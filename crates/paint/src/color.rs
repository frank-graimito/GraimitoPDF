//! Espacios de color (ISO 32000-1, §8.6) hacia DeviceRGB sin linealizar.
//!
//! **CMYK.** La arena solo fija los extremos (conformidad: papel y negro, con `0 0 0 1` → `(0,0,0)` o
//! `(35,31,32)`) y, en los PDFs reales, coincidir a ±32 niveles con algún juez. Se usa una tabla de 9⁴ colores
//! calculada de un perfil SWOP de licencia libre (`cmyk.py`, NOTICE.md). Diferencia con lo que dibujan los jueces
//! en 6.561 mezclas (media · máxima · % de más de 32 niveles):
//!
//! | Conversión | MuPDF | PDFium | PDFKit | Poppler |
//! |---|---|---|---|---|
//! | tabla de 9⁴ | 1,7 · 20 · 0 | 1,6 · 14 · 0 | 13 · 42 · 0,1 | 12 · 68 · 2 |
//! | multilineal entre las 16 tintas llenas | 13 · 68 · 2 | 13 · 65 · 2 | 11 · 68 · 1,2 | 2,9 · 15 · 0 |
//!
//! Las fórmulas sin perfil, `(1−c)(1−k)` y `1 − min(1, c+k)` (§10.3.5), se van más de 32 niveles en el 21 % y el
//! 70 % de las mezclas. Es también lo que se ve al imprimir: el cian puro no es `(0,255,255)`.
use crate::icc::{self, Curve, Profile};
use gr_base::{Budget, Error, Result};
use gr_psfn::{Compiled, FnSpec, Function};
use std::sync::{Arc, OnceLock};

/// Muestras que se convierten de una vez.
const BATCH: usize = 256;
/// Componentes de un DeviceN (el límite de ISO 32000-2).
const MAX_COMPS: usize = 32;
const BAD: Error = Error::Syntax("espacio de color");

/// Espacio de color tal como viene en el fichero, con sus objetos ya resueltos.
#[derive(Clone)]
pub enum ColorSpec {
    /// Perfil o sustitución ya resuelto en la página.
    Ready(ColorSpace),
    Gray,
    Rgb,
    Cmyk,
    CalGray {
        white: [f64; 3],
        gamma: f64,
    },
    /// `matrix` en el orden del fichero: `XA YA ZA XB YB ZB XC YC ZC`.
    CalRgb {
        white: [f64; 3],
        gamma: [f64; 3],
        matrix: [f64; 9],
    },
    /// `range`: `amin amax bmin bmax`.
    Lab {
        white: [f64; 3],
        range: [f64; 4],
    },
    Icc {
        n: usize,
        profile: Vec<u8>,
        range: Option<Vec<f64>>,
        alternate: Option<Box<ColorSpec>>,
    },
    Indexed {
        base: Box<ColorSpec>,
        hival: i64,
        table: Vec<u8>,
    },
    Separation {
        name: Vec<u8>,
        alternate: Box<ColorSpec>,
        tint: Function,
    },
    DeviceN {
        names: Vec<Vec<u8>>,
        alternate: Box<ColorSpec>,
        tint: Function,
    },
}

/// `/DefaultGray`, `/DefaultRGB` y `/DefaultCMYK` de los recursos vigentes: sustituyen a los de dispositivo,
/// también cuando son la base de un Indexed o el alternativo de una tinta (§8.6.5.6).
#[derive(Clone, Default)]
pub struct Defaults {
    pub gray: Option<ColorSpec>,
    pub rgb: Option<ColorSpec>,
    pub cmyk: Option<ColorSpec>,
}

/// Espacio listo para convertir. Clonarlo es barato.
#[derive(Clone)]
pub struct ColorSpace(Arc<Inner>);

struct Inner {
    kind: Kind,
    /// Intervalo válido de cada componente.
    ranges: Vec<[f64; 2]>,
}

enum Kind {
    /// Nodos, y los mismos empaquetados para [`Fast`].
    Grid(Vec<u8>, OnceLock<Nodes>),
    /// La conversión delega, pero el color inicial depende del espacio
    /// declarado: DeviceCMYK (negro) o ICC con perfil roto (ceros).
    DefaultCmyk(ColorSpace),
    Alternate(ColorSpace),
    Gray,
    Rgb,
    Cmyk,
    /// Curva por componente y matriz a RGB lineal: CalRGB e ICC de matriz.
    Matrix([Curve; 3], [[f64; 3]; 3]),
    /// Gris con curva (CalGray, ICC gris); `true` si la curva da L*.
    Luma(Curve, bool),
    /// Blanco y matriz de XYZ a RGB lineal.
    Lab([f64; 3], [[f64; 3]; 3]),
    Palette(Vec<[f32; 3]>),
    Tint(Function, Compiled, ColorSpace),
    /// Separation /None y DeviceN de solo /None: no deja marca.
    None,
}

