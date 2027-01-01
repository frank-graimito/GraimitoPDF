mod common;
use common::*;
use gr_paint::{ColorSpace, ColorSpec, Defaults};

const SRGB_D50: [[f64; 3]; 3] =
    [[0.4360747, 0.2225045, 0.0139322], [0.3850649, 0.7168786, 0.0971045], [0.1430804, 0.0606169, 0.7141733]];
const D65: [f64; 3] = [0.9505, 1.0, 1.089];

fn levels(c: [f32; 3]) -> [i32; 3] {
    c.map(|v| (255.0 * v + 0.5).floor() as i32)
}
fn oetf(v: f64) -> f64 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.0031308 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}
fn eotf(v: f64) -> f64 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}
fn close(a: [f32; 3], b: [f64; 3], tol: f64, what: &str) {
    assert!((0..3).all(|i| (a[i] as f64 - b[i]).abs() <= tol), "{what}: {a:?} {b:?}");
}
/// XYZ (blanco D65) → sRGB, sin tablas.
fn naive(x: f64, y: f64, z: f64) -> [f64; 3] {
    [
        oetf(3.2404542 * x - 1.5371385 * y - 0.4985314 * z),
        oetf(-0.9692660 * x + 1.8760108 * y + 0.0415560 * z),
        oetf(0.0556434 * x - 0.2040259 * y + 1.0572252 * z),
    ]
}
fn boxed(s: ColorSpec) -> Box<ColorSpec> {
    Box::new(s)
}
fn adobe(alternate: Option<ColorSpec>, cut: usize) -> ColorSpec {
    let m = [[0.60974, 0.31111, 0.01947], [0.20528, 0.62567, 0.06087], [0.14919, 0.06322, 0.74457]];
    let mut profile = icc(&[curv(1, |_| 2.2), curv(1, |_| 2.2), curv(1, |_| 2.2)], &m);
    profile.truncate(profile.len() - cut);
    ColorSpec::Icc { n: 3, profile, range: None, alternate: alternate.map(Box::new) }
}

fn every_space() -> Vec<ColorSpace> {
    let lab = ColorSpec::Lab { white: D65, range: [-100.0, 100.0, -90.0, 110.0] };
    let table: Vec<u8> = (0..=255u8).flat_map(|i| [i, 255 - i, i.wrapping_mul(7)]).collect();
    [
        ColorSpec::Gray,
        ColorSpec::Rgb,
        ColorSpec::Cmyk,
        ColorSpec::CalGray { white: D65, gamma: 1.8 },
        ColorSpec::CalRgb {
            white: D65,
            gamma: [2.2, 1.8, 1.0],
            matrix: [0.41, 0.21, 0.02, 0.36, 0.72, 0.12, 0.18, 0.07, 0.95],
        },
        lab.clone(),
        adobe(None, 0),
        ColorSpec::Indexed { base: boxed(lab), hival: 200, table: table.clone() },
        ColorSpec::Indexed { base: boxed(ColorSpec::Cmyk), hival: 9, table },
        ColorSpec::Separation {
            name: b"Tinta".to_vec(),
            alternate: boxed(ColorSpec::Cmyk),
            tint: ramp([0.0, 1.0], &[0.0; 4], &[0.1, 0.9, 0.4, 0.2], 1.3),
        },
        ColorSpec::Separation {
            name: b"All".to_vec(),
            alternate: boxed(ColorSpec::Gray),
            tint: ramp([0.0, 1.0], &[0.0], &[1.0], 1.0),
        },
        // Falla (raíz de negativo) en parte de los puntos: no puede arrastrar a los vecinos.
        ColorSpec::DeviceN {
            names: vec![b"A".to_vec(), b"None".to_vec()],
            alternate: boxed(ColorSpec::Rgb),
            tint: calc(&[0.0, 1.0, 0.0, 1.0], 3, "{ 1 index 0.3 sub sqrt 3 1 roll }"),
        },
    ]
    .into_iter()
    .map(space)
    .collect()
}

