//! Imágenes y sus máscaras (ISO 32000-1, §8.9) como pinturas.
//!
//! Las filas entran en flujo ([`Rows::push`]) y solo se guarda lo que hace falta para el área visible:
//!
//! - **Reducción**: media exacta del área de cada píxel, con pesos fraccionarios en los bordes y ya en RGB (nunca
//!   se promedian índices). Con los ejes derechos (o girados 90°) se acumula directamente sobre los píxeles de
//!   dispositivo. Girada de otro modo, se reduce antes a dos muestras por píxel y se promedia una rejilla de
//!   hasta 6 × 6 puntos dentro de cada píxel.
//! - **Ampliación**: la muestra que cae en el centro del píxel. Bilineal si lo pide `/Interpolate` o si la
//!   ampliación no llega a 4×; desde ahí se ven los cuadros, que es lo que la norma describe.
//!
//! Los pesos son enteros y las sumas, exactas: da igual sumar antes a lo ancho o a lo alto, quién reduzca cada fila y en
//! qué orden lleguen los tramos ([`Slab`]). Una imagen ampliada con los ejes derechos no se copia: se convierte al
//! pintar, y cada fila suya, ya estirada, sirve para todas las de dispositivo que caen en ella.
//!
//! La imagen no tiene borde propio: fuera de ella repite su última muestra. El contorno lo pone la figura (el
//! cuadrado unidad con la CTM), que es quien sabe de cobertura.
use crate::blank;
use crate::color::ColorSpace;
use crate::decode::{BATCH, Decoder, gray, opacity};
use crate::mesh::quantize;
use gr_base::{Error, IRect, Matrix, Paint, Rect, Result, Rgba, pool, try_vec};
use std::cell::RefCell;
use std::collections::{BTreeMap, btree_map::Entry};
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};

const BAD: Error = Error::Syntax("imagen");
/// Columnas de la imagen que se suman a la vez: sus sumas caben en la caché.
const WINDOW: usize = 4096;
/// Desde estas muestras por celda sale mejor sumar a lo ancho y no a lo alto.
const WIDE: usize = 12;
/// Muestras de una celda que se suman con un peso cada una, sin mirar cuál es el borde.
const TAPS_FEW: usize = 5;
/// Celdas que se miran juntas en una imagen de un bit, y las muestras que pueden abarcar.
const PIECE: usize = 32;
const WIDEST: usize = PIECE * TAPS_FEW + 8;
/// Peso máximo de una celda en cada eje, si no toca más muestras que estas.
const UNITS: usize = 1 << 16;
/// Píxeles seguidos de una fila ampliada que se guardan juntos, y cuántos de estos trozos.
const STRETCH: usize = 512;
const STRETCHES: usize = 64;
/// Los que se estiran aparte, sin guardarlos.
const FEW: usize = 32;
/// Imágenes más pequeñas se convierten sin preparar tablas.
const SMALL: usize = 4096;
/// Puntos dentro de un píxel al reducir una imagen girada, y el salto entre las filas de su retícula: cada uno en su
/// columna y en su fila, así que promedian como una cuadrícula de 6 × 6 y con cualquier giro.
const TAPS: usize = 29;
const LEAP: usize = 12;
/// Desde esta ampliación, sin `/Interpolate`, no se suaviza.
const BLOCKY: f64 = 4.0;

/// Diccionario de una imagen, o de una de sus máscaras.
#[derive(Debug, Clone)]
pub struct ImageSpec {
    pub width: usize,
    pub height: usize,
    /// Bits por componente: 1, 2, 4, 8 o 16.
    pub bits: u8,
    pub decode: Option<Vec<f64>>,
    pub interpolate: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaskKind {
    /// `/ImageMask` y `/Mask` explícita: se pinta donde la muestra (tras `/Decode`) vale 0.
    Stencil,
    /// `/SMask`: la muestra es la opacidad.
    Soft,
}

/// Tramo `lo..hi` de la imagen que se promedia en una celda.
#[derive(Debug, Clone, Copy)]
struct Cell {
    lo: f64,
    hi: f64,
}

/// Un eje de la imagen, visto desde el eje de dispositivo que le toca.
#[derive(Debug, Clone, Copy)]
enum Axis {
    /// Una celda por píxel de dispositivo desde `origin`; `flip` si van al revés.
    Cells { origin: i32, count: usize, flip: bool },
    /// Muestra que cae en el centro: `k·(i + 0,5) + o`, de las `n` que hay; se guardan desde `start`.
    Center { k: f64, o: f64, n: usize, start: usize, count: usize, smooth: bool },
}

impl Axis {
    /// Eje de `n` muestras con `u = k·X + o`, para los píxeles `span`.
    fn new(k: f64, o: f64, n: usize, span: Range<i32>, smooth: bool) -> Result<(Axis, Vec<Cell>)> {
        let count = (span.end as i64 - span.start as i64).max(1) as usize;
        let size = n as f64;
        if k.abs() > 1.0 {
            let mut cells = try_vec(count, Cell { lo: 0.0, hi: 0.0 })?;
            for (i, c) in cells.iter_mut().enumerate() {
                let x = (span.start as i64 + if k < 0.0 { count - 1 - i } else { i } as i64) as f64;
                let (a, b) = (k * x + o, k * (x + 1.0) + o);
                let (lo, hi) = (a.min(b).clamp(0.0, size), a.max(b).clamp(0.0, size));
                *c = if hi > lo {
                    Cell { lo, hi }
                } else {
                    let s = lo.min(size - 1.0).floor();
                    Cell { lo: s, hi: s + 1.0 }
                };
            }
            return Ok((Axis::Cells { origin: span.start, count, flip: k < 0.0 }, cells));
        }
        let at = |x: i32| k * (x as f64 + 0.5) + o;
        let ends = [at(span.start), at(span.end.max(span.start + 1) - 1)];
        let (start, count) = crop(ends[0].min(ends[1]), ends[0].max(ends[1]), n);
        Ok((Axis::Center { k, o, n, start, count, smooth }, identity(start, count)?))
    }

