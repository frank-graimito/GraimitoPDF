#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// Matriz PDF `[a b c d e f]` con vectores fila: `x' = a·x + c·y + e`, `y' = b·x + d·y + f`.
/// Siempre en f64, sin FMA ni reasociar: el orden de las operaciones forma parte del resultado.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matrix {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl Default for Matrix {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Matrix {
    pub const IDENTITY: Matrix = Matrix { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.0, f: 0.0 };

    pub const fn new(a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> Self {
        Matrix { a, b, c, d, e, f }
    }

    /// `self × next`: aplica primero `self` y después `next`. El operador `cm` es `m.then(&ctm)`.
    pub fn then(&self, next: &Matrix) -> Matrix {
        let (m, n) = (self, next);
        Matrix {
            a: m.a * n.a + m.b * n.c,
            b: m.a * n.b + m.b * n.d,
            c: m.c * n.a + m.d * n.c,
            d: m.c * n.b + m.d * n.d,
            e: m.e * n.a + m.f * n.c + n.e,
            f: m.e * n.b + m.f * n.d + n.f,
        }
    }

    pub fn apply(&self, p: Point) -> Point {
        Point { x: self.a * p.x + self.c * p.y + self.e, y: self.b * p.x + self.d * p.y + self.f }
    }

    /// Solo la parte lineal (vectores, no puntos).
    pub fn apply_vec(&self, p: Point) -> Point {
        Point { x: self.a * p.x + self.c * p.y, y: self.b * p.x + self.d * p.y }
    }

    pub fn det(&self) -> f64 {
        self.a * self.d - self.b * self.c
    }

    /// `None` si es singular o no finita.
    pub fn invert(&self) -> Option<Matrix> {
        let k = self.det();
        if k == 0.0 || !k.is_finite() {
            return None;
        }
        let m = Matrix {
            a: self.d / k,
            b: -self.b / k,
            c: -self.c / k,
            d: self.a / k,
            e: (self.c * self.f - self.d * self.e) / k,
            f: (self.b * self.e - self.a * self.f) / k,
        };
        [m.a, m.b, m.c, m.d, m.e, m.f].iter().all(|v| v.is_finite()).then_some(m)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

impl Rect {
    /// Vacía: el neutro de `add`.
    pub const EMPTY: Rect = Rect { x0: f64::INFINITY, y0: f64::INFINITY, x1: f64::NEG_INFINITY, y1: f64::NEG_INFINITY };

    pub fn add(&mut self, p: Point) {
        self.x0 = self.x0.min(p.x);
        self.y0 = self.y0.min(p.y);
        self.x1 = self.x1.max(p.x);
        self.y1 = self.y1.max(p.y);
    }

    pub fn is_empty(&self) -> bool {
        !(self.x0 < self.x1 && self.y0 < self.y1)
    }

    /// Caja envolvente de la imagen de `self`.
    pub fn transform(&self, m: &Matrix) -> Rect {
        let mut r = Rect::EMPTY;
        for (x, y) in [(self.x0, self.y0), (self.x1, self.y0), (self.x0, self.y1), (self.x1, self.y1)] {
            r.add(m.apply(Point { x, y }));
        }
        r
    }

    /// Píxeles que toca, recortados a `clip`. Aguanta infinitos y NaN (caja vacía).
    pub fn pixels(&self, clip: IRect) -> IRect {
        if !(self.x0 <= self.x1 && self.y0 <= self.y1) {
            return IRect { x0: clip.x0, y0: clip.y0, x1: clip.x0, y1: clip.y0 };
        }
        // `as i32` satura, así que los valores enormes no dan la vuelta.
        IRect {
            x0: self.x0.floor() as i32,
            y0: self.y0.floor() as i32,
            x1: self.x1.ceil() as i32,
            y1: self.y1.ceil() as i32,
        }
        .intersect(clip)
    }
}

/// Rectángulo de píxeles, semiabierto: `x0..x1 × y0..y1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IRect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl IRect {
    pub const fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        IRect { x0, y0, x1, y1 }
    }

    pub fn is_empty(&self) -> bool {
        self.x0 >= self.x1 || self.y0 >= self.y1
    }

    pub fn width(&self) -> usize {
        (self.x1 as i64 - self.x0 as i64).max(0) as usize
    }

    pub fn height(&self) -> usize {
        (self.y1 as i64 - self.y0 as i64).max(0) as usize
    }

    /// Nunca devuelve una caja invertida.
    pub fn intersect(&self, o: IRect) -> IRect {
        let (x0, y0) = (self.x0.max(o.x0), self.y0.max(o.y0));
        IRect { x0, y0, x1: self.x1.min(o.x1).max(x0), y1: self.y1.min(o.y1).max(y0) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FillRule {
    #[default]
    NonZero,
    EvenOdd,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Seg {
    Move(Point),
    Line(Point),
    Curve(Point, Point, Point),
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
enum Verb {
    Move,
    Line,
    Curve,
    Close,
}

/// Trazado compacto: 16 bytes por punto y 1 por operador (los hay de millones de aristas).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Path {
    verbs: Vec<Verb>,
    pts: Vec<Point>,
}

impl Path {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn move_to(&mut self, p: Point) {
        self.verbs.push(Verb::Move);
        self.pts.push(p);
    }

    pub fn line_to(&mut self, p: Point) {
        self.verbs.push(Verb::Line);
        self.pts.push(p);
    }

    pub fn curve_to(&mut self, a: Point, b: Point, p: Point) {
        self.verbs.push(Verb::Curve);
        self.pts.extend_from_slice(&[a, b, p]);
    }

    pub fn close(&mut self) {
        self.verbs.push(Verb::Close);
    }

    pub fn rect(&mut self, x: f64, y: f64, w: f64, h: f64) {
        self.move_to(Point { x, y });
        self.line_to(Point { x: x + w, y });
        self.line_to(Point { x: x + w, y: y + h });
        self.line_to(Point { x, y: y + h });
        self.close();
    }

    pub fn is_empty(&self) -> bool {
        self.verbs.is_empty()
    }

    /// Número de operadores.
    pub fn len(&self) -> usize {
        self.verbs.len()
    }

    pub fn clear(&mut self) {
        self.verbs.clear();
        self.pts.clear();
    }

    pub fn append(&mut self, o: &Path) {
        self.verbs.extend_from_slice(&o.verbs);
        self.pts.extend_from_slice(&o.pts);
    }

    pub fn segs(&self) -> impl Iterator<Item = Seg> + '_ {
        self.segs_from(0)
    }

    /// Los operadores desde el número `verb`, sin recorrer los puntos de los anteriores.
    pub fn segs_from(&self, verb: usize) -> impl Iterator<Item = Seg> + '_ {
        let (before, verbs) = self.verbs.split_at(verb.min(self.verbs.len()));
        // Sin tablas ni sumas anchas, para que se vectorice: puede haber millones delante. 64 operadores son 192 puntos.
        let points = |v: &Verb| (*v != Verb::Close) as u8 + 2 * (*v == Verb::Curve) as u8;
        let mut i = before.chunks(64).map(|c| c.iter().map(points).sum::<u8>() as usize).sum();
        verbs.iter().map(move |v| {
            let p = &self.pts[i..];
            match v {
                Verb::Move => {
                    i += 1;
                    Seg::Move(p[0])
                }
                Verb::Line => {
                    i += 1;
                    Seg::Line(p[0])
                }
                Verb::Curve => {
                    i += 3;
                    Seg::Curve(p[0], p[1], p[2])
                }
                Verb::Close => Seg::Close,
            }
        })
    }

    pub fn transform(&self, m: &Matrix) -> Path {
        Path { verbs: self.verbs.clone(), pts: self.pts.iter().map(|&p| m.apply(p)).collect() }
    }

    /// Caja de los puntos de control (contiene la curva).
    pub fn bounds(&self) -> Rect {
        let mut r = Rect::EMPTY;
        self.pts.iter().for_each(|&p| r.add(p));
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cm_order_and_inverse() {
        let p = Point { x: 3.0, y: 5.0 };
        let (t, s) = (Matrix::new(1.0, 0.0, 0.0, 1.0, 10.0, 20.0), Matrix::new(2.0, 0.0, 0.0, 4.0, 0.0, 0.0));
        assert_eq!(t.then(&s).apply(p), s.apply(t.apply(p)));
        assert_eq!(t.then(&s).apply(p), Point { x: 26.0, y: 100.0 });
        assert_eq!(s.then(&t).apply(p), Point { x: 16.0, y: 40.0 });
        let m = Matrix::new(2.0, 1.0, -3.0, 4.0, 7.0, 9.0);
        let q = m.invert().unwrap().apply(m.apply(p));
        assert!((q.x - p.x).abs() < 1e-12 && (q.y - p.y).abs() < 1e-12);
        assert!(Matrix::new(1.0, 2.0, 2.0, 4.0, 0.0, 0.0).invert().is_none());
    }

    #[test]
    fn hostile_boxes_do_not_wrap() {
        let clip = IRect::new(0, 0, 100, 50);
        let huge = Rect { x0: -1e300, y0: -1e300, x1: 1e300, y1: 1e300 };
        assert_eq!(huge.pixels(clip), clip);
        assert!(Rect { x0: f64::NAN, y0: 0.0, x1: 1.0, y1: 1.0 }.pixels(clip).is_empty());
        assert!(Rect { x0: 200.0, y0: 0.0, x1: 300.0, y1: 1.0 }.pixels(clip).is_empty());
        assert_eq!(IRect::new(i32::MIN, 0, i32::MAX, 1).width(), u32::MAX as usize);
    }

    #[test]
    fn path_round_trip() {
        let mut p = Path::new();
        p.rect(1.0, 2.0, 3.0, 4.0);
        p.curve_to(Point::default(), Point::default(), Point { x: 9.0, y: 9.0 });
        assert_eq!(p.segs().count(), 6);
        p.rect(5.0, 6.0, 7.0, 8.0);
        for i in 0..=p.len() + 1 {
            assert!(p.segs_from(i).eq(p.segs().skip(i)));
        }
        let mut long = Path::new();
        (0..150).for_each(|_| long.append(&p));
        for i in [63, 64, 65, 500, long.len()] {
            assert!(long.segs_from(i).eq(long.segs().skip(i)));
        }
        p = Path { verbs: p.verbs[..6].to_vec(), pts: p.pts[..7].to_vec() };
        assert_eq!(p.segs().last(), Some(Seg::Curve(Point::default(), Point::default(), Point { x: 9.0, y: 9.0 })));
        assert_eq!(p.bounds(), Rect { x0: 0.0, y0: 0.0, x1: 9.0, y1: 9.0 });
    }
}
