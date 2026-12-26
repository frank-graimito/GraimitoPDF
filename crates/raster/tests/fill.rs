//! Relleno contra fuerza bruta: número de vueltas en 32 × 32 puntos por píxel.
use gr_base::{Coverage, FillRule, IRect, Path, Point, Seg};
use gr_raster::fill;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn f(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn n(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn p(&mut self, a: f64, b: f64) -> Point {
        Point { x: self.f(a, b), y: self.f(a, b) }
    }
}

const S: usize = 32;

/// Aristas del path con las curvas en 256 tramos, sin compartir nada con el código probado.
fn lines(path: &Path) -> Vec<(Point, Point)> {
    let (mut out, mut start, mut cur) = (Vec::new(), Point::default(), Point::default());
    for s in path.segs() {
        match s {
            Seg::Move(p) => {
                out.push((cur, start));
                (start, cur) = (p, p);
            }
            Seg::Line(p) => {
                out.push((cur, p));
                cur = p;
            }
            Seg::Curve(a, b, c) => {
                let o = cur;
                for i in 1..=256 {
                    let (t, s) = (i as f64 / 256.0, 1.0 - i as f64 / 256.0);
                    let f = |o: f64, a: f64, b: f64, c: f64| {
                        s * s * s * o + 3.0 * s * s * t * a + 3.0 * s * t * t * b + t * t * t * c
                    };
                    let p = Point { x: f(o.x, a.x, b.x, c.x), y: f(o.y, a.y, b.y, c.y) };
                    out.push((cur, p));
                    cur = p;
                }
            }
            Seg::Close => {
                out.push((cur, start));
                cur = start;
            }
        }
    }
    out.push((cur, start));
    out
}

/// Media de S × S puntos por píxel.
fn brute(path: &Path, rule: FillRule, area: IRect) -> Vec<f64> {
    let (w, h) = (area.width(), area.height());
    let e = lines(path);
    let mut out = vec![0.0; w * h];
    let mut turns = vec![0i32; w * S + 1];
    for r in 0..h * S {
        let y = area.y0 as f64 + (r as f64 + 0.5) / S as f64;
        turns.fill(0);
        for (a, b) in &e {
            if (a.y <= y) == (b.y <= y) {
                continue;
            }
            let x = a.x + (y - a.y) * ((b.x - a.x) / (b.y - a.y));
            let i = ((x - area.x0 as f64) * S as f64 - 0.5).ceil().clamp(0.0, (w * S) as f64) as usize;
            turns[i] += if b.y > a.y { 1 } else { -1 };
        }
        let mut t = 0;
        for i in 0..w * S {
            t += turns[i];
            let inside = if rule == FillRule::NonZero { t != 0 } else { t & 1 != 0 };
            out[r / S * w + i / S] += inside as u32 as f64 / (S * S) as f64;
        }
    }
    out
}

fn dense(c: &Coverage) -> Vec<f32> {
    let w = c.area.width();
    let mut v = vec![0.0; w * c.area.height()];
    for (y, row) in (c.area.y0..c.area.y1).zip(v.chunks_exact_mut(w)) {
        c.dense_row(y, c.area.x0, row);
    }
    v
}

fn poly(p: &mut Path, pts: &[Point], close: bool) {
    p.move_to(pts[0]);
    pts[1..].iter().for_each(|&q| p.line_to(q));
    if close {
        p.close();
    }
}

fn ring(p: &mut Path, c: Point, r: f64, turn: f64) {
    let k = 0.5522847498 * r;
    let at = |a: f64, b: f64| Point { x: c.x + a, y: c.y + b * turn };
    p.move_to(at(r, 0.0));
    p.curve_to(at(r, k), at(k, r), at(0.0, r));
    p.curve_to(at(-k, r), at(-r, k), at(-r, 0.0));
    p.curve_to(at(-r, -k), at(-k, -r), at(0.0, -r));
    p.curve_to(at(k, -r), at(r, -k), at(r, 0.0));
    p.close();
}

/// Una figura al azar de la familia `kind`, alrededor de un área de 24 × 24 en el origen.
fn shape(kind: usize, r: &mut Rng) -> Path {
    let mut p = Path::new();
    let (lo, hi) = (-4.0, 28.0);
    match kind {
        0 => {
            let n = 3 + r.n(12);
            let pts: Vec<_> = (0..n).map(|_| r.p(lo, hi)).collect();
            poly(&mut p, &pts, r.n(2) == 0);
        }
        1 => {
            let (n, c, s) = (5 + 2 * r.n(20), r.p(8.0, 16.0), r.f(3.0, 14.0));
            let k = (n / 2) as f64;
            let a0 = r.f(0.0, 6.3);
            let pts: Vec<_> = (0..n)
                .map(|i| {
                    let a = a0 + i as f64 * k * std::f64::consts::TAU / n as f64;
                    Point { x: c.x + s * a.cos(), y: c.y + s * a.sin() }
                })
                .collect();
            poly(&mut p, &pts, true);
        }
        2 => {
            p.move_to(r.p(lo, hi));
            for _ in 0..1 + r.n(5) {
                p.curve_to(r.p(lo, hi), r.p(lo, hi), r.p(lo, hi));
            }
        }
        3 => {
            let c = r.p(6.0, 18.0);
            let a = r.f(1.0, 12.0);
            ring(&mut p, c, a, 1.0);
            ring(&mut p, c, a * r.f(0.3, 0.99), if r.n(2) == 0 { 1.0 } else { -1.0 });
        }
        4 => {
            for _ in 0..1 + r.n(30) {
                let (a, b) = (r.p(lo, hi), r.p(lo, hi));
                poly(&mut p, &[a, b, Point { x: b.x + 0.01, y: b.y }], true);
            }
        }
        5 => {
            // Lo mismo varias veces, en los dos sentidos, y con aristas de ida y vuelta.
            let pts: Vec<_> = (0..5).map(|_| r.p(lo, hi)).collect();
            for _ in 0..1 + r.n(4) {
                poly(&mut p, &pts, true);
            }
            let back: Vec<_> = pts.iter().rev().copied().collect();
            if r.n(3) == 0 {
                poly(&mut p, &back, true);
            }
            let (a, b) = (r.p(lo, hi), r.p(lo, hi));
            poly(&mut p, &[a, b, a], true);
        }
        6 => {
            let far = |r: &mut Rng| Point { x: r.f(-1e6, 1e6), y: r.f(-1e6, 1e6) };
            let pts = [far(r), r.p(lo, hi), far(r), r.p(lo, hi)];
            poly(&mut p, &pts, true);
        }
        7 => {
            // Vértices en la rejilla: aristas sobre los bordes de los píxeles.
            let pts: Vec<_> = (0..8).map(|_| Point { x: r.n(26) as f64 - 1.0, y: r.n(26) as f64 - 1.0 }).collect();
            poly(&mut p, &pts, true);
            for _ in 0..r.n(5) {
                p.rect(r.n(20) as f64 / 2.0, r.n(20) as f64 / 2.0, r.n(20) as f64 / 2.0, r.n(20) as f64 / 2.0);
            }
        }
        _ => {
            let pts: Vec<_> = (0..60).map(|_| r.p(lo, hi)).collect();
            poly(&mut p, &pts, true);
        }
    }
    p
}

const NAMES: [&str; 9] =
    ["polígono", "estrella", "curvas", "anillo", "agujas", "repetidas", "a 1e6", "rejilla", "60 lados"];

/// 450 figuras de una familia: error medio y máximo.
fn compare(kind: usize) -> (f64, f64) {
    let mut r = Rng(1 + kind as u64);
    let (mut sum, mut max, mut n) = (0.0, 0.0f64, 0.0);
    for _ in 0..450 {
        let (dx, dy) = (r.n(50) as i32 - 25, r.n(50) as i32 - 25);
        let area = IRect::new(dx, dy, dx + 24, dy + 24);
        let p = shape(kind, &mut r).transform(&gr_base::Matrix::new(1.0, 0.0, 0.0, 1.0, dx as f64, dy as f64));
        let rule = if r.n(2) == 0 { FillRule::NonZero } else { FillRule::EvenOdd };
        let c = fill(&p, rule, area).unwrap();
        assert!(c.is_valid());
        for (a, b) in dense(&c).iter().zip(brute(&p, rule, area)) {
            let d = (*a as f64 - b).abs();
            (sum, max, n) = (sum + d, max.max(d), n + 1.0);
        }
    }
    (sum / n, max)
}

#[test]
fn matches_brute_force() {
    let all: Vec<_> = std::thread::scope(|s| {
        let t: Vec<_> = (0..NAMES.len()).map(|k| s.spawn(move || compare(k))).collect();
        t.into_iter().map(|t| t.join().unwrap()).collect()
    });
    for (name, (mean, max)) in NAMES.iter().zip(&all) {
        println!("{name:10} error medio {mean:.6} máximo {max:.4}");
    }
    // Los propios 32 × 32 puntos fallan ~1/32 en un borde.
    assert!(all.iter().all(|&(mean, max)| mean < 0.001 && max < 0.04));
}

/// Mezcla de agujas y polígonos tan apretada que obliga a usar sublíneas.
fn thicket(n: usize, size: f64, base: f64) -> Path {
    let mut r = Rng(7);
    let mut p = Path::new();
    for _ in 0..n {
        let (a, b) = (r.p(0.0, size), r.p(0.0, size));
        let l = (b.x - a.x).hypot(b.y - a.y).max(1e-9);
        let c = Point { x: b.x - (b.y - a.y) / l * base, y: b.y + (b.x - a.x) / l * base };
        poly(&mut p, &[a, b, c], true);
    }
    p
}

#[test]
fn crowded_bands_converge() {
    // 64 × 64 px con 60 aristas por píxel de media, contra 32 × 32 puntos... con ese mismo ruido.
    let area = IRect::new(0, 0, 64, 64);
    for (rule, n) in [(FillRule::NonZero, 6000), (FillRule::EvenOdd, 3000)] {
        let p = thicket(n, 64.0, 0.02);
        let c = dense(&fill(&p, rule, area).unwrap());
        let b = brute(&p, rule, area);
        let e = c.iter().zip(&b).map(|(a, b)| (*a as f64 - b).abs()).sum::<f64>() / b.len() as f64;
        let bias = c.iter().zip(&b).map(|(a, b)| *a as f64 - b).sum::<f64>() / b.len() as f64;
        println!("espesura {rule:?}: medio {e:.5}, sesgo {bias:.6}");
        assert!(e < 0.02 && bias.abs() < 0.001);
    }
}

#[test]
fn exact_values() {
    let area = IRect::new(0, 0, 4, 4);
    let mut p = Path::new();
    p.rect(0.5, 0.25, 2.0, 1.5);
    let want = [0.375, 0.75, 0.375, 0.0, 0.375, 0.75, 0.375, 0.0];
    let c = fill(&p, FillRule::NonZero, area).unwrap();
    assert_eq!(dense(&c)[..8], want);
    // El camino general da lo mismo que el atajo de los rectángulos, y repetirlo no cambia nada.
    p.rect(0.5, 0.25, 2.0, 1.5);
    assert_eq!(dense(&fill(&p, FillRule::NonZero, area).unwrap())[..8], want);
    assert!(fill(&p, FillRule::EvenOdd, area).unwrap().is_empty());
    // Una aguja vale su área.
    let mut p = Path::new();
    poly(&mut p, &[Point { x: 1.0, y: 1.0 }, Point { x: 1.01, y: 1.0 }, Point { x: 1.0, y: 2.0 }], true);
    assert!((dense(&fill(&p, FillRule::NonZero, area).unwrap())[5] - 0.005).abs() < 1e-7);
}

#[test]
fn hostile_input() {
    let area = IRect::new(-3, -3, 61, 61);
    let odd = [
        0.0,
        1.0,
        -0.0,
        30.0,
        1e-300,
        1e9,
        -1e12,
        1e18,
        -1e300,
        f64::MAX,
        f64::MIN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
    ];
    let mut r = Rng(3);
    for _ in 0..3000 {
        let mut p = Path::new();
        for _ in 0..1 + r.n(12) {
            let mut q = || Point { x: odd[r.n(odd.len())], y: odd[r.n(odd.len())] };
            let (a, b, c) = (q(), q(), q());
            match r.n(5) {
                0 => p.move_to(a),
                1 | 2 => p.line_to(a),
                3 => p.curve_to(a, b, c),
                _ => p.close(),
            }
        }
        for rule in [FillRule::NonZero, FillRule::EvenOdd] {
            assert!(fill(&p, rule, area).unwrap().is_valid());
            assert!(fill(&p, rule, IRect::new(5, 5, 5, 9)).unwrap().is_valid());
        }
    }
    // 200.000 aristas por el mismo punto y 70.000 cuadrados iguales.
    let mut p = Path::new();
    for i in 0..100_000 {
        let a = i as f64 * 0.001;
        poly(&mut p, &[Point { x: 30.0, y: 30.0 }, Point { x: 30.0 + 40.0 * a.cos(), y: 30.0 + 40.0 * a.sin() }], true);
    }
    assert!(fill(&p, FillRule::NonZero, area).unwrap().is_valid());
    let mut p = Path::new();
    (0..70_000).for_each(|_| p.rect(1.5, 1.5, 10.0, 10.0));
    let c = fill(&p, FillRule::NonZero, area).unwrap();
    assert!(c.is_valid() && dense(&c)[64 * 10 + 10] == 1.0);
}