#[test]
fn conformance_values() {
    let rgb = |c: [f64; 3]| ramp([0.0, 1.0], &[1.0; 3], &c, 1.0);
    let sep = space(ColorSpec::Separation {
        name: b"n".to_vec(),
        alternate: boxed(ColorSpec::Rgb),
        tint: rgb([230.0 / 255.0, 120.0 / 255.0, 20.0 / 255.0]),
    });
    assert_eq!(levels(sep.to_rgb(&[1.0])), [230, 120, 20]);
    assert_eq!(sep.initial(), [1.0]);
    let lab = space(ColorSpec::Lab { white: D65, range: [-100.0, 100.0, -100.0, 100.0] });
    assert_eq!(levels(lab.to_rgb(&[60.0, 0.0, 0.0])), [145; 3]);
    let palette = (0..8).flat_map(|i| [i * 10, 200 - i, i]).collect();
    let idx = space(ColorSpec::Indexed { base: boxed(ColorSpec::Rgb), hival: 7, table: palette });
    for (v, want) in [(-3.0, 0), (17.0, 7), (3.4, 3), (3.5, 4), (f64::NAN, 0), (f64::INFINITY, 7)] {
        assert_eq!(levels(idx.to_rgb(&[v])), [want * 10, 200 - want, want]);
    }
    assert_eq!(idx.decode(4), [[0.0, 15.0]]);
    let cmyk = space(ColorSpec::Cmyk);
    assert_eq!(cmyk.initial(), [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(levels(cmyk.to_rgb(&[0.0; 4])), [255; 3]);
    assert_eq!(levels(cmyk.to_rgb(&[0.0, 0.0, 0.0, 1.0])), [35, 31, 32]);
    assert_eq!(levels(cmyk.to_rgb(&[1.0; 4])), [0; 3]);
    // Un nodo de la tabla y mezclas de dentro, calculadas aparte con numpy.
    for (c, want) in [
        ([0.5, 0.0, 0.0, 0.0], [109.0, 207.0, 246.0]),
        ([0.3, 0.6, 0.1, 0.4], [121.6, 80.0, 113.0]),
        ([0.9, 0.45, 0.77, 0.2], [24.0, 100.4, 78.48]),
        ([0.05, 0.02, 0.97, 0.61], [121.72, 116.72, 5.52]),
    ] {
        close(cmyk.to_rgb(&c), want.map(|v| v / 255.0), 2e-4, "cmyk");
    }
    assert_eq!(levels(space(ColorSpec::Gray).to_rgb(&[f64::NAN])), [0; 3]);
}

#[test]
fn against_naive_formulas() {
    let mut r = Rng(7);
    let w = D65;
    let cal = space(ColorSpec::CalRgb {
        white: w,
        gamma: [2.2, 1.8, 1.0],
        matrix: [0.41, 0.21, 0.02, 0.36, 0.72, 0.12, 0.18, 0.07, 0.95],
    });
    let lab = space(ColorSpec::Lab { white: w, range: [-100.0, 100.0, -100.0, 100.0] });
    let icc = space(adobe(None, 0));
    let gray = space(ColorSpec::CalGray { white: [0.9, 1.0, 0.7], gamma: 1.8 });
    for _ in 0..20_000 {
        let v = [r.unit(), r.unit(), r.unit()];
        let [a, b, c] = [v[0].powf(2.2), v[1].powf(1.8), v[2]];
        let xyz = [0.41 * a + 0.36 * b + 0.18 * c, 0.21 * a + 0.72 * b + 0.07 * c, 0.02 * a + 0.12 * b + 0.95 * c];
        close(cal.to_rgb(&v), naive(xyz[0], xyz[1], xyz[2]), 2e-3, "CalRGB");
        let [l, a, b] = [100.0 * v[0], 200.0 * v[1] - 100.0, 200.0 * v[2] - 100.0];
        let g = |t: f64| if t > 6.0 / 29.0 { t.powi(3) } else { 108.0 / 841.0 * (t - 4.0 / 29.0) };
        let m = (l + 16.0) / 116.0;
        let xyz = [w[0] * g(m + a / 500.0), g(m), w[2] * g(m - b / 200.0)];
        close(lab.to_rgb(&[l, a, b]), naive(xyz[0], xyz[1], xyz[2]), 2e-3, "Lab");
        // Adobe RGB (1998), en D65 directamente.
        let [a, b, c] = v.map(|t| t.powf(2.19921875));
        let xyz = [
            0.5767309 * a + 0.1855540 * b + 0.1881852 * c,
            0.2973769 * a + 0.6273491 * b + 0.0752741 * c,
            0.0270343 * a + 0.0706872 * b + 0.9911085 * c,
        ];
        close(icc.to_rgb(&v), naive(xyz[0], xyz[1], xyz[2]), 4e-3, "ICC");
        close(gray.to_rgb(&v[..1]), [oetf(v[0].powf(1.8)); 3], 1e-4, "CalGray");
    }
}

#[test]
fn icc_profiles() {
    // sRGB, con curva paramétrica o con tabla, es DeviceRGB bit a bit.
    let p = [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045];
    let mut r = Rng(3);
    for curve in [para(3, &p), curv(1024, eotf)] {
        let s = space(ColorSpec::Icc {
            n: 3,
            profile: icc(&vec![curve.clone(); 3], &SRGB_D50),
            range: None,
            alternate: None,
        });
        let g = space(ColorSpec::Icc { n: 1, profile: icc(&[curve], &[]), range: None, alternate: None });
        for _ in 0..100 {
            let v = [r.unit(), r.unit(), r.unit()];
            assert_eq!(s.to_rgb(&v), v.map(|v| v as f32));
            assert_eq!(g.to_rgb(&v), [v[0] as f32; 3]);
        }
    }
    let g = space(ColorSpec::Icc { n: 1, profile: icc(&[para(0, &[1.0])], &[]), range: None, alternate: None });
    close(g.to_rgb(&[0.5]), [oetf(0.5); 3], 1e-4, "gris lineal");
    // Cortado por cualquier sitio: al alternativo, y sin él, al de dispositivo.
    let full = match adobe(None, 0) {
        ColorSpec::Icc { profile, .. } => profile.len(),
        _ => unreachable!(),
    };
    let lab = ColorSpec::Lab { white: D65, range: [0.0, 1.0, 0.0, 1.0] };
    for cut in 1..full {
        assert_eq!(space(adobe(None, cut)).to_rgb(&[0.2, 0.5, 0.7]), [0.2, 0.5, 0.7]);
    }
    assert_eq!(space(adobe(Some(lab.clone()), 9)).to_rgb(&[1.0; 3]), space(lab).to_rgb(&[1.0; 3]));
    assert_eq!(space(adobe(Some(ColorSpec::Gray), 9)).to_rgb(&[1.0, 0.0, 0.0]), [1.0, 0.0, 0.0]);
    let four = ColorSpec::Icc { n: 4, profile: vec![0; 200], range: None, alternate: None };
    assert_eq!(levels(space(four).to_rgb(&[0.0, 0.0, 0.0, 1.0])), [35, 31, 32]);
    assert!(
        ColorSpace::new(&ColorSpec::Icc { n: 2, profile: vec![], range: None, alternate: None }, &Defaults::default())
            .is_err()
    );
}

#[test]
fn defaults_none_and_nesting() {
    let lab = ColorSpec::Lab { white: D65, range: [-1.0, 1.0, -1.0, 1.0] };
    let d = Defaults {
        gray: Some(ColorSpec::CalGray { white: D65, gamma: 1.0 }),
        rgb: Some(lab),
        cmyk: Some(ColorSpec::Rgb),
    };
    let make = |s: &ColorSpec| ColorSpace::new(s, &d).unwrap();
    close(make(&ColorSpec::Gray).to_rgb(&[0.5]), [oetf(0.5); 3], 1e-4, "DefaultGray");
    let idx = ColorSpec::Indexed { base: boxed(ColorSpec::Rgb), hival: 0, table: vec![153, 128, 128] };
    assert_eq!(levels(make(&idx).to_rgb(&[0.0])), [145; 3]);
    // Un Default con otro número de componentes no sirve.
    assert_eq!(levels(make(&ColorSpec::Cmyk).to_rgb(&[0.0, 0.0, 0.0, 1.0])), [35, 31, 32]);
    let tint = ramp([0.0, 1.0], &[0.0], &[1.0], 1.0);
    let sep = |name: &[u8]| ColorSpec::Separation {
        name: name.to_vec(),
        alternate: boxed(ColorSpec::Gray),
        tint: tint.clone(),
    };
    close(make(&sep(b"X")).to_rgb(&[0.5]), [oetf(0.5); 3], 1e-4, "alternativo");
    // /All, por su alternativo, como los demás lectores (§8.6.6.4 dice que no se mire).
    assert_eq!(make(&sep(b"All")).to_rgb(&[0.25]), make(&sep(b"X")).to_rgb(&[0.25]));
    assert!(!make(&sep(b"None")).marks() && make(&sep(b"All")).marks());
    // Una función con menos salidas que componentes el alternativo: a toda tinta, negro, y sin tinta, blanco.
    let short = ColorSpec::Separation { name: b"All".to_vec(), alternate: boxed(ColorSpec::Cmyk), tint: tint.clone() };
    let short = make(&short);
    assert_eq!((levels(short.to_rgb(&[1.0])), levels(short.to_rgb(&[0.0]))), ([0; 3], [255; 3]));
    let mut deep = ColorSpec::Gray;
    for _ in 0..40 {
        deep = ColorSpec::Separation { name: b"X".to_vec(), alternate: boxed(deep), tint: tint.clone() };
    }
    assert!(ColorSpace::new(&deep, &d).is_err());
}

#[test]
fn rows_match_single_colors() {
    let mut r = Rng(11);
    for (k, cs) in every_space().iter().enumerate() {
        let range = cs.decode(8);
        let cols: Vec<Vec<f64>> = range
            .iter()
            .map(|&[a, b]| (0..700).map(|_| r.range(a - 0.1 * (b - a), b + 0.1 * (b - a))).collect())
            .collect();
        let whole = |a: usize, b: usize| {
            let mut out = vec![[0.0; 3]; b - a];
            cs.convert(&cols.iter().map(|c| &c[a..b]).collect::<Vec<_>>(), &mut out);
            out
        };
        let all = whole(0, 700);
        assert_eq!(all, [whole(0, 3), whole(3, 400), whole(400, 700)].concat(), "{k}");
        for (i, want) in all.iter().enumerate() {
            assert_eq!(cs.to_rgb(&cols.iter().map(|c| c[i]).collect::<Vec<_>>()), *want, "{k}");
            assert!(want.iter().all(|v| (0.0..=1.0).contains(v)), "{k} {want:?}");
        }
    }
}

#[test]
fn icc_lab_and_initial_ink() {
    let mut profile = vec![0; 128];
    profile[16..20].copy_from_slice(b"Lab ");
    profile[36..40].copy_from_slice(b"acsp");
    let lab = space(ColorSpec::Icc { n: 3, profile, range: None, alternate: None });
    assert_eq!(lab.decode(8), [[0., 100.], [-128., 127.], [-128., 127.]]);
    let gray = levels(lab.to_rgb(&[50., 0., 0.]));
    assert!(gray.iter().all(|n| (118..=119).contains(n)));
    let four = ColorSpec::Icc {
        n: 4,
        profile: Vec::new(),
        range: Some(vec![0.1, 1., 0., 1., 0., 1., 0., 1.]),
        alternate: None,
    };
    assert_eq!(space(four.clone()).initial(), [0.1, 0., 0., 0.]);
    let defaults = Defaults { cmyk: Some(four), ..Defaults::default() };
    assert_eq!(ColorSpace::new(&ColorSpec::Cmyk, &defaults).unwrap().initial(), [0., 0., 0., 1.]);
}