    /// Celdas entre las que cae el píxel `i` y peso de la segunda.
    #[inline]
    fn locate(&self, i: i32) -> (usize, usize, f32) {
        match *self {
            Axis::Cells { origin, count, flip } => {
                let i = (i as i64 - origin as i64).clamp(0, count as i64 - 1) as usize;
                let i = if flip { count - 1 - i } else { i };
                (i, i, 0.0)
            }
            Axis::Center { k, o, n, start, count, smooth } => locate(k * (i as f64 + 0.5) + o, n, start, count, smooth),
        }
    }
}

#[inline]
fn locate(u: f64, n: usize, start: usize, count: usize, smooth: bool) -> (usize, usize, f32) {
    let fit = |i: usize| i.saturating_sub(start).min(count - 1);
    if smooth {
        let t = (u - 0.5).clamp(0.0, (n - 1) as f64);
        let i = t as usize;
        (fit(i), fit(i + 1), (t - i as f64) as f32)
    } else {
        let i = fit(u.max(0.0) as usize);
        (i, i, 0.0)
    }
}

/// Muestras necesarias para leer entre `lo` y `hi`, con una de margen: primera y cuántas.
fn crop(lo: f64, hi: f64, n: usize) -> (usize, usize) {
    let start = ((lo - 1.5).max(0.0) as usize).min(n - 1);
    let end = ((hi + 2.5).max(1.0) as usize).clamp(start + 1, n);
    (start, end - start)
}

fn identity(start: usize, count: usize) -> Result<Vec<Cell>> {
    let mut cells = try_vec(count, Cell { lo: 0.0, hi: 0.0 })?;
    cells.iter_mut().enumerate().for_each(|(i, c)| {
        *c = Cell { lo: (start + i) as f64, hi: (start + i + 1) as f64 };
    });
    Ok(cells)
}

/// Cómo se llega de un píxel a las celdas guardadas.
#[derive(Debug, Clone, Copy)]
enum Map {
    /// Ejes derechos; `swap` si la imagen está tumbada (sus columnas van con la `y` de dispositivo).
    Straight { u: Axis, v: Axis, swap: bool },
    /// Cualquier otra: `u = ux·X + uy·Y + u0` en celdas, contadas desde la primera guardada.
    Skew { u: [f64; 3], v: [f64; 3], size: [usize; 2], reduce: bool, smooth: bool },
    /// Matriz singular: no se ve.
    Nothing,
}

/// Imagen o máscara preparada para un área.
pub struct Plane<const C: usize> {
    map: Map,
    /// Celdas por fila.
    wide: usize,
    /// Valores por celda: `C`, o uno si es gris opaco.
    depth: usize,
    data: Vec<u16>,
    /// Si no hace falta guardar celdas, la imagen misma.
    source: Option<Source<C>>,
    /// Llegaron todas las filas visibles y no hay ninguna muestra transparente.
    opaque: bool,
}

/// Filas de una imagen, sin convertir.
struct Source<const C: usize> {
    data: Arc<Vec<u8>>,
    stride: usize,
    bits: u8,
    decoder: Decoder<C>,
    /// Primera muestra y peso de la segunda de cada píxel desde `x0`, y margen de una por si se pide algo de fuera.
    steps: Vec<(u32, f32)>,
    x0: i32,
    /// Distingue sus filas de las de otras imágenes en [`LINES`].
    id: usize,
}

const UNIT: f32 = 65535.0;
/// Coma fija de las muestras de una imagen girada: con este tope las sumas caben de sobra.
const FIXED: u32 = 24;
const LIMIT: f64 = (1u64 << 32) as f64;

/// Filas de imagen ya estiradas que recuerda cada hilo.
struct Lines {
    /// Imagen, fila y trozo de cada una.
    tags: [(usize, usize, i32); STRETCHES],
    data: Vec<[f32; 4]>,
}

thread_local!(static LINES: RefCell<Lines> =
    const { RefCell::new(Lines { tags: [(0, 0, 0); STRETCHES], data: Vec::new() }) });

/// Primera muestra y peso de la segunda de los píxeles desde `x`.
fn steps(along: &Axis, x: i32, out: &mut [(u32, f32)]) {
    for (i, o) in out.iter_mut().enumerate() {
        let (p, q, f) = along.locate(x.saturating_add(i as i32));
        *o = (p as u32, if p == q { 0.0 } else { f });
    }
}

impl<const C: usize> Source<C> {
    /// Los píxeles desde `x` de la fila `line` de la imagen, estirada y sin dividir por [`UNIT`]. `N`: los que caben en
    /// `out`, y dos más. Con pocos, limpiar la memoria de un trozo entero costaría más que estirarlos.
    fn stretch<const N: usize>(&self, along: &Axis, start: usize, line: usize, x: i32, out: &mut [[f32; C]]) {
        let row = &self.data[line * self.stride..][..self.stride];
        let mut own = [(0, 0.0); N];
        let at = x as i64 - self.x0 as i64;
        let steps = match usize::try_from(at).ok().and_then(|at| self.steps.get(at..at + out.len())) {
            Some(s) => s,
            None => {
                steps(along, x, &mut own[..out.len()]);
                &own[..out.len()]
            }
        };
        // Ampliando, un píxel no avanza más de una muestra.
        let mut px = [[0; C]; N];
        let ends = [steps[0].0 as usize, steps[steps.len() - 1].0 as usize];
        let (lo, hi) = (ends[0].min(ends[1]), ends[0].max(ends[1]));
        // La siguiente a la última solo falta si es el borde, y entonces no pesa.
        let last = match along {
            Axis::Center { count, .. } => (hi + 1).min(count - 1),
            Axis::Cells { .. } => hi,
        };
        self.decoder.row(row, self.bits, start + lo, &mut px[..=last - lo]);
        for (o, &(p, f)) in out.iter_mut().zip(steps) {
            let [p, q] = px[p as usize - lo..][..2] else { continue };
            let (p, q) = (p.map(|v| v as f32), q.map(|v| v as f32));
            *o = std::array::from_fn(|c| p[c] + (q[c] - p[c]) * f);
        }
    }

    fn row(&self, (u, v): (&Axis, &Axis), (first, top): (usize, usize), x: i32, y: i32, out: &mut [[f32; C]]) {
        let (a, b, f) = v.locate(y);
        let blend = |a: &[[f32; C]], b: &[[f32; C]], out: &mut [[f32; C]]| {
            if f == 0.0 {
                out.iter_mut().zip(a).for_each(|(o, a)| *o = a.map(|v| v / UNIT));
            } else {
                for ((o, a), b) in out.iter_mut().zip(a).zip(b) {
                    *o = std::array::from_fn(|c| (a[c] + (b[c] - a[c]) * f) / UNIT);
                }
            }
        };
        // Unos pocos píxeles sueltos no pagan un trozo entero.
        let n = out.len();
        let used = [a, b].into_iter().take(1 + (f != 0.0) as usize);
        if n <= 8 {
            let mut lines = [[[0.0; C]; 8]; 2];
            used.zip(&mut lines).for_each(|(y, line)| self.stretch::<10>(u, first, top + y, x, &mut line[..n]));
            return blend(&lines[0], &lines[1], out);
        }
        if n <= FEW {
            let mut lines = [[[0.0; C]; FEW]; 2];
            used.zip(&mut lines)
                .for_each(|(y, line)| self.stretch::<{ FEW + 2 }>(u, first, top + y, x, &mut line[..n]));
            return blend(&lines[0], &lines[1], out);
        }
        LINES.with_borrow_mut(|lines| {
            let Lines { tags, data } = lines;
            if data.is_empty() {
                data.resize(STRETCHES * STRETCH, [0.0; 4]);
            }
            let (mut x, mut out) = (x, out);
            while !out.is_empty() {
                let part = x.div_euclid(STRETCH as i32);
                let from = x.rem_euclid(STRETCH as i32) as usize;
                let (now, rest) = out.split_at_mut((STRETCH - from).min(out.len()));
                // Las dos filas son seguidas o la misma: nunca se estorban.
                let slot = |y: usize| (y + top) % 2 + 2 * (self.id % 2) + 4 * (part as usize % (STRETCHES / 4));
                for y in [a, b].into_iter().take(1 + (f != 0.0) as usize) {
                    let (slot, tag) = (slot(y), (self.id, top + y, part));
                    if tags[slot] != tag {
                        let line = data[slot * STRETCH..][..STRETCH].as_flattened_mut().as_chunks_mut::<C>().0;
                        self.stretch::<{ STRETCH + 2 }>(u, first, top + y, part * STRETCH as i32, &mut line[..STRETCH]);
                        tags[slot] = tag;
                    }
                }
                let line = |y: usize| &data[slot(y) * STRETCH..][..STRETCH].as_flattened().as_chunks::<C>().0[from..];
                blend(line(a), if f == 0.0 { line(a) } else { line(b) }, now);
                x = x.saturating_add(now.len() as i32);
                out = rest;
            }
        });
    }
}

/// Suma exacta de las muestras de una imagen girada. Incluso con todas a
/// 65535, los TAPS sumandos caben en cada canal de 32 bits.
#[inline]
fn sum_taps<const C: usize>(at: &[i32; TAPS], read: impl Fn(i32) -> [u16; C]) -> [u32; C] {
    let mut sum = [0; C];
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    if C == 4 {
        use std::arch::aarch64::*;
        // SAFETY: NEON habilitado. Cada muestra tiene cuatro u16 y la suma cuatro u32.
        unsafe {
            let mut acc = vdupq_n_u32(0);
            for &k in at {
                acc = vaddw_u16(acc, vld1_u16(read(k).as_ptr()));
            }
            vst1q_u32(sum.as_mut_ptr(), acc);
        }
        return sum;
    }
    for &k in at {
        let s = read(k);
        sum = std::array::from_fn(|c| sum[c] + s[c] as u32);
    }
    sum
}

#[test]
fn rotated_samples_keep_all_channels() {
    let at = std::array::from_fn(|i| i as i32 - 12);
    let read = |k: i32| [u16::MAX, (k + 12) as u16, (k * k) as u16, 0];
    let expected = std::array::from_fn(|c| at.iter().map(|&k| read(k)[c] as u32).sum());
    assert_eq!(sum_taps(&at, read), expected);
}

impl<const C: usize> Plane<C> {
    /// [`Paint::cost`] de este plano, medido: 0,7 ns por píxel si ya está reducido, 6 si se amplía y 36 si está girado y
    /// hay que promediar.
    fn cost(&self) -> u64 {
        match self.map {
            Map::Nothing | Map::Straight { u: Axis::Cells { .. }, v: Axis::Cells { .. }, .. } => 1,
            Map::Skew { reduce: true, .. } => 24,
            _ => 5,
        }
    }