/// sRGB de las 9⁴ mezclas de ocho en ocho avos, con `k` como índice más rápido. Lo genera `cmyk.py`; ver NOTICE.md.
static INKS: &[u8; 9 * 9 * 9 * 9 * 3] = include_bytes!("cmyk.bin");

/// Interpola en el símplex que contiene la mezcla: cinco lecturas en vez de las dieciséis de la multilineal, con el
/// mismo error frente al perfil. En coma fija, así que en los nodos sale el valor de la tabla. Aguanta NaN: da 0.
#[inline]
pub(crate) fn cmyk(c: f32, m: f32, y: f32, k: f32) -> [f32; 3] {
    simplex::<8>(INKS, [(c, 729), (m, 81), (y, 9), (k, 1)])
}

#[inline]
fn simplex<const LAST: u32>(table: &[u8], components: [(f32, u32); 4]) -> [f32; 3] {
    const ONE: u32 = 1 << 15;
    let mut at = 0;
    // Resto de cada eje en los bits altos y su paso por la tabla en los bajos: se ordenan juntos.
    let mut axis = components.map(|(v, step)| {
        let v = ((v * (LAST * ONE) as f32) as u32).min(LAST * ONE);
        let cell = (v / ONE).min(LAST - 1);
        at += cell * step;
        (v - cell * ONE) << 16 | step
    });
    for (i, j) in [(0, 1), (2, 3), (0, 2), (1, 3), (1, 2)] {
        (axis[i], axis[j]) = (axis[i].max(axis[j]), axis[i].min(axis[j]));
    }
    let mut sum = [0; 3];
    let mut left = ONE;
    for next in axis.into_iter().chain([0]) {
        let weight = left - (next >> 16);
        let ink = &table[3 * at as usize..][..3];
        for (s, &v) in sum.iter_mut().zip(ink) {
            *s += weight * v as u32;
        }
        left = next >> 16;
        at += next & 0xffff;
    }
    sum.map(|s| s as f32 / (255 * ONE) as f32)
}

/// Nodos de una rejilla de colores, con 21 bits por canal: caben los de `255 · PART`.
type Nodes = Arc<[u64]>;
/// Partes de una celda de la rejilla.
const PART: u32 = 1 << 13;
/// Niveles de luz lineal de [`Fast::Matrix`]. Cerca del negro, uno son 0,2 niveles de sRGB.
const LIGHTS: usize = 1 << 14;

fn pack(table: &[u8]) -> Nodes {
    table.as_chunks::<3>().0.iter().map(|p| p[0] as u64 | (p[1] as u64) << 21 | (p[2] as u64) << 42).collect()
}

/// Conversión de componentes de 8 bits a sRGB de 16, con lo que depende de cada uno ya calculado.
pub(crate) enum Fast {
    /// Lo que aporta cada componente a la luz de los tres canales, en `LIGHTS`.
    Matrix(Vec<[[f32; 4]; 256]>),
    /// Como [`simplex`]. Por componente y valor: su celda, y el resto y el paso como allí.
    Grid(Vec<[(u32, u32); 256]>, Nodes),
}

impl Fast {
    pub fn comps(&self) -> usize {
        match self {
            Fast::Matrix(_) => 3,
            Fast::Grid(axes, _) => axes.len(),
        }
    }

    /// Lo que ocupan sus tablas, sin los nodos, que son del espacio de color.
    pub fn bytes(&self) -> usize {
        match self {
            Fast::Matrix(t) => size_of_val(&t[..]),
            Fast::Grid(t, _) => size_of_val(&t[..]),
        }
    }

