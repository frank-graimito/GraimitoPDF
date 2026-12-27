mod common;
use common::*;
use gr_base::{IRect, Matrix, Paint, Point, Rgba, Solid};
use gr_paint::{ColorSpec, Image, ImageSpec, MaskKind, Place, Rows, Stencil};
use std::sync::Arc;

const W: usize = 60;
const AREA: IRect = IRect::new(0, 0, W as i32, W as i32);

fn spec(width: usize, height: usize, bits: u8) -> ImageSpec {
    ImageSpec { width, height, bits, decode: None, interpolate: false }
}
fn at(ctm: Matrix) -> Place {
    Place { ctm, area: AREA }
}
/// Empaqueta valores crudos por filas.
fn pack(v: &[u32], per_row: usize, bits: u8) -> Vec<u8> {
    v.chunks(per_row)
        .flat_map(|row| {
            let all: Vec<bool> = row.iter().flat_map(|v| (0..bits).rev().map(move |i| v >> i & 1 != 0)).collect();
            all.chunks(8).map(|c| c.iter().enumerate().map(|(i, &b)| (b as u8) << (7 - i)).sum()).collect::<Vec<u8>>()
        })
        .collect()
}
fn feed<const C: usize>(mut rows: Rows<C>, data: &[u8]) -> gr_paint::Plane<C> {
    rows.push(data).unwrap();
    rows.finish()
}
fn pixels(p: &dyn Paint) -> Vec<Rgba> {
    (0..W as i32).flat_map(|y| row(p, 0, y, W)).collect()
}
fn close(a: Rgba, b: [f64; 4], tol: f64, what: &str) {
    assert!(a.iter().zip(b).all(|(a, b)| (*a as f64 - b).abs() <= tol), "{what}: {a:?} {b:?}");
}
/// De píxel a coordenadas de imagen (fila 0 arriba).
fn image_coords(ctm: &Matrix, w: usize, h: usize, x: f64, y: f64) -> (f64, f64) {
    let p = ctm.invert().unwrap().apply(Point { x, y });
    (p.x * w as f64, (1.0 - p.y) * h as f64)
}
/// Solape de `a..b` con cada muestra, recortado a la imagen y normalizado.
fn weights(a: f64, b: f64, n: usize) -> Vec<f64> {
    let (a, b) = (a.min(b).clamp(0.0, n as f64), a.max(b).clamp(0.0, n as f64));
    (0..n).map(|i| ((b.min(i as f64 + 1.0) - a.max(i as f64)).max(0.0)) / (b - a)).collect()
}
/// Matriz de ejes derechos, con espejos y tumbada o no, que lleva la imagen a `sx × sy` píxeles.
fn straight(r: &mut Rng, sx: f64, sy: f64) -> Matrix {
    let mut s = |v: f64| if r.below(2) == 0 { (v, 0.0) } else { (-v, v) };
    let ((a, e), (d, f)) = (s(sx), s(sy));
    let (e, f) = (e + r.range(0.0, W as f64 - sx), f + r.range(0.0, W as f64 - sy));
    if r.below(2) == 0 { Matrix::new(a, 0.0, 0.0, d, e, f) } else { Matrix::new(0.0, d, a, 0.0, e, f) }
}

#[test]
fn reduction_is_the_exact_area() {
    let mut r = Rng(1);
    for case in 0..80 {
        let bits = [1, 2, 4, 8, 16][case % 5];
        let (w, h) = (60 + r.below(150), 60 + r.below(150));
        let max = (1u32 << bits) - 1;
        let gray = case % 2 == 0;
        let n = if gray { 1 } else { 3 };
        let raw: Vec<u32> = (0..w * h * n).map(|_| (r.next() >> 9) as u32 & max).collect();
        let mut s = spec(w, h, bits);
        let decode = [[1.0, 0.0], [0.0, 1.0], [0.2, 0.7]][case % 3];
        s.decode = (case % 3 != 1).then(|| decode.repeat(n));
        let (sx, sy) = (r.range(2.0, 55.0), r.range(2.0, 55.0));
        let ctm = straight(&mut r, sx, sy);
        let cs = space(if gray { ColorSpec::Gray } else { ColorSpec::Rgb });
        let img = Image::new(feed(Rows::color(&s, &cs, None, &at(ctm)).unwrap(), &pack(&raw, w * n, bits)), None, None);
        assert!(img.opaque());
        for y in 0..W {
            let line = row(&img, 0, y as i32, W);
            for (x, got) in line.into_iter().enumerate() {
                let (u0, v0) = image_coords(&ctm, w, h, x as f64, y as f64);
                let (u1, v1) = image_coords(&ctm, w, h, x as f64 + 1.0, y as f64 + 1.0);
                let inside = |a: f64, b: f64, n: usize| a.min(b) > 0.0 && a.max(b) < n as f64;
                if !(inside(u0, u1, w) && inside(v0, v1, h)) {
                    continue;
                }
                let (wu, wv) = (weights(u0, u1, w), weights(v0, v1, h));
                let mut want = [0.0, 0.0, 0.0, 1.0];
                for (j, wv) in wv.iter().enumerate().filter(|w| *w.1 > 0.0) {
                    for (i, wu) in wu.iter().enumerate().filter(|w| *w.1 > 0.0) {
                        for (c, o) in want[..3].iter_mut().enumerate() {
                            let v = raw[(j * w + i) * n + if gray { 0 } else { c }] as f64 / max as f64;
                            *o += wu * wv * (decode[0] + v * (decode[1] - decode[0]));
                        }
                    }
                }
                close(got, want, 2e-5, &format!("{case} {x},{y}"));
            }
        }
    }
}

