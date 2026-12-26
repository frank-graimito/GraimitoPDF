use gr_base::{Coverage, FULL, IRect, Paint, Rgba, Solid, Span};
use gr_comp::{Blend, Cmyk, Group, Layer, Mask, Mode, Space, paint, product, resolve, union};

const UNIT: IRect = IRect::new(0, 0, 1, 1);
const RED: Solid = Solid([1., 0., 0., 1.]);
const BLUE: Solid = Solid([0., 0., 1., 1.]);

fn dense(area: IRect, mut f: impl FnMut(i32, i32) -> f32) -> Coverage {
    let mut c = Coverage::full(area);
    for (s, y) in c.spans.iter_mut().zip(area.y0..area.y1) {
        s.at = c.values.len() as u32;
        c.values.extend((area.x0..area.x1).map(|x| f(x, y)));
    }
    c
}

struct Gradient;
impl Paint for Gradient {
    fn row(&self, x: i32, y: i32, out: &mut [Rgba]) {
        for (i, p) in out.iter_mut().enumerate() {
            *p = [(x + i as i32).rem_euclid(97) as f32 / 97., y.rem_euclid(79) as f32 / 79., 0.6, 1.];
        }
    }
    fn opaque(&self) -> bool {
        true
    }
}

fn page(rows: i32, k: i32) -> Vec<u8> {
    let page = IRect::new(-8 * k, -3 * k, 72 * k, 68 * k);
    let bounds = IRect::new(-4 * k, -2 * k, 68 * k, 99 * k);
    let clip = dense(page, |x, y| (x + y).rem_euclid(9) as f32 / 8.);
    let figure = dense(bounds, |x, y| (x - y).rem_euclid(7) as f32 / 6.);
    let lines: Vec<_> = (page.y0..page.y1).step_by((rows * k) as usize).collect();
    let full = Coverage::full(page);
    // Dos bandas por tarea para probar también la reutilización.
    gr_base::pool::map(lines.len().div_ceil(2), |i| {
        let mut dst = Layer::default();
        let mut group = Layer::default();
        let mut inner = Layer::default();
        let mut out = Vec::new();
        for &y in lines[2 * i..].iter().take(2) {
            let area = IRect::new(page.x0, y, page.x1, (y + rows * k).min(page.y1));
            dst.reset(area).unwrap();
            paint(&mut dst, &full, None, &Gradient, &Blend::default()).unwrap();
            group.begin_group(&dst, bounds, Group { knockout: true, ..Group::default() }).unwrap();
            paint(&mut group, &figure, Some(&clip), &BLUE, &Blend { mode: Mode::Screen, ..Blend::default() }).unwrap();
            inner.begin_group(&group, page, Group { isolated: true, ..Group::default() }).unwrap();
            paint(&mut inner, &figure, None, &Gradient, &Blend::default()).unwrap();
            let mask = Mask::luminosity(&inner, [0.25; 3], &[1., 0.]).unwrap();
            group
                .end_group(
                    &inner,
                    &Blend { alpha: 0.7, soft_mask: Some(&mask), shape_alpha: true, mode: Mode::Multiply },
                )
                .unwrap();
            dst.end_group(&group, &Blend { mode: Mode::Color, ..Blend::default() }).unwrap();
            out.extend(resolve(&dst, k as usize).unwrap());
        }
        out
    })
    .concat()
}

#[test]
fn band_invariance() {
    for k in [1, 2, 4] {
        let expected = page(71, k);
        assert_eq!(expected.len(), 80 * 71 * 3);
        for rows in [1, 7, 64] {
            assert!(page(rows, k) == expected, "k={k}, filas={rows}");
        }
    }
}