    pub fn row(&self, src: &[u8], out: &mut [[u16; 4]]) {
        match self {
            Fast::Matrix(columns) => {
                static T: OnceLock<Vec<u16>> = OnceLock::new();
                let code = |i: usize| (encode(i as f64 / LIGHTS as f64) * 65535.0 + 0.5) as u16;
                let table: &[u16; LIGHTS + 1] =
                    T.get_or_init(|| (0..=LIGHTS).map(code).collect()).as_slice().try_into().expect("LIGHTS + 1");
                let [r, g, b] = &columns[..] else { return };
                for (o, p) in out.iter_mut().zip(src.as_chunks::<3>().0) {
                    let (r, g, b) = (&r[p[0] as usize], &g[p[1] as usize], &b[p[2] as usize]);
                    let light: [f32; 4] = std::array::from_fn(|c| r[c] + g[c] + b[c]);
                    let [r, g, b, _] = light.map(|v| table[(v as u32 as usize).min(LIGHTS)]);
                    *o = [r, g, b, u16::MAX];
                }
            }
            Fast::Grid(axes, nodes) => match &axes[..] {
                [x, y, z] => {
                    for (o, p) in out.iter_mut().zip(src.as_chunks::<3>().0) {
                        let axis = [x[p[0] as usize], y[p[1] as usize], z[p[2] as usize]];
                        *o = blend(nodes, axis, &[(0, 1), (1, 2), (0, 1)]);
                    }
                }
                [x, y, z, w] => {
                    for (o, p) in out.iter_mut().zip(src.as_chunks::<4>().0) {
                        let axis = [x[p[0] as usize], y[p[1] as usize], z[p[2] as usize], w[p[3] as usize]];
                        *o = blend(nodes, axis, &[(0, 1), (2, 3), (0, 2), (1, 3), (1, 2)]);
                    }
                }
                _ => {}
            },
        }
    }
}

/// Lo de [`simplex`], con los tres canales a la vez en un entero. `sort`: red que ordena los ejes.
#[inline(always)]
fn blend<const N: usize>(nodes: &[u64], axis: [(u32, u32); N], sort: &[(usize, usize)]) -> [u16; 4] {
    let mut at: u32 = axis.iter().map(|a| a.0).sum();
    let mut axis = axis.map(|a| a.1);
    for &(i, j) in sort {
        (axis[i], axis[j]) = (axis[i].max(axis[j]), axis[i].min(axis[j]));
    }
    let (mut sum, mut left) = (0, PART);
    for next in axis {
        sum += nodes[at as usize] * (left - (next >> 16)) as u64;
        left = next >> 16;
        at += next & 0xffff;
    }
    sum += nodes[at as usize] * left as u64;
    let level = |shift: u32| (((sum >> shift) as u32 & 0x1f_ffff) * 257 + PART / 2).div_euclid(PART) as u16;
    [level(0), level(21), level(42), u16::MAX]
}

/// Aguanta NaN: da `lo`.
#[inline]
fn clamp(v: f64, [lo, hi]: [f64; 2]) -> f64 {
    v.max(lo).min(hi)
}

/// Luz lineal → sRGB, con tabla: el error (< 2e-5) queda muy por debajo de medio nivel de 8 bits.
pub(crate) fn encode(v: f64) -> f32 {
    const N: usize = 4096;
    static T: OnceLock<Vec<f32>> = OnceLock::new();
    let t = T.get_or_init(|| {
        let f = |i: usize| {
            let v = i as f64 / N as f64;
            (if v <= 0.0031308 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }) as f32
        };
        (0..N).map(f).chain([1.0, 1.0]).collect()
    });
    let u = (clamp(v, [0.0, 1.0]) * N as f64) as f32;
    let i = u as usize;
    t[i] + (t[i + 1] - t[i]) * (u - i as f32)
}

pub(crate) fn dot(m: &[f64; 3], v: [f64; 3]) -> f64 {
    m[0] * v[0] + m[1] * v[1] + m[2] * v[2]
}

