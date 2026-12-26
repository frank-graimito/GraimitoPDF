//! Especificaciones mutadas y el mismo dibujo con cualquier número de hilos.
mod common;
use common::*;
use gr_base::{Budget, IRect, Matrix, Paint, Rect, Rgba};
use gr_paint::*;
use std::hash::{DefaultHasher, Hash, Hasher};

const AREA: IRect = IRect::new(-3, 2, 37, 34);

/// Un número razonable la mayoría de las veces, y si no, uno de los que rompen cosas.
fn odd(r: &mut Rng, a: f64, b: f64) -> f64 {
    const BAD: [f64; 14] = [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        0.0,
        -0.0,
        1e300,
        -1e300,
        1e-300,
        f64::MIN_POSITIVE,
        1e18,
        -1e18,
        1.0,
        0.5,
        2147483648.0,
    ];
    if r.below(12) == 0 { BAD[r.below(BAD.len())] } else { r.range(a, b) }
}
fn odds<const N: usize>(r: &mut Rng, a: f64, b: f64) -> [f64; N] {
    [0; N].map(|_| odd(r, a, b))
}
fn list(r: &mut Rng, n: usize, a: f64, b: f64) -> Vec<f64> {
    let n = if r.below(10) == 0 { r.below(12) } else { n };
    (0..n).map(|_| odd(r, a, b)).collect()
}
fn matrix(r: &mut Rng) -> Matrix {
    let [a, b, c, d, e, f] = odds(r, -40.0, 40.0);
    match r.below(3) {
        0 => Matrix::new(a, 0.0, 0.0, d, e, f),
        1 => Matrix::new(0.0, b, c, 0.0, e, f),
        _ => Matrix::new(a, b, c, d, e, f),
    }
}
fn noise(r: &mut Rng, most: usize) -> Vec<u8> {
    let n = r.below(most);
    r.bytes(n)
}

fn color_spec(r: &mut Rng, depth: usize) -> ColorSpec {
    let sub = |r: &mut Rng| Box::new(if depth > 2 { ColorSpec::Rgb } else { color_spec(r, depth + 1) });
    let white = |r: &mut Rng| if r.below(3) == 0 { odds(r, 0.1, 1.2) } else { [0.95, 1.0, 1.09] };
    match r.below(11) {
        0 => ColorSpec::Gray,
        1 => ColorSpec::Cmyk,
        2 => ColorSpec::CalGray { white: white(r), gamma: odd(r, 0.3, 3.0) },
        3 => ColorSpec::CalRgb { white: white(r), gamma: odds(r, 0.3, 3.0), matrix: odds(r, 0.0, 1.0) },
        4 => ColorSpec::Lab { white: white(r), range: odds(r, -100.0, 100.0) },
        5 | 6 => {
            let n = [1, 3, 3, 4, 7][r.below(5)];
            let curve = match r.below(3) {
                0 => para(r.below(6) as u16, &odds::<7>(r, 0.0, 2.0)),
                1 => curv(1, |_| 2.2),
                _ => curv(9, |v| v * v),
            };
            let mut profile = icc(
                &vec![curve; if n == 1 { 1 } else { 3 }],
                &[odds(r, 0.0, 1.0), odds(r, 0.0, 1.0), odds(r, 0.0, 1.0)],
            );
            for _ in 0..r.below(6) {
                let i = r.below(profile.len());
                profile[i] = r.next() as u8;
            }
            profile.truncate(if r.below(4) == 0 { r.below(profile.len()) } else { profile.len() });
            let range = (r.below(3) == 0).then(|| list(r, 2 * n, -1.0, 2.0));
            ColorSpec::Icc { n, profile, range, alternate: (r.below(2) == 0).then(|| sub(r)) }
        }
        7 => ColorSpec::Indexed { base: sub(r), hival: r.next() as i64 >> r.below(64), table: noise(r, 900) },
        8 => {
            let name = [&b"T"[..], b"All", b"None"][r.below(3)].to_vec();
            ColorSpec::Separation {
                name,
                alternate: sub(r),
                tint: ramp([0.0, 1.0], &[0.1; 4], &[0.9, 7.0, -3.0, 0.5], 1.5),
            }
        }
        9 => ColorSpec::DeviceN {
            names: vec![b"A".to_vec(); 1 + r.below(3)],
            alternate: sub(r),
            tint: calc(&[0.0, 1.0, 0.0, 1.0], 4, "{ 2 copy sub sqrt 3 1 roll 2 copy div 3 1 roll }"),
        },
        _ => ColorSpec::Rgb,
    }
}

