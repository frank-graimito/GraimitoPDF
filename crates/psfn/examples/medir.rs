//! Mide el tipo 4: analizar + compilar + evaluar en una rejilla de N × N, y compara bits con el intérprete.
//!
//!   medir PROGRAMA.ps [N = 1008] [puntos = 2000] [veces = 5]     (PROGRAMA.ps: lo que escribe programa.py)
use gr_base::pool;
use gr_psfn::{FnSpec, Function};
use std::sync::Mutex;
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |i: usize, d: usize| args.get(i).map_or(d, |a| a.parse().expect("número"));
    let (side, points, times) = (arg(2, 1008), arg(3, 2000), arg(4, 5));
    let file = std::fs::read(&args[1]).expect("programa");
    let cut = file.iter().position(|&c| c == b'\n').expect("cabecera");
    let head = String::from_utf8_lossy(&file[..cut]).into_owned();
    let mut lists = head.split('|').map(|l| {
        let v: Vec<f64> = l.split_whitespace().map(|x| x.parse().expect("número")).collect();
        v.chunks(2).map(|p| [p[0], p[1]]).collect::<Vec<_>>()
    });
    let (domain, range) = (lists.next().expect("Domain"), lists.next().expect("Range"));
    let spec = FnSpec::PostScript { domain: domain.clone(), range, code: file[cut + 1..].to_vec() };

    // Bandas de ocho filas: los bucles aprovechan mejor los carriles con lotes de miles de puntos.
    const ROWS: usize = 8;
    let at = |i: usize, d: [f64; 2]| d[0] + (i as f64 + 0.5) * (d[1] - d[0]) / side as f64;
    let (mut total, mut build) = (Vec::new(), Vec::new());
    let mut image = Vec::new();
    for _ in 0..times {
        let start = Instant::now();
        let f = Function::parse(&spec).expect("función");
        let c = f.compile();
        build.push(start.elapsed().as_secs_f64());
        let bands: Vec<Mutex<Vec<f64>>> = (0..side.div_ceil(ROWS)).map(|_| Mutex::default()).collect();
        pool::run(bands.len(), |b| {
            let rows = b * ROWS..((b + 1) * ROWS).min(side);
            let n = rows.len() * side;
            let x: Vec<f64> = (0..n).map(|i| at(i % side, domain[0])).collect();
            let y: Vec<f64> = (0..n).map(|i| at(rows.start + i / side, domain[1])).collect();
            let mut out = vec![0.0; n * f.outputs()];
            let mut cols: Vec<&mut [f64]> = out.chunks_mut(n).collect();
            c.eval_batch(&[&x, &y], &mut cols).expect("evaluar");
            *bands[b].lock().expect("banda") = out;
        });
        total.push(start.elapsed().as_secs_f64());
        image = bands.into_iter().map(|b| b.into_inner().expect("banda")).collect::<Vec<_>>();
        if total.len() == 1 && args.len() > 5 {
            println!("{c:?}");
        }
        assert!(c.is_vector(), "sin compilar");
    }
    let median = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };

    // Puntos al azar de la rejilla contra el intérprete.
    let f = Function::parse(&spec).expect("función");
    let bad = pool::map(points, |k| {
        let r = (k as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let r = (r ^ r >> 31).wrapping_mul(0xbf58_476d_1ce4_e5b9) >> 20;
        let (x, y) = (r as usize % side, (r >> 22) as usize % side);
        let mut one = vec![0.0; f.outputs()];
        f.eval(&[at(x, domain[0]), at(y, domain[1])], &mut one).expect("evaluar");
        let band = &image[y / ROWS];
        let n = band.len() / f.outputs();
        let i = y % ROWS * side + x;
        one.iter().enumerate().any(|(c, v)| v.to_bits() != band[c * n + i].to_bits()) as usize
    });
    let sum = image.iter().flatten().fold(0u64, |h, v| h.rotate_left(5).wrapping_mul(31) ^ v.to_bits());
    println!(
        "{}: {:.4} s (compilar {:.4} s), {} de {points} puntos distintos, huella {sum:016x}",
        args[1],
        median(&mut total),
        median(&mut build),
        bad.iter().sum::<usize>(),
    );
}