    fn row(&self, x: i32, y: i32, out: &mut [[f32; C]]) {
        if let (Some(source), Map::Straight { u, v, .. }) = (&self.source, &self.map)
            && let (Axis::Center { start: first, .. }, Axis::Center { start: top, .. }) = (u, v)
        {
            source.row((u, v), (*first, *top), x, y, out);
        } else if self.depth == C {
            self.cells(self.data.as_chunks().0, |p| p, x, y, out);
        } else {
            self.cells(&self.data, gray, x, y, out);
        }
    }

    /// Desde las celdas guardadas, que `full` completa.
    fn cells<T: Copy>(&self, data: &[T], full: impl Fn(T) -> [u16; C], x: i32, y: i32, out: &mut [[f32; C]]) {
        match self.map {
            Map::Nothing => out.fill([0.0; C]),
            // Una celda por píxel, seguidas.
            Map::Straight { u: Axis::Cells { origin, count, flip: false }, v, swap: false }
                if x >= origin
                    && (x as i64 - origin as i64) as usize + out.len() <= count
                    && matches!(v, Axis::Cells { .. }) =>
            {
                let cells = &data[v.locate(y).0 * self.wide + (x - origin) as usize..];
                out.iter_mut().zip(cells).for_each(|(o, p)| *o = full(*p).map(|v| v as f32 / UNIT));
            }
            Map::Straight { u, v, swap } => {
                let (line, along) = if swap { (u.locate(y), v) } else { (v.locate(y), u) };
                let (step, stride) = if swap { (self.wide, 1) } else { (1, self.wide) };
                let (a, b) = (&data[line.0 * stride..], &data[line.1 * stride..]);
                for (i, o) in out.iter_mut().enumerate() {
                    let (p, q, f) = along.locate(x.wrapping_add(i as i32));
                    let (p, q) = (p * step, q * step);
                    if f == 0.0 && line.2 == 0.0 {
                        *o = full(a[p]).map(|v| v as f32 / UNIT);
                    } else {
                        for (c, o) in o.iter_mut().enumerate() {
                            let mix = |s: &[T]| {
                                let (v, w) = (full(s[p])[c] as f32, full(s[q])[c] as f32);
                                v + (w - v) * f
                            };
                            let (v, w) = (mix(a), mix(b));
                            *o = (v + (w - v) * line.2) / UNIT;
                        }
                    }
                }
            }
            Map::Skew { u, v, size, reduce, smooth } => {
                let at = |m: &[f64; 3], x: f64, y: f64| m[0] * x + m[1] * y + m[2];
                let mut taps = [(0, 0); TAPS];
                let fixed = |t: f64| (t.clamp(-LIMIT, LIMIT) * (1u64 << FIXED) as f64).floor() as i64;
                for (k, t) in taps.iter_mut().enumerate() {
                    let f = |i: usize| (i as f64 + 0.5) / TAPS as f64 - 0.5;
                    let (dx, dy) = (f(k), f(k * LEAP % TAPS));
                    *t = (fixed(u[0] * dx + u[1] * dy), fixed(v[0] * dx + v[1] * dy));
                }
                let taps = &taps;
                // Los saltos en 32 bits: reduciendo son de una o dos celdas.
                let near = taps.iter().all(|t| t.0.abs() < 1 << 30 && t.1.abs() < 1 << 30) && self.wide < 1 << 20;
                let [du, dv] = [|t: &(i64, i64)| t.0 as i32, |t: &(i64, i64)| t.1 as i32].map(|f| taps.map(|t| f(&t)));
                let wide = self.wide as i32;
                let reach = |v: fn(&(i64, i64)) -> i64| {
                    let all = taps.iter().map(v);
                    (all.clone().min().unwrap_or(0), all.max().unwrap_or(0))
                };
                let (ru, rv) = (reach(|t| t.0), reach(|t| t.1));
                let inside = |t: i64, r: (i64, i64), n: usize| t + r.0 >= 0 && (t + r.1) >> FIXED < n as i64;
                for (i, o) in out.iter_mut().enumerate() {
                    let (px, py) = (x.wrapping_add(i as i32) as f64 + 0.5, y as f64 + 0.5);
                    let (cu, cv) = (at(&u, px, py), at(&v, px, py));
                    if reduce {
                        let (cu, cv) = (fixed(cu), fixed(cv));
                        let mut sum = [0u32; C];
                        let mut add = |k: usize| {
                            let s = full(data[k]);
                            sum = std::array::from_fn(|c| sum[c] + s[c] as u32);
                        };
                        if near && inside(cu, ru, size[0]) && inside(cv, rv, size[1]) {
                            // Aparte la celda del centro, lo demás cabe en 32 bits y se calcula de varios en varios.
                            let part = |t: i64| (t & ((1 << FIXED) - 1)) as i32;
                            let (fu, fv) = (part(cu), part(cv));
                            let base = (cv >> FIXED) * self.wide as i64 + (cu >> FIXED);
                            let at: [i32; TAPS] =
                                std::array::from_fn(|k| ((fv + dv[k]) >> FIXED) * wide + ((fu + du[k]) >> FIXED));
                            sum = sum_taps(&at, |k| full(data[(base + k as i64) as usize]));
                        } else if inside(cu, ru, size[0]) && inside(cv, rv, size[1]) {
                            for (du, dv) in taps {
                                add(((cv + dv) >> FIXED) as usize * self.wide + ((cu + du) >> FIXED) as usize);
                            }
                        } else {
                            let fit = |t: i64, n: usize| (t.max(0) >> FIXED).min(n as i64 - 1) as usize;
                            for (du, dv) in taps {
                                add(fit(cv + dv, size[1]) * self.wide + fit(cu + du, size[0]));
                            }
                        }
                        *o = sum.map(|v| v as f32 / (UNIT * TAPS as f32));
                    } else {
                        let (p, q, f) = locate(cu, size[0], 0, size[0], smooth);
                        let (r, s, g) = locate(cv, size[1], 0, size[1], smooth);
                        for (c, o) in o.iter_mut().enumerate() {
                            let get = |j: usize, i: usize| full(data[j * self.wide + i])[c] as f32;
                            let (a, b) = (get(r, p), get(s, p));
                            let (a, b) = (a + (get(r, q) - a) * f, b + (get(s, q) - b) * f);
                            *o = (a + (b - a) * g) / UNIT;
                        }
                    }
                }
            }
        }
    }
}

/// Muestras seguidas que toca una celda en un eje y sus pesos: el de la primera, el de la última y el de las demás.
#[derive(Clone, Copy)]
struct Span {
    first: usize,
    last: usize,
    unit: u32,
    head: u32,
    tail: u32,
}

impl Span {
    fn new(cell: &Cell) -> Span {
        let (first, last) = (cell.lo as usize, cell.hi.ceil() as usize - 1);
        let unit = (UNITS / (last - first + 1)).max(1) as u32;
        if first == last {
            return Span { first, last, unit, head: unit, tail: unit };
        }
        let part = |v: f64| ((v * unit as f64 + 0.5) as u32).max(1);
        Span { first, last, unit, head: part((first + 1) as f64 - cell.lo), tail: part(cell.hi - last as f64) }
    }

    fn len(&self) -> usize {
        self.last - self.first + 1
    }

    #[inline(always)]
    fn weight(&self, i: usize) -> u32 {
        if i == self.first {
            self.head
        } else if i == self.last {
            self.tail
        } else {
            self.unit
        }
    }

