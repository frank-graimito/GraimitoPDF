//! De `Path` a aristas: aplanado, saneado de coordenadas y recorte al área.
use crate::TOL;
use gr_base::{Error, IRect, Path, Point, Result, Seg};

/// Arista en coordenadas del área (origen en su esquina, `0..=w × 0..=h`), con `y0 <= y1`.
/// `d` son las vueltas que suma: +1 si el contorno la recorre hacia abajo, -1 hacia arriba.
/// Las horizontales (`y0 == y1`, `x0 < x1`) solo las usan las sublíneas verticales.
#[derive(Clone, Copy, Debug)]
pub struct Edge {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
    pub d: i32,
}

/// Más allá de esto las coordenadas se saturan, cada una por su lado, y una figura girada se deforma: por
/// eso el tope está lejos de lo que pide un zoom de verdad (celdas de 1e20 px). No está más lejos para que
/// nada desborde: lo que más crece, `off * off` en `steps`, llega a 1e240. Lo que se pierde es precisión, la
/// de un f64: el cruce de una arista con el área se conoce a 1e-4 px con coordenadas de 1e12 y a 1e4 px con
/// 1e20. Lo que cubre o deja fuera el área entera sale bien igual; un borde así de largo que la cruce, no.
const FAR: f64 = 1e60;

/// Dónde acaban las aristas de cada contorno y si este sigue a la derecha del área, donde se descartan.
pub type Ends = Vec<(usize, bool)>;

pub struct Edges<'a> {
    pub out: &'a mut Vec<Edge>,
    w: f64,
    h: f64,
    ox: f64,
    oy: f64,
    /// Algo del contorno queda a la derecha del área y se ha descartado.
    beyond: bool,
}