#[test]
fn enlargement_samples_the_center() {
    let mut r = Rng(2);
    let mut done = 0;
    for case in 0..120 {
        let (w, h) = (2 + r.below(12), 2 + r.below(12));
        let raw: Vec<u32> = (0..w * h * 3).map(|_| r.below(256) as u32).collect();
        let mut s = spec(w, h, 8);
        s.interpolate = case % 3 == 0;
        // Derecha o girada; siempre ampliada.
        let k = r.range(1.05, 6.0);
        let m = straight(&mut r, (w as f64 * k).min(58.0), (h as f64 * k).min(58.0));
        let m = if case % 2 == 0 {
            m
        } else {
            let (c, s) = (0.8, 0.6);
            m.then(&Matrix::new(c, s, -s, c, 10.0, -8.0))
        };
        let img = Image::new(
            feed(Rows::color(&s, &space(ColorSpec::Rgb), None, &at(m)).unwrap(), &pack(&raw, w * 3, 8)),
            None,
            None,
        );
        let (o, a, b) =
            (image_coords(&m, w, h, 0.0, 0.0), image_coords(&m, w, h, 1.0, 0.0), image_coords(&m, w, h, 0.0, 1.0));
        let rate = |f: fn((f64, f64)) -> f64| (f(a) - f(o)).hypot(f(b) - f(o));
        if rate(|p| p.0).max(rate(|p| p.1)) > 1.0 {
            continue; // tumbada, alguna se reduce: es la otra prueba
        }
        done += 1;
        let smooth = s.interpolate || rate(|p| p.0).min(rate(|p| p.1)) > 0.25;
        for y in 0..W {
            for (x, got) in row(&img, 0, y as i32, W).into_iter().enumerate() {
                let (u, v) = image_coords(&m, w, h, x as f64 + 0.5, y as f64 + 0.5);
                if !(u > 0.0 && v > 0.0 && u < w as f64 && v < h as f64) {
                    continue;
                }
                let get = |i: f64, j: f64, c: usize| {
                    raw[(j.clamp(0.0, h as f64 - 1.0) as usize * w + i.clamp(0.0, w as f64 - 1.0) as usize) * 3 + c]
                        as f64
                        / 255.0
                };
                let mut want = [0.0, 0.0, 0.0, 1.0];
                for (c, o) in want[..3].iter_mut().enumerate() {
                    *o = if smooth {
                        let (i, j) = ((u - 0.5).floor(), (v - 0.5).floor());
                        let (f, g) = (u - 0.5 - i, v - 0.5 - j);
                        (1.0 - g) * ((1.0 - f) * get(i, j, c) + f * get(i + 1.0, j, c))
                            + g * ((1.0 - f) * get(i, j + 1.0, c) + f * get(i + 1.0, j + 1.0, c))
                    } else {
                        if (u - u.round()).abs() < 1e-6 || (v - v.round()).abs() < 1e-6 {
                            continue;
                        }
                        get(u.floor(), v.floor(), c)
                    };
                }
                if want[0] != 0.0 {
                    close(got, want, 1e-5, &format!("{case} {x},{y} suave {smooth} {w}x{h} {u},{v} {m:?}"));
                }
            }
        }
    }
    assert!(done > 60);
}