    /// Suma de los pesos.
    fn total(&self) -> u64 {
        match self.len() {
            1 => self.head as u64,
            n => self.head as u64 + self.tail as u64 + self.unit as u64 * (n as u64 - 2),
        }
    }
}

/// Fila de celdas que aún espera filas de la imagen: lo que suma, el peso de lo que ha llegado y las que faltan.
struct Open {
    sum: Vec<u64>,
    weight: u64,
    left: usize,
}

/// Filas seguidas de una imagen, ya reducidas y sin entregar. Sale de [`Rows::slab`] y vuelve con [`Rows::merge`].
pub struct Slab {
    /// Celdas verticales terminadas dentro del tramo, desde la primera.
    first: usize,
    done: Vec<u16>,
    /// Las que comparte con otros tramos.
    open: Vec<(usize, Open)>,
}

/// Recibe las filas de una imagen o máscara. `C` es 4 para color y 1 para máscaras.
pub struct Rows<const C: usize> {
    decoder: Decoder<C>,
    bits: u8,
    height: usize,
    stride: usize,
    across: Vec<Span>,
    /// Si ninguna celda horizontal pasa de [`TAPS_FEW`] muestras, sus pesos, con ceros detrás.
    few: Vec<[u32; TAPS_FEW]>,
    /// Inverso del peso de cada celda horizontal.
    share: Vec<f64>,
    down: Vec<Span>,
    /// Si es tan pequeña que puede llegar ya convertida, lo que ocupa así. Que llegue depende de los hilos: se cobra lo mismo
    /// de las dos maneras.
    small: Option<usize>,
    /// Cada celda es una muestra.
    same: bool,
    /// Columnas de la imagen que se miran.
    cols: Range<usize>,
    /// Fila que llega ahora y bytes sueltos de ella.
    next: usize,
    rest: Vec<u8>,
    map: Map,
    /// Píxeles que se van a pedir.
    area: IRect,
    sink: Mutex<Sink>,
}

/// Lo que [`Rows::bilevel`] guarda de una fila de celdas a otra, por trozo: la última fila convertida y cuál es.
#[derive(Default)]
struct Bilevel {
    px: Vec<u16>,
    last: Vec<usize>,
}

/// Donde se juntan los tramos.
#[derive(Default)]
struct Sink {
    /// Vacío hasta [`Rows::reserve`].
    data: Vec<u16>,
    /// Celdas verticales cerradas, y las que esperan filas.
    full: Vec<bool>,
    open: BTreeMap<usize, Open>,
}

/// La tabla de un componente, o nada si los bytes ya son el valor.
fn luma<const C: usize>(table: Vec<u16>) -> Decoder<C> {
    if table.len() == 256 && table.iter().enumerate().all(|(i, &v)| v as usize == 257 * i) {
        Decoder::Raw(1)
    } else {
        Decoder::Luma(table)
    }
}

/// Colocación común a una imagen y sus máscaras.
#[derive(Debug, Clone, Copy)]
pub struct Place {
    /// Del cuadrado unidad a píxeles.
    pub ctm: Matrix,
    /// Píxeles que se van a pedir (la caja del recorte, por ejemplo). Fuera de ellos se repite el borde.
    pub area: IRect,
}

impl Rows<4> {
    /// Imagen en color. `key`: intervalos de `/Mask` por color, sobre las muestras crudas; con `/SMask` no se
    /// usa (§8.9.6.4).
    pub fn color(spec: &ImageSpec, space: &ColorSpace, key: Option<&[[u32; 2]]>, place: &Place) -> Result<Self> {
        Self::new(spec, space.comps() * spec.bits as usize, decoder(spec, space, key)?, place)
    }

    /// Imagen cuyas filas ya son lo que dio [`converted`]. `spec` es la de antes de convertirla.
    pub fn done(spec: &ImageSpec, place: &Place) -> Result<Self> {
        Self::new(spec, 64, Decoder::Done, place)
    }
}

/// Las muestras de una imagen entera ya convertidas, para [`Rows::done`]: si es pequeña y se repite, convertirlas cuesta
/// más que pintarla. `None` si leerlas del original ya es barato.
pub fn converted(spec: &ImageSpec, space: &ColorSpace, data: &[u8]) -> Result<Option<Vec<u8>>> {
    let stride = spec.width.saturating_mul(space.comps() * spec.bits as usize).div_ceil(8);
    let size = spec.width.saturating_mul(spec.height);
    if size == 0 || size > SMALL || data.len() / stride < spec.height {
        return Ok(None);
    }
    let decoder = decoder(spec, space, None)?;
    if matches!(decoder, Decoder::Raw(_) | Decoder::Luma(_)) {
        return Ok(None);
    }
    let mut px = [[0; 4]; SMALL];
    for (row, out) in data.chunks_exact(stride).zip(px[..size].chunks_exact_mut(spec.width)) {
        decoder.row(row, spec.bits, 0, out);
    }
    Ok(Some(px[..size].as_flattened().iter().flat_map(|v| v.to_ne_bytes()).collect()))
}

/// ¿Compensa una tabla con el resultado de cada valor? 65.536 entradas, solo si la imagen tiene más muestras.
fn tabled(spec: &ImageSpec) -> bool {
    spec.bits <= 8 || spec.width.saturating_mul(spec.height) > 1 << 16
}

fn decoder(spec: &ImageSpec, space: &ColorSpace, key: Option<&[[u32; 2]]>) -> Result<Decoder<4>> {
    let n = space.comps();
    let default = space.decode(spec.bits);
    let decode = match &spec.decode {
        Some(d) if d.len() >= 2 * n && d.iter().all(|v| v.is_finite()) => d.as_chunks::<2>().0[..n].to_vec(),
        _ => default.clone(),
    };
    let key = key.filter(|k| k.len() >= n).map_or(&[][..], |k| &k[..n]);
    // Los bytes ya son el valor: ni conversión ni tabla.
    let plain = space.is_plain() && spec.bits == 8 && key.is_empty() && decode.iter().all(|d| *d == [0.0, 1.0]);
    let fast = || {
        let many = spec.width.saturating_mul(spec.height) >= SMALL;
        if spec.bits == 8 && key.is_empty() && many { space.fast(&decode) } else { None }
    };
    Ok(if plain {
        Decoder::Raw(n)
    } else if n == 1 && tabled(spec) && matches!(spec.bits, 1 | 2 | 4 | 8 | 16) {
        let count = 1usize << spec.bits;
        let raw: Vec<u8> = match spec.bits {
            16 => (0..count).flat_map(|v| (v as u16).to_be_bytes()).collect(),
            b => (0..count).map(|v| (v << (8 - b)) as u8).collect(),
        };
        let mut table = try_vec(count, [0; 4])?;
        // Un valor por byte: se leen como filas de una muestra.
        if spec.bits >= 8 {
            Decoder::color((space, &decode, key), (&raw, spec.bits), 0, &mut table);
        } else {
            for (t, b) in table.iter_mut().zip(&raw) {
                Decoder::color((space, &decode, key), (&[*b], spec.bits), 0, std::slice::from_mut(t));
            }
        }
        if table.iter().all(|&[r, g, b, a]| r == g && g == b && a == u16::MAX) {
            luma(table.iter().map(|p| p[0]).collect())
        } else {
            Decoder::Table(table)
        }
    } else if let Some(fast) = fast() {
        Decoder::Fast(fast)
    } else {
        Decoder::Color { space: space.clone(), decode, key: key.to_vec() }
    })
}

impl Rows<1> {
    pub fn mask(spec: &ImageSpec, kind: MaskKind, place: &Place) -> Result<Self> {
        if kind == MaskKind::Stencil && spec.bits != 1 || !matches!(spec.bits, 1 | 2 | 4 | 8 | 16) {
            return Err(BAD);
        }
        let [lo, hi] = match spec.decode.as_deref() {
            Some([a, b, ..]) if a.is_finite() && b.is_finite() => [*a, *b],
            _ => [0.0, 1.0],
        };
        let decoder = if spec.bits == 8 && kind == MaskKind::Soft && [lo, hi] == [0.0, 1.0] {
            Decoder::Raw(1)
        } else if tabled(spec) {
            let mut table = try_vec(1 << spec.bits, 0)?;
            for (v, t) in table.iter_mut().enumerate() {
                let a = opacity([lo, hi], spec.bits, v as u32);
                *t = quantize(if kind == MaskKind::Stencil { 1.0 - a } else { a } as f32);
            }
            luma(table)
        } else {
            Decoder::Deep([lo, hi])
        };
        Self::new(spec, spec.bits as usize, decoder, place)
    }
}

impl<const C: usize> Rows<C> {
    /// `pixel`: bits por muestra, con todos sus componentes.
    fn new(spec: &ImageSpec, pixel: usize, decoder: Decoder<C>, place: &Place) -> Result<Self> {
        let (w, h) = (spec.width, spec.height);
        // Hasta 2^31 por lado las coordenadas en f64 distinguen cada muestra de sobra.
        if !(1..=1 << 31).contains(&w) || !(1..=1 << 31).contains(&h) || !matches!(spec.bits, 1 | 2 | 4 | 8 | 16) {
            return Err(BAD);
        }
        let stride = w.checked_mul(pixel).ok_or(Error::Limit("ancho de imagen"))?.div_ceil(8);
        let unit = Rect { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 };
        let bounds = unit.transform(&place.ctm);
        let area = bounds.pixels(place.area);
        let (map, across, down) = match place.ctm.invert() {
            Some(inverse) if !area.is_empty() => layout(&inverse, (w, h), &bounds, area, spec.interpolate)?,
            _ => (Map::Nothing, Vec::new(), Vec::new()),
        };
        let [across, down] = [across, down].map(|cells| cells.iter().map(Span::new).collect::<Vec<_>>());
        across.len().checked_mul(down.len()).ok_or(Error::Limit("memoria"))?;
        let cols = match (across.first(), across.last()) {
            (Some(a), Some(b)) => a.first..b.last + 1,
            _ => 0..0,
        };
        let single =
            |s: &[Span]| s.iter().zip(s.first().map_or(0, |s| s.first)..).all(|(s, i)| (s.first, s.last) == (i, i));
        Ok(Rows {
            decoder,
            bits: spec.bits,
            height: h,
            stride,
            cols,
            next: 0,
            rest: Vec::new(),
            map,
            area,
            sink: Mutex::new(Sink::default()),
            small: w.checked_mul(h).filter(|n| C == 4 && *n <= SMALL).map(|n| 8 * n),
            same: single(&across) && single(&down),
            few: if across.iter().all(|s| s.len() <= TAPS_FEW) {
                let weights = |s: &Span| std::array::from_fn(|i| if i < s.len() { s.weight(s.first + i) } else { 0 });
                across.iter().map(weights).collect()
            } else {
                Vec::new()
            },
            share: across.iter().map(|s| 1.0 / s.total() as f64).collect(),
            across,
            down,
        })
    }