fn look(r: &mut Rng, inputs: usize) -> Option<Look> {
    let defaults = Defaults { rgb: (r.below(5) == 0).then(|| color_spec(r, 1)), ..Defaults::default() };
    let space = ColorSpace::new(&color_spec(r, 0), &defaults).ok()?;
    let n = space.comps();
    let functions = match (inputs, r.below(4)) {
        (0, 0) => vec![],
        (2, _) => vec![calc(&[0.0, 1.0, -5.0, 5.0], n, &format!("{{ {} exch div }}", "2 copy ".repeat(n)))],
        (_, 1) => vec![ramp([0.0, 1.0], &[0.0], &[1.0], 1.0); n],
        (0, _) => vec![],
        _ => vec![ramp([-1.0, 1.0], &vec![0.0; n], &vec![1.0; n], if r.below(4) == 0 { -1.0 } else { 1.0 })],
    };
    let bbox = (r.below(3) == 0).then(|| {
        let [x0, y0, x1, y1] = odds(r, -10.0, 50.0);
        Rect { x0, y0, x1, y1 }
    });
    Some(Look { space, functions, background: (r.below(3) == 0).then(|| list(r, n, -1.0, 2.0)), bbox })
}

/// Todo píxel es un RGBA premultiplicado válido, y si dice ser opaca lo es.
fn check(p: &dyn Paint, digest: &mut DefaultHasher) {
    let solid = p.opaque();
    for y in AREA.y0..AREA.y1 {
        for c in row(p, AREA.x0, y, AREA.width()) {
            let [r, g, b, a]: Rgba = c;
            assert!((0.0..=1.0).contains(&a) && [r, g, b].iter().all(|v| *v >= 0.0 && *v <= a + 1e-5), "{c:?}");
            assert!(!solid || a == 1.0);
            c.map(f32::to_bits).hash(digest);
        }
    }
}

/// Una especificación al azar. `true` si llegó a pintar.
fn one(seed: u64, digest: &mut DefaultHasher) -> bool {
    let r = &mut Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
    let budget = Budget::new(u64::MAX, 3_000_000);
    match r.below(4) {
        0 => {
            let extend = [r.below(2) == 0, r.below(2) == 0];
            let geometry = match r.below(3) {
                0 => Geometry::Function { domain: odds(r, -5.0, 5.0), matrix: matrix(r) },
                1 => Geometry::Axial { coords: odds(r, -20.0, 50.0), domain: odds(r, -1.0, 2.0), extend },
                _ => {
                    let mut coords = odds(r, -20.0, 50.0);
                    (coords[2], coords[5]) = (odd(r, 0.0, 30.0), odd(r, 0.0, 30.0));
                    Geometry::Radial { coords, domain: odds(r, -1.0, 2.0), extend }
                }
            };
            let Some(l) = look(r, if matches!(geometry, Geometry::Function { .. }) { 2 } else { 1 }) else {
                return false;
            };
            let Ok(s) = Shading::new(&l, &geometry, &matrix(r), &Matrix::new(1.3, 0.0, 0.0, -1.3, 0.0, 30.0)) else {
                return false;
            };
            check(&s, digest);
        }
        1 => {
            let Some(l) = look(r, 0) else { return false };
            let flag_bits = [2, 4, 8, 8, 3][r.below(5)];
            let kind = match r.below(4) {
                0 => MeshKind::Free { flag_bits },
                1 => MeshKind::Lattice {
                    columns: if r.below(9) == 0 { r.next() as usize >> r.below(64) } else { 2 + r.below(9) },
                },
                2 => MeshKind::Coons { flag_bits },
                _ => MeshKind::Tensor { flag_bits },
            };
            let comps = if l.functions.is_empty() { l.space.comps() } else { 1 };
            let mut decode = odds::<4>(r, -30.0, 60.0).to_vec();
            decode.extend(list(r, 2 * comps, 0.0, 1.0));
            let bits = |r: &mut Rng, common: &[u8]| {
                if r.below(8) == 0 { r.below(40) as u8 } else { common[r.below(common.len())] }
            };
            let (coord_bits, comp_bits) = (bits(r, &[8, 12, 16, 24, 32]), bits(r, &[1, 2, 4, 8, 12, 16]));
            let mut data = noise(r, 1500);
            // Marcas válidas casi siempre: si no, todo son triángulos sueltos.
            data.iter_mut().step_by(7).for_each(|b| *b &= 0x43);
            let m = if r.below(2) == 0 { matrix(r) } else { Matrix::IDENTITY };
            let Ok(mesh) =
                Mesh::new(&l, MeshSpec { kind, coord_bits, comp_bits, decode, data }, &m, &Matrix::IDENTITY, &budget)
            else {
                return false;
            };
            let Ok(p) = mesh.raster(AREA, &budget) else { return false };
            check(&p, digest);
        }
        _ => {
            let Some(l) = look(r, 0) else { return false };
            let side = |r: &mut Rng| if r.below(15) == 0 { r.next() as usize >> r.below(64) } else { 1 + r.below(90) };
            let spec = |r: &mut Rng, n: usize| ImageSpec {
                width: side(r),
                height: side(r),
                bits: if r.below(20) == 0 { r.below(20) as u8 } else { [1, 2, 4, 8, 16][r.below(5)] },
                decode: (r.below(3) == 0).then(|| list(r, 2 * n, -1.0, 2.0)),
                interpolate: r.below(2) == 0,
            };
            let area = if r.below(6) == 0 { IRect::new(9, 9, 9, 40) } else { AREA };
            let place = Place { ctm: matrix(r), area };
            let n = l.space.comps();
            let key: Option<Vec<[u32; 2]>> =
                (r.below(4) == 0).then(|| (0..n).map(|_| [r.below(9) as u32, r.below(300) as u32]).collect());
            fn fill<const C: usize>(r: &mut Rng, mut rows: Rows<C>) -> Plane<C> {
                for _ in 0..r.below(12) {
                    if r.below(9) == 0 {
                        rows.skip(r.below(5));
                    }
                    let data = noise(r, 9000);
                    rows.push(&data).unwrap();
                }
                rows.finish()
            }
            let color = spec(r, n);
            let Ok(rows) = Rows::color(&color, &l.space, key.as_deref(), &place) else { return false };
            let color = fill(r, rows);
            let mut alpha = None;
            if r.below(2) == 0 {
                let kind = if r.below(2) == 0 { MaskKind::Soft } else { MaskKind::Stencil };
                let Ok(rows) = Rows::mask(&spec(r, 1), kind, &place) else { return false };
                let mask = fill(r, rows);
                if r.below(3) == 0 {
                    check(&Stencil::new(mask, std::sync::Arc::new(Image::new(color, None, None))), digest);
                    return true;
                }
                alpha = Some(mask);
            }
            let matte = (r.below(3) == 0).then_some([0.2, 0.9, 0.5]);
            check(&Image::new(color, alpha, matte), digest);
        }
    }
    true
}