/// Un bit va por trozos y se salta lo liso: lo mismo que esa imagen a 8 bits, que va por el camino general.
#[test]
fn bilevel_matches_eight_bits() {
    let mut r = Rng(77);
    for (w, h) in [(411usize, 90usize), (64, 3), (1000, 120)] {
        // Papel liso con alguna mancha, y franjas de tinta lisa.
        let mut bits = vec![1u32; w * h];
        for _ in 0..12 {
            let (x, y) = (r.next() as usize % w, r.next() as usize % h);
            for (j, i) in (y..(y + 9).min(h)).flat_map(|j| (x..(x + 150).min(w)).map(move |i| (j, i))) {
                bits[j * w + i] = if (i + j) % 7 == 0 { r.next() as u32 & 1 } else { 0 };
            }
        }
        let bytes: Vec<u32> = bits.iter().map(|b| b * 255).collect();
        for k in [0.93, 0.61, 0.34, 0.27] {
            let m = Matrix::new(w as f64 * k, 0.0, 0.0, -(h as f64) * k, 3.3, h as f64 * k + 1.7);
            let cs = space(ColorSpec::Gray);
            let [a, b] = [(1, &bits), (8, &bytes)].map(|(n, raw)| {
                let place = Place { ctm: m, area: IRect::new(0, 0, 950, 120) };
                let rows = Rows::color(&spec(w, h, n), &cs, None, &place).unwrap();
                let image = Image::new(feed(rows, &pack(raw, w, n)), None, None);
                (0..120).flat_map(|y| row(&image, 0, y, 950)).collect::<Vec<_>>()
            });
            assert!(a == b, "{w} {h} {k}");
        }
    }
}

#[test]
fn rotated_reduction_averages() {
    let mut r = Rng(3);
    // Muy girada y casi derecha. Con un tercio menos de puntos, la primera y la última no pasan.
    for (k, turn, limit) in [(1.4, 0.6435f64, 0.006), (3.7, 0.6435, 0.011), (11.0, 0.6435, 0.0055), (1.9, 0.02, 0.0065)]
    {
        let (sin, cos) = turn.sin_cos();
        let n = (40.0 * k) as usize;
        // Manchas suaves más ruido de una muestra: sin promediar, el ruido se nota.
        let raw: Vec<u32> = (0..n * n)
            .map(|i| {
                let (x, y) = ((i % n) as f64 / n as f64, (i / n) as f64 / n as f64);
                (110.0 + 60.0 * (7.0 * x).sin() * (5.0 * y).cos() + r.range(-60.0, 60.0)) as u32
            })
            .collect();
        let m = Matrix::new(40.0 * cos, 40.0 * sin, -40.0 * sin, 40.0 * cos, 24.0 * sin / 0.6, 1.0);
        let img = Image::new(
            feed(Rows::color(&spec(n, n, 8), &space(ColorSpec::Gray), None, &at(m)).unwrap(), &pack(&raw, n, 8)),
            None,
            None,
        );
        let (mut sum, mut seen) = (0.0, 0);
        for y in 0..W {
            for (x, got) in row(&img, 0, y as i32, W).into_iter().enumerate() {
                let (mut v, mut all) = (0.0, true);
                for t in 0..32 * 32 {
                    let (dx, dy) = ((t % 32) as f64 / 32.0 + 1.0 / 64.0, (t / 32) as f64 / 32.0 + 1.0 / 64.0);
                    let (a, b) = image_coords(&m, n, n, x as f64 + dx, y as f64 + dy);
                    all &= a > 0.0 && b > 0.0 && a < n as f64 && b < n as f64;
                    v += if all { raw[b as usize * n + a as usize] as f64 / 255.0 / 1024.0 } else { 0.0 };
                }
                if all {
                    seen += 1;
                    sum += (got[0] as f64 - v).abs();
                }
            }
        }
        assert!(seen > 1000 && sum / (seen as f64) < limit, "{k}: {}", sum / seen as f64);
    }
}