#[test]
fn sparse_coverage() {
    let area = IRect::new(-3, -2, 6, 3);
    let a = Coverage {
        area,
        rows: vec![0, 0, 0, 2, 2, 2],
        spans: vec![Span { x: -2, len: 3, at: 0 }, Span { x: 2, len: 3, at: FULL }],
        values: vec![0.4, 0.5, 0.75],
    };
    let b = dense(IRect::new(-1, -1, 4, 2), |_, _| 0.5);
    for (add, c) in [(true, union(&a, &b).unwrap()), (false, product(&a, &b).unwrap())] {
        assert!(c.is_valid());
        for y in -3..4 {
            let (mut va, mut vb, mut v) = ([0.; 9], [0.; 9], [0.; 9]);
            a.dense_row(y, -3, &mut va);
            b.dense_row(y, -3, &mut vb);
            c.dense_row(y, -3, &mut v);
            for j in 0..9 {
                let expected = if add { (va[j] + vb[j]).min(1.) } else { va[j] * vb[j] };
                assert_eq!(v[j], expected);
            }
        }
        if !add {
            let mut l = Layer::new(area).unwrap();
            let mut other = Layer::new(area).unwrap();
            paint(&mut l, &a, Some(&b), &RED, &Blend::default()).unwrap();
            paint(&mut other, &c, None, &RED, &Blend::default()).unwrap();
            assert_eq!(l.pixels(), other.pixels());
        }
    }
    let edges = union(&dense(UNIT, |_, _| 0.3), &dense(UNIT, |_, _| 0.7)).unwrap();
    assert_eq!(edges, Coverage::full(UNIT));
}

#[test]
fn masks_and_knockout() {
    let c = Coverage::full(UNIT);
    let mut m = Layer::new(UNIT).unwrap();
    paint(&mut m, &c, None, &Solid([0., 0., 0., 0.25]), &Blend::default()).unwrap();
    let lum = Mask::luminosity(&m, [1.; 3], &[]).unwrap();
    let a = Mask::alpha(&m, &[1., 0.5, 0.]).unwrap();
    assert_eq!(lum.at(0, 0), 0.75);
    assert_eq!(lum.at(-1, 0), 1.);
    let product = lum.product(&a).unwrap();
    assert_eq!(product.at(0, 0), 0.5625);
    assert_eq!(product.at(1, 1), 1.);
    for shape_alpha in [true, false] {
        let mut group = Layer::default();
        group.begin_group(&m, UNIT, Group { isolated: true, knockout: true, ..Group::default() }).unwrap();
        paint(&mut group, &c, None, &RED, &Blend::default()).unwrap();
        paint(&mut group, &c, None, &BLUE, &Blend { alpha: 0., shape_alpha, ..Blend::default() }).unwrap();
        assert_eq!(group.rgba(0, 0), if shape_alpha { RED.0 } else { [0.; 4] });
    }
}

#[test]
fn spread_matches_explicit_mask() {
    let area = IRect::new(0, 0, 64, 4);
    let mut m = Layer::new(area).unwrap();
    let coverage = dense(area, |_, y| [0.0, 0.3, 1.0, 0.0][y as usize]);
    paint(&mut m, &coverage, None, &RED, &Blend::default()).unwrap();
    let mask = Mask::alpha(&m, &[]).unwrap();
    let spread = mask.spread(&[(2, 0), (3, 1), (4, 2), (-1, 1)], 64).unwrap();
    assert_eq!(spread.at(64, 1), 0.);
    assert_eq!(spread.at(63, 1), 0.3);
    let draw = |mask: &Mask, alpha| {
        let mut parent = Layer::new(area).unwrap();
        let mut child = Layer::default();
        paint(&mut parent, &Coverage::full(area), None, &BLUE, &Blend::default()).unwrap();
        child.begin_group(&parent, area, Group::default()).unwrap();
        paint(&mut child, &Coverage::full(area), None, &RED, &Blend::default()).unwrap();
        paint(&mut child, &Coverage::full(IRect::new(0, 2, 9, 3)), None, &BLUE, &Blend::default()).unwrap();
        parent.end_group(&child, &Blend { soft_mask: Some(mask), alpha, ..Blend::default() }).unwrap();
        parent.pixels().unwrap().to_vec()
    };
    for alpha in [0.7, 1.] {
        assert_eq!(draw(&spread, alpha), draw(&mask, alpha));
    }
}

