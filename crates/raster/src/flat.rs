//! Contornos pequeños que se pintan muchas veces trasladados: las letras de un texto.
//!
//! Aplanar un contorno, ordenar sus aristas y decidir cuáles son frontera no depende de dónde caiga, solo de su
//! parte lineal. Aquí se hace una vez, y cada vez que se pinta (en cada banda y en cada sitio) se barren las mismas
//! aristas con el desplazamiento sumado. La cuenta de cada fila es la de [`crate::exact::Exact::plain`]. Si el
//! contorno se cruza, como el de un trazo, antes se parten sus aristas por los cruces.
use crate::edges::{Edge, Edges};
use crate::exact::{Acc, EPS, PAIRS, Rows, Sink, settle, untangle};
use crate::stroke::stretch;
use crate::{StrokeStyle, stroke_outline};
use gr_base::{Coverage, FillRule, IRect, Matrix, Path, Rect, Result};
use std::cell::Cell;

/// Lado máximo, en píxeles, de lo que se guarda aplanado, y lo más lejos del origen que puede quedar.
const SIDE: f64 = 1024.0;
const FAR: f64 = 1e6;
/// Aristas máximas, y parejas por arista que se comparan: aquí se hace una vez, no una por banda.
const EDGES: usize = 1 << 14;
const MORE: usize = 64;
/// Trabajo ([`crate::spent`]) de sacar una arista y compararla con otras: con pocas parejas es la mitad, y con todas, el triple.
const EDGE: u64 = 64;

/// Un contorno aplanado y resuelto, sin colocar.
pub struct Flat {
    /// Aristas frontera, sin horizontales, por `y0`; `d` es su papel: +1 si a su derecha empieza el interior. Sus
    /// coordenadas son relativas a `origin`.
    edges: Vec<Edge>,
    /// `dx / dy` de cada una.
    slopes: Vec<f64>,
    origin: (f64, f64),
    /// Entre qué columnas quedan todas, también desde `origin`.
    across: (f64, f64),
    /// Caja de los puntos de control con la parte lineal aplicada.
    bounds: Rect,
}

/// Lo que va saliendo de [`Flat::each`], con las filas y columnas desde la esquina del área.
pub enum Step {
    /// `len` píxeles seguidos de cobertura `v`, en (0, 1].
    Run { y: usize, x: usize, len: usize, v: f32 },
    /// La fila `y` es igual que la anterior.
    Same { y: usize },
}

struct Each<F> {
    y: usize,
    to: F,
}

impl<F: FnMut(Step)> Sink for Each<F> {
    #[inline]
    fn run(&mut self, x: usize, len: usize, v: f64) {
        // Con los mismos umbrales que `Rows::run`.
        if v > EPS {
            (self.to)(Step::Run { y: self.y, x, len, v: if v >= 1.0 - EPS { 1.0 } else { v as f32 } });
        }
    }
    #[inline]
    fn end(&mut self) -> Result<()> {
        self.y += 1;
        Ok(())
    }
    #[inline]
    fn again(&mut self) -> Result<()> {
        (self.to)(Step::Same { y: self.y });
        self.end()
    }
}

#[derive(Default)]
struct Scratch {
    acc: Acc,
    active: Vec<Live>,
}

/// Una arista en curso, ya en su sitio.
#[derive(Clone, Copy)]
struct Live {
    /// Por dónde va: donde empieza o donde cruza la fila que toca.
    x: f64,
    y: f64,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    slope: f64,
    d: f64,
}

impl Live {
    #[inline]
    fn at(&self, y: f64) -> f64 {
        (self.x0 + (y - self.y0) * self.slope).clamp(self.x0.min(self.x1), self.x0.max(self.x1))
    }
}

thread_local! {
    static SCRATCH: Cell<Option<Box<Scratch>>> = const { Cell::new(None) };
}

/// Si la caja no pasa de [`SIDE`] ni queda lejos del origen. Sin puntos válidos está del revés, y tampoco vale.
fn small(b: &Rect) -> bool {
    let size = b.x0 <= b.x1 && b.y0 <= b.y1 && b.x1 - b.x0 <= SIDE && b.y1 - b.y0 <= SIDE;
    size && b.x0 >= -FAR && b.y0 >= -FAR && b.x1 <= FAR && b.y1 <= FAR
}