#[test]
fn color_spaces_and_raw_values() {
    // Página entera con una sola muestra: el color sale exacto.
    let full = Matrix::new(W as f64, 0.0, 0.0, W as f64, 0.0, 0.0);
    let one = |s: &ImageSpec, cs: ColorSpec, key: Option<&[[u32; 2]]>, data: &[u8]| {
        row(&Image::new(feed(Rows::color(s, &space(cs), key, &at(full)).unwrap(), data), None, None), 30, 30, 1)[0]
    };
    let byte = |v: f32| (255.0 * v + 0.5).floor() as i32;
    assert_eq!(one(&spec(1, 1, 8), ColorSpec::Rgb, None, &[240, 150, 30]).map(byte), [240, 150, 30, 255]);
    let table: Vec<u8> = (0..=255u8).flat_map(|i| [i, 200 - i.min(200), 7]).collect();
    let indexed = |hival| ColorSpec::Indexed { base: Box::new(ColorSpec::Rgb), hival, table: table.clone() };
    // `/Decode [3 258]`: la muestra 0 es el color 3; las que se pasan, el último.
    let mut s = spec(1, 1, 8);
    s.decode = Some(vec![3.0, 258.0]);
    assert_eq!(one(&s, indexed(255), None, &[0]).map(byte), [3, 197, 7, 255]);
    assert_eq!(one(&s, indexed(9), None, &[200]).map(byte), [9, 191, 7, 255]);
    assert_eq!(one(&spec(1, 1, 4), indexed(15), None, &[0xB0]).map(byte), [11, 189, 7, 255]);
    s.decode = Some([1.0, 0.0].repeat(4));
    assert_eq!(one(&s, ColorSpec::Cmyk, None, &[255; 4]).map(byte), [255; 4]);
    assert_eq!(one(&spec(1, 1, 8), ColorSpec::Cmyk, None, &[0, 0, 0, 255]).map(byte), [35, 31, 32, 255]);
    let lab = ColorSpec::Lab { white: [0.9505, 1.0, 1.089], range: [-100.0, 100.0, -100.0, 100.0] };
    assert_eq!(one(&spec(1, 1, 16), lab, None, &[153, 153, 128, 0, 128, 0]).map(byte), [145, 145, 145, 255]);
    // Máscara por color: sobre la muestra cruda, con /Decode invertido o sin él.
    let mut s = spec(1, 1, 8);
    s.decode = Some(vec![1.0, 0.0]);
    assert_eq!(one(&s, ColorSpec::Gray, Some(&[[10, 20]]), &[15]), [0.0; 4]);
    assert_eq!(one(&s, ColorSpec::Gray, Some(&[[10, 20]]), &[21]).map(byte), [234, 234, 234, 255]);
    let key = [[0, 9], [0, 9], [5, 5]];
    assert_eq!(one(&spec(1, 1, 8), ColorSpec::Rgb, Some(&key), &[1, 2, 5]), [0.0; 4]);
    assert_eq!(one(&spec(1, 1, 8), ColorSpec::Rgb, Some(&key), &[1, 2, 6]).map(byte), [1, 2, 6, 255]);
}

#[test]
fn indices_are_converted_before_averaging() {
    // Índices 0 y 2 a partes iguales; el 1 es un color trampa.
    let cs =
        ColorSpec::Indexed { base: Box::new(ColorSpec::Rgb), hival: 2, table: vec![255, 0, 0, 0, 255, 0, 0, 0, 255] };
    let raw: Vec<u32> = (0..200 * 200).map(|i| (i % 200 + i / 200) as u32 % 2 * 2).collect();
    let m = Matrix::new(20.0, 0.0, 0.0, 20.0, 10.0, 10.0);
    let img = Image::new(
        feed(Rows::color(&spec(200, 200, 2), &space(cs), None, &at(m)).unwrap(), &pack(&raw, 200, 2)),
        None,
        None,
    );
    close(row(&img, 20, 20, 1)[0], [0.5, 0.0, 0.5, 1.0], 1e-4, "ajedrez");
}