#[test]
fn cmyk_channels() {
    // La tinta K reemplaza el mínimo común de CMY.
    let cmyk = Cmyk {
        from_rgb: |[r, g, b]| {
            let t = r.max(g).max(b);
            [t - r, t - g, t - b, 1. - t]
        },
        to_rgb: |[c, m, y, k]| [c, m, y].map(|v| 1. - v - k),
    };
    let c = Coverage::full(UNIT);
    let mut parent = Layer::new(UNIT).unwrap();
    let mut layer = Layer::default();
    for (mode, expected) in [
        (Mode::Normal, [0.5, 0.75, 0.75, 1.]),
        (Mode::Multiply, [0., 0.375, 0.375, 1.]),
        (Mode::Color, [0.25, 0.5, 0.5, 1.]),
        (Mode::Luminosity, [0.5, 0.75, 0.75, 1.]),
    ] {
        layer
            .begin_group(&parent, UNIT, Group { isolated: true, space: Space::Cmyk(cmyk), ..Group::default() })
            .unwrap();
        let paint_color = |layer: &mut Layer, p, mode| {
            paint(layer, &c, None, &Solid(p), &Blend { mode, ..Blend::default() }).unwrap()
        };
        paint_color(&mut layer, [0.25, 0.5, 0.5, 1.], Mode::Normal);
        paint_color(&mut layer, [0.5, 0.75, 0.75, 1.], mode);
        parent.end_group(&layer, &Blend::default()).unwrap();
        assert_eq!(parent.rgba(0, 0), expected);
    }
}

#[test]
fn resolve_and_limits() {
    let mut layer = Layer::new(IRect::new(0, 0, 2, 2)).unwrap();
    paint(&mut layer, &Coverage::full(IRect::new(0, 0, 2, 1)), None, &RED, &Blend::default()).unwrap();
    assert_eq!(resolve(&layer, 2).unwrap(), [255, 128, 128]);
    assert!(resolve(&layer, 0).is_err());
    assert!(resolve(&layer, 3).is_err());
    assert!(Layer::new(IRect::new(i32::MIN, i32::MIN, i32::MAX, i32::MAX)).is_err());
    let mut invalid = Coverage::full(UNIT);
    invalid.spans[0].at = 0;
    assert!(paint(&mut layer, &invalid, None, &RED, &Blend::default()).is_err());
    let mut empty = Layer::new(IRect::new(1, i32::MIN, 0, i32::MAX)).unwrap();
    empty.reset(UNIT).unwrap();
    assert_eq!(resolve(&empty, 1).unwrap(), [255; 3]);
}

#[test]
fn normal_fast_paths() {
    let area = IRect::new(-83, -1, 292, 2);
    let full = Coverage::full(area);
    let partial = dense(area, |x, y| (x - y).rem_euclid(51) as f32 / 50.);
    let translucent = Solid([0.26, 0.12, 0.41, 0.49]);
    let flat: &dyn Paint = &translucent;
    let mut fast = Layer::new(area).unwrap();
    let mut general = Layer::default();
    general.reset_with_shape(area).unwrap();
    for ink in [flat, &RED, &Gradient] {
        for c in [&full, &partial] {
            for alpha in [0., 0.43, 1.] {
                let b = Blend { alpha, ..Blend::default() };
                paint(&mut fast, c, None, ink, &b).unwrap();
                paint(&mut general, c, None, ink, &b).unwrap();
                assert!(fast.pixels() == general.pixels());
            }
        }
    }
    for alpha in [1., 0.37] {
        let mut group = Layer::default();
        group.begin_group(&general, area, Group { isolated: true, ..Group::default() }).unwrap();
        paint(&mut group, &partial, None, &Gradient, &Blend::default()).unwrap();
        let b = Blend { alpha, ..Blend::default() };
        fast.end_group(&group, &b).unwrap();
        general.end_group(&group, &b).unwrap();
        assert!(fast.pixels() == general.pixels());
    }
}