    /// Memoria que se cobra por el resultado: la que retiene, y como poco la de copiar lo que se ve. `data` es lo que ocupa la
    /// imagen, si llega de una vez ([`Self::whole`]); si llega por partes, 0.
    pub fn bytes(&self, data: usize) -> usize {
        let cells = 2 * self.down.len() * self.line();
        let kept = match self.small {
            // Como estaba retiene además su tabla.
            Some(n) => self.span().map_or(0, |(_, s)| {
                (s.len() * size_of::<(u32, f32)>() + n + size_of::<[[u16; 4]; 256]>()).min(self.seen())
            }),
            None => self.direct(data).map_or(0, |d| d.2),
        };
        size_of::<Plane<C>>() + kept.max(cells)
    }

    /// Unidades de `Budget` que cuesta colocarla y leer sus `input` bytes entre todos los hilos: 0,27 ns por muestra. Reducir
    /// cada fila tiene un coste fijo incluso si solo aporta un byte, y colocarla, aunque tenga un píxel, otro: un microsegundo
    /// y medio, con la tabla de una pequeña. Las demás tablas, que se hacen cada vez, aparte.
    pub fn work(&self, input: u64) -> u64 {
        // Con menos de ocho bits cada byte trae varias muestras. Solo salen a la vez las de un bit que dan un canal.
        let packed = if self.bits < 8 && (self.bits > 1 || self.decoder.channels() > 1) { 8 / self.bits } else { 1 };
        let tables = if self.small.is_some() { 0 } else { self.decoder.bytes() as u64 / 4 };
        900 + tables + input.saturating_mul(packed as u64) / 6 + 8 * self.needed().len() as u64
    }

    /// Lo que ocuparía copiar lo que se ve, a ocho bytes por píxel.
    fn seen(&self) -> usize {
        self.area.width().saturating_mul(self.area.height()).saturating_mul(8)
    }

    /// El eje horizontal de una imagen que se puede convertir al pintar, y los píxeles cuyos pasos se guardan.
    fn span(&self) -> Option<(Axis, Range<i32>)> {
        let Map::Straight { u: u @ Axis::Center { .. }, v: Axis::Center { .. }, swap: false } = self.map else {
            return None;
        };
        // Los trozos que se guardan son enteros.
        let size = STRETCH as i32;
        let x0 = self.area.x0.div_euclid(size).saturating_mul(size);
        let count = ((self.area.x1 as i64 - x0 as i64) as usize).next_multiple_of(STRETCH);
        Some((u, x0..x0.saturating_add(count as i32)))
    }

    /// Si una imagen de `data` bytes que llega de una vez se puede quedar como está y convertirse al pintar: su eje
    /// horizontal, los píxeles cuyos pasos se guardan y lo que retiene entre todo. Solo si no pasa de los ocho bytes por
    /// píxel que ocuparía copiar lo que se ve: de una enorme puede verse una esquina, y las tablas de una diminuta, repetida
    /// un millón de veces, son gigas.
    fn direct(&self, data: usize) -> Option<(Axis, Range<i32>, usize)> {
        let (u, span) = self.span()?;
        let held = (span.len() * size_of::<(u32, f32)>()).saturating_add(data).saturating_add(self.decoder.bytes());
        let fits =
            self.next == 0 && self.decoder.cheap() && data / self.stride >= self.needed().end && held <= self.seen();
        fits.then_some((u, span, held))
    }

    /// Valores por celda de los que se guardan.
    fn depth(&self) -> usize {
        if self.decoder.channels() == 1 { 1 } else { C }
    }

    /// Valores que se guardan por fila de celdas.
    fn line(&self) -> usize {
        self.across.len() * self.depth()
    }

    /// Bytes de una fila.
    pub fn stride(&self) -> usize {
        self.stride
    }

    /// Filas de la imagen que hacen falta; las demás se pueden saltar con [`Self::skip`] o mandar igual.
    pub fn needed(&self) -> Range<usize> {
        match (self.down.first(), self.down.last()) {
            (Some(a), Some(b)) => a.first..b.last + 1,
            _ => 0..0,
        }
    }

    /// Da por recibidas `rows` filas sin mirarlas. Solo entre filas enteras.
    pub fn skip(&mut self, rows: usize) {
        self.next = self.next.saturating_add(rows).min(self.height);
    }

    /// Prepara el sitio del resultado. Hay que llamarla antes de [`Self::merge`]; las demás lo hacen solas.
    pub fn reserve(&mut self) -> Result<()> {
        let size = self.line() * self.down.len();
        let sink = self.sink.get_mut().unwrap_or_else(PoisonError::into_inner);
        if sink.data.is_empty() {
            sink.data = blank(size)?;
            sink.full = blank(self.down.len())?;
        }
        Ok(())
    }

    /// La imagen de una vez. Ampliada con los ejes derechos no se copia.
    pub fn whole(mut self, data: &Arc<Vec<u8>>) -> Result<Plane<C>> {
        static ID: AtomicUsize = AtomicUsize::new(1);
        if let Some((u, span, _)) = self.direct(data.len()) {
            let x0 = span.start;
            let mut all = try_vec(span.len(), (0, 0.0))?;
            steps(&u, x0, &mut all);
            return Ok(Plane {
                map: self.map,
                wide: 0,
                depth: C,
                data: Vec::new(),
                opaque: self.decoder.opaque(),
                source: Some(Source {
                    data: data.clone(),
                    stride: self.stride,
                    bits: self.bits,
                    decoder: self.decoder,
                    steps: all,
                    x0,
                    id: ID.fetch_add(1, Relaxed),
                }),
            });
        }
        self.push(data)?;
        Ok(self.finish())
    }

    /// Los siguientes bytes de la imagen, en trozos de cualquier tamaño. Cuanto más grandes, mejor se reparten
    /// entre los hilos; el resultado no cambia. Lo que sobre tras la última fila no se mira.
    pub fn push(&mut self, mut bytes: &[u8]) -> Result<()> {
        self.reserve()?;
        if !self.rest.is_empty() {
            let n = (self.stride - self.rest.len()).min(bytes.len());
            self.keep(&bytes[..n])?;
            bytes = &bytes[n..];
            if self.rest.len() < self.stride {
                return Ok(());
            }
            let row = std::mem::take(&mut self.rest);
            self.rows(&row);
        }
        let whole = bytes.len() / self.stride * self.stride;
        self.rows(&bytes[..whole]);
        if self.next < self.height { self.keep(&bytes[whole..]) } else { Ok(()) }
    }

    fn keep(&mut self, bytes: &[u8]) -> Result<()> {
        self.rest.try_reserve(bytes.len()).map_err(|_| Error::Limit("memoria"))?;
        self.rest.extend_from_slice(bytes);
        Ok(())
    }