#[test]
fn masks_keep_their_own_resolution() {
    let full = Matrix::new(W as f64, 0.0, 0.0, -(W as f64), 0.0, W as f64);
    let color = |key: Option<&[[u32; 2]]>| {
        feed(Rows::color(&spec(2, 2, 8), &space(ColorSpec::Gray), key, &at(full)).unwrap(), &[51, 204, 204, 51])
    };
    // Bandas de 3 muestras de 120: con la imagen a 2×2 no caben.
    let bands: Vec<u32> = (0..120 * 120).map(|i| (i % 120 / 3 % 2) as u32).collect();
    let mask = |bits: u8, kind, decode: Option<Vec<f64>>| {
        let max = (1u32 << bits) - 1;
        let data = pack(&bands.iter().map(|v| v * max).collect::<Vec<_>>(), 120, bits);
        feed(Rows::mask(&ImageSpec { decode, ..spec(120, 120, bits) }, kind, &at(full)).unwrap(), &data)
    };
    // Píxel de 2 muestras: bandas llenas, vacías y a medias. Un 1 en /Mask tapa; en /SMask deja ver.
    let soft = [0.0, 0.5, 1.0];
    for (m, want) in [
        (mask(1, MaskKind::Stencil, None), soft.map(|v| 1.0 - v)),
        (mask(1, MaskKind::Stencil, Some(vec![1.0, 0.0])), soft),
        (mask(1, MaskKind::Soft, None), soft),
        (mask(4, MaskKind::Soft, None), soft),
        (mask(16, MaskKind::Soft, Some(vec![1.0, 0.0])), soft.map(|v| 1.0 - v)),
    ] {
        let img = Image::new(color(None), Some(m), None);
        assert!(!img.opaque());
        for (x, a) in want.into_iter().enumerate() {
            close(row(&img, x as i32, 5, 1)[0], [0.2 * a, 0.2 * a, 0.2 * a, a], 2e-5, "máscara");
        }
    }
    // El color tapado no mancha a su vecino al suavizar: el visible sale siempre a 0,8.
    let small = Matrix::new(7.0, 0.0, 0.0, -7.0, 0.0, 7.0);
    let keyed = Image::new(
        feed(
            Rows::color(&spec(2, 2, 8), &space(ColorSpec::Gray), Some(&[[51, 51]]), &at(small)).unwrap(),
            &[51, 204, 204, 51],
        ),
        None,
        None,
    );
    for p in pixels(&keyed).iter().filter(|p| p[3] > 0.01) {
        assert!((p[0] / p[3] - 0.8).abs() < 1e-4, "{p:?}");
    }
    assert!(!keyed.opaque() && !Image::new(color(Some(&[[51, 51]])), None, None).opaque());
}

#[test]
fn matte_and_stencil() {
    let mut r = Rng(8);
    let (n, matte) = (50, [0.9, 0.1, 0.4]);
    let m = Matrix::new(25.0, 0.0, 0.0, 25.0, 3.0, 3.0);
    let color: Vec<[f64; 3]> = (0..n * n).map(|_| [r.unit(), r.unit(), r.unit()]).collect();
    let alpha: Vec<u32> = (0..n * n).map(|_| r.below(256) as u32).collect();
    let mixed: Vec<u32> = (0..n * n * 3)
        .map(|i| {
            let (a, k) = (alpha[i / 3] as f64 / 255.0, matte[i % 3]);
            ((k + a * (color[i / 3][i % 3] - k)) * 65535.0).round() as u32
        })
        .collect();
    let base =
        feed(Rows::color(&spec(n, n, 16), &space(ColorSpec::Rgb), None, &at(m)).unwrap(), &pack(&mixed, n * 3, 16));
    let mask = feed(Rows::mask(&spec(n, n, 8), MaskKind::Soft, &at(m)).unwrap(), &pack(&alpha, n, 8));
    let img = Image::new(base, Some(mask), Some(matte.map(|v| v as f32)));
    // Cada píxel son 2×2 muestras: la media de α·c, exacta aunque los colores ya vinieran mezclados.
    for (x, got) in row(&img, 3, 10, 25).into_iter().enumerate() {
        let mut want = [0.0; 4];
        for k in 0..4 {
            let i = (n - 1 - (2 * 7 + k / 2)) * n + 2 * x + k % 2;
            let a = alpha[i] as f64 / 255.0;
            (0..3).for_each(|c| want[c] += 0.25 * a * color[i][c]);
            want[3] += 0.25 * a;
        }
        close(got, want, 5e-5, "matte");
    }
    // Estarcido: 0 pinta; la tinta puede ser cualquier pintura.
    struct Stripes;
    impl Paint for Stripes {
        fn row(&self, x: i32, y: i32, out: &mut [Rgba]) {
            out.iter_mut()
                .enumerate()
                .for_each(|(i, o)| *o = [(x + i as i32) as f32 / 100.0, y as f32 / 100.0, 0.0, 1.0]);
        }
    }
    let full = Matrix::new(W as f64, 0.0, 0.0, W as f64, 0.0, 0.0);
    let make = |ink: Arc<dyn Paint>, decode| {
        let s = ImageSpec { decode, ..spec(2, 1, 1) };
        Stencil::new(feed(Rows::mask(&s, MaskKind::Stencil, &at(full)).unwrap(), &[0b0100_0000]), ink)
    };
    let s = make(Arc::new(Solid([0.2, 0.3, 0.4, 1.0])), None);
    assert_eq!((row(&s, 10, 9, 1)[0], row(&s, 50, 9, 1)[0]), ([0.2, 0.3, 0.4, 1.0], [0.0; 4]));
    let s = make(Arc::new(Stripes), Some(vec![1.0, 0.0]));
    assert_eq!((row(&s, 10, 9, 1)[0], row(&s, 50, 9, 1)[0]), ([0.0; 4], [0.5, 0.09, 0.0, 1.0]));
    assert!(Rows::mask(&spec(2, 2, 8), MaskKind::Stencil, &at(full)).is_err());
}

