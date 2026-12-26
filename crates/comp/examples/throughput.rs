//! scripts/turno.py --medir -- cargo run -p gr-comp --example throughput --release
use gr_base::{Coverage, IRect, Solid};
use gr_comp::{Blend, Group, Layer, paint};
use std::hint::black_box;
use std::time::Instant;

const BAND: IRect = IRect::new(0, 0, 1024, 64);

fn measure(name: &str, mut work: impl FnMut()) {
    for _ in 0..16 {
        work();
    }
    let mut times = [0.; 7];
    for time in &mut times {
        let start = Instant::now();
        for _ in 0..256 {
            work();
        }
        *time = start.elapsed().as_secs_f64();
    }
    times.sort_by(f64::total_cmp);
    println!("{name}: {:.1} Mpx/s", (256 * BAND.width() * BAND.height()) as f64 / 1e6 / times[3]);
}

fn main() {
    let mut dst = Layer::new(BAND).unwrap();
    let mut child = Layer::default();
    let ink = Solid([0.75, 0.1, 0.4, 1.]);
    let full = Coverage::full(BAND);
    let mut partial = full.clone();
    for span in &mut partial.spans {
        span.at = partial.values.len() as u32;
        partial.values.extend((0..span.len).map(|x| (x % 251) as f32 / 251.));
    }
    let normal = Blend::default();
    let alpha = Blend { alpha: 0.6, ..normal };
    for (name, shape, state) in [("Opaco", &full, &normal), ("Cobertura", &partial, &normal), ("Alfa", &full, &alpha)] {
        measure(name, || {
            paint(&mut dst, black_box(shape), None, black_box(&ink), black_box(state)).unwrap();
            black_box(&dst);
        });
    }
    for isolated in [true, false] {
        let group = Group { isolated, ..Group::default() };
        measure(if isolated { "Aislado" } else { "No aislado" }, || {
            child.begin_group(&dst, BAND, black_box(group)).unwrap();
            paint(&mut child, &full, None, &ink, &alpha).unwrap();
            dst.end_group(black_box(&child), &normal).unwrap();
            black_box(&dst);
        });
    }
}