fn run(seeds: std::ops::Range<u64>) -> u64 {
    let (mut digest, mut drawn) = (DefaultHasher::new(), 0);
    let count = seeds.end - seeds.start;
    for seed in seeds {
        let ok = std::panic::catch_unwind(|| {
            let mut d = DefaultHasher::new();
            (one(seed, &mut d), d.finish())
        });
        let (painted, d) = ok.unwrap_or_else(|_| panic!("semilla {seed}"));
        drawn += painted as u64;
        d.hash(&mut digest);
    }
    assert!(drawn * 3 > count, "solo {drawn} de {count} llegan a pintar");
    digest.finish()
}

// Cuatro tandas de 5.000, para que vayan a la vez.
#[test]
fn mutated_a() {
    run(0..5_000);
}
#[test]
fn mutated_b() {
    run(5_000..10_000);
}
#[test]
fn mutated_c() {
    run(10_000..15_000);
}
#[test]
fn mutated_d() {
    run(15_000..20_000);
}

/// Malla e imagen con trabajo de sobra para repartir.
fn heavy() -> u64 {
    let mut d = DefaultHasher::new();
    let mut r = Rng(77);
    let l = Look { space: space(ColorSpec::Rgb), functions: vec![], background: None, bbox: None };
    let data = r.bytes(7 * 120 * 120);
    for (kind, decode) in [
        (MeshKind::Lattice { columns: 120 }, vec![-9.0, 300.0, -9.0, 300.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0]),
        (MeshKind::Coons { flag_bits: 8 }, vec![0.0, 280.0, 0.0, 280.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0]),
    ] {
        let spec = MeshSpec { kind, coord_bits: 16, comp_bits: 8, decode, data: data.clone() };
        let mesh = Mesh::new(&l, spec, &Matrix::IDENTITY, &Matrix::IDENTITY, &Budget::new(u64::MAX, u64::MAX)).unwrap();
        let p = mesh.raster(IRect::new(0, 0, 300, 300), &Budget::new(u64::MAX, u64::MAX)).unwrap();
        (0..300).flat_map(|y| row(&p, 0, y, 300)).for_each(|c| c.map(f32::to_bits).hash(&mut d));
    }
    let s = ImageSpec { width: 1100, height: 900, bits: 8, decode: None, interpolate: false };
    for m in [Matrix::new(290.0, 0.0, 0.0, 280.0, 3.3, 4.4), Matrix::new(200.0, 80.0, -80.0, 200.0, 90.0, 5.0)] {
        let place = Place { ctm: m, area: IRect::new(0, 0, 300, 300) };
        let mut rows = Rows::color(&s, &space(ColorSpec::Cmyk), None, &place).unwrap();
        rows.push(&r.bytes(1100 * 900 * 4)).unwrap();
        let p = Image::new(rows.finish(), None, None);
        (0..300).flat_map(|y| row(&p, 0, y, 300)).for_each(|c| c.map(f32::to_bits).hash(&mut d));
    }
    d.finish()
}

#[test]
fn same_bits_with_any_thread_count() {
    // El número de hilos se lee una vez por proceso: cada recuento, en uno nuevo.
    if std::env::var_os("GR_PAINT_DIGEST").is_some() {
        println!("digest {:x} {:x}", heavy(), run(0..600));
        return;
    }
    let digest = |threads: &str| {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "same_bits_with_any_thread_count", "--nocapture"])
            .env("GR_PAINT_DIGEST", "1")
            .env("GRAIMITO_THREADS", threads)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.lines().find_map(|l| l.split("digest ").nth(1).map(str::to_owned)).unwrap_or_else(|| panic!("{text}"))
    };
    let one = digest("1");
    assert_eq!(one, digest("4"));
    assert_eq!(one, digest("8"));
}