/// De XYZ con blanco `w` a RGB lineal: adaptación de Bradford a D65 y matriz de sRGB. El blanco da (1, 1, 1).
pub(crate) fn from_xyz(w: [f64; 3]) -> Result<[[f64; 3]; 3]> {
    const CONE: [[f64; 3]; 3] = [[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]];
    const BACK: [[f64; 3]; 3] =
        [[0.9869929, -0.1470543, 0.1599627], [0.4323053, 0.5183603, 0.0492912], [-0.0085287, 0.0400428, 0.9684867]];
    const RGB: [[f64; 3]; 3] =
        [[3.2404542, -1.5371385, -0.4985314], [-0.9692660, 1.8760108, 0.0415560], [0.0556434, -0.2040259, 1.0572252]];
    if !w.iter().all(|v| v.is_finite() && *v > 0.0) {
        return Err(BAD);
    }
    let d65 = [0.95047, 1.0, 1.08883];
    // Filas de RGB·BACK, escaladas por la razón entre blancos, y por CONE.
    let mut m = [[0.0; 3]; 3];
    for (row, line) in m.iter_mut().enumerate() {
        for (cone, axis) in CONE.iter().enumerate() {
            let gain = dot(axis, d65) / dot(axis, w);
            let k = (0..3).map(|j| RGB[row][j] * BACK[j][cone]).sum::<f64>() * gain;
            (0..3).for_each(|j| line[j] += k * axis[j]);
        }
        let white = dot(line, w);
        line.iter_mut().for_each(|v| *v /= white);
    }
    if m.iter().flatten().all(|v| v.is_finite()) { Ok(m) } else { Err(BAD) }
}

fn valid_ranges(range: Option<&[f64]>, n: usize) -> Option<Vec<[f64; 2]>> {
    let r = range?;
    (r.len() == 2 * n && r.as_chunks::<2>().0.iter().all(|p| p[0] <= p[1]) && r.iter().all(|v| v.is_finite()))
        .then(|| r.as_chunks::<2>().0.to_vec())
}

impl ColorSpace {
    /// Identidad del espacio compilado para las cachés que dependen del color heredado.
    pub fn same(&self, other: &Self) -> bool {
        // Los de dispositivo son iguales aunque los haya construido cada página.
        let kinds = || std::mem::discriminant(&self.0.kind) == std::mem::discriminant(&other.0.kind);
        Arc::ptr_eq(&self.0, &other.0) || (self.is_device() && kinds())
    }

    pub fn is_device(&self) -> bool {
        matches!(self.0.kind, Kind::Gray | Kind::Rgb | Kind::Cmyk)
    }

    pub fn new(spec: &ColorSpec, defaults: &Defaults) -> Result<Self> {
        Self::budgeted(spec, defaults, &Budget::new(u64::MAX, u64::MAX))
    }

    pub fn budgeted(spec: &ColorSpec, defaults: &Defaults, budget: &Budget) -> Result<Self> {
        Self::build(spec, defaults, 0, budget)
    }

    /// Solo el perfil. El alternativo puede depender de los recursos locales.
    pub fn icc(profile: &[u8], n: usize, range: Option<&[f64]>, budget: &Budget) -> Result<Self> {
        if n == 3 && profile.get(16..20) == Some(b"Lab ") && profile.get(36..40) == Some(b"acsp") {
            let white = [0.9642, 1.0, 0.8249];
            let ranges = valid_ranges(range, n).unwrap_or_else(|| vec![[0., 100.], [-128., 127.], [-128., 127.]]);
            return Ok(Self::of(Kind::Lab(white, from_xyz(white)?), ranges));
        }
        let p = icc::parse(profile, n)?;
        let bytes = |curve: &Curve| if let Curve::Table(t) = curve { t.capacity() as u64 * 4 } else { 0 };
        budget.take(match &p {
            Profile::Grid(t) => t.capacity() as u64,
            Profile::Gray(c, _) => bytes(c),
            Profile::Rgb(c, _) => c.iter().map(bytes).sum(),
        })?;
        Self::profile(p, n, range)
    }

    /// Operaciones de funciones de tinta por muestra.
    pub fn cost(&self) -> u64 {
        match &self.0.kind {
            Kind::DefaultCmyk(a) | Kind::Alternate(a) => a.cost(),
            Kind::Tint(f, _, a) => f.cost().saturating_add(a.cost()),
            _ => 0,
        }
    }

    /// Trabajo con la función ya compilada para muchas muestras.
    pub fn batch_cost(&self) -> u64 {
        match &self.0.kind {
            Kind::DefaultCmyk(a) | Kind::Alternate(a) => a.batch_cost(),
            Kind::Tint(_, c, a) => c.cost().saturating_add(a.batch_cost()),
            _ => 0,
        }
    }

    /// Nanosegundos, más o menos, por muestra de una imagen, si convertirla cuesta más que leerla. Solo para repartir el
    /// trabajo: no se cobra.
    pub fn pixel_time(&self) -> u64 {
        match &self.0.kind {
            Kind::DefaultCmyk(a) | Kind::Alternate(a) => a.pixel_time(),
            Kind::Tint(..) => self.batch_cost().saturating_mul(8),
            Kind::Lab(..) => 25,
            _ => 0,
        }
    }