impl Edges<'_> {
    /// Las aristas de `path` que afectan a `area`.
    #[cfg(test)]
    pub fn build(path: &Path, area: IRect, out: &mut Vec<Edge>) -> Result<()> {
        out.clear();
        Self::add(path, area, out, &mut Vec::new())
    }

    /// Añade a `out` las aristas de `path` que afectan a `area`; en `ends` apunta los contornos.
    pub fn add(path: &Path, area: IRect, out: &mut Vec<Edge>, ends: &mut Ends) -> Result<()> {
        let (w, h) = (area.width() as f64, area.height() as f64);
        let mut e = Edges { out, w, h, ox: area.x0 as f64, oy: area.y0 as f64, beyond: false };
        e.room(path.len())?;
        let (mut start, mut cur) = (None, Point::default());
        for s in path.segs() {
            match s {
                Seg::Move(p) => {
                    let Some(p) = e.local(p) else { continue };
                    if let Some(s) = start {
                        e.line(cur, s)?;
                        ends.push((e.out.len(), std::mem::take(&mut e.beyond)));
                    }
                    (start, cur) = (Some(p), p);
                }
                Seg::Line(p) => {
                    let Some(p) = e.local(p) else { continue };
                    if start.is_some() {
                        e.line(cur, p)?;
                    }
                    start = start.or(Some(p));
                    cur = p;
                }
                Seg::Curve(a, b, p) => {
                    let Some(p) = e.local(p) else { continue };
                    let from = if start.is_some() { cur } else { p };
                    start = start.or(Some(p));
                    match (e.local(a), e.local(b)) {
                        (Some(a), Some(b)) => e.cubic([from, a, b, p], 0)?,
                        _ => e.line(from, p)?,
                    }
                    cur = p;
                }
                Seg::Close => {
                    if let Some(s) = start {
                        e.line(cur, s)?;
                        cur = s;
                    }
                }
            }
        }
        if let Some(s) = start {
            e.line(cur, s)?;
        }
        ends.push((e.out.len(), std::mem::take(&mut e.beyond)));
        Ok(())
    }

    fn room(&mut self, n: usize) -> Result<()> {
        self.out.try_reserve(n).map_err(|_| Error::Limit("memoria de aristas"))
    }

    /// Un punto con NaN se ignora; los infinitos y los enormes se saturan.
    fn local(&self, p: Point) -> Option<Point> {
        let q = Point { x: p.x - self.ox, y: p.y - self.oy };
        (!q.x.is_nan() && !q.y.is_nan()).then(|| Point { x: q.x.clamp(-FAR, FAR), y: q.y.clamp(-FAR, FAR) })
    }

    fn cubic(&mut self, p: [Point; 4], depth: u32) -> Result<()> {
        let fold = |f: fn(f64, f64) -> f64| {
            let g = |k: fn(&Point) -> f64| f(f(k(&p[0]), k(&p[1])), f(k(&p[2]), k(&p[3])));
            (g(|q| q.x), g(|q| q.y))
        };
        let ((x0, y0), (x1, y1)) = (fold(f64::min), fold(f64::max));
        // Entera a un lado del área: solo cuenta de dónde a dónde va.
        if x1 <= 0.0 || y1 <= 0.0 || x0 >= self.w || y0 >= self.h {
            return self.line(p[0], p[3]);
        }
        // Repartida la flecha (`balanced`), el error es dos tercios de ella; con una sola cuerda, toda.
        let mut n = steps(&p, 1.5 * TOL);
        if n == 1.0 {
            n = steps(&p, TOL).min(2.0);
        }
        if n > 64.0 && depth < 48 {
            let (a, b) = split(&p);
            self.cubic(a, depth + 1)?;
            return self.cubic(b, depth + 1);
        }
        let n = n.min(64.0) as u32;
        self.room(n as usize)?;
        let mut a = p[0];
        for i in 1..n {
            let b = balanced(&p, i, n);
            self.line(a, b)?;
            a = b;
        }
        self.line(a, p[3])
    }

    #[inline]
    fn push(&mut self, e: Edge) -> Result<()> {
        if self.out.len() == self.out.capacity() {
            self.room(self.out.len().max(64))?;
        }
        self.out.push(e);
        Ok(())
    }

    /// Arista entre dos puntos locales, recortada al área. Lo que queda a la izquierda se proyecta sobre `x = 0`
    /// (conserva las vueltas); lo que queda a la derecha, encima o debajo no influye.
    fn line(&mut self, p: Point, q: Point) -> Result<()> {
        let up = p.y > q.y || (p.y == q.y && p.x > q.x);
        let (a, b, d) = if up { (q, p, -1) } else { (p, q, 1) };
        if a == b || b.y <= 0.0 || a.y >= self.h {
            return Ok(());
        }
        if a.x >= self.w && b.x >= self.w {
            self.beyond = true;
            return Ok(());
        }
        if a.y >= 0.0 && b.y <= self.h && a.x.min(b.x) >= 0.0 && a.x.max(b.x) <= self.w {
            return self.push(Edge { x0: a.x, y0: a.y, x1: b.x, y1: b.y, d });
        }
        let (dx, dy) = (b.x - a.x, b.y - a.y);
        let at_y = |y: f64| if dx == 0.0 { a.x } else { a.x + (y - a.y) * (dx / dy) };
        let (mut a2, mut b2) = (a, b);
        if a.y < 0.0 {
            a2 = Point { x: at_y(0.0), y: 0.0 };
        }
        if b.y > self.h {
            b2 = Point { x: at_y(self.h), y: self.h };
        }
        let at_x = |x: f64| (a.y + (x - a.x) * (dy / dx)).clamp(a2.y, b2.y);
        // Hasta tres trozos, de arriba abajo: izquierda, dentro y derecha (o al revés).
        let mut cuts = [a2, a2, b2, b2];
        let (lo, hi) = (a2.x.min(b2.x), a2.x.max(b2.x));
        if lo < 0.0 && hi > 0.0 {
            let c = Point { x: 0.0, y: at_x(0.0) };
            if dx > 0.0 { cuts[1] = c } else { cuts[2] = c }
        }
        if lo < self.w && hi > self.w {
            let c = Point { x: self.w, y: at_x(self.w) };
            if dx > 0.0 { cuts[2] = c } else { cuts[1] = c }
        }
        for s in cuts.windows(2) {
            let (a, b) = (s[0], s[1]);
            if a == b {
                continue;
            }
            if a.x >= self.w && b.x >= self.w {
                self.beyond = true;
                continue;
            }
            let e = Edge { x0: a.x.clamp(0.0, self.w), y0: a.y, x1: b.x.clamp(0.0, self.w), y1: b.y, d };
            if e.y0 < e.y1 || e.x0 < e.x1 {
                self.push(e)?;
            }
        }
        Ok(())
    }
}

/// Pasos uniformes para que la cuerda no se aparte más de `tol` (cota de Wang). Con los controles sobre la cuerda, 1.
pub fn steps(p: &[Point; 4], tol: f64) -> f64 {
    let (cx, cy) = (p[3].x - p[0].x, p[3].y - p[0].y);
    let l2 = cx * cx + cy * cy;
    if [p[1], p[2]].iter().all(|q| {
        let (x, y) = (q.x - p[0].x, q.y - p[0].y);
        let along = x * cx + y * cy;
        let off = x * cy - y * cx;
        along >= 0.0 && along <= l2 && off * off <= (0.05 * tol) * (0.05 * tol) * l2
    }) {
        return 1.0;
    }
    let dd = |a: Point, b: Point, c: Point| (a.x - 2.0 * b.x + c.x).hypot(a.y - 2.0 * b.y + c.y);
    let m = dd(p[0], p[1], p[2]).max(dd(p[1], p[2], p[3]));
    // `max` deja 1 si algo salió NaN.
    (0.75 * m / tol).sqrt().ceil().max(1.0)
}