#[test]
fn same_bits_in_any_chunks_and_areas() {
    let mut r = Rng(4);
    let turn = |k: f64| Matrix::new(0.8 * k, 0.6 * k, -0.6 * k, 0.8 * k, 24.0, 1.0);
    for (case, m) in [
        Matrix::new(50.3, 0.0, 0.0, -41.7, 2.2, 51.1),
        Matrix::new(0.0, 33.0, 57.0, 1e-9, 1.1, 5.0),
        turn(38.0),
        Matrix::new(500.0, 0.0, 0.0, -900.0, -200.0, 500.0),
        turn(700.0),
    ]
    .into_iter()
    .enumerate()
    {
        let (w, h) = (173, 211);
        let data = pack(&(0..w * h * 3).map(|_| r.below(256) as u32).collect::<Vec<_>>(), w * 3, 8);
        let s = spec(w, h, 8);
        let new = |area| {
            Rows::color(&s, &space(ColorSpec::Rgb), Some(&[[0, 90], [0, 255], [0, 255]]), &Place { ctm: m, area })
                .unwrap()
        };
        let whole = Image::new(feed(new(AREA), &data), None, None);
        // Fuera de la caja de la imagen no hay nada que respetar.
        let seen = gr_base::Rect { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 }.transform(&m).pixels(AREA);
        let mut rows = new(AREA);
        let (need, mut at) = (rows.needed(), 0);
        if case % 2 == 0 {
            rows.skip(need.start);
            at = need.start * rows.stride();
        }
        while at < data.len() {
            let n = (1 + r.below(2500)).min(data.len() - at);
            rows.push(&data[at..at + n]).unwrap();
            at += n;
        }
        assert_eq!(pixels(&Image::new(rows.finish(), None, None)), pixels(&whole), "{case}");
        for a in [IRect::new(0, 10, 60, 17), IRect::new(20, 25, 41, 47)] {
            let part = Image::new(feed(new(a), &data), None, None);
            let a = a.intersect(seen);
            for y in a.y0..a.y1 {
                assert_eq!(row(&part, a.x0, y, a.width()), row(&whole, a.x0, y, a.width()), "{case} {y}");
            }
        }
        split_rows(&whole, 120, -4..70, &mut r);
    }
}

#[test]
fn truncated_and_impossible() {
    let m = Matrix::new(50.0, 0.0, 0.0, -50.0, 0.0, 50.0);
    // Faltan filas: lo que llegó se ve y el resto es transparente.
    let img = Image::new(
        feed(Rows::color(&spec(100, 100, 8), &space(ColorSpec::Gray), None, &at(m)).unwrap(), &[255; 5050]),
        None,
        None,
    );
    assert!(!img.opaque());
    assert_eq!((row(&img, 5, 24, 1)[0], row(&img, 5, 25, 1)[0]), ([1.0; 4], [0.0; 4]));
    // Medidas imposibles con cuatro bytes de datos.
    for (w, h) in [(1 << 31, 1 << 31), (1 << 31, 1), (1, 1 << 31)] {
        for bits in [1, 16] {
            let r = Rows::color(&spec(w, h, bits), &space(ColorSpec::Cmyk), None, &at(m)).unwrap();
            assert_eq!(pixels(&Image::new(feed(r, &[1, 2, 3, 4]), None, None)).len(), W * W);
        }
    }
    let new = |w, h, bits| Rows::color(&spec(w, h, bits), &space(ColorSpec::Gray), None, &at(m)).is_err();
    assert!(new(0, 1, 8) && new(1, 0, 8) && new(1, 1, 3) && new(usize::MAX, 1, 8));
    // Matriz singular, o imagen fuera del área.
    for m in [Matrix::new(5.0, 5.0, 5.0, 5.0, 0.0, 0.0), Matrix::new(5.0, 0.0, 0.0, 5.0, 900.0, 0.0)] {
        let img = Image::new(
            feed(Rows::color(&spec(1, 1, 8), &space(ColorSpec::Gray), None, &at(m)).unwrap(), &[9]),
            None,
            None,
        );
        assert!(!img.opaque() && pixels(&img).iter().all(|p| *p == [0.0; 4]));
    }
}