/// Colores opacos de 8 bits apilados sobre una capa nueva: el píxel que queda.
fn stack(colors: &[([u8; 3], Mode)]) -> Vec<u8> {
    let mut layer = Layer::new(UNIT).unwrap();
    for &([r, g, b], mode) in colors {
        let color = Solid([r as f32 / 255., g as f32 / 255., b as f32 / 255., 1.]);
        paint(&mut layer, &Coverage::full(UNIT), None, &color, &Blend { mode, ..Blend::default() }).unwrap();
    }
    resolve(&layer, 1).unwrap()
}

#[test]
fn rounding_does_not_flip_extremes() {
    // Un fondo que vale 1 − 1 ulp no es «distinto de blanco» para ColorBurn, ni 1 ulp «distinto de negro».
    let (white, black, red) = ([255; 3], [0; 3], [255, 0, 0]);
    assert_eq!(stack(&[(white, Mode::Normal), ([128; 3], Mode::Screen), (black, Mode::ColorBurn)]), white);
    assert_eq!(stack(&[(black, Mode::Normal), (red, Mode::Color), (white, Mode::ColorDodge)]), black);
    let gray = stack(&[([32, 56, 24], Mode::Normal), ([84, 48, 112], Mode::Multiply), (red, Mode::Saturation)]);
    assert_eq!(gray, [11; 3]);
}

#[test]
fn hostile_transfer_tables_and_backdrops() {
    let c = Coverage::full(UNIT);
    let mut black = Layer::new(UNIT).unwrap();
    paint(&mut black, &c, None, &Solid([0., 0., 0., 1.]), &Blend::default()).unwrap();
    let (inf, nan) = (f32::INFINITY, f32::NAN);
    for (table, v) in [([inf, 0.], 1.), ([1e38, -3e38], 1.), ([1., nan], 1.), ([0., inf], 0.), ([nan, 1.], 0.)] {
        assert_eq!(Mask::luminosity(&black, [0.; 3], &table).unwrap().at(0, 0), v, "{table:?}");
    }
    // La salida se recorta después de interpolar: TR = [0, 2] en 0,25 vale 0,5.
    let mut quarter = Layer::new(UNIT).unwrap();
    paint(&mut quarter, &c, None, &Solid([1., 1., 1., 0.25]), &Blend::default()).unwrap();
    assert_eq!(Mask::alpha(&quarter, &[0., 2.]).unwrap().at(0, 0), 0.5);
    // BC fuera de rango o infinito se recorta también en RGB.
    let mut half = Layer::new(UNIT).unwrap();
    paint(&mut half, &c, None, &Solid([0., 0., 0., 0.5]), &Blend::default()).unwrap();
    assert_eq!(Mask::luminosity(&half, [2.; 3], &[]).unwrap().at(0, 0), 0.5);
    let wild = Mask::luminosity(&black, [inf; 3], &[]).unwrap();
    assert_eq!((wild.at(0, 0), wild.at(5, 5)), (0., 1.));
}

