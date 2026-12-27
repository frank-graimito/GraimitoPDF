//! Trazos contra la definición: un punto está pintado si, en espacio de usuario, cae en el rectángulo de algún segmento, en
//! una unión o en un remate. 16 × 16 puntos por píxel.
use gr_base::{Coverage, FillRule, IRect, Matrix, Path, Point};
use gr_raster::{Cap, Join, StrokeStyle, fill, spent, stroke, stroke_outline, stroke_parts, stroke_rows, wide_outline};

struct Rng(u64);
impl Rng {
    fn f(&mut self, a: f64, b: f64) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        a + (b - a) * (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn n(&mut self, n: usize) -> usize {
        self.f(0.0, n as f64) as usize
    }
}

fn pt(x: f64, y: f64) -> Point {
    Point { x, y }
}
fn sub(a: Point, b: Point) -> Point {
    pt(a.x - b.x, a.y - b.y)
}
fn dot(a: Point, b: Point) -> f64 {
    a.x * b.x + a.y * b.y
}
fn cross(a: Point, b: Point) -> f64 {
    a.x * b.y - a.y * b.x
}
fn unit(a: Point) -> Point {
    let l = a.x.hypot(a.y);
    pt(a.x / l, a.y / l)
}

/// Quebrada de referencia; `soft[i]`: el vértice `i` es interior de una curva y ahí solo gira la pluma.
#[derive(Clone)]
struct Line {
    p: Vec<Point>,
    soft: Vec<bool>,
    closed: bool,
}

impl Line {
    fn covers(&self, q: Point, s: &StrokeStyle) -> bool {
        let hw = s.width * 0.5;
        let n = self.p.len();
        let disc = |c: Point| (q.x - c.x).hypot(q.y - c.y) <= hw;
        if n == 1 {
            return s.cap == Cap::Round && disc(self.p[0]);
        }
        let segs = if self.closed { n } else { n - 1 };
        let dir = |i: usize| unit(sub(self.p[(i + 1) % n], self.p[i % n]));
        for i in 0..segs {
            let (a, b, t) = (self.p[i], self.p[(i + 1) % n], dir(i));
            let v = sub(q, a);
            let (u, len) = (dot(v, t), sub(b, a).x.hypot(sub(b, a).y));
            let ext = |end: bool| if s.cap == Cap::Square && !self.closed && end { hw } else { 0.0 };
            if u >= -ext(i == 0) && u <= len + ext(i + 1 == segs) && cross(t, v).abs() <= hw {
                return true;
            }
        }
        if !self.closed && s.cap == Cap::Round && (disc(self.p[0]) || disc(self.p[n - 1])) {
            return true;
        }
        let joints = if self.closed { 0..n } else { 1..n - 1 };
        joints.into_iter().any(|i| {
            let (c, ta, tb) = (self.p[i], dir((i + n - 1) % n), dir(i));
            // Cuña exterior: detrás del final de `a` y delante del principio de `b`, hasta el bisel o el inglete.
            let v = sub(q, c);
            let k = cross(ta, tb);
            let side = if k > 0.0 { -1.0 } else { 1.0 };
            let (na, nb) = (pt(-ta.y * side, ta.x * side), pt(-tb.y * side, tb.x * side));
            if dot(v, ta) < 0.0 || dot(v, tb) > 0.0 {
                return false;
            }
            if self.soft[i] || s.join == Join::Round {
                return disc(c);
            }
            let half = ((1.0 + dot(ta, tb)) * 0.5).sqrt(); // cos(giro/2) = sin(ángulo/2)
            if s.join == Join::Miter && 1.0 / half <= s.miter {
                return dot(v, na) <= hw && dot(v, nb) <= hw;
            }
            let m = unit(pt(na.x + nb.x, na.y + nb.y));
            dot(v, m) <= hw * half
        })
    }

