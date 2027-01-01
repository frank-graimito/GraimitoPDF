//! Sombreados de función, axiales y radiales (ISO 32000-1, §8.7.4.5.2 a .4).
//!
//! Cada píxel se evalúa en su centro, en f64 y en el orden en que lo escribe el PDF: sin rejillas y sin componer
//! matrices que el fichero da por separado. En los de un parámetro el color sale de [`Shades`], que solo interpola
//! donde se ha visto que da igual.
use crate::color::{ColorSpace, batch};
use gr_base::{Error, Matrix, Paint, Rect, Result, Rgba};
use gr_psfn::{Compiled, Function};
use std::sync::{Arc, OnceLock, PoisonError};

/// Píxeles que se evalúan de una vez.
const BATCH: usize = 256;
const BAD: Error = Error::Syntax("sombreado");

/// Lo común a todos los sombreados.
#[derive(Clone)]
pub struct Look {
    pub space: ColorSpace,
    /// `/Function`: ninguna (solo mallas), una con todas las salidas o una por componente.
    pub functions: Vec<Function>,
    /// `/Background`. Solo cuenta en un patrón: con `sh`, dejarlo en `None`.
    pub background: Option<Vec<f64>>,
    /// `/BBox`, en el espacio del sombreado. Se comprueba en el centro del píxel; quien quiera el borde
    /// suavizado recorta con la figura y lo deja en `None`.
    pub bbox: Option<Rect>,
}

#[derive(Debug, Clone, Copy)]
pub enum Geometry {
    /// Tipo 1. `domain`: `x0 x1 y0 y1`.
    Function { domain: [f64; 4], matrix: Matrix },
    /// Tipo 2. `coords`: `x0 y0 x1 y1`.
    Axial { coords: [f64; 4], domain: [f64; 2], extend: [bool; 2] },
    /// Tipo 3. `coords`: `x0 y0 r0 x1 y1 r1`.
    Radial { coords: [f64; 6], domain: [f64; 2], extend: [bool; 2] },
}

/// Inversa de una matriz tal como se aplica aquí: primero se resta el origen y luego se multiplica por la
/// inversa de la parte lineal. Con los ejes derechos eso es `(px − e)·(1/a)`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Inverse {
    e: f64,
    f: f64,
    x: [f64; 2],
    y: [f64; 2],
}

impl Inverse {
    pub fn new(m: &Matrix) -> Option<Self> {
        let (x, y) = if m.b == 0.0 && m.c == 0.0 {
            ([1.0 / m.a, 0.0], [0.0, 1.0 / m.d])
        } else if m.a == 0.0 && m.d == 0.0 {
            ([0.0, 1.0 / m.b], [1.0 / m.c, 0.0])
        } else {
            let k = m.det();
            ([m.d / k, -m.c / k], [-m.b / k, m.a / k])
        };
        let all = [m.e, m.f, x[0], x[1], y[0], y[1]];
        all.iter().all(|v| v.is_finite()).then_some(Inverse { e: m.e, f: m.f, x, y })
    }

    #[inline]
    pub fn apply(&self, (px, py): (f64, f64)) -> (f64, f64) {
        let (u, v) = (px - self.e, py - self.f);
        (u * self.x[0] + v * self.x[1], u * self.y[0] + v * self.y[1])
    }
}

/// De píxeles al espacio del sombreado, pasando por el de la página.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ToShading {
    Affine { base: Inverse, ctm: Option<Inverse> },
    Page { bbox: Rect, pixels: (f64, f64), rotate: u16 },
}

impl ToShading {
    pub fn new(ctm: &Matrix, base: &Matrix) -> Option<Self> {
        let ctm = if *ctm == Matrix::IDENTITY { None } else { Some(Inverse::new(ctm)?) };
        Some(Self::Affine { base: Inverse::new(base)?, ctm })
    }

    /// Centro del píxel `(x, y)`.
    #[inline]
    pub fn center(&self, x: i32, y: i32) -> (f64, f64) {
        let (x, y) = (x as f64 + 0.5, y as f64 + 0.5);
        match *self {
            Self::Affine { base, ctm } => {
                let p = base.apply((x, y));
                ctm.map_or(p, |m| m.apply(p))
            }
            Self::Page { bbox: b, pixels: (w, h), rotate } => {
                // Deshacer el giro en píxeles y medir desde la esquina superior izquierda.
                // Si el producto es exacto, la distancia al borde solo redondea al dividir.
                let (u, v, nx, ny) = match rotate {
                    90 => (y, w - x, h, w),
                    180 => (w - x, h - y, w, h),
                    270 => (h - y, x, h, w),
                    _ => (x, y, w, h),
                };
                (b.x0 + u * (b.x1 - b.x0) / nx, b.y1 - v * (b.y1 - b.y0) / ny)
            }
        }
    }
}