    /// DeviceGray, DeviceRGB o DeviceCMYK según el número de componentes.
    pub fn device(n: usize) -> Result<Self> {
        let kind = match n {
            1 => Kind::Gray,
            3 => Kind::Rgb,
            4 => Kind::Cmyk,
            _ => return Err(BAD),
        };
        Ok(Self::of(kind, vec![[0.0, 1.0]; n]))
    }

    fn of(kind: Kind, ranges: Vec<[f64; 2]>) -> Self {
        ColorSpace(Arc::new(Inner { kind, ranges }))
    }

    fn build(spec: &ColorSpec, defaults: &Defaults, depth: usize, budget: &Budget) -> Result<Self> {
        if depth > 8 {
            return Err(Error::Limit("espacios de color anidados"));
        }
        let device = |n: usize, other: &Option<ColorSpec>| match other {
            // Un Default no se redefine a sí mismo, y uno roto o de otro número de componentes no cuenta.
            Some(s) => match Self::build(s, &Defaults::default(), depth + 1, budget) {
                Ok(cs) if cs.comps() == n => Ok(cs),
                Err(e @ Error::Limit(_)) => Err(e),
                _ => Self::device(n),
            },
            None => Self::device(n),
        };
        let unit = |n: usize| vec![[0.0, 1.0]; n];
        Ok(match spec {
            ColorSpec::Ready(cs) => cs.clone(),
            ColorSpec::Gray => device(1, &defaults.gray)?,
            ColorSpec::Rgb => device(3, &defaults.rgb)?,
            ColorSpec::Cmyk => {
                let cs = device(4, &defaults.cmyk)?;
                if defaults.cmyk.is_some() { Self::of(Kind::DefaultCmyk(cs.clone()), cs.0.ranges.clone()) } else { cs }
            }
            ColorSpec::CalGray { white, gamma } => {
                from_xyz(*white)?;
                Self::of(Kind::Luma(power(*gamma)?, false), unit(1))
            }
            ColorSpec::CalRgb { white, gamma, matrix: m } => {
                if !m.iter().all(|v| v.is_finite()) {
                    return Err(BAD);
                }
                let to = from_xyz(*white)?;
                let columns = to.map(|r| [0, 3, 6].map(|j| dot(&r, [m[j], m[j + 1], m[j + 2]])));
                let curves = [power(gamma[0])?, power(gamma[1])?, power(gamma[2])?];
                Self::of(Kind::Matrix(curves, columns), unit(3))
            }
            ColorSpec::Lab { white, range: r } => {
                if !(r[0] <= r[1] && r[2] <= r[3] && r.iter().all(|v| v.is_finite())) {
                    return Err(BAD);
                }
                let ranges = vec![[0.0, 100.0], [r[0], r[1]], [r[2], r[3]]];
                Self::of(Kind::Lab(*white, from_xyz(*white)?), ranges)
            }
            ColorSpec::Icc { n, profile, range, alternate } => {
                let own = Self::icc(profile, *n, range.as_deref(), budget);
                let cs = match (own, alternate) {
                    (Ok(cs), _) => return Ok(cs),
                    (Err(e @ Error::Limit(_)), _) => return Err(e),
                    (Err(_), Some(a)) => match Self::build(a, defaults, depth + 1, budget) {
                        Ok(cs) if cs.comps() == *n => cs,
                        Err(e @ Error::Limit(_)) => return Err(e),
                        _ => Self::device(*n)?,
                    },
                    (Err(_), None) => Self::device(*n)?,
                };
                let ranges = valid_ranges(range.as_deref(), *n).unwrap_or_else(|| cs.0.ranges.clone());
                Self::of(Kind::Alternate(cs), ranges)
            }
            ColorSpec::Indexed { base, hival, table } => {
                let base = Self::build(base, defaults, depth + 1, budget)?;
                if !base.marks() {
                    return Ok(Self::of(Kind::None, unit(1)));
                }
                let last = (*hival).clamp(0, 255) as usize;
                let n = base.comps();
                budget.work(base.batch_cost().saturating_mul(last as u64 + 1).div_ceil(8))?;
                budget.take(12 * (last as u64 + 1))?;
                let decode = base.decode(8);
                // Entradas que faltan: ceros.
                let at = |i: usize, c: usize| table.get(i * n + c).copied().unwrap_or(0) as f64;
                let cols: Vec<Vec<f64>> = (0..n)
                    .map(|c| {
                        (0..=last).map(|i| decode[c][0] + at(i, c) * (decode[c][1] - decode[c][0]) / 255.0).collect()
                    })
                    .collect();
                let mut colors = vec![[0.0; 3]; last + 1];
                base.convert(&cols.iter().map(|c| &c[..]).collect::<Vec<_>>(), &mut colors);
                Self::of(Kind::Palette(colors), vec![[0.0, last as f64]])
            }
            ColorSpec::Separation { name, .. } if name == b"None" => Self::of(Kind::None, unit(1)),
            ColorSpec::Separation { alternate, tint, .. } => {
                match Self::tint(1, alternate, tint, defaults, depth, budget) {
                    // Con una función o un alternativo que no valen, la tinta va a los cuatro del CMYK: a más, más oscuro.
                    Err(Error::Syntax(_)) => {
                        let (domain, c0, c1) = (unit(1), vec![0.0; 4], vec![1.0; 4]);
                        let all = Function::parse(&FnSpec::Exponential { domain, range: vec![], c0, c1, n: 1.0 })?;
                        Self::tint(1, &ColorSpec::Cmyk, &all, defaults, depth, budget)?
                    }
                    cs => cs?,
                }
            }
            ColorSpec::DeviceN { names, alternate, tint } => {
                if names.is_empty() || names.len() > MAX_COMPS {
                    return Err(Error::Limit("tintas de DeviceN"));
                }
                if names.iter().all(|n| n == b"None") {
                    Self::of(Kind::None, unit(names.len()))
                } else {
                    Self::tint(names.len(), alternate, tint, defaults, depth, budget)?
                }
            }
        })
    }