#[test]
fn cmyk_masks_and_inherited_spaces() {
    // R = (1 − C)(1 − K) y su inversa con K máximo.
    let cmyk = Cmyk {
        from_rgb: |[r, g, b]| {
            let t = r.max(g).max(b);
            if t == 0. { [0., 0., 0., 1.] } else { [1. - r / t, 1. - g / t, 1. - b / t, 1. - t] }
        },
        to_rgb: |[c, m, y, k]| [c, m, y].map(|v| (1. - v) * (1. - k)),
    };
    // Grupo de máscara CMYK vacío: sin nada pintado vale lo mismo dentro que fuera de su caja (§11.5.3).
    let page = Layer::new(UNIT).unwrap();
    let mut group = Layer::default();
    group.begin_group(&page, UNIT, Group { isolated: true, space: Space::Cmyk(cmyk), ..Group::default() }).unwrap();
    let mask = Mask::luminosity(&group, [0.5, 0.25, 0.25], &[]).unwrap();
    assert_eq!(mask.at(0, 0), mask.at(9, 9));
    assert!((mask.at(0, 0) - 0.325).abs() < 1e-6, "{}", mask.at(0, 0));

    // Un grupo no aislado hereda el espacio del padre aunque declare otro (§11.7.2).
    let c = Coverage::full(UNIT);
    let mut page = Layer::new(UNIT).unwrap();
    paint(&mut page, &c, None, &Solid([0.5, 0.5, 0.5, 1.]), &Blend::default()).unwrap();
    group.begin_group(&page, UNIT, Group { space: Space::Cmyk(cmyk), ..Group::default() }).unwrap();
    paint(&mut group, &c, None, &Solid([0.8, 0.4, 0.4, 1.]), &Blend { mode: Mode::Multiply, ..Blend::default() })
        .unwrap();
    page.end_group(&group, &Blend::default()).unwrap();
    assert_eq!(resolve(&page, 1).unwrap(), [102, 51, 51]);
}

#[test]
fn repeated_neighbours_blend_like_lone_pixels() {
    // Al cerrar un grupo se aprovecha la cuenta del píxel anterior si nada cambia: uno a uno tiene que dar lo mismo.
    let cmyk = Cmyk {
        from_rgb: |[r, g, b]| {
            let t = r.max(g).max(b);
            [t - r, t - g, t - b, 1. - t]
        },
        to_rgb: |[c, m, y, k]| [c, m, y].map(|v| 1. - v - k),
    };
    let area = IRect::new(0, 0, 90, 3);
    let inks = |n: i32| dense(area, move |x, y| ((x / n + y) % 3) as f32 / 2.);
    let spec = Group { isolated: true, space: Space::Cmyk(cmyk), ..Group::default() };
    for mode in [Mode::Multiply, Mode::Overlay, Mode::Color] {
        let blend = Blend { mode, alpha: 0.7, ..Blend::default() };
        let run = |boxes: &[IRect]| {
            let (mut page, mut group, mut child) = (Layer::new(area).unwrap(), Layer::default(), Layer::default());
            group.begin_group(&page, area, spec).unwrap();
            paint(&mut group, &inks(4), None, &RED, &Blend::default()).unwrap();
            for b in boxes {
                child.begin_group(&group, *b, spec).unwrap();
                paint(&mut child, &inks(7), None, &BLUE, &Blend::default()).unwrap();
                group.end_group(&child, &blend).unwrap();
            }
            page.end_group(&group, &Blend::default()).unwrap();
            page.pixels().unwrap().to_vec()
        };
        let lone: Vec<_> = (0..270).map(|i| IRect::new(i % 90, i / 90, i % 90 + 1, i / 90 + 1)).collect();
        assert_eq!(run(&[area]), run(&lone));
    }
}

#[test]
fn sample_bits_match_normal_paint() {
    let area = IRect::new(0, 0, 64, 3);
    let mut bits = Layer::default();
    let mut spans = Layer::default();
    for layer in [&mut bits, &mut spans] {
        layer.reset(area).unwrap();
        paint(layer, &Coverage::full(area), None, &BLUE, &Blend::default()).unwrap();
    }
    for (full, partial, alpha) in [
        (u64::MAX, 0, 0.4),
        (0, u64::MAX, 0.75),
        (0x1234_5678_90ab_cdef, 0x8000_0000_0000_1000, 0.63),
        (0xff00_ff00_ff00_ff00, 0x00ff_00ff_00ff_00ff, 1.),
    ] {
        let color = Solid([0.63, 0.125, 0.432, 0.74]);
        bits.paint_samples(1, color.0, alpha, full, partial, 0.37);
        let c = dense(IRect::new(0, 1, 64, 2), |x, _| {
            if full >> x & 1 != 0 {
                1.
            } else if partial >> x & 1 != 0 {
                0.37
            } else {
                0.
            }
        });
        paint(&mut spans, &c, None, &color, &Blend { alpha, ..Blend::default() }).unwrap();
        assert_eq!(spans.pixels(), bits.pixels());
    }
}