/// Entera, en trozos y con cada fila por su lado: los mismos bits. Reducida, ampliada, del revés, tumbada y girada.
/// Una imagen pequeña convertida por adelantado da lo mismo que convertirla cada vez, y cuesta lo mismo: lo que se cobra
/// no puede depender de qué imágenes le dio tiempo a convertir a otro hilo.
#[test]
fn converted_image_matches_the_original() {
    let mut r = Rng(31);
    let mut some = 0;
    for case in 0..40 {
        let cs = space([ColorSpec::Gray, ColorSpec::Rgb, ColorSpec::Cmyk][case % 3].clone());
        let (w, h) = (1 + r.below(60), 1 + r.below(60));
        let decode = (case % 4 == 0).then(|| [0.9, 0.2].repeat(cs.comps()));
        let s = ImageSpec { decode, ..spec(w, h, [8, 4, 16][case / 3 % 3]) };
        let (sx, sy) = (r.range(5.0, 160.0), r.range(5.0, 160.0));
        let place = at(straight(&mut r, sx, sy));
        let rows = Rows::color(&s, &cs, None, &place).unwrap();
        let data = r.bytes(rows.stride() * h);
        let Some(ready) = gr_paint::converted(&s, &cs, &data).unwrap() else { continue };
        some += 1;
        let done = Rows::done(&s, &place).unwrap();
        assert_eq!(rows.bytes(data.len()), done.bytes(ready.len()), "{case}");
        assert_eq!(rows.work(data.len() as u64), done.work(data.len() as u64), "{case}");
        let plain = Image::new(rows.whole(&Arc::new(data)).unwrap(), None, None);
        let ready = Image::new(done.whole(&Arc::new(ready)).unwrap(), None, None);
        assert_eq!(pixels(&plain), pixels(&ready), "{case}");
    }
    assert!(some > 10);
}

#[test]
fn whole_image_matches_loose_rows() {
    let mut r = Rng(9);
    let spaces = [ColorSpec::Gray, ColorSpec::Rgb, ColorSpec::Cmyk];
    for case in 0..60 {
        let bits = [8, 1, 8, 16, 8, 2][case % 6];
        let cs = space(spaces[case / 2 % 3].clone());
        let (w, h) = (1 + r.below(130), 1 + r.below(130));
        let (sx, sy) = (r.range(5.0, 60.0), r.range(5.0, 60.0));
        let zoom = [1.0, 7.0][case / 3 % 2];
        let m = match case % 7 {
            6 => Matrix::new(sx, 0.4 * sy, -0.4 * sx, sy, 20.0, 1.0),
            _ => straight(&mut r, sx, sy).then(&Matrix::new(zoom, 0.0, 0.0, zoom, 0.0, 0.0)),
        };
        let s = ImageSpec { interpolate: case % 5 == 0, ..spec(w, h, bits) };
        let new = || Rows::color(&s, &cs, None, &at(m)).unwrap();
        let data = r.bytes(new().stride() * h);
        let whole = Image::new(new().whole(&Arc::new(data.clone())).unwrap(), None, None);
        let mut loose = new();
        loose.reserve().unwrap();
        let mut order: Vec<usize> = (0..h).collect();
        (1..h).for_each(|i| order.swap(i, r.below(i + 1)));
        order
            .iter()
            .for_each(|&y| loose.merge(loose.slab(y, &data[y * loose.stride()..][..loose.stride()], loose.stride())));
        let loose = Image::new(loose.finish(), None, None);
        assert_eq!(pixels(&whole), pixels(&loose), "{case}");
        assert_eq!(whole.opaque(), loose.opaque(), "{case}");
        split_rows(&whole, 120, -4..70, &mut r);
        let mask = |rows: Rows<1>, whole: bool| {
            let data = &data[..rows.stride() * h];
            let plane = if whole { rows.whole(&Arc::new(data.to_vec())).unwrap() } else { feed(rows, data) };
            pixels(&Stencil::new(plane, Arc::new(Solid([1.0; 4]))))
        };
        let new = || Rows::mask(&s, MaskKind::Soft, &at(m)).unwrap();
        assert_eq!(mask(new(), true), mask(new(), false), "{case}");
    }
}