impl Flat {
    /// Bytes de cada arista, y los que ocupa como mucho.
    pub const EDGE: usize = size_of::<Edge>() + size_of::<f64>();
    pub const MOST: usize = EDGES * Self::EDGE;

    /// `path` con la parte lineal de `m`. `None` si no es pequeño o cuesta demasiado: eso lo resuelve [`crate::fill`].
    pub fn new(path: &Path, m: &Matrix, rule: FillRule) -> Result<Option<Flat>> {
        let m = Matrix { e: 0.0, f: 0.0, ..*m };
        Flat::resolve(&path.transform(&m), path.bounds().transform(&m), rule)
    }

    /// El trazo sin guiones de `path` con la parte lineal de `m`. `None` si no es pequeño o cuesta demasiado.
    pub fn stroke(path: &Path, style: &StrokeStyle, m: &Matrix) -> Result<Option<Flat>> {
        let m = Matrix { e: 0.0, f: 0.0, ..*m };
        // Antes de hacer el contorno, que de una curva enorme puede ocupar gigas.
        let (b, pen) = (path.bounds().transform(&m), style.width * stretch(&m));
        if !small(&Rect { x1: b.x1 + pen, y1: b.y1 + pen, ..b }) {
            return Ok(None);
        }
        let far = IRect::new(-FAR as i32, -FAR as i32, FAR as i32, FAR as i32);
        let outline = stroke_outline(path, style, &m, far)?;
        Flat::resolve(&outline, outline.bounds(), FillRule::NonZero)
    }

    /// `path`, ya en píxeles.
    fn resolve(path: &Path, bounds: Rect, rule: FillRule) -> Result<Option<Flat>> {
        let b = bounds;
        if !small(&b) {
            return Ok(None);
        }
        // Un píxel de margen: las cuerdas compensadas se salen un poco de la caja de control, y aquí nada se recorta.
        let area = IRect::new(
            b.x0.floor() as i32 - 1,
            b.y0.floor() as i32 - 1,
            b.x1.ceil() as i32 + 1,
            b.y1.ceil() as i32 + 1,
        );
        let (w, h) = (area.width() as f64, area.height() as f64);
        let (mut edges, mut ends) = (Vec::new(), Vec::new());
        Edges::add(path, area, &mut edges, &mut ends)?;
        crate::fill::spend(EDGE * edges.len() as u64);
        // Una arista en el borde del área es una arista recortada.
        let inside = |e: &Edge| e.x0.min(e.x1) > 0.0 && e.x0.max(e.x1) < w && e.y0 > 0.0 && e.y1 < h;
        if edges.len() > EDGES || !edges.iter().all(inside) {
            return Ok(None);
        }
        edges.sort_unstable_by(|a, b| a.y0.total_cmp(&b.y0));
        let mut turns = Vec::new();
        if !settle(&mut edges, rule, &mut turns, PAIRS)
            && !(untangle(&mut edges, 0, &mut Vec::new(), MORE)
                && edges.len() <= EDGES
                && settle(&mut edges, rule, &mut turns, MORE))
        {
            return Ok(None);
        }
        edges.retain(|e| e.d != 0 && e.y0 < e.y1);
        edges.shrink_to_fit();
        let slopes = edges.iter().map(|e| (e.x1 - e.x0) / (e.y1 - e.y0)).collect();
        let across = edges.iter().fold((w, 0.0f64), |(lo, hi), e| (lo.min(e.x0).min(e.x1), hi.max(e.x0).max(e.x1)));
        Ok(Some(Flat { edges, slopes, origin: (area.x0 as f64, area.y0 as f64), across, bounds }))
    }

    /// Memoria que ocupa.
    pub fn size(&self) -> usize {
        size_of::<Flat>() + self.edges.capacity() * size_of::<Edge>() + self.slopes.capacity() * size_of::<f64>()
    }

    /// Caja de los puntos de control con el contorno desplazado `(dx, dy)`.
    pub fn bounds(&self, dx: f64, dy: f64) -> Rect {
        let b = self.bounds;
        Rect { x0: b.x0 + dx, y0: b.y0 + dy, x1: b.x1 + dx, y1: b.y1 + dy }
    }