fn split(p: &[Point; 4]) -> ([Point; 4], [Point; 4]) {
    let mid = |a: Point, b: Point| Point { x: (a.x + b.x) * 0.5, y: (a.y + b.y) * 0.5 };
    let (ab, bc, cd) = (mid(p[0], p[1]), mid(p[1], p[2]), mid(p[2], p[3]));
    let (abc, bcd) = (mid(ab, bc), mid(bc, cd));
    let m = mid(abc, bcd);
    ([p[0], ab, abc, m], [m, bcd, cd, p[3]])
}

pub fn point(p: &[Point; 4], t: f64) -> Point {
    let s = 1.0 - t;
    let (a, b, c, d) = (s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t);
    Point { x: a * p[0].x + b * p[1].x + c * p[2].x + d * p[3].x, y: a * p[0].y + b * p[1].y + c * p[2].y + d * p[3].y }
}

/// Punto `i` de `n` desplazado `-P''·h²/12`: dos tercios de la flecha hacia fuera. Así las cuerdas compensan
/// el área que recortan (error medio nulo) y el máximo sigue por debajo de la tolerancia.
fn balanced(p: &[Point; 4], i: u32, n: u32) -> Point {
    let (t, h) = (i as f64 / n as f64, 1.0 / n as f64);
    let q = point(p, t);
    let k = 0.5 * h * h;
    let dd = |a: f64, b: f64, c: f64, d: f64| (1.0 - t) * (a - 2.0 * b + c) + t * (b - 2.0 * c + d);
    Point { x: q.x - k * dd(p[0].x, p[1].x, p[2].x, p[3].x), y: q.y - k * dd(p[0].y, p[1].y, p[2].y, p[3].y) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gr_base::{FillRule, Matrix};

    #[test]
    fn huge_turned_figures() {
        let area = IRect::new(0, 0, 40, 30);
        let k = 0.5522847498307936;
        for size in [1e3, 1e12, 1e20, 1e59] {
            let mut square = Path::new();
            square.rect(-1.0, -1.0, 2.0, 2.0);
            let mut disc = Path::new();
            let p = |x, y| Point { x, y };
            disc.move_to(p(1.0, 0.0));
            disc.curve_to(p(1.0, k), p(k, 1.0), p(0.0, 1.0));
            disc.curve_to(p(-k, 1.0), p(-1.0, k), p(-1.0, 0.0));
            disc.curve_to(p(-1.0, -k), p(-k, -1.0), p(0.0, -1.0));
            disc.curve_to(p(k, -1.0), p(1.0, -k), p(1.0, 0.0));
            for (shape, name) in [(&square, "cuadrado"), (&disc, "disco")] {
                for turn in [0.1f64, 0.4, 0.9, 2.5] {
                    let (s, c) = turn.sin_cos();
                    // Centrada cerca del área la cubre entera; a tres radios, ni la toca.
                    for (away, inside) in [(0.1, 1.0), (3.0, 0.0)] {
                        let m = Matrix::new(c * size, s * size, -s * size, c * size, away * size, -0.2 * size);
                        let path = shape.transform(&m);
                        let cover = crate::fill(&path, FillRule::NonZero, area).unwrap();
                        let mut row = [0.0; 40];
                        for y in 0..30 {
                            cover.dense_row(y, 0, &mut row);
                            assert!(row.iter().all(|v| *v == inside), "{name} de {size:e}, giro {turn}, fila {y}");
                        }
                        let mut edges = Vec::new();
                        Edges::build(&path, area, &mut edges).unwrap();
                        assert!(edges.len() <= 4096, "{name} de {size:e}: {} aristas", edges.len());
                    }
                }
            }
            // Un borde curvo que sí cruza el área es lo que más se parte: tampoco se dispara.
            let mut edges = Vec::new();
            Edges::build(&disc.transform(&Matrix::new(size, 0.0, 0.0, size, size + 20.0, 15.0)), area, &mut edges)
                .unwrap();
            assert!(edges.len() <= 4096, "borde de {size:e}: {} aristas", edges.len());
        }
    }
}