    fn tint(
        n: usize,
        alternate: &ColorSpec,
        tint: &Function,
        defaults: &Defaults,
        depth: usize,
        budget: &Budget,
    ) -> Result<Self> {
        let alt = Self::build(alternate, defaults, depth + 1, budget)?;
        if tint.inputs() != n || tint.outputs() < alt.comps() {
            return Err(BAD);
        }
        budget.work(tint.cost())?;
        Ok(Self::of(Kind::Tint(tint.clone(), tint.compile(), alt), vec![[0.0, 1.0]; n]))
    }

    fn profile(p: Profile, n: usize, range: Option<&[f64]>) -> Result<Self> {
        let d50 = [0.9642, 1.0, 0.8249];
        let kind = match p {
            Profile::Grid(t) => Kind::Grid(t, OnceLock::new()),
            Profile::Gray(c, lab) => Kind::Luma(c, lab),
            Profile::Rgb(curves, m) => {
                let to = from_xyz(d50)?;
                Kind::Matrix(curves, to.map(|r| [0, 1, 2].map(|j| dot(&r, [m[0][j], m[1][j], m[2][j]]))))
            }
        };
        let ranges = valid_ranges(range, n).unwrap_or_else(|| vec![[0., 1.]; n]);
        if matches!(kind, Kind::Grid(..)) {
            return Ok(Self::of(kind, ranges));
        }
        let cs = Self::of(kind, ranges.clone());
        // Un perfil que no se aparta ni medio nivel de sRGB es DeviceRGB (o DeviceGray): casi todos los reales.
        const STEPS: usize = 17;
        let count = STEPS.pow(n as u32);
        let cols: Vec<Vec<f64>> = (0..n)
            .map(|c| (0..count).map(|i| (i / STEPS.pow(c as u32) % STEPS) as f64 / (STEPS - 1) as f64).collect())
            .collect();
        let mut out = vec![[0.0; 3]; count];
        cs.convert(&cols.iter().map(|c| &c[..]).collect::<Vec<_>>(), &mut out);
        let same = |i: usize| (0..3).all(|c| (out[i][c] as f64 - cols[c.min(n - 1)][i]).abs() <= 0.5 / 255.0);
        if (0..count).all(same) {
            return Ok(Self::of(if n == 1 { Kind::Gray } else { Kind::Rgb }, ranges));
        }
        Ok(cs)
    }

    pub fn comps(&self) -> usize {
        self.0.ranges.len()
    }

    /// `false` si pintar con este espacio no deja marca (tinta `/None`).
    pub fn marks(&self) -> bool {
        match &self.0.kind {
            Kind::Alternate(a) | Kind::DefaultCmyk(a) => a.marks(),
            Kind::None => false,
            _ => true,
        }
    }