/// `/BBox` y `/Background` ya listos.
#[derive(Clone, Copy)]
pub(crate) struct Frame {
    bbox: Option<Rect>,
    background: Rgba,
}

impl Frame {
    pub fn new(look: &Look) -> Self {
        let background = look.background.as_ref().map_or([0.0; 4], |c| opaque(look.space.to_rgb(c)));
        Frame { bbox: look.bbox, background }
    }

    /// Color de lo que el sombreado no cubre. Fuera de la caja no hay ni fondo, como en MuPDF, PDFium y Poppler.
    pub fn outside(&self) -> Rgba {
        self.background
    }

    pub fn boxed(&self) -> bool {
        self.bbox.is_some()
    }

    #[inline]
    pub fn covers(&self, (x, y): (f64, f64)) -> bool {
        self.bbox.is_none_or(|b| x >= b.x0 && x <= b.x1 && y >= b.y0 && y <= b.y1)
    }
}

pub(crate) fn opaque([r, g, b]: [f32; 3]) -> Rgba {
    [r, g, b, 1.0]
}

/// De los parámetros de la función (o los componentes, si no la hay) a RGB.
pub(crate) struct Ramp {
    space: ColorSpace,
    functions: Vec<(Function, Compiled)>,
    /// Salidas que se reservan por muestra: las de todas las funciones.
    wide: usize,
}

impl Ramp {
    pub fn cost(&self) -> u64 {
        self.functions.iter().fold(self.space.batch_cost(), |n, (_, c)| n.saturating_add(c.cost()))
    }

    /// `inputs`: parámetros que da la geometría.
    pub fn new(look: &Look, inputs: usize) -> Result<Self> {
        let (fs, n) = (&look.functions, look.space.comps());
        let fits = match &fs[..] {
            [f] => f.outputs() >= n,
            _ => fs.len() == n && fs.iter().all(|f| f.outputs() == 1),
        };
        if !fits || fs.iter().any(|f| f.inputs() != inputs) {
            return Err(BAD);
        }
        let functions: Vec<_> = fs.iter().map(|f| (f.clone(), f.compile())).collect();
        Ok(Ramp { space: look.space.clone(), wide: fs.iter().map(|f| f.outputs()).sum(), functions })
    }

    /// `scratch` se reutiliza entre llamadas.
    pub fn colors(&self, args: &[&[f64]], out: &mut [[f32; 3]], scratch: &mut Vec<f64>) {
        let len = out.len();
        if len == 0 {
            return;
        }
        scratch.resize(self.wide * len, 0.0);
        let mut at = 0;
        for (f, compiled) in &self.functions {
            let end = at + f.outputs() * len;
            batch(f, compiled, args, &mut scratch[at..end]);
            at = end;
        }
        let cols: Vec<&[f64]> = scratch.chunks_exact(len).take(self.space.comps()).collect();
        self.space.convert(&cols, out);
    }
}

/// Tramos en que se parte el dominio de una rampa de un parámetro, y lo que puede apartarse de la recta el centro de uno
/// (de 0 a 1) para darlo por recto. Se escapa una raya más fina que medio tramo: 1/2.048 del eje.
const TRACTS: usize = 1024;
const FLAT: f32 = 1.0 / 65536.0;

/// Colores de una rampa de un parámetro. Cada tramo se calcula la primera vez que se pide y sale igual lo pida quien lo
/// pida: los colores de sus extremos si entre ellos es recto, o nada, y entonces cada punto se evalúa.
struct Shades {
    space: ColorSpace,
    start: f64,
    scale: f64,
    tracts: OnceLock<Vec<Tract>>,
}

type Tract = OnceLock<Option<[[f32; 3]; 2]>>;