    /// Filas enteras.
    fn rows(&mut self, bytes: &[u8]) {
        let count = (bytes.len() / self.stride).min(self.height - self.next);
        let needed = self.needed();
        let from = needed.start.clamp(self.next, self.next + count) - self.next;
        let to = needed.end.clamp(self.next + from, self.next + count) - self.next;
        // Cada tarea, unos 256 KB de entrada y no más de 1 MB de resultados; cada tanda, unos 8 MB.
        let line = self.across.len() * C;
        let task = ((256 << 10) / self.stride).min((1 << 20) / (4 * line.max(1))).max(1);
        let batch = ((8 << 20) / (4 * line.max(1))).max(1).next_multiple_of(task);
        // Cada tarea escribe en su sitio las celdas que son solo suyas.
        let mut data = std::mem::take(&mut self.sink.get_mut().unwrap_or_else(PoisonError::into_inner).data);
        let line = self.line();
        let this = &*self;
        for start in (from..to).step_by(batch) {
            let end = (start + batch).min(to);
            let part = |t: usize| (start + t * task, (start + (t + 1) * task).min(end));
            let (mut rest, mut at) = (&mut data[..], 0);
            let parts: Vec<_> = (0..(end - start).div_ceil(task))
                .map(|t| {
                    let own = this.own(this.next + part(t).0, this.next + part(t).1);
                    let (now, tail) =
                        std::mem::take(&mut rest)[(own.start - at) * line..].split_at_mut(own.len() * line);
                    (rest, at) = (tail, own.end);
                    Mutex::new((own, now))
                })
                .collect();
            pool::run(parts.len(), |t| {
                let (a, b) = part(t);
                let (own, done) = &mut *parts[t].lock().unwrap_or_else(PoisonError::into_inner);
                let bytes = &bytes[a * this.stride..b * this.stride];
                let open = this.reduce(this.next + a, bytes, this.stride, done);
                let mut sink = this.sink.lock().unwrap_or_else(PoisonError::into_inner);
                sink.full[own.clone()].fill(true);
                this.join(&mut sink, open);
            });
        }
        let mut sink = self.sink.lock().unwrap_or_else(PoisonError::into_inner);
        sink.data = data;
        self.settle(&mut sink);
        drop(sink);
        self.next += count;
    }

    /// Reduce filas seguidas de la imagen desde la `y`: cada una empieza `pitch` bytes después de la anterior y
    /// de la última basta con lo suyo. Se puede llamar desde varios hilos, cada fila una vez.
    pub fn slab(&self, y: usize, data: &[u8], pitch: usize) -> Slab {
        let whole = self.own(y, y + (data.len() + pitch - self.stride) / pitch);
        let mut done = vec![0; whole.len() * self.line()];
        let open = self.reduce(y, data, pitch, &mut done);
        Slab { first: whole.start, done, open }
    }

    /// Celdas verticales que no tocan más filas que estas.
    fn own(&self, from: usize, end: usize) -> Range<usize> {
        let first = self.down.partition_point(|s| s.first < from);
        first..self.down.partition_point(|s| s.last < end).max(first)
    }

    /// Lo de [`Self::slab`]: las celdas que son solo de estas filas van a `done`, y devuelve las demás.
    fn reduce(&self, y: usize, data: &[u8], pitch: usize, done: &mut [u16]) -> Vec<(usize, Open)> {
        match self.decoder.channels() {
            1 => self.reduce_by::<1>(y, data, pitch, done),
            3 => self.reduce_by::<3>(y, data, pitch, done),
            _ => self.reduce_by::<4>(y, data, pitch, done),
        }
    }

    /// `N`: canales que se suman.
    fn reduce_by<const N: usize>(
        &self,
        from: usize,
        data: &[u8],
        pitch: usize,
        done: &mut [u16],
    ) -> Vec<(usize, Open)> {
        let end = from + (data.len() + pitch - self.stride) / pitch;
        let row = |y: usize| &data[(y - from) * pitch..][..self.stride];
        let (wide, line, whole) = (self.across.len(), self.line(), self.own(from, end));
        // Celdas que tocan estas filas.
        let cells = self.down.partition_point(|s| s.last < from)..self.down.partition_point(|s| s.first < end);
        let mut open = Vec::new();
        if wide == 0 {
            return open;
        }
        if self.same {
            for (i, out) in whole.zip(done.chunks_exact_mut(line)) {
                let row = row(self.down[i].first);
                if N == 1 {
                    self.decoder.gray(row, self.bits, self.cols.start, out);
                } else {
                    self.decoder.row(row, self.bits, self.cols.start, out.as_chunks_mut().0);
                }
            }
            return open;
        }
        let window = self.cols.len().min(WINDOW);
        let (mut px, mut acc) = (vec![[0; C]; window], vec![0; (window + TAPS_FEW) * N]);
        let mut sums = vec![[0u64; N]; wide];
        // Con una sola ventana, la fila que comparten dos celdas ya está convertida.
        let mut last = None;
        let few = window == self.cols.len() && !self.few.is_empty();
        let short = few && self.across.iter().all(|s| s.len() <= 3);
        let flat = N == 3 && self.cols.len() / wide >= WIDE;
        let mut bilevel = Bilevel::default();
        for i in cells {
            let s = &self.down[i];
            let rows = s.first.max(from)..(s.last + 1).min(end);
            if let (Decoder::Luma(table), 1, true, true) = (&self.decoder, self.bits, few, whole.contains(&i)) {
                let out = &mut done[(i - whole.start) * line..][..line];
                self.bilevel((table, short), s, rows.clone().map(|y| (y, row(y))), &mut bilevel, out);
                continue;
            }
            sums.fill([0; N]);
            for x in self.cols.clone().step_by(WINDOW) {
                let cols = x..(x + WINDOW).min(self.cols.end);
                if flat {
                    for y in rows.clone() {
                        self.flat(&row(y)[3 * x..3 * cols.end], &cols, s.weight(y), sums.as_flattened_mut());
                    }
                    continue;
                }
                let padded = &mut acc[..(cols.len() + TAPS_FEW) * N];
                let acc = &mut padded[..cols.len() * N];
                acc.fill(0);
                for y in rows.clone() {
                    let ready = last == Some(y) && window == self.cols.len();
                    self.decoder.add((row(y), self.bits), x, s.weight(y), (&mut px, ready), acc);
                    last = Some(y);
                }
                match (few, short) {
                    (false, _) => self.gather(acc.as_chunks().0, &cols, &mut sums),
                    (true, true) => self.gather_few::<N, 3>(0, self.cols.start, padded.as_chunks().0, &mut sums),
                    (true, false) => {
                        self.gather_few::<N, TAPS_FEW>(0, self.cols.start, padded.as_chunks().0, &mut sums)
                    }
                }
            }
            let weight = rows.clone().map(|y| s.weight(y) as u64).sum();
            if whole.contains(&i) {
                self.close(0, &sums, weight, &mut done[(i - whole.start) * line..][..line]);
            } else {
                let sum = sums.as_flattened().to_vec();
                open.push((i, Open { sum, weight, left: s.len() - rows.len() }));
            }
        }
        open
    }

    /// Suma sobre las celdas horizontales las columnas `cols`, ya sumadas a lo alto.
    fn gather<const N: usize>(&self, acc: &[[u32; N]], cols: &Range<usize>, sums: &mut [[u64; N]]) {
        let from = self.across.partition_point(|s| s.last < cols.start);
        for (s, sum) in self.across[from..].iter().zip(&mut sums[from..]).take_while(|(s, _)| s.first < cols.end) {
            let run = &acc[s.first.max(cols.start) - cols.start..(s.last + 1).min(cols.end) - cols.start];
            let mut all = [0u64; N];
            run.iter().for_each(|p| (0..N).for_each(|c| all[c] += p[c] as u64));
            let (head, tail) = ((s.first >= cols.start) as u32, (s.last < cols.end) as u32);
            let (head, tail) = ((head * (s.unit - s.head)) as u64, (tail * (s.unit - s.tail)) as u64);
            let (a, b) = (&run[0], &run[run.len() - 1]);
            for c in 0..N {
                sum[c] += all[c] * s.unit as u64 - a[c] as u64 * head - b[c] as u64 * tail;
            }
        }
    }