    /// Cobertura del contorno desplazado `(dx, dy)` dentro de `area`, en `out` (se aprovecha su memoria). `false`, sin
    /// tocar `out`, si `area` lo corta por la izquierda o por la derecha: entonces hay que rellenarlo con [`crate::fill`].
    pub fn fill(&self, dx: f64, dy: f64, area: IRect, out: &mut Coverage) -> Result<bool> {
        if !self.fits(dx, dy, area) {
            return Ok(false);
        }
        // Las filas de `Coverage` son los finales de `Rows` con un cero delante.
        let mut rows = Rows {
            ends: std::mem::take(&mut out.rows),
            spans: std::mem::take(&mut out.spans),
            values: std::mem::take(&mut out.values),
        };
        rows.truncate(0, 0, 0);
        rows.ends.push(0);
        self.sweep(dx, dy, area, &mut rows)?;
        rows.spans.iter_mut().for_each(|s| s.x += area.x0);
        (out.area, out.rows, out.spans, out.values) = (area, rows.ends, rows.spans, rows.values);
        debug_assert!(out.is_valid());
        Ok(true)
    }

    /// Como [`Flat::fill`], con la memoria que haya soltado [`crate::recycle`].
    pub fn cover(&self, dx: f64, dy: f64, area: IRect) -> Result<Option<Coverage>> {
        let mut out = crate::fill::blank(area)?;
        Ok(self.fill(dx, dy, area, &mut out)?.then_some(out))
    }

    /// Lo mismo que [`Flat::fill`], fila a fila según se calcula y sin guardarlo. `false`, sin llamar a `to`, en los
    /// mismos casos.
    pub fn each(&self, dx: f64, dy: f64, area: IRect, to: impl FnMut(Step)) -> Result<bool> {
        let fits = self.fits(dx, dy, area);
        if fits {
            self.sweep(dx, dy, area, &mut Each { y: 0, to })?;
        }
        Ok(fits)
    }

    /// Dónde cae el origen dentro de `area`.
    fn shift(&self, dx: f64, dy: f64, area: IRect) -> (f64, f64) {
        (self.origin.0 + dx - area.x0 as f64, self.origin.1 + dy - area.y0 as f64)
    }

    /// `area` no lo corta ni por la izquierda ni por la derecha.
    fn fits(&self, dx: f64, dy: f64, area: IRect) -> bool {
        let (sx, sy) = self.shift(dx, dy, area);
        self.across.0 + sx >= 0.0 && self.across.1 + sx <= area.width() as f64 && sy.is_finite()
    }