/// Las tablas de color frente a la conversión exacta, que es la que se usa cuando hay `/Mask` por color.
#[test]
fn color_tables_match_the_exact_conversion() {
    let mut r = Rng(10);
    let m = [[0.60974, 0.31111, 0.01947], [0.20528, 0.62567, 0.06087], [0.14919, 0.06322, 0.74457]];
    let icc = |g: f64| ColorSpec::Icc {
        n: 3,
        profile: icc(&[curv(1, |_| g), curv(300, |x| x * x), para(0, &[1.8])], &m),
        range: None,
        alternate: None,
    };
    let white = [0.95, 1.0, 1.08];
    let cal = ColorSpec::CalRgb {
        white,
        gamma: [1.0, 2.2, 3.0],
        matrix: [0.41, 0.21, 0.02, 0.36, 0.72, 0.12, 0.18, 0.07, 0.95],
    };
    for (cs, n) in [(icc(2.2), 3), (icc(1.0), 3), (cal, 3), (ColorSpec::Cmyk, 4)] {
        for decode in [None, Some([1.0, 0.0, 0.2, 0.7, 0.0, 1.0, -0.5, 1.5][..2 * n].to_vec())] {
            let s = ImageSpec { decode, ..spec(64, 64, 8) };
            let data = r.bytes(64 * 64 * n);
            let place = at(Matrix::new(64.0, 0.0, 0.0, -64.0, 0.0, 64.0));
            let draw = |key: Option<&[[u32; 2]]>| {
                pixels(&Image::new(feed(Rows::color(&s, &space(cs.clone()), key, &place).unwrap(), &data), None, None))
            };
            for (a, b) in draw(None).iter().zip(draw(Some(&[[256, 256]; 4]))) {
                assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.2 / 255.0), "{a:?} {b:?}");
            }
        }
    }
}

/// Una imagen con menos muestras que entradas tendría su tabla no la hace, y da lo mismo que con ella.
#[test]
fn small_deep_masks_need_no_table() {
    let full = Matrix::new(W as f64, 0.0, 0.0, W as f64, 0.0, 0.0);
    for v in [0, 1, 77, 32768, 65534, 65535] {
        for decode in [None, Some(vec![1.0, 0.0]), Some(vec![0.2, 0.7]), Some(vec![-3.0, 5.0])] {
            let read = |side: usize| {
                let s = ImageSpec { decode: decode.clone(), ..spec(side, side, 16) };
                let rows = Rows::mask(&s, MaskKind::Soft, &at(full)).unwrap();
                let tables = rows.work(0) - 900 - 8 * rows.needed().len() as u64;
                let mask = feed(rows, &pack(&vec![v; side * side], side, 16));
                (tables, pixels(&Stencil::new(mask, Arc::new(Solid([1.0; 4])))))
            };
            let (small, large) = (read(1), read(257));
            assert!((small.0, large.0) == (0, 1 << 15) && small.1 == large.1, "{v} {decode:?}");
        }
    }
}

/// Con menos de ocho bits se paga por muestra y no por byte, salvo si salen ocho a la vez: las de un bit en un canal.
#[test]
fn packed_samples_are_paid_one_by_one() {
    let full = Matrix::new(W as f64, 0.0, 0.0, W as f64, 0.0, 0.0);
    let palette = |hival| ColorSpec::Indexed { base: Box::new(ColorSpec::Rgb), hival, table: (0..48).collect() };
    let cost = |bits: u8, cs: ColorSpec| {
        let rows = Rows::color(&spec(1000, 1000, bits), &space(cs), None, &at(full)).unwrap();
        rows.work(6_000_000) - rows.work(0)
    };
    assert_eq!([1, 2, 4, 8].map(|b| cost(b, palette((1 << b.min(4)) - 1))), [8, 4, 2, 1].map(|n| n * 1_000_000));
    assert_eq!([1, 2, 4, 8].map(|b| cost(b, ColorSpec::Gray)), [1, 4, 2, 1].map(|n| n * 1_000_000));
}

/// Quedarse con la imagen como viene, y con las tablas para leerla, solo si ocupa menos que lo que se ve de ella.
#[test]
fn enlarged_images_hold_the_least() {
    let hold = |side: usize, size: f64, area: i32| {
        let place = Place { ctm: Matrix::new(size, 0.0, 0.0, size, 0.0, 0.0), area: IRect::new(0, 0, area, area) };
        let s = ImageSpec { decode: Some(vec![1.0, 0.0]), ..spec(side, side, 8) };
        Rows::color(&s, &space(ColorSpec::Gray), None, &place).unwrap().bytes(side * side)
    };
    assert!(hold(1, 9.0, 1000) < 1024, "{}", hold(1, 9.0, 1000));
    assert!(hold(3000, 9000.0, 20) < 20_000, "{}", hold(3000, 9000.0, 20));
}