    /// Una fila de celdas `cell` de una imagen de un bit, con todas sus filas, a trozos: donde el papel o la tinta
    /// son lisos la media es ese mismo tono (los pesos suman uno y se redondea al entero más cercano).
    fn bilevel<'a>(
        &self,
        (table, short): (&[u16], bool),
        cell: &Span,
        rows: impl Iterator<Item = (usize, &'a [u8])> + Clone,
        spare: &mut Bilevel,
        out: &mut [u16],
    ) {
        let weight = rows.clone().map(|(y, _)| cell.weight(y) as u64).sum();
        spare.last.resize(out.len().div_ceil(PIECE), usize::MAX);
        let mut sums = [[0]; PIECE];
        for ((n, out), last) in out.chunks_mut(PIECE).enumerate().zip(&mut spare.last) {
            let from = n * PIECE;
            let cells = &self.across[from..from + out.len()];
            let start = cells[0].first / 8 * 8;
            let end = cells[cells.len() - 1].last + 1;
            let bytes = start / 8..end.div_ceil(8);
            let tone = rows.clone().next().map_or(0, |(_, row)| row[start / 8]);
            if matches!(tone, 0 | 255)
                && rows.clone().all(|(_, row)| row[bytes.clone()].iter().fold(0, |d, b| d | (b ^ tone)) == 0)
            {
                out.fill(table[(tone & 1) as usize]);
                continue;
            }
            // Lo convertido de la última fila sirve a la celda siguiente, que casi siempre la comparte.
            let size = end - start;
            if spare.px.len() < (n + 1) * WIDEST {
                spare.px.resize((n + 1) * WIDEST, 0);
            }
            let px = &mut spare.px[n * WIDEST..][..size];
            let mut acc = [0; WIDEST + TAPS_FEW];
            for (y, row) in rows.clone() {
                if std::mem::replace(last, y) != y {
                    crate::decode::luma(table, (row, 1), start, px);
                }
                let weight = cell.weight(y);
                acc.iter_mut().zip(&*px).for_each(|(s, &v)| *s += v as u32 * weight);
            }
            let sums = &mut sums[..out.len()];
            if short {
                self.gather_few::<1, 3>(from, start, acc.as_chunks().0, sums);
            } else {
                self.gather_few::<1, TAPS_FEW>(from, start, acc.as_chunks().0, sums);
            }
            self.close(from, sums, weight, out);
        }
    }

    /// Como [`Self::gather`] con celdas de `K` muestras como mucho: las que hay desde la `from`, con `acc` desde la
    /// columna `start`. Detrás de `acc` hay ceros.
    fn gather_few<const N: usize, const K: usize>(
        &self,
        from: usize,
        start: usize,
        acc: &[[u32; N]],
        sums: &mut [[u64; N]],
    ) {
        for ((s, weights), sum) in self.across[from..].iter().zip(&self.few[from..]).zip(sums) {
            let Some((run, _)) = acc[s.first - start..].split_first_chunk::<K>() else { continue };
            let mut all = [0u64; N];
            for (p, &w) in run.iter().zip(weights) {
                all = std::array::from_fn(|c| all[c] + p[c] as u64 * w as u64);
            }
            *sum = all;
        }
    }

    /// Lo mismo que sumar a lo alto y luego [`Self::gather`], con una fila de RGB de 8 bits.
    fn flat(&self, row: &[u8], cols: &Range<usize>, weight: u32, sums: &mut [u64]) {
        let from = self.across.partition_point(|s| s.last < cols.start);
        let sums = &mut sums.as_chunks_mut::<3>().0[from..];
        for (s, sum) in self.across[from..].iter().zip(sums).take_while(|(s, _)| s.first < cols.end) {
            let run = &row[3 * (s.first.max(cols.start) - cols.start)..3 * ((s.last + 1).min(cols.end) - cols.start)];
            let (all, end) = (sum_rgb(run), run.len() - 3);
            let (head, tail) = ((s.first >= cols.start) as u32, (s.last < cols.end) as u32);
            let (head, tail) = ((head * (s.unit - s.head)) as u64, (tail * (s.unit - s.tail)) as u64);
            for c in 0..3 {
                let part = all[c] * s.unit as u64 - run[c] as u64 * head - run[end + c] as u64 * tail;
                sum[c] += part * 257 * weight as u64;
            }
        }
    }

    /// De sumas a medias, desde la celda `from`. `weight`: el de las filas que han llegado.
    fn close<const N: usize>(&self, from: usize, sums: &[[u64; N]], weight: u64, out: &mut [u16]) {
        let weight = 1.0 / weight as f64;
        // Nunca pasa de 65535,5; por 32 bits se convierte de varios en varios.
        let mean = |sum: u64, share: f64| (sum as f64 * (share * weight) + 0.5) as u32 as u16;
        if N == 1 {
            for ((o, s), &share) in out.iter_mut().zip(sums.as_flattened()).zip(&self.share[from..]) {
                *o = mean(*s, share);
            }
            return;
        }
        for ((o, s), &share) in out.as_chunks_mut::<C>().0.iter_mut().zip(sums).zip(&self.share[from..]) {
            let v = s.map(|v| mean(v, share));
            *o = std::array::from_fn(|c| if c < N { v[c] } else { u16::MAX });
        }
    }

    /// Junta un tramo con los que ya llegaron. El resultado no depende del orden.
    pub fn merge(&self, slab: Slab) {
        let line = self.line();
        if line == 0 {
            return;
        }
        let mut sink = self.sink.lock().unwrap_or_else(PoisonError::into_inner);
        sink.data[slab.first * line..][..slab.done.len()].copy_from_slice(&slab.done);
        sink.full[slab.first..][..slab.done.len() / line].fill(true);
        self.join(&mut sink, slab.open);
        self.settle(&mut sink);
    }

    /// Suma lo de otro tramo a las celdas que esperan filas.
    fn join(&self, sink: &mut Sink, parts: Vec<(usize, Open)>) {
        for (i, part) in parts {
            match sink.open.entry(i) {
                Entry::Vacant(e) => _ = e.insert(part),
                Entry::Occupied(mut e) => {
                    let whole = e.get_mut();
                    whole.sum.iter_mut().zip(&part.sum).for_each(|(a, b)| *a += b);
                    whole.weight += part.weight;
                    // Lo que falta: a cada uno le faltaba lo que trae el otro.
                    whole.left = (whole.left + part.left).saturating_sub(self.down[i].len());
                }
            }
        }
    }

    /// Cierra las celdas que ya tienen todas sus filas.
    fn settle(&self, sink: &mut Sink) {
        let Sink { data, full, open } = sink;
        open.retain(|&i, cell| {
            if cell.left == 0 {
                self.close_open(cell, i, data);
                full[i] = true;
            }
            cell.left > 0
        });
    }

    fn close_open(&self, open: &Open, i: usize, data: &mut [u16]) {
        let out = &mut data[i * self.line()..][..self.line()];
        match self.decoder.channels() {
            1 => self.close(0, open.sum.as_chunks::<1>().0, open.weight, out),
            3 => self.close(0, open.sum.as_chunks::<3>().0, open.weight, out),
            _ => self.close(0, open.sum.as_chunks::<4>().0, open.weight, out),
        }
    }