    /// Las filas de `area`, con el contorno desplazado `(dx, dy)`.
    fn sweep(&self, dx: f64, dy: f64, area: IRect, rows: &mut impl Sink) -> Result<()> {
        let ((sx, sy), w, h) = (self.shift(dx, dy, area), area.width(), area.height());
        let mut s = SCRATCH.take().unwrap_or_default();
        s.acc.room(w)?;
        let Scratch { acc, active } = &mut *s;
        active.clear();
        let edges = &self.edges;
        let (mut next, mut still) = (0, false);
        for y in 0..h {
            let (top, bot) = (y as f64, (y + 1) as f64);
            while next < edges.len() && edges[next].y0 + sy < bot {
                // Lo que acaba por encima del área no cuenta.
                let e = &edges[next];
                if e.y1 + sy > top {
                    let (x0, y0, x1, y1) = (e.x0 + sx, e.y0 + sy, e.x1 + sx, e.y1 + sy);
                    let mut live = Live { x: x0, y: y0, x0, y0, x1, y1, slope: self.slopes[next], d: e.d as f64 };
                    if y0 < top {
                        (live.x, live.y) = (live.at(top), top);
                    }
                    active.push(live);
                    still = false;
                }
                next += 1;
            }
            if active.is_empty() {
                rows.end()?;
                continue;
            }
            if still && active.iter().all(|e| e.y1 >= bot) {
                active.iter_mut().for_each(|e| e.y = bot);
                rows.again()?;
                continue;
            }
            still = true;
            let mut n = 0;
            for i in 0..active.len() {
                let e = active[i];
                let (y, x) = if e.y1 <= bot { (e.y1, e.x1) } else { (bot, e.at(bot)) };
                acc.line(e.x, x, (y - e.y) * e.d);
                still &= e.x0 == e.x1 && e.y == top && e.y1 > bot;
                active[n] = Live { x, y, ..e };
                n += (e.y1 > bot) as usize;
            }
            active.truncate(n);
            acc.flush(w, rows)?;
        }
        SCRATCH.set(Some(s));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gr_base::Point;

    /// Una «o»: dos contornos curvos, uno dentro de otro.
    fn ring() -> Path {
        let p = |x, y| Point { x, y };
        let mut path = Path::new();
        for (r, turn) in [(10.0, 1.0), (6.0, -1.0)] {
            let k = 0.5522847498307936 * r;
            path.move_to(p(r, 0.0));
            path.curve_to(p(r, turn * k), p(k, turn * r), p(0.0, turn * r));
            path.curve_to(p(-k, turn * r), p(-r, turn * k), p(-r, 0.0));
            path.curve_to(p(-r, -turn * k), p(-k, -turn * r), p(0.0, -turn * r));
            path.curve_to(p(k, -turn * r), p(r, -turn * k), p(r, 0.0));
            path.close();
        }
        path
    }

    /// Un lazo que se cruza.
    fn bow() -> Path {
        let mut path = Path::new();
        path.move_to(Point { x: -9.0, y: -8.0 });
        for (x, y) in [(9.0, 9.0), (8.0, -7.0), (-8.0, 9.0), (-9.0, 1.0), (9.0, 1.0)] {
            path.line_to(Point { x, y });
        }
        path.close();
        path
    }

    /// Una letra que no cabe se descarta por su caja, sin hacer antes su contorno.
    #[test]
    fn huge_strokes_are_left_out() {
        let style = |width| StrokeStyle { width, ..Default::default() };
        let scale = |k| Matrix::new(k, 0.0, 0.0, k, 0.0, 0.0);
        assert!(Flat::stroke(&ring(), &style(1.0), &scale(2.0)).unwrap().is_some());
        for (width, k) in [(1.0, 60.0), (600.0, 2.0), (1.0, 3e6), (f64::NAN, 1.0), (1.0, f64::NAN)] {
            assert!(Flat::stroke(&ring(), &style(width), &scale(k)).unwrap().is_none(), "{width} {k}");
        }
    }

    #[test]
    fn shifted_matches_fill() {
        [ring(), bow()].iter().for_each(shifted);
    }

    fn shifted(path: &Path) {
        let mut out = Coverage::empty(IRect::new(0, 0, 0, 0));
        for (a, d) in [(1.0, 1.0), (2.5, -3.25), (0.3, 0.7)] {
            let m = Matrix::new(a, 0.0, 0.0, d, 0.0, 0.0);
            for rule in [FillRule::NonZero, FillRule::EvenOdd] {
                let flat = Flat::new(path, &m, rule).unwrap().expect("contorno pequeño");
                for (dx, dy) in [(100.0, 80.0), (3000.37, 2999.81), (40.5, 40.25)] {
                    let placed = path.transform(&Matrix { e: dx, f: dy, ..m });
                    let whole = flat.bounds(dx, dy).pixels(IRect::new(0, 0, 4000, 4000));
                    assert_eq!(whole, placed.bounds().pixels(IRect::new(0, 0, 4000, 4000)));
                    // Entero, por trozos de filas como los de una banda, y con sitio de sobra alrededor.
                    let wide = IRect::new(whole.x0 - 3, whole.y0 - 2, whole.x1 + 5, whole.y1 + 2);
                    let slice = |y0: i32, y1: i32| IRect::new(whole.x0, y0, whole.x1, y1);
                    let mid = (whole.y0 + whole.y1) / 2;
                    for area in [whole, wide, slice(whole.y0, mid), slice(mid, whole.y1), slice(mid - 1, mid + 1)] {
                        assert!(flat.fill(dx, dy, area, &mut out).unwrap());
                        let want = crate::fill(&placed, rule, area).unwrap();
                        assert_eq!(out.area, area);
                        // Fila a fila, los mismos valores.
                        let w = area.width();
                        let mut each = vec![0.0; w * area.height()];
                        let took = flat.each(dx, dy, area, |step| match step {
                            Step::Run { y, x, len, v } => each[y * w + x..][..len].fill(v),
                            Step::Same { y } => each.copy_within((y - 1) * w..y * w, y * w),
                        });
                        assert!(took.unwrap());
                        let mut row = vec![0.0; w];
                        for y in 0..area.height() {
                            out.dense_row(area.y0 + y as i32, area.x0, &mut row);
                            assert_eq!(row, each[y * w..][..w]);
                        }
                        let (mut got, mut exp) = (vec![0.0; area.width()], vec![0.0; area.width()]);
                        for y in area.y0..area.y1 {
                            out.dense_row(y, area.x0, &mut got);
                            want.dense_row(y, area.x0, &mut exp);
                            for (g, e) in got.iter().zip(&exp) {
                                assert!((g - e).abs() < 1e-6, "fila {y}: {g} y {e}");
                            }
                        }
                    }
                    // Cortado por un lado no vale.
                    assert!(
                        !flat.fill(dx, dy, IRect::new(whole.x0 + 1, whole.y0, whole.x1, whole.y1), &mut out).unwrap()
                    );
                    assert!(
                        !flat.fill(dx, dy, IRect::new(whole.x0, whole.y0, whole.x1 - 1, whole.y1), &mut out).unwrap()
                    );
                }
            }
        }
    }

    #[test]
    fn big_is_left_to_fill() {
        let far = Matrix::new(200.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        assert!(Flat::new(&ring(), &far, FillRule::NonZero).unwrap().is_none());
        let nan = Matrix::new(f64::NAN, 0.0, 0.0, 1.0, 0.0, 0.0);
        assert!(Flat::new(&ring(), &nan, FillRule::NonZero).unwrap().is_none());
    }

    /// Trazos que se pisan a sí mismos, con curvas más cerradas que la pluma: de los tramos de frontera guardados sale la
    /// misma área que del contorno entero.
    #[test]
    fn stroke_matches_the_whole_outline() {
        let mut seed = 5u64;
        let mut noise = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let (mut out, mut made) = (Coverage::empty(IRect::new(0, 0, 0, 0)), 0);
        for round in 0..60 {
            let mut path = Path::new();
            for _ in 0..1 + round % 3 {
                let mut p = || Point { x: noise() * 40.0, y: noise() * 30.0 };
                path.move_to(p());
                for _ in 0..3 {
                    path.curve_to(p(), p(), p());
                    path.line_to(p());
                }
                path.close();
            }
            let join = [crate::Join::Miter, crate::Join::Round, crate::Join::Bevel][round % 3];
            let style = StrokeStyle { width: [0.4, 1.6, 7.0][round / 3 % 3], join, ..StrokeStyle::default() };
            let m = Matrix::new(1.0, 0.2, -0.3, 1.1, 0.0, 0.0);
            let Some(flat) = Flat::stroke(&path, &style, &m).unwrap() else { continue };
            made += 1;
            for (dx, dy) in [(100.0, 80.0), (300.37, 299.81)] {
                let all = flat.bounds(dx, dy).pixels(IRect::new(0, 0, 4000, 4000));
                let mid = (all.y0 + all.y1) / 2;
                for area in [all, IRect::new(all.x0, all.y0, all.x1, mid), IRect::new(all.x0, mid, all.x1, all.y1)] {
                    assert!(flat.fill(dx, dy, area, &mut out).unwrap());
                    let want = crate::stroke(&path, &style, &Matrix { e: dx, f: dy, ..m }, area).unwrap();
                    let (mut got, mut exp) = (vec![0.0; area.width()], vec![0.0; area.width()]);
                    for y in area.y0..area.y1 {
                        out.dense_row(y, area.x0, &mut got);
                        want.dense_row(y, area.x0, &mut exp);
                        for (x, (g, e)) in got.iter().zip(&exp).enumerate() {
                            assert!((g - e).abs() < 1e-5, "ronda {round}, {x} {y}: {g} y {e}");
                        }
                    }
                }
            }
        }
        assert!(made > 50, "{made}");
    }
}
