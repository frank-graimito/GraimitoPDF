//! Medición reproducible con speed.py. La entrada se lee antes del cronómetro.
use gr_filters::{InflateReader, inflate_parallel};
use std::time::Instant;

fn main() {
    let data = std::fs::read(std::env::args_os().nth(1).unwrap()).unwrap();
    let mut n = 0usize;
    let mut consume = |s: &[u8]| {
        n += std::hint::black_box(s).len();
        true
    };
    let parallel = std::env::args().nth(2).unwrap() == "parallel";
    let now = Instant::now();
    if parallel {
        assert!(inflate_parallel(&data, usize::MAX, consume));
    } else {
        let mut r = InflateReader::new(&data, usize::MAX);
        while let Some(bytes) = r.next_chunk() {
            consume(bytes);
        }
        assert!(r.complete());
    }
    let elapsed = now.elapsed().as_secs_f64();
    println!(
        "{} {} hilos, {:.3} s, {:.1} MB/s",
        if parallel { "paralelo" } else { "serie" },
        gr_base::pool::threads(),
        elapsed,
        n as f64 / 1e6 / elapsed
    );
}