/// Los bloques de un solo color de una capa CMYK dan lo mismo que sus píxeles: las mismas órdenes en una capa ancha y en
/// tiras donde no cabe ningún bloque entero. Y un grupo no aislado con todo Normal, lo mismo sin copiar el fondo.
#[test]
fn cmyk_blocks_match_pixels() {
    let cmyk = Cmyk {
        from_rgb: |[r, g, b]| {
            let k = 1. - r.max(g).max(b);
            [1. - r - k, 1. - g - k, 1. - b - k, k]
        },
        to_rgb: |[c, m, y, k]| [c, m, y].map(|v| 1. - (v + k).min(1.)),
    };
    let rect = |x0: i32, x1: i32, v: Option<f32>| {
        let area = IRect::new(x0, 0, x1, 2);
        let len = (x1 - x0) as u32;
        let values = v.map_or(Vec::new(), |v| vec![v; len as usize]);
        let at = if v.is_some() { 0 } else { gr_base::FULL };
        let span = gr_base::Span { x: x0, len, at };
        Coverage { area, rows: vec![0, 1, 2], spans: vec![span; 2], values }
    };
    let draw = |area: IRect, mode: Mode, blind: bool| {
        let mut page = Layer::new(area).unwrap();
        let mut group = Layer::default();
        let spec = Group { isolated: true, space: Space::Cmyk(cmyk), ..Group::default() };
        group.begin_group(&page, area, spec).unwrap();
        let put = |to: &mut Layer, c: Coverage, color, alpha| {
            gr_comp::paint(to, &c, None, &Solid(color), &Blend { alpha, ..Blend::default() }).unwrap();
        };
        put(&mut group, rect(3, 300, None), [0.2, 0.7, 0.4, 1.], 1.);
        put(&mut group, rect(70, 290, None), [0.9, 0.1, 0.3, 1.], 0.4);
        put(&mut group, rect(150, 220, Some(0.3)), [0.1, 0.1, 0.8, 1.], 1.);
        let mut inner = Layer::default();
        inner.begin_group(&group, area, Group { blind, ..Group::default() }).unwrap();
        put(&mut inner, rect(40, 260, None), [0.8, 0.8, 0.2, 1.], 1.);
        put(&mut inner, rect(200, 280, Some(0.6)), [0.3, 0.6, 0.6, 1.], 0.7);
        group.end_group(&inner, &Blend { mode, alpha: 0.9, ..Blend::default() }).unwrap();
        page.end_group(&group, &Blend::default()).unwrap();
        (0..2).flat_map(|y| (area.x0..area.x1).map(move |x| (x, y))).map(|(x, y)| page.rgba(x, y)).collect::<Vec<_>>()
    };
    let modes = [Mode::Normal, Mode::Multiply, Mode::Screen, Mode::Darken, Mode::Lighten, Mode::Overlay];
    for mode in modes {
        for blind in [false, true] {
            let whole = draw(IRect::new(0, 0, 320, 2), mode, blind);
            for x0 in (0..320).step_by(20) {
                let strip = draw(IRect::new(x0, 0, x0 + 20, 2), mode, false);
                for (i, p) in strip.iter().enumerate() {
                    let q = whole[i / 20 * 320 + x0 as usize + i % 20];
                    assert!(
                        p.iter().zip(q).all(|(a, b)| (a - b).abs() < 1e-5),
                        "{mode:?} {blind} {x0} {i}: {p:?} {q:?}"
                    );
                }
            }
        }
    }
}