impl Shades {
    /// Los de esa rampa, y si son nuevos: los sombreados que repiten función comparten los del último mientras los haya.
    fn new(look: &Look, [t0, t1]: [f64; 2]) -> Option<(Arc<Self>, bool)> {
        let scale = TRACTS as f64 / (t1 - t0);
        if !scale.is_finite() {
            return None;
        }
        let new = Arc::new(Shades { space: look.space.clone(), start: t0, scale, tracts: OnceLock::new() });
        // Con una función por componente, cada uno los suyos.
        let [f] = &look.functions[..] else { return Some((new, true)) };
        let mut last = f.shared().lock().unwrap_or_else(PoisonError::into_inner);
        let same = |s: &Arc<Self>| (s.start, s.scale) == (t0, scale) && s.space.same(&look.space);
        if let Some(old) = last.upgrade().and_then(|s| s.downcast().ok()).filter(same) {
            return Some((old, false));
        }
        *last = Arc::downgrade(&new) as _;
        Some((new, true))
    }

    fn colors(&self, ramp: &Ramp, args: &[f64], out: &mut [[f32; 3]], scratch: &mut Vec<f64>) {
        let tracts = self.tracts.get_or_init(|| vec![OnceLock::new(); TRACTS]);
        let tract = |t: f64| {
            let s = (t - self.start) * self.scale;
            (s, (s as usize).min(TRACTS - 1))
        };
        // Los que faltan, juntos. A una función compilada quince puntos le cuestan como tres: los que sobren, para los tramos
        // vecinos, que en un degradado vertical son los de las filas siguientes.
        let mut new: Vec<usize> = args.iter().map(|&t| tract(t).1).filter(|&k| tracts[k].get().is_none()).collect();
        new.dedup();
        let group = 5 / new.len().clamp(1, 5);
        if group > 1 && ramp.functions.iter().any(|(_, c)| c.is_vector()) {
            new.iter_mut().for_each(|k| *k /= group);
            new.dedup();
            new = new.iter().flat_map(|g| g * group..((g + 1) * group).min(TRACTS)).collect();
        }
        if !new.is_empty() {
            let point = |k: usize| [0.0, 0.5, 1.0].map(|f| self.start + (k as f64 + f) / self.scale);
            let points: Vec<f64> = new.iter().flat_map(|&k| point(k)).collect();
            let mut colors = vec![[0.0; 3]; points.len()];
            ramp.colors(&[&points], &mut colors, scratch);
            for (&k, [a, m, b]) in new.iter().zip(colors.as_chunks().0) {
                let flat = (0..3).all(|c| ((a[c] + b[c]) * 0.5 - m[c]).abs() <= FLAT);
                _ = tracts[k].set(flat.then_some([*a, *b]));
            }
        }
        let (mut left, mut at, mut n) = ([0.0; BATCH], [0; BATCH], 0);
        for (i, (&t, o)) in args.iter().zip(out.iter_mut()).enumerate() {
            let (s, k) = tract(t);
            if let Some([a, b]) = tracts[k].get().and_then(Option::as_ref) {
                let f = (s - k as f64) as f32;
                *o = std::array::from_fn(|c| a[c] + (b[c] - a[c]) * f);
            } else {
                (left[n], at[n]) = (t, i);
                n += 1;
            }
        }
        let mut colors = [[0.0; 3]; BATCH];
        ramp.colors(&[&left[..n]], &mut colors[..n], scratch);
        at[..n].iter().zip(colors).for_each(|(&i, c)| out[i] = c);
    }
}

/// Sombreado de tipo 1, 2 o 3 listo para pintar.
pub struct Shading {
    kind: Kind,
    ramp: Ramp,
    shades: Option<(Arc<Shades>, bool)>,
    frame: Frame,
    to: Option<ToShading>,
}

enum Kind {
    Plane {
        domain: [f64; 4],
        matrix: Inverse,
    },
    Line {
        x0: f64,
        y0: f64,
        dx: f64,
        dy: f64,
        len2: f64,
        domain: [f64; 2],
        extend: [bool; 2],
    },
    Circles {
        x0: f64,
        y0: f64,
        r0: f64,
        dx: f64,
        dy: f64,
        dr: f64,
        a: f64,
        domain: [f64; 2],
        extend: [bool; 2],
    },
    /// Geometría sin extensión: solo se ve el fondo.
    Nothing,
}

impl Shading {
    /// Lo que puede llegar a retener, sin los tramos que ya tuviera otro.
    pub fn bytes(&self) -> u64 {
        let new = self.shades.as_ref().is_some_and(|s| s.1);
        (size_of::<Self>() + if new { TRACTS * size_of::<Tract>() } else { 0 }) as u64
    }