    /// Los valores son ya los de DeviceRGB o DeviceGray: una imagen de 8 bits no necesita conversión.
    pub(crate) fn is_plain(&self) -> bool {
        matches!(self.0.kind, Kind::Gray | Kind::Rgb)
    }

    /// Conversión con tablas de tres o cuatro componentes de 8 bits, si este espacio la tiene.
    pub(crate) fn fast(&self, decode: &[[f64; 2]]) -> Option<Fast> {
        let value = |c: usize, i: usize| {
            let [lo, hi] = decode[c];
            clamp(lo + i as f64 * (hi - lo) / 255.0, [0.0, 1.0])
        };
        let grid = |nodes: &Nodes, last: usize| {
            let n = decode.len();
            let axis = |c: usize| {
                let step = (last + 1).pow((n - 1 - c) as u32);
                std::array::from_fn(|i| {
                    let v = (value(c, i) * (last as u32 * PART) as f64 + 0.5) as u32;
                    let cell = (v / PART).min(last as u32 - 1);
                    (cell * step as u32, (v - cell * PART) << 16 | step as u32)
                })
            };
            Some(Fast::Grid((0..n).map(axis).collect(), nodes.clone()))
        };
        match &self.0.kind {
            Kind::DefaultCmyk(a) | Kind::Alternate(a) => a.fast(decode),
            Kind::Cmyk => {
                static NODES: OnceLock<Nodes> = OnceLock::new();
                grid(NODES.get_or_init(|| pack(INKS)), 8)
            }
            Kind::Grid(t, nodes) => grid(nodes.get_or_init(|| pack(t)), if decode.len() == 3 { 16 } else { 8 }),
            Kind::Matrix(curves, m) => {
                let mut columns = vec![[[0.0; 4]; 256]; 3];
                for (c, column) in columns.iter_mut().enumerate() {
                    for (i, v) in column.iter_mut().enumerate() {
                        let light = curves[c].eval(value(c, i)) * LIGHTS as f64;
                        // El medio que falta para redondear, repartido entre las tres.
                        (0..3).for_each(|r| v[r] = (m[r][c] * light + 0.5 / 3.0) as f32);
                    }
                }
                Some(Fast::Matrix(columns))
            }
            _ => None,
        }
    }

    /// Color inicial tras `cs`/`CS` (tabla 74).
    pub fn initial(&self) -> Vec<f64> {
        match self.0.kind {
            Kind::Cmyk | Kind::DefaultCmyk(_) => vec![0.0, 0.0, 0.0, 1.0],
            Kind::Tint(..) | Kind::None => vec![1.0; self.comps()],
            _ => self.0.ranges.iter().map(|&r| clamp(0.0, r)).collect(),
        }
    }

    /// `/Decode` por omisión de una imagen de `bits` por componente (tabla 90).
    pub fn decode(&self, bits: u8) -> Vec<[f64; 2]> {
        match self.0.kind {
            Kind::Palette(_) => vec![[0.0, ((1u64 << bits.min(16)) - 1) as f64]],
            _ => self.0.ranges.clone(),
        }
    }

    /// Un color. Los componentes que falten valen 0; los que se salgan de su intervalo se recortan.
    pub fn to_rgb(&self, comps: &[f64]) -> [f32; 3] {
        let cols: Vec<[f64; 1]> = (0..self.comps()).map(|i| [comps.get(i).copied().unwrap_or(0.0)]).collect();
        let mut out = [[0.0; 3]];
        self.convert(&cols.iter().map(|c| &c[..]).collect::<Vec<_>>(), &mut out);
        out[0]
    }