    /// Trozos según el patrón de guiones, andando paso a paso.
    fn dashed(&self, s: &StrokeStyle) -> Vec<Line> {
        if s.dash.is_empty() {
            return vec![self.clone()];
        }
        let (mut i, mut left) = (0, s.phase);
        let n = s.dash.len();
        while left >= s.dash[i % n] {
            left -= s.dash[i % n];
            i += 1;
        }
        left = s.dash[i % n] - left;
        let mut pts = self.p.clone();
        let mut soft = self.soft.clone();
        if self.closed {
            pts.push(pts[0]);
            soft.push(soft[0]);
        }
        let mut out: Vec<Line> = Vec::new();
        let begin = |p: Point| Line { p: vec![p], soft: vec![false], closed: false };
        let mut cur = (i % 2 == 0).then(|| begin(pts[0]));
        for w in 0..pts.len() - 1 {
            let (mut a, b) = (pts[w], pts[w + 1]);
            loop {
                let d = sub(b, a);
                let len = d.x.hypot(d.y);
                if left > len {
                    left -= len;
                    if let Some(c) = &mut cur {
                        c.p.push(b);
                        c.soft.push(soft[w + 1]);
                    }
                    break;
                }
                a = pt(a.x + d.x * left / len, a.y + d.y * left / len);
                if let Some(mut c) = cur.take() {
                    c.p.push(a);
                    c.soft.push(false);
                    out.push(c);
                } else {
                    cur = Some(begin(a));
                }
                i += 1;
                left = s.dash[i % n];
            }
        }
        out.extend(cur.filter(|c| c.p.len() > 1));
        if self.closed && out.len() == 1 && out[0].p.len() == pts.len() {
            return vec![self.clone()];
        }
        out
    }
}

fn dense(c: &Coverage) -> Vec<f32> {
    let w = c.area.width();
    let mut v = vec![0.0; w * c.area.height()];
    for (y, row) in (c.area.y0..c.area.y1).zip(v.chunks_exact_mut(w)) {
        c.dense_row(y, c.area.x0, row);
    }
    v
}

const AREA: IRect = IRect::new(0, 0, 32, 32);

/// Error medio y máximo.
fn compare(path: &Path, lines: &[Line], s: &StrokeStyle, m: &Matrix) -> (f64, f64) {
    let c = stroke(path, s, m, AREA).unwrap();
    assert!(c.is_valid());
    let back = m.invert().unwrap();
    let parts: Vec<Line> = lines.iter().flat_map(|l| l.dashed(s)).collect();
    let (mut sum, mut max) = (0.0, 0.0f64);
    for (i, v) in dense(&c).iter().enumerate() {
        let (x, y) = ((i % 32) as f64, (i / 32) as f64);
        let mut n = 0;
        for k in 0..256 {
            let q = back.apply(pt(x + ((k % 16) as f64 + 0.5) / 16.0, y + ((k / 16) as f64 + 0.5) / 16.0));
            n += parts.iter().any(|l| l.covers(q, s)) as u32;
        }
        let d = (*v as f64 - n as f64 / 256.0).abs();
        (sum, max) = (sum + d, max.max(d));
    }
    (sum / 1024.0, max)
}

fn style(r: &mut Rng) -> StrokeStyle {
    StrokeStyle {
        width: r.f(0.3, 6.0),
        cap: [Cap::Butt, Cap::Round, Cap::Square][r.n(3)],
        join: [Join::Miter, Join::Round, Join::Bevel][r.n(3)],
        miter: [1.0, 2.0, 4.0, 10.0][r.n(4)],
        ..Default::default()
    }
}

fn matrix(r: &mut Rng) -> Matrix {
    match r.n(3) {
        0 => Matrix::IDENTITY,
        1 => Matrix::new(2.2, 0.0, 0.0, -0.45, -18.0, 23.0),
        _ => Matrix::new(0.9, r.f(-0.4, 0.4), 1.3, 0.7, -10.0, 4.0),
    }
}

fn polyline(r: &mut Rng) -> (Path, Line) {
    let n = 2 + r.n(5);
    let p: Vec<Point> = (0..n).map(|_| pt(r.f(3.0, 29.0), r.f(3.0, 29.0))).collect();
    let closed = n > 2 && r.n(2) == 0;
    let mut path = Path::new();
    path.move_to(p[0]);
    p[1..].iter().for_each(|&q| path.line_to(q));
    if closed {
        path.close();
    }
    (path, Line { soft: vec![false; n], p, closed })
}

fn check(name: &str, runs: usize, mean: f64, most: f64, f: impl Fn(&mut Rng) -> (f64, f64) + Sync) {
    let parts: Vec<(f64, f64)> = std::thread::scope(|s| {
        let f = &f;
        let t: Vec<_> = (0..8u64)
            .map(|k| {
                s.spawn(move || {
                    let mut r = Rng(0x9E3779B97F4A7C15 ^ (k + 1));
                    (0..runs / 8).map(|_| f(&mut r)).fold((0.0, 0.0f64), |a, b| (a.0 + b.0, a.1.max(b.1)))
                })
            })
            .collect();
        t.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let (sum, max) = parts.iter().fold((0.0, 0.0f64), |a, b| (a.0 + b.0, a.1.max(b.1)));
    println!("{name:12} error medio {:.6} máximo {max:.4}", sum / runs as f64);
    assert!(sum / (runs as f64) < mean && max < most, "{name}");
}

#[test]
fn polylines() {
    check("quebradas", 800, 0.001, 0.08, |r| {
        let (p, l) = polyline(r);
        compare(&p, &[l], &style(r), &matrix(r))
    });
}

#[test]
fn dashes() {
    check("guiones", 800, 0.001, 0.15, |r| {
        let (p, l) = polyline(r);
        let mut s = style(r);
        s.dash = (0..2 * (1 + r.n(2))).map(|_| r.f(0.5, 9.0)).collect();
        s.phase = r.f(0.0, 12.0);
        compare(&p, &[l], &s, &matrix(r))
    });
}

#[test]
fn curves() {
    check("curvas", 96, 0.001, 0.15, |r| {
        let (mut path, mut l) = (Path::new(), Line { p: vec![], soft: vec![], closed: false });
        let mut q = || pt(r.f(4.0, 28.0), r.f(4.0, 28.0));
        let mut a = q();
        path.move_to(a);
        (l.p, l.soft) = (vec![a], vec![false]);
        for _ in 0..2 {
            let (b, c, d) = (q(), q(), q());
            path.curve_to(b, c, d);
            for i in 1..=80 {
                let (t, s) = (i as f64 / 80.0, 1.0 - i as f64 / 80.0);
                let f = |a: f64, b: f64, c: f64, d: f64| {
                    s * s * s * a + 3.0 * s * s * t * b + 3.0 * s * t * t * c + t * t * t * d
                };
                l.p.push(pt(f(a.x, b.x, c.x, d.x), f(a.y, b.y, c.y, d.y)));
                l.soft.push(i < 80);
            }
            a = d;
        }
        let mut s = style(r);
        if r.n(2) == 0 {
            s.dash = [r.f(1.0, 6.0), r.f(1.0, 6.0)].into();
        }
        compare(&path, &[l], &s, &matrix(r))
    });
}

fn total(c: &Coverage) -> f64 {
    dense(c).iter().map(|v| *v as f64).sum()
}

fn line(a: Point, b: Point) -> Path {
    let mut p = Path::new();
    p.move_to(a);
    p.line_to(b);
    p
}

#[test]
fn degenerate_and_thin() {
    let id = Matrix::IDENTITY;
    let area = |p: &Path, s: &StrokeStyle, m: &Matrix| total(&stroke(p, s, m, AREA).unwrap());
    let disc = std::f64::consts::PI * 9.0;
    // Longitud cero en sus tres formas: disco o nada.
    let mut lone = Path::new();
    lone.move_to(pt(16.0, 16.0));
    let round = |cap| StrokeStyle { width: 6.0, cap, ..Default::default() };
    assert_eq!(area(&lone, &round(Cap::Round), &id), 0.0);
    let mut shut = lone.clone();
    shut.close();
    for p in [&shut, &line(pt(16.0, 16.0), pt(16.0, 16.0))] {
        assert!((area(p, &round(Cap::Round), &id) - disc).abs() < 0.02);
        assert!((area(p, &round(Cap::Round), &Matrix::new(0.5, 0.0, 0.0, 1.5, 8.0, -8.0)) - 0.75 * disc).abs() < 0.02);
        assert_eq!(area(p, &round(Cap::Butt), &id) + area(p, &round(Cap::Square), &id), 0.0);
    }
    // Puntos: guiones de longitud cero.
    let row = line(pt(4.0, 16.0), pt(28.0, 16.0));
    let dots = |cap| StrokeStyle { width: 2.0, cap, dash: [0.0, 5.0].into(), ..Default::default() };
    assert!((area(&row, &dots(Cap::Round), &id) - 5.0 * std::f64::consts::PI).abs() < 0.02);
    assert!((area(&row, &dots(Cap::Square), &id) - 20.0).abs() < 1e-3);
    assert_eq!(area(&row, &dots(Cap::Butt), &id), 0.0);
    // Grosor 0: 1 px sea cual sea la escala, también con guiones. Y una línea fina vale su área.
    let hair = StrokeStyle { width: 0.0, ..Default::default() };
    assert!((area(&row, &hair, &id) - 24.0).abs() < 1e-3);
    let far = line(pt(4000.0, 16.0), pt(28000.0, 16.0));
    let small = Matrix::new(0.001, 0.0, 0.0, 1.0, 0.0, 0.0);
    assert!((area(&far, &hair, &small) - 24.0).abs() < 1e-3);
    assert!((area(&far, &StrokeStyle { dash: [2000.0, 4000.0].into(), ..hair }, &small) - 8.0).abs() < 1e-3);
    assert!((area(&row, &StrokeStyle { width: 0.01, ..Default::default() }, &id) - 0.24).abs() < 1e-4);
    // Pasar dos veces pinta una.
    let mut twice = row.clone();
    twice.line_to(pt(4.0, 16.0));
    assert!((area(&twice, &StrokeStyle::default(), &id) - 24.0).abs() < 1e-3);
}

fn circle(r: f64) -> Path {
    let (k, c) = (0.5522847498 * r, 16.0);
    let q = |x: f64, y: f64| pt(c + x, c + y);
    let mut p = Path::new();
    p.move_to(q(r, 0.0));
    p.curve_to(q(r, k), q(k, r), q(0.0, r));
    p.curve_to(q(-k, r), q(-r, k), q(-r, 0.0));
    p.curve_to(q(-r, -k), q(-k, -r), q(0.0, -r));
    p.curve_to(q(k, -r), q(r, -k), q(r, 0.0));
    p.close();
    p
}

/// Más ancho que el radio de la curva: la pluma retrocede por dentro en todos los tramos y el trazo es un disco.
#[test]
fn tighter_than_the_pen() {
    for (r, width) in [(2.0, 10.0), (0.3, 1.6), (4.0, 8.2)] {
        for join in [Join::Miter, Join::Round] {
            let s = StrokeStyle { width, join, ..Default::default() };
            let got = total(&stroke(&circle(r), &s, &Matrix::IDENTITY, AREA).unwrap());
            let out = r + 0.5 * width;
            let want = std::f64::consts::PI * out * out;
            // Las cuerdas del borde de fuera se quedan hasta 0,02 px dentro del círculo.
            assert!(got < want && got > want * (1.0 - 0.03 / out), "{r} {width} {join:?}: {got} {want}");
        }
    }
}

#[test]
fn closed_circle() {
    let r = 11.0;
    let p = circle(r);
    let around = std::f64::consts::TAU * r;
    for join in [Join::Miter, Join::Round, Join::Bevel] {
        for width in [0.05, 1.0, 7.0] {
            let s = StrokeStyle { width, join, ..Default::default() };
            let got = total(&stroke(&p, &s, &Matrix::IDENTITY, AREA).unwrap());
            let want = around * width;
            assert!((got - want).abs() < 0.002 * want, "{join:?} {width}: {got} {want}");
            let s = StrokeStyle { dash: [around / 8.0].into(), ..s };
            let got = total(&stroke(&p, &s, &Matrix::IDENTITY, AREA).unwrap());
            assert!((got - want / 2.0).abs() < 0.002 * want, "guiones {join:?} {width}: {got}");
            let s = StrokeStyle { dash: [1e-7, 3e-7].into(), ..s };
            let got = total(&stroke(&p, &s, &Matrix::IDENTITY, AREA).unwrap());
            assert!((got - want / 4.0).abs() < 0.002 * want, "finos {join:?} {width}: {got}");
        }
    }
}

#[test]
fn dashes_below_the_pixel() {
    let id = Matrix::IDENTITY;
    let row = line(pt(4.0, 16.0), pt(28.0, 16.0));
    let s = |dash: &[f64], cap| StrokeStyle { width: 2.0, cap, dash: dash.into(), ..Default::default() };
    // 10^13 guiones a lo largo de 24 px: la proporción, sin contarlos.
    for (dash, want) in [(vec![1e-12, 3e-12], 0.25), (vec![1e-6, 2e-6, 3e-6, 4e-6], 0.4), (vec![1e-9], 0.5)] {
        let c = stroke(&row, &s(&dash, Cap::Butt), &id, AREA).unwrap();
        assert!((total(&c) - 48.0 * want).abs() < 0.01, "{dash:?} {}", total(&c));
        assert!(dense(&c).iter().all(|v| *v == 0.0 || (*v as f64 - want).abs() < 1e-5));
    }
    // Donde el trazo se cruza a sí mismo, la segunda pasada tapa su parte de lo que dejó la primera.
    let mut both = row.clone();
    both.move_to(pt(16.0, 4.0));
    both.line_to(pt(16.0, 28.0));
    let c = dense(&stroke(&both, &s(&[1e-6, 3e-6], Cap::Butt), &id, AREA).unwrap());
    assert!((c[15 * 32 + 15] - 0.4375).abs() < 1e-5 && (c[15 * 32 + 9] - 0.25).abs() < 1e-5, "{}", c[15 * 32 + 15]);
    // El remate tapa el hueco: línea maciza.
    for cap in [Cap::Square, Cap::Round] {
        let c = stroke(&row, &s(&[0.0007, 0.0007], cap), &id, AREA).unwrap();
        assert!(dense(&c)[15 * 32 + 5..15 * 32 + 27].iter().all(|v| *v == 1.0));
    }
    // A los dos lados del umbral (1/16 px) sale lo mismo.
    let sum = |p: f64| total(&stroke(&row, &s(&[0.3 * p, 0.7 * p], Cap::Butt), &id, AREA).unwrap());
    assert!((sum(0.0626) - sum(0.0624)).abs() < 0.05, "{} {}", sum(0.0626), sum(0.0624));
    // Una línea más corta que el periodo respeta la fase: entera dentro de un guion o de un hueco.
    let bit = line(pt(10.0, 16.0), pt(10.02, 16.0));
    let at = |phase| total(&stroke(&bit, &StrokeStyle { phase, ..s(&[0.025, 0.025], Cap::Butt) }, &id, AREA).unwrap());
    assert!((at(0.0) - 0.04).abs() < 1e-5 && at(0.026) == 0.0);
    // Un periodo subpíxel repetido millones de veces se integra incluso por encima de FINE.
    let long = line(pt(0., 16.), pt(600_000., 16.));
    let (_, faint, alpha) = gr_raster::stroke_parts(&long, &s(&[0.1, 0.1], Cap::Butt), &id, AREA).unwrap();
    assert!(!faint.is_empty() && alpha == 0.5);
    // Kilómetros de línea fuera de la página, con la fase en su sitio.
    let long = line(pt(-6e6, 16.0), pt(6e6, 16.0));
    let c = dense(&stroke(&long, &s(&[4.0, 4.0], Cap::Butt), &id, AREA).unwrap());
    assert!((0..32).all(|x| c[15 * 32 + x] == if x % 8 < 4 { 1.0 } else { 0.0 }));
}

fn hostile(seed: u64) {
    let odd = [0.0, 1.0, 20.0, 1e-300, 1e9, -1e12, 1e18, -1e300, f64::MAX, f64::INFINITY, f64::NAN, 5e-324];
    let mut r = Rng(seed);
    for _ in 0..200 {
        let mut p = Path::new();
        for _ in 0..1 + r.n(6) {
            let mut q = || pt(odd[r.n(12)], odd[r.n(12)]);
            let (a, b, c) = (q(), q(), q());
            match r.n(5) {
                0 => p.move_to(a),
                1 | 2 => p.line_to(a),
                3 => p.curve_to(a, b, c),
                _ => p.close(),
            }
        }
        let mut s = style(&mut r);
        (s.width, s.miter, s.phase) = (odd[r.n(12)], odd[r.n(12)], odd[r.n(12)]);
        s.dash = (0..r.n(4)).map(|_| odd[r.n(12)]).collect();
        let m = [Matrix::IDENTITY, Matrix::new(odd[r.n(12)], odd[r.n(12)], 0.0, odd[r.n(12)], 0.0, 0.0)][r.n(2)];
        // Vale un error limpio; no vale ni pánico ni colgarse.
        if let Ok(c) = stroke(&p, &s, &m, AREA) {
            assert!(c.is_valid());
        }
    }
}

#[test]
fn hostile_input() {
    std::thread::scope(|s| (77..85).for_each(|k| drop(s.spawn(move || hostile(k)))));
    let s = StrokeStyle { dash: [1e-9].into(), ..Default::default() };
    assert!(stroke_outline(&line(pt(0.0, 9.0), pt(30.0, 9.0)), &s, &Matrix::IDENTITY, AREA).is_err());
}

/// Cada banda saca otra vez los guiones y ordena sus aristas: se cobra, aunque casi no pinten.
#[test]
fn dashes_are_paid() {
    let s = StrokeStyle { width: 0.5, dash: [0.5, 0.5].into(), ..Default::default() };
    spent();
    stroke(&line(pt(0.0, 9.0), pt(30.0, 9.0)), &s, &Matrix::IDENTITY, AREA).unwrap();
    let few = spent();
    let mut p = Path::new();
    p.move_to(pt(0.0, 9.0));
    (0..100).for_each(|i| p.line_to(pt(30.0 * (i % 2) as f64, 9.0)));
    stroke(&p, &s, &Matrix::IDENTITY, AREA).unwrap();
    assert!(few > 30 * 200 && spent() > 100 * 30 * 200);
}

/// De una curva de mil millones de píxeles solo se afina lo que pasa cerca del área, y se ve lo mismo.
#[test]
fn giant_curves_are_coarse_far_away() {
    let mut p = Path::new();
    p.move_to(pt(0.0, 0.0));
    p.curve_to(pt(1e9, 1e9), pt(-1e9, 1e9), pt(20.0, 9.0));
    let s = StrokeStyle { width: 3.0, ..Default::default() };
    let all = IRect::new(-1_000_000_000, -1_000_000_000, 1_000_000_000, 1_000_000_000);
    let [near, whole] = [AREA, all].map(|area| stroke_outline(&p, &s, &Matrix::IDENTITY, area).unwrap());
    assert!(50 * near.len() < whole.len(), "{} {}", near.len(), whole.len());
    let [a, b] = [near, whole].map(|p| dense(&fill(&p, FillRule::NonZero, AREA).unwrap()));
    let worst = a.iter().zip(&b).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    assert!(a.iter().any(|v| *v > 0.0) && worst < 1e-5, "{worst}");
}

/// Con una pluma enorme cada curva gira a cuerdas de un mínimo fijo, y lo que ocupa se sabe antes de hacerlo.
#[test]
fn huge_pens_are_bounded() {
    let mut p = Path::new();
    p.move_to(pt(0.0, 0.0));
    (0..8).for_each(|i| p.curve_to(pt(9.0 * i as f64, 9.0), pt(30.0, -9.0 * i as f64), pt(i as f64, i as f64)));
    for (join, cap) in [(Join::Miter, Cap::Butt), (Join::Round, Cap::Round)] {
        for width in [2e2, 3e3, 1e5, 1e7, 1e9] {
            let s = StrokeStyle { width, join, cap, ..Default::default() };
            let o = stroke_outline(&p, &s, &Matrix::IDENTITY, AREA).unwrap();
            let (got, most) = (17 * o.len() as u64, wide_outline(&p, &s, &Matrix::IDENTITY));
            assert!(got < most && most <= 8 * 1_000_000 + 9 * 200_000, "{width}: {got} {most}");
        }
    }
    assert_eq!(wide_outline(&p, &StrokeStyle { width: 1e2, ..Default::default() }, &Matrix::IDENTITY), 0);
}

/// Con remate redondo un guion son decenas de operadores: el tope los cuenta, que son lo que ocupa.
#[test]
fn round_dashes_have_a_ceiling() {
    let mut p = Path::new();
    p.move_to(pt(0.0, 1.0));
    (0..20_000).for_each(|i| p.line_to(pt(31.0 * ((i + 1) % 2) as f64, 1.0 + 30.0 * i as f64 / 2e4)));
    let s = |cap| StrokeStyle { width: 6.0, cap, dash: [0.5, 0.5].into(), ..Default::default() };
    assert!(stroke(&p, &s(Cap::Butt), &Matrix::IDENTITY, AREA).is_ok());
    assert!(stroke(&p, &s(Cap::Round), &Matrix::IDENTITY, AREA).is_err());
}

/// Las zonas lejanas de una curva con guiones van en un tramo, y los de cerca siguen cayendo donde caían.
#[test]
fn far_zones_keep_the_phase() {
    let mut p = Path::new();
    p.move_to(pt(3.0, 0.0));
    p.curve_to(pt(9e4, 9e4), pt(-9e4, 9e4), pt(20.0, 9.0));
    p.curve_to(pt(-9e4, 7e4), pt(9e4, 9e4), pt(12.0, 30.0));
    let all = IRect::new(-100_000, -100_000, 100_000, 100_000);
    for width in [0.0, 3.0] {
        let s = StrokeStyle { width, dash: [2.0, 1.5].into(), ..Default::default() };
        let near = dense(&stroke(&p, &s, &Matrix::IDENTITY, AREA).unwrap());
        let (whole, _, _) = stroke_parts(&p, &s, &Matrix::IDENTITY, all).unwrap();
        let whole = dense(&fill(&whole, FillRule::NonZero, AREA).unwrap());
        let worst = near.iter().zip(&whole).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(near.iter().filter(|v| **v > 0.0).count() > 30 && worst < 1e-3, "{width}: {worst}");
    }
    // Los tramos que no llegan a guardarse también se cobran.
    let mut p = Path::new();
    p.move_to(pt(0.0, 0.0));
    (0..20).for_each(|_| p.curve_to(pt(1e9, 1e9), pt(-1e9, 1e9), pt(20.0, 9.0)));
    let s = StrokeStyle { dash: [1e8, 1e8].into(), ..Default::default() };
    gr_raster::spent();
    stroke(&p, &s, &Matrix::IDENTITY, AREA).unwrap();
    let used = gr_raster::spent();
    assert!(used > 20 * 7000 * 15, "{used}");
}

/// El contorno hecho solo para unas filas las rellena igual que el entero, hasta el último bit.
#[test]
fn rows_fill_like_the_whole() {
    let mut r = Rng(5);
    for (join, loose) in [(Join::Miter, true), (Join::Round, true), (Join::Miter, false), (Join::Round, false)] {
        let mut p = Path::new();
        for i in 0..300 {
            // Sueltos, o todos seguidos en un subtrazado que sube y baja.
            let y = if loose { r.n(9000) as f64 / 100.0 } else { 90.0 * (i as f64 / 9.0).sin().abs() };
            let (x, y) = (r.n(3200) as f64 / 100.0, y - 30.0);
            if loose || i == 0 {
                p.move_to(pt(x, y));
            }
            p.line_to(pt(x + 2.3, y + 0.7));
            p.curve_to(pt(x + 1.0, y + 2.0), pt(x - 3.0, y + 1.0), pt(x, y + 0.4));
        }
        let s = StrokeStyle { width: 0.7, join, ..Default::default() };
        let whole = stroke_outline(&p, &s, &Matrix::IDENTITY, AREA).unwrap();
        for y in [0, 13, 27] {
            let part = IRect::new(0, y, 32, y + 5);
            let (rows, turn) = stroke_rows(&p, &s, &Matrix::IDENTITY, AREA, y..y + 5).unwrap();
            assert!(rows.len() < whole.len() / 4 && turn.is_none());
            assert!(fill(&rows, FillRule::NonZero, part).unwrap() == fill(&whole, FillRule::NonZero, part).unwrap());
            // Con guiones, los largos se recortan igual.
            for on in [4.0, 900.0] {
                let s = StrokeStyle { dash: [on, 3.0].into(), ..s.clone() };
                let whole = fill(&stroke_outline(&p, &s, &Matrix::IDENTITY, part).unwrap(), FillRule::NonZero, part);
                assert!(stroke(&p, &s, &Matrix::IDENTITY, part).unwrap() == whole.unwrap());
            }
        }
    }
}

/// Miles de aristas que se cortan todas con todas en un píxel: se deja al pasar del tope, no después de contarlas.
#[test]
fn tangles_give_up_in_time() {
    let mut p = Path::new();
    for i in 0..1500 {
        let (a, b) = (i as f64 / 1500.0, (i * 7 % 1500) as f64 / 1500.0);
        p.move_to(pt(3.0 + a, 0.0));
        p.line_to(pt(3.0 + b, 32.0));
        p.line_to(pt(3.0 + b + 1e-4, 32.0));
    }
    spent();
    fill(&p, FillRule::NonZero, AREA).unwrap();
    let paid = spent();
    assert!(paid < 200_000_000, "{paid}");
}

fn integrated(p: &Path, period: f64) -> Vec<f32> {
    let style = StrokeStyle { width: 4., dash: [period * 0.25, period * 0.75].into(), ..Default::default() };
    dense(&stroke(p, &style, &Matrix::IDENTITY, AREA).unwrap())
}

#[test]
fn integrated_duplicate() {
    let mut rect = line(pt(4., 4.), pt(28., 4.));
    rect.line_to(pt(28., 28.));
    rect.line_to(pt(4., 28.));
    rect.close();
    for p in [rect, line(pt(4., 16.), pt(28., 16.))] {
        let mut twice = p.clone();
        twice.append(&p);
        for period in [0.01, 1e-6] {
            assert!(integrated(&p, period) == integrated(&twice, period));
        }
    }
}

#[test]
fn integrated_aligned_parallel_lines() {
    let mut p = line(pt(4., 15.), pt(28., 15.));
    p.append(&line(pt(4., 17.), pt(28., 17.)));
    for period in [0.01, 1e-6] {
        assert_eq!(integrated(&p, period)[15 * 32 + 15], 0.25);
    }
}

#[test]
fn integrated_short_joint() {
    let mut p = line(pt(13., 16.), pt(16., 16.));
    p.line_to(pt(16., 19.));
    // Por dentro se pisan los guiones de los dos tramos, y por fuera la unión lleva los de uno.
    let c = integrated(&p, 1e-6);
    assert_eq!([16, 14].map(|y| c[y * 32 + 15 + (16 - y) / 2]), [1. - 0.75_f32.powi(2), 0.25]);
}

/// Una línea que se cruza a sí misma vale lo que dos.
#[test]
fn integrated_loop() {
    let mut p = line(pt(4., 16.), pt(28., 16.));
    [pt(28., 28.), pt(16., 28.), pt(16., 4.)].into_iter().for_each(|q| p.line_to(q));
    assert_eq!(integrated(&p, 1e-6)[15 * 32 + 15], 1. - 0.75_f32.powi(2));
}

#[test]
fn integrated_three_directions() {
    let mut p = line(pt(4., 16.), pt(28., 16.));
    p.append(&line(pt(16., 4.), pt(16., 28.)));
    p.append(&line(pt(4., 4.), pt(28., 28.)));
    assert_eq!(integrated(&p, 1e-6)[15 * 32 + 15], 1. - 0.75_f32.powi(3));
}

/// Los tramos de una curva a guiones se cuentan enteros, vea lo que vea el área.
#[test]
fn pieces_count_what_dashes_repeat() {
    let mut path = Path::new();
    path.move_to(Point { x: 0.0, y: 0.0 });
    path.line_to(Point { x: 1e9, y: 0.0 });
    assert_eq!(gr_raster::pieces(&path, &Matrix::IDENTITY), 2);
    let far = |x, y| Point { x, y };
    path.curve_to(far(1e9, 1e9), far(-1e9, 1e9), far(5.0, 5.0));
    assert_eq!(gr_raster::pieces(&path, &Matrix::IDENTITY), 2 + 16384);
}