    /// `ctm` lleva del espacio del sombreado al de la página y `base`, de la página a píxeles. Van aparte
    /// para no redondear su producto; si solo se tiene la composición, `ctm` es la identidad.
    pub fn new(look: &Look, geometry: &Geometry, ctm: &Matrix, base: &Matrix) -> Result<Self> {
        let finite = |v: &[f64]| if v.iter().all(|v| v.is_finite()) { Ok(()) } else { Err(BAD) };
        let mut inputs = 1;
        let kind = match *geometry {
            Geometry::Function { domain, matrix } => {
                finite(&domain)?;
                inputs = 2;
                match Inverse::new(&matrix) {
                    Some(matrix) if domain[0] <= domain[1] && domain[2] <= domain[3] => Kind::Plane { domain, matrix },
                    _ => return Err(BAD),
                }
            }
            Geometry::Axial { coords: [x0, y0, x1, y1], domain, extend } => {
                finite(&[x0, y0, x1, y1, domain[0], domain[1]])?;
                let (dx, dy) = (x1 - x0, y1 - y0);
                let len2 = dx * dx + dy * dy;
                if len2 > 0.0 { Kind::Line { x0, y0, dx, dy, len2, domain, extend } } else { Kind::Nothing }
            }
            Geometry::Radial { coords: [x0, y0, r0, x1, y1, r1], domain, extend } => {
                finite(&[x0, y0, r0, x1, y1, r1, domain[0], domain[1]])?;
                if r0 < 0.0 || r1 < 0.0 {
                    return Err(BAD);
                }
                let (dx, dy, dr) = (x1 - x0, y1 - y0, r1 - r0);
                if (dx, dy, dr) == (0.0, 0.0, 0.0) || (r0, r1) == (0.0, 0.0) {
                    Kind::Nothing
                } else {
                    // Círculos tangentes por dentro: a = 0. Si solo queda el ruido del redondeo, también; si no,
                    // aparecería una segunda raíz a distancia 1e15 que las extensiones darían por buena.
                    let (plus, a) = (dx * dx + dy * dy + dr * dr, dx * dx + dy * dy - dr * dr);
                    let a = if a.abs() <= 1e-12 * plus { 0.0 } else { a };
                    Kind::Circles { x0, y0, r0, dx, dy, dr, a, domain, extend }
                }
            }
        };
        let shades = match kind {
            Kind::Line { domain, .. } | Kind::Circles { domain, .. } => Shades::new(look, domain),
            _ => None,
        };
        let (ramp, frame, to) = (Ramp::new(look, inputs)?, Frame::new(look), ToShading::new(ctm, base));
        Ok(Shading { kind, ramp, shades, frame, to })
    }

    /// Si el espacio del sombreado es el de la página, usar los lados originales antes de
    /// redondear la escala. En una función iterada importa hasta el último bit del argumento.
    pub fn on_page(&mut self, bbox: Rect, pixels: (f64, f64), rotate: u16) {
        // Reservar margen para multiplicar por una coordenada de dispositivo (i32).
        let span = (bbox.x1 - bbox.x0).max(bbox.y1 - bbox.y0);
        if matches!(self.kind, Kind::Plane { .. }) && self.to.is_some() && span < f64::MAX / (1u64 << 32) as f64 {
            self.to = Some(ToShading::Page { bbox, pixels, rotate });
        }
    }

    /// Parámetros de la función en un punto, o `None` si ahí no se pinta.
    #[inline]
    fn params(&self, (x, y): (f64, f64)) -> Option<[f64; 2]> {
        // `s` en 0..=1 entre los dos extremos; fuera, solo si se extiende por ese lado. NaN no pinta.
        let along = |s: f64, [t0, t1]: [f64; 2], [before, after]: [bool; 2]| {
            let s = if (0.0..=1.0).contains(&s) {
                s
            } else if s < 0.0 && before {
                0.0
            } else if s > 1.0 && after {
                1.0
            } else {
                return None;
            };
            Some([t0 + (t1 - t0) * s, 0.0])
        };
        match self.kind {
            Kind::Plane { domain: [x0, x1, y0, y1], matrix } => {
                let (u, v) = matrix.apply((x, y));
                (u >= x0 && u <= x1 && v >= y0 && v <= y1).then_some([u, v])
            }
            Kind::Line { x0, y0, dx, dy, len2, domain, extend } => {
                along(((x - x0) * dx + (y - y0) * dy) / len2, domain, extend)
            }
            Kind::Circles { x0, y0, r0, dx, dy, dr, a, domain, extend } => {
                // |p − s·d| = r0 + s·dr, es decir a·s² − 2·b·s + c = 0. De las dos raíces manda la mayor que
                // tenga radio no negativo y caiga dentro (o en una extensión).
                let (px, py) = (x - x0, y - y0);
                let b = px * dx + py * dy + r0 * dr;
                let c = px * px + py * py - r0 * r0;
                let disc = b * b - a * c;
                if disc < 0.0 {
                    return None;
                }
                // Sin cancelación, y con a = 0 queda la raíz única c/2b.
                let q = b + disc.sqrt().copysign(b);
                let (s, t) = (q / a, c / q);
                let (hi, lo) = if s < t { (t, s) } else { (s, t) };
                let valid = |s: f64| if s.is_finite() && r0 + s * dr >= 0.0 { along(s, domain, extend) } else { None };
                // Con una de las dos no finita, la comparación de arriba no ordena: se prueban ambas igual.
                valid(hi).or_else(|| valid(lo))
            }
            Kind::Nothing => None,
        }
    }
}

