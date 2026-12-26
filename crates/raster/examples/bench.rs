//! Medidas del rasterizador: `scripts/turno.py --medir -- cargo run -p gr-raster --release --example bench [masa [aristas]]`.
use gr_base::{Coverage, FillRule, IRect, Path, Point};
use gr_raster::{StrokeStyle, fill, stroke};
use std::hint::black_box;
use std::time::Instant;

fn next(s: &mut u64) -> f64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    (*s >> 11) as f64 / (1u64 << 53) as f64
}

/// Mejor de 7 tandas, en ns por llamada.
fn time(name: &str, n: u32, mut f: impl FnMut() -> Coverage) {
    let best = (0..7)
        .map(|_| {
            let t = Instant::now();
            (0..n).for_each(|_| drop(black_box(f())));
            t.elapsed().as_secs_f64() / n as f64
        })
        .fold(f64::INFINITY, f64::min);
    println!("{name:34} {:12.0} ns", best * 1e9);
}

fn ring(p: &mut Path, x: f64, y: f64, r: f64, s: f64) {
    let (k, q) = (0.5522847498 * r, |a: f64, b: f64| Point { x: x + a, y: y + s * b });
    p.move_to(q(r, 0.0));
    p.curve_to(q(r, k), q(k, r), q(0.0, r));
    p.curve_to(q(-k, r), q(-r, k), q(-r, 0.0));
    p.curve_to(q(-r, -k), q(-k, -r), q(0.0, -r));
    p.curve_to(q(k, -r), q(r, -k), q(r, 0.0));
    p.close();
}

/// Agujas de lado a lado de la página: `n` aristas.
fn needles(n: usize, size: f64) -> Path {
    let mut s = 88172645463325252;
    let mut p = Path::new();
    for _ in 0..n / 3 {
        let mut side = || {
            let t = next(&mut s) * size;
            [(t, 0.0), (t, size), (0.0, t), (size, t)][(next(&mut s) * 4.0) as usize]
        };
        let ((ax, ay), (bx, by)) = (side(), side());
        let l = (bx - ax).hypot(by - ay).max(1e-9);
        p.move_to(Point { x: ax, y: ay });
        p.line_to(Point { x: bx, y: by });
        p.line_to(Point { x: bx - (by - ay) / l * 0.0042, y: by + (bx - ax) / l * 0.0042 });
        p.close();
    }
    p
}

fn main() {
    let page = IRect::new(0, 0, 1008, 1008);
    if std::env::args().nth(1).as_deref() == Some("masa") {
        let n = std::env::args().nth(2).and_then(|v| v.parse().ok()).unwrap_or(1_000_000);
        let p = needles(n, 1008.0);
        let t = Instant::now();
        let c = fill(&p, FillRule::NonZero, page).unwrap();
        let s = t.elapsed().as_secs_f64();
        let mark =
            c.values.iter().fold(c.spans.len() as u64, |h, v| (h ^ v.to_bits() as u64).wrapping_mul(0x100000001b3));
        println!("{n} aristas, {} hilos: {s:.2} s, huella {mark:016x}", gr_base::pool::threads());
        return;
    }
    // Un «10» de palo: anillo con hueco y asta; ocho curvas y cuatro rectas. Y otro con el asta pisando el anillo.
    let glyph = |x0: f64| {
        let mut p = Path::new();
        ring(&mut p, 104.3, 105.2, 3.1, 1.0);
        ring(&mut p, 104.3, 105.2, 2.0, -1.0);
        p.move_to(Point { x: x0, y: 101.9 });
        for (x, y) in [(x0 + 1.0, 101.9), (x0 + 1.0, 108.4), (x0, 108.4)] {
            p.line_to(Point { x, y });
        }
        p.close();
        p
    };
    let small = IRect::new(100, 100, 111, 111);
    let (over, glyph) = (glyph(106.6), glyph(108.6));
    time("glifo de 10 px", 20000, || fill(&glyph, FillRule::NonZero, small).unwrap());
    time("glifo de 10 px con solape", 20000, || fill(&over, FillRule::NonZero, small).unwrap());
    time("glifo de 10 px, área la página", 20000, || fill(&glyph, FillRule::NonZero, page).unwrap());
    let mut r = Path::new();
    r.rect(100.3, 100.4, 9.5, 7.2);
    time("rectángulo de 10 × 7", 50000, || fill(&r, FillRule::NonZero, small).unwrap());
    let mut r = Path::new();
    r.rect(0.5, 0.5, 1007.0, 1007.0);
    time("rectángulo de 1 Mpx", 2000, || fill(&r, FillRule::NonZero, page).unwrap());
    let mut big = Path::new();
    ring(&mut big, 504.0, 504.0, 503.0, 1.0);
    time("círculo de 1008 px", 500, || fill(&big, FillRule::NonZero, page).unwrap());
    let mut star = Path::new();
    for i in 0..101 {
        let a = i as f64 * 50.0 * std::f64::consts::TAU / 101.0;
        let q = Point { x: 504.0 + 500.0 * a.cos(), y: 504.0 + 500.0 * a.sin() };
        if i == 0 { star.move_to(q) } else { star.line_to(q) }
    }
    time("estrella de 101 puntas, 1008 px", 20, || fill(&star, FillRule::EvenOdd, page).unwrap());
    let some = needles(3000, 1008.0);
    time("1.000 agujas, 1008 px", 5, || fill(&some, FillRule::NonZero, page).unwrap());
    let some = needles(30000, 1008.0);
    time("10.000 agujas, 1008 px", 1, || fill(&some, FillRule::NonZero, page).unwrap());
    let mut l = Path::new();
    l.move_to(Point { x: 100.0, y: 100.0 });
    l.line_to(Point { x: 180.0, y: 130.0 });
    let st = StrokeStyle { width: 1.5, ..Default::default() };
    time("línea de 85 px", 20000, || stroke(&l, &st, &gr_base::Matrix::IDENTITY, page).unwrap());
    let st = StrokeStyle { width: 3.0, dash: [3.0, 2.0].into(), ..Default::default() };
    time("círculo de 1008 px a guiones 3-2", 50, || stroke(&big, &st, &gr_base::Matrix::IDENTITY, page).unwrap());
    let st = StrokeStyle { width: 4.5, dash: [1e-6, 2e-6].into(), ..Default::default() };
    time("círculo de 1008 px a guiones 1e-6", 50, || stroke(&big, &st, &gr_base::Matrix::IDENTITY, page).unwrap());
}