    /// Muchos colores, por columnas: `cols[c][i]` es el componente `c` de la muestra `i`. Da los mismos bits
    /// que [`Self::to_rgb`]. Donde falle la función de tinta, sus salidas valen 0.
    ///
    /// # Panics
    /// Si `cols` no trae `comps()` columnas de `out.len()` valores.
    pub fn convert(&self, cols: &[&[f64]], out: &mut [[f32; 3]]) {
        assert!(cols.len() == self.comps() && cols.iter().all(|c| c.len() == out.len()));
        const UNIT: [f64; 2] = [0.0, 1.0];
        let f = |c: usize, i: usize| clamp(cols[c][i], UNIT) as f32;
        let each = out.iter_mut().enumerate();
        match &self.0.kind {
            Kind::DefaultCmyk(a) | Kind::Alternate(a) => a.convert(cols, out),
            Kind::Grid(t, _) if cols.len() == 3 => {
                each.for_each(|(i, o)| *o = simplex::<16>(t, [(f(0, i), 289), (f(1, i), 17), (f(2, i), 1), (0., 0)]))
            }
            Kind::Grid(t, _) => each
                .for_each(|(i, o)| *o = simplex::<8>(t, [(f(0, i), 729), (f(1, i), 81), (f(2, i), 9), (f(3, i), 1)])),
            Kind::Gray => each.for_each(|(i, o)| *o = [f(0, i); 3]),
            Kind::Rgb => each.for_each(|(i, o)| *o = [f(0, i), f(1, i), f(2, i)]),
            Kind::Cmyk => each.for_each(|(i, o)| *o = cmyk(f(0, i), f(1, i), f(2, i), f(3, i))),
            Kind::None => out.fill([1.0; 3]),
            Kind::Matrix(curves, m) => each.for_each(|(i, o)| {
                let v = [0, 1, 2].map(|c| curves[c].eval(clamp(cols[c][i], UNIT)));
                *o = [0, 1, 2].map(|r| encode(dot(&m[r], v)));
            }),
            Kind::Luma(curve, lab) => each.for_each(|(i, o)| {
                let v = curve.eval(clamp(cols[0][i], UNIT));
                *o = [encode(if *lab { cube((100.0 * v + 16.0) / 116.0) } else { v }); 3];
            }),
            Kind::Lab(w, m) => each.for_each(|(i, o)| {
                let v = [0, 1, 2].map(|c| clamp(cols[c][i], self.0.ranges[c]));
                let y = (v[0] + 16.0) / 116.0;
                let xyz = [w[0] * cube(y + v[1] / 500.0), w[1] * cube(y), w[2] * cube(y - v[2] / 200.0)];
                *o = [0, 1, 2].map(|r| encode(dot(&m[r], xyz)));
            }),
            Kind::Palette(colors) => each.for_each(|(i, o)| {
                // Redondear y recortar; `as` satura y manda NaN a 0.
                *o = colors[((cols[0][i] + 0.5).floor() as usize).min(colors.len() - 1)];
            }),
            Kind::Tint(tint, compiled, alt) => {
                let (n, wide) = (alt.comps(), tint.outputs());
                let mut vals = vec![0.0; wide * BATCH.min(out.len())];
                for (b, out) in out.chunks_mut(BATCH).enumerate() {
                    let len = out.len();
                    let mut args = [&[][..]; MAX_COMPS];
                    for (a, c) in args.iter_mut().zip(cols) {
                        *a = &c[b * BATCH..b * BATCH + len];
                    }
                    batch(tint, compiled, &args[..cols.len()], &mut vals[..wide * len]);
                    let mut alts = [&[][..]; MAX_COMPS];
                    for (a, c) in alts.iter_mut().zip(vals.chunks_exact(len)) {
                        *a = c;
                    }
                    alt.convert(&alts[..n], out);
                }
            }
        }
    }
}

/// Evalúa una función por columnas (`out`: una detrás de otra). Si el lote falla se repite punto a punto,
/// para que un punto malo no estropee a sus vecinos: ese da ceros.
pub(crate) fn batch(f: &Function, compiled: &Compiled, args: &[&[f64]], out: &mut [f64]) {
    let n = args[0].len();
    let mut cols: Vec<&mut [f64]> = out.chunks_exact_mut(n).collect();
    if compiled.eval_batch(args, &mut cols).is_ok() {
        return;
    }
    let (mut x, mut y) = (vec![0.0; args.len()], vec![0.0; cols.len()]);
    for i in 0..n {
        x.iter_mut().zip(args).for_each(|(x, a)| *x = a[i]);
        if f.eval(&x, &mut y).is_err() {
            y.fill(0.0);
        }
        cols.iter_mut().zip(&y).for_each(|(c, &y)| c[i] = y);
    }
}

/// `x^gamma` como curva.
fn power(gamma: f64) -> Result<Curve> {
    if !(gamma.is_finite() && gamma > 0.0) {
        return Err(BAD);
    }
    Ok(Curve::Formula([gamma, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0]))
}

/// Inversa de la función de L*: `t³`, o el tramo recto cerca del negro.
pub(crate) fn cube(t: f64) -> f64 {
    if t > 6.0 / 29.0 { t * t * t } else { 3.0 * (6.0 / 29.0) * (6.0 / 29.0) * (t - 4.0 / 29.0) }
}