/// Píxel que se queda con el fondo.
const NONE: u16 = u16::MAX;

impl Paint for Shading {
    fn row(&self, x: i32, y: i32, out: &mut [Rgba]) {
        out.fill(self.frame.outside());
        let Some(to) = &self.to else { return };
        let mut args = [[0.0; BATCH]; 2];
        // Color que le toca a cada píxel; los que repiten parámetro (extensiones, degradados verticales) lo comparten.
        let mut at = [NONE; BATCH];
        let mut colors = [[0.0; 3]; BATCH];
        let mut scratch = Vec::new();
        for (b, out) in out.chunks_mut(BATCH).enumerate() {
            let mut n = 0;
            for (i, at) in at[..out.len()].iter_mut().enumerate() {
                *at = NONE;
                let p = to.center(x.wrapping_add((b * BATCH + i) as i32), y);
                if !self.frame.covers(p) {
                    out[i] = [0.0; 4];
                } else if let Some([u, v]) = self.params(p) {
                    let same = |a: f64, b: f64| a.to_bits() == b.to_bits();
                    if n == 0 || !same(args[0][n - 1], u) || !same(args[1][n - 1], v) {
                        (args[0][n], args[1][n]) = (u, v);
                        n += 1;
                    }
                    *at = n as u16 - 1;
                }
            }
            let args: [&[f64]; 2] = [&args[0][..n], &args[1][..n]];
            if let Some((shades, _)) = &self.shades {
                shades.colors(&self.ramp, args[0], &mut colors[..n], &mut scratch);
            } else {
                let inputs = if matches!(self.kind, Kind::Plane { .. }) { 2 } else { 1 };
                self.ramp.colors(&args[..inputs], &mut colors[..n], &mut scratch);
            }
            for (out, &i) in out.iter_mut().zip(&at) {
                if i != NONE {
                    *out = opaque(colors[i as usize]);
                }
            }
        }
    }

    fn opaque(&self) -> bool {
        !self.frame.boxed()
            && (self.frame.outside()[3] == 1.0
                || self.to.is_some()
                    && matches!(self.kind, Kind::Line { extend: [true, true], len2, .. } if len2.is_finite()))
    }

    /// La geometría, de 7 a 10 ns; lo demás son las funciones.
    fn cost(&self) -> u64 {
        6 + self.ramp.cost() / 2 + 2 * u64::from(matches!(self.to, Some(ToShading::Page { .. })))
    }
}

/// Mismo centro aunque la página esté girada. El recíproco redondeado y la división directa
/// no coinciden en todos los píxeles de esta rejilla.
#[test]
fn page_centers_round_once() {
    let bbox = Rect { x0: 0.0, y0: -3.0, x1: 73.0, y1: 38.0 };
    for x in 0..31 {
        for y in 0..17 {
            let expected = ((2 * x + 1) as f64 * 73.0 / 62.0, 38.0 - (33 - 2 * y) as f64 * 41.0 / 34.0);
            for (rotate, i, j) in [(0, x, 16 - y), (90, y, x), (180, 30 - x, y), (270, 16 - y, 30 - x)] {
                let pixels = if rotate % 180 == 0 { (31.0, 17.0) } else { (17.0, 31.0) };
                assert_eq!(ToShading::Page { bbox, pixels, rotate }.center(i, j), expected);
            }
        }
    }
}