    /// Lo que no haya llegado queda transparente; una celda a medias, la media de lo que llegó.
    pub fn finish(mut self) -> Plane<C> {
        let Sink { mut data, mut full, open } =
            std::mem::take(self.sink.get_mut().unwrap_or_else(PoisonError::into_inner));
        let (wide, mut depth) = (self.across.len(), self.depth());
        let complete = !full.is_empty() && full.iter().all(|&f| f);
        let opaque =
            complete && (self.decoder.opaque() || data.as_chunks::<C>().0.iter().all(|p| p[C - 1] == u16::MAX));
        for (&i, open) in &open {
            self.close_open(open, i, &mut data);
            full[i] = true;
        }
        if depth < C && !complete && wide > 0 {
            // Un gris con huecos necesita su opacidad.
            let rows = data.chunks_exact(wide).zip(&full);
            data = rows.flat_map(|(row, &f)| row.iter().flat_map(move |&v| if f { gray(v) } else { [0; C] })).collect();
            depth = C;
        }
        // Sin haber recibido nada no hay celdas que mirar.
        let map = if data.is_empty() { Map::Nothing } else { self.map };
        Plane { map, wide, depth, data, source: None, opaque }
    }
}

/// Suma de cada componente de unos píxeles RGB de 8 bits.
fn sum_rgb(px: &[u8]) -> [u64; 3] {
    let mut sum = [0u64; 3];
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
    let rest = px;
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    let rest = {
        use std::arch::aarch64::*;
        let (blocks, tail) = px.as_chunks::<48>();
        // Con 2^16 bloques cada carril de 32 bits va sobrado.
        for blocks in blocks.chunks(1 << 16) {
            // SAFETY: NEON está habilitado y cada carga lee los 48 bytes de su bloque.
            unsafe {
                let mut acc = [vdupq_n_u32(0); 3];
                for b in blocks {
                    let v = vld3q_u8(b.as_ptr());
                    acc[0] = vpadalq_u16(acc[0], vpaddlq_u8(v.0));
                    acc[1] = vpadalq_u16(acc[1], vpaddlq_u8(v.1));
                    acc[2] = vpadalq_u16(acc[2], vpaddlq_u8(v.2));
                }
                (0..3).for_each(|c| sum[c] += vaddlvq_u32(acc[c]));
            }
        }
        tail
    };
    for p in rest.as_chunks::<3>().0 {
        (0..3).for_each(|c| sum[c] += p[c] as u64);
    }
    sum
}

/// Elige cómo se guarda y se lee la imagen: mapa y celdas de cada eje.
fn layout(
    m: &Matrix,
    (w, h): (usize, usize),
    bounds: &Rect,
    area: IRect,
    interpolate: bool,
) -> Result<(Map, Vec<Cell>, Vec<Cell>)> {
    let (fw, fh) = (w as f64, h as f64);
    // Coordenadas de imagen (fila 0 arriba) desde las de dispositivo.
    let u = [fw * m.a, fw * m.c, fw * m.e];
    let v = [-fh * m.b, -fh * m.d, fh * (1.0 - m.f)];
    if !u.iter().chain(&v).all(|v| v.is_finite()) {
        return Ok((Map::Nothing, Vec::new(), Vec::new()));
    }
    let (rate_u, rate_v) = (u[0].hypot(u[1]), v[0].hypot(v[1]));
    // Con enlace a 4×, como la mayoría de los lectores.
    let smooth = interpolate || rate_u.min(rate_v) * BLOCKY > 1.0;
    // Un eje está derecho si a lo largo de toda la imagen no se desvía ni una milésima. Se mira la imagen
    // entera, y no el área, para que el dibujo no dependa de qué parte se pida.
    let (dx, dy) = (bounds.x1 - bounds.x0, bounds.y1 - bounds.y0);
    let (cx, cy) = (0.5 * (bounds.x0 + bounds.x1), 0.5 * (bounds.y0 + bounds.y1));
    let flat = |cross: f64, length: f64, rate: f64| cross.abs() * length <= 1e-3 * rate.max(1.0);
    let (xs, ys) = (area.x0..area.x1, area.y0..area.y1);
    if flat(u[1], dy, rate_u) && flat(v[0], dx, rate_v) {
        let (au, across) = Axis::new(u[0], u[2] + u[1] * cy, w, xs.clone(), smooth)?;
        let (av, down) = Axis::new(v[1], v[2] + v[0] * cx, h, ys, smooth)?;
        return Ok((Map::Straight { u: au, v: av, swap: false }, across, down));
    }
    if flat(u[0], dx, rate_u) && flat(v[1], dy, rate_v) {
        let (au, across) = Axis::new(u[1], u[2] + u[0] * cx, w, ys.clone(), smooth)?;
        let (av, down) = Axis::new(v[0], v[2] + v[1] * cy, h, xs, smooth)?;
        return Ok((Map::Straight { u: au, v: av, swap: true }, across, down));
    }
    let axis = |m: [f64; 3], n: usize, rate: f64| -> Result<([f64; 3], Vec<Cell>)> {
        let at = |x: i32, y: i32| m[0] * x as f64 + m[1] * y as f64 + m[2];
        let ends = [at(area.x0, area.y0), at(area.x1, area.y0), at(area.x0, area.y1), at(area.x1, area.y1)];
        let (lo, hi) = ends.iter().fold((f64::MAX, f64::MIN), |(a, b), &v| (a.min(v), b.max(v)));
        // Más de dos muestras por píxel: antes se reduce a dos.
        let count = if rate > 2.0 { (n as f64 * 2.0 / rate).ceil().max(1.0) } else { n as f64 };
        let k = count / n as f64;
        let (start, len) = crop(lo * k, hi * k, count as usize);
        let mut cells = identity(start, len)?;
        if k < 1.0 {
            cells.iter_mut().for_each(|c| *c = Cell { lo: c.lo / k, hi: (c.hi / k).min(n as f64) });
        }
        Ok(([m[0] * k, m[1] * k, m[2] * k - start as f64], cells))
    };
    let ((u, across), (v, down)) = (axis(u, w, rate_u)?, axis(v, h, rate_v)?);
    let size = [across.len(), down.len()];
    let reduce = rate_u > 1.0 || rate_v > 1.0;
    Ok((Map::Skew { u, v, size, reduce, smooth }, across, down))
}

/// Imagen en color con su máscara.
pub struct Image {
    color: Plane<4>,
    alpha: Option<Plane<1>>,
    matte: Option<[f32; 3]>,
}

impl Image {
    /// `alpha`: `/SMask` o `/Mask` explícita, a su propia resolución. `matte`: `/Matte` de la máscara, ya en
    /// RGB: el color viene mezclado con él y aquí se deshace.
    pub fn new(color: Plane<4>, alpha: Option<Plane<1>>, matte: Option<[f32; 3]>) -> Self {
        Image { color, alpha, matte }
    }
}

impl Paint for Image {
    fn row(&self, x: i32, y: i32, out: &mut [Rgba]) {
        self.color.row(x, y, out);
        let Some(alpha) = &self.alpha else { return };
        let mut a = [[0.0]; BATCH];
        for (b, out) in out.chunks_mut(BATCH).enumerate() {
            let a = &mut a[..out.len()];
            alpha.row(x.wrapping_add((b * BATCH) as i32), y, a);
            for (o, &[a]) in out.iter_mut().zip(&*a) {
                match self.matte {
                    // c' = m + α(c − m), luego α·c = c' − (1 − α)·m: es lineal, así que vale también para la
                    // media de muchas muestras.
                    Some(m) => {
                        let b = o[3];
                        (0..3).for_each(|c| o[c] = (o[c] - (1.0 - a) * b * m[c]).clamp(0.0, a * b));
                        o[3] = a * b;
                    }
                    None => o.iter_mut().for_each(|v| *v *= a),
                }
            }
        }
    }

    fn opaque(&self) -> bool {
        self.alpha.is_none() && self.color.opaque
    }

    fn cost(&self) -> u64 {
        self.color.cost() + self.alpha.as_ref().map_or(0, Plane::cost)
    }
}

/// Máscara de estarcido: deja pasar `ink`, que puede ser un color plano o cualquier otra pintura.
pub struct Stencil {
    mask: Plane<1>,
    ink: Arc<dyn Paint>,
}

impl Stencil {
    pub fn new(mask: Plane<1>, ink: Arc<dyn Paint>) -> Self {
        Stencil { mask, ink }
    }

    /// Deja lo que cae en la máscara.
    fn cut(&self, x: i32, y: i32, out: &mut [Rgba]) {
        let mut a = [[0.0]; BATCH];
        for (b, out) in out.chunks_mut(BATCH).enumerate() {
            let a = &mut a[..out.len()];
            self.mask.row(x.wrapping_add((b * BATCH) as i32), y, a);
            out.iter_mut().zip(&*a).for_each(|(o, &[a])| o.iter_mut().for_each(|v| *v *= a));
        }
    }
}

impl Paint for Stencil {
    fn row(&self, x: i32, y: i32, out: &mut [Rgba]) {
        match self.ink.solid() {
            Some(c) => out.fill(c),
            None => self.ink.row(x, y, out),
        }
        self.cut(x, y, out);
    }

    fn shape(&self, x: i32, y: i32, out: &mut [Rgba]) -> bool {
        let own = self.ink.shape(x, y, out);
        if own {
            self.cut(x, y, out);
        }
        own
    }

    fn cost(&self) -> u64 {
        self.mask.cost() + if self.ink.solid().is_some() { 0 } else { self.ink.cost() }
    }
}
