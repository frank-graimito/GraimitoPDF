//! Oráculo escalar en f64. Conserva el color recto del resultado visible
//! y retira el fondo explícitamente solo al salir del grupo (§11.4.4).
use Mode::*;
use gr_base::{Coverage, IRect, Solid};
use gr_comp::{Blend, Group, Layer, Mask, Mode, paint};

const MODES: [Mode; 16] = [
    Normal, Multiply, Screen, Overlay, Darken, Lighten, ColorDodge, ColorBurn, HardLight, SoftLight, Difference,
    Exclusion, Hue, Saturation, Color, Luminosity,
];
const AREA: IRect = IRect::new(-1, 4, 0, 5);
type Color = [f64; 3];

fn lum(v: Color) -> f64 {
    (30. * v[0] + 59. * v[1] + 11. * v[2]) / 100.
}

fn ordered(c: Color) -> [usize; 3] {
    let mut idx = [0, 1, 2];
    idx.sort_by(|&i, &j| c[i].total_cmp(&c[j]));
    idx
}

fn sat(c: Color) -> f64 {
    let [lo, _, hi] = ordered(c);
    c[hi] - c[lo]
}

fn set_sat(c: Color, s: f64) -> Color {
    let [lo, mid, hi] = ordered(c);
    let mut result = [0.; 3];
    if c[hi] > c[lo] {
        result[mid] = (c[mid] - c[lo]) * s / (c[hi] - c[lo]);
        result[hi] = s;
    }
    result
}

fn set_lum(c: Color, l: f64) -> Color {
    let [lo, _, hi] = ordered(c);
    let scale = if c[lo] - lum(c) + l < 0. {
        l / (lum(c) - c[lo])
    } else if c[hi] - lum(c) + l > 1. {
        (1. - l) / (c[hi] - lum(c))
    } else {
        1.
    };
    c.map(|v| l + scale * (v - lum(c)))
}

fn blend(mode: Mode, back: Color, source: Color) -> Color {
    match mode {
        Hue => set_lum(set_sat(source, sat(back)), lum(back)),
        Saturation => set_lum(set_sat(back, sat(source)), lum(back)),
        Color => set_lum(source, lum(back)),
        Luminosity => set_lum(back, lum(source)),
        _ => std::array::from_fn(|i| {
            let (b, s) = (back[i], source[i]);
            match mode {
                Normal => s,
                Multiply => b * s,
                Screen => 1. - (1. - b) * (1. - s),
                Overlay => {
                    if b <= 0.5 {
                        2. * b * s
                    } else {
                        1. - (2. - 2. * b) * (1. - s)
                    }
                }
                Darken => b.min(s),
                Lighten => b.max(s),
                ColorDodge => {
                    if b <= 0. {
                        0.
                    } else if s >= 1. {
                        1.
                    } else {
                        (b / (1. - s)).min(1.)
                    }
                }
                ColorBurn => {
                    if b >= 1. {
                        1.
                    } else if s <= 0. {
                        0.
                    } else {
                        (1. - (1. - b) / s).max(0.)
                    }
                }
                HardLight => {
                    if s <= 0.5 {
                        2. * s * b
                    } else {
                        1. - (2. - 2. * s) * (1. - b)
                    }
                }
                SoftLight => {
                    if s <= 0.5 {
                        b - (1. - 2. * s) * b * (1. - b)
                    } else {
                        let d = if b <= 0.25 { 16. * b.powi(3) - 12. * b * b + 4. * b } else { b.sqrt() };
                        b + (2. * s - 1.) * (d - b)
                    }
                }
                Difference => (s - b).abs(),
                Exclusion => s * (1. - b) + b * (1. - s),
                _ => unreachable!(),
            }
        }),
    }
}

#[derive(Clone, Copy, Default, Debug)]
struct Sample {
    color: Color,
    alpha: f64,
}

impl Sample {
    fn composite(self, src: Sample, mode: Mode) -> Sample {
        let a = self.alpha + src.alpha - self.alpha * src.alpha;
        if a == 0. {
            return Sample::default();
        }
        let t = src.alpha / a;
        let mixed = blend(mode, self.color, src.color);
        let color = std::array::from_fn(|i| {
            (1. - t) * self.color[i] + t * ((1. - self.alpha) * src.color[i] + self.alpha * mixed[i])
        });
        Sample { color, alpha: a }
    }
}

#[derive(Default)]
struct Reference {
    initial: Sample,
    visible: Sample,
    shape: f64,
    alpha: f64,
    knockout: bool,
}

impl Reference {
    fn base(&self) -> Sample {
        if self.knockout { self.initial } else { self.visible }
    }

    fn put(&mut self, mut src: Sample, shape: f64, mode: Mode) {
        self.shape += shape * (1. - self.shape);
        if self.knockout {
            if shape == 0. {
                return;
            }
            src.alpha /= shape;
            let result = self.initial.composite(src, mode);
            let old = self.visible;
            let a = (1. - shape) * old.alpha + shape * result.alpha;
            self.visible.alpha = a;
            self.visible.color = if a == 0. {
                [0.; 3]
            } else {
                std::array::from_fn(|i| {
                    ((1. - shape) * old.alpha * old.color[i] + shape * result.alpha * result.color[i]) / a
                })
            };
            self.alpha = (1. - shape) * self.alpha + shape * src.alpha;
        } else {
            self.visible = self.visible.composite(src, mode);
            self.alpha += src.alpha * (1. - self.alpha);
        }
    }

    fn remove(&self) -> Sample {
        if self.alpha == 0. {
            return Sample::default();
        }
        let scale = self.initial.alpha * (1. / self.alpha - 1.);
        let color = std::array::from_fn(|i| {
            let c = self.visible.color[i];
            (c + scale * (c - self.initial.color[i])).clamp(0., 1.)
        });
        Sample { color, alpha: self.alpha }
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
        (self.0 >> 32) as u32
    }
    fn value(&mut self) -> f32 {
        (self.next() >> 8) as f32 / 16777216.
    }
    fn flag(&mut self) -> bool {
        self.next() % 2 == 1
    }
    fn mode(&mut self) -> Mode {
        MODES[self.next() as usize % 16]
    }
}

fn partial(v: f32) -> Coverage {
    let mut c = Coverage::full(AREA);
    c.spans[0].at = 0;
    c.values.push(v);
    c
}

fn draw(layer: &mut Layer, r: &mut Reference, rng: &mut Rng, depth: usize, max: &mut f64) {
    for step in 0..3 {
        let mode = rng.mode();
        let mask_value = rng.value();
        let mask = Mask::alpha(&Layer::default(), &[mask_value]).unwrap();
        let blend = Blend { mode, alpha: rng.value(), shape_alpha: rng.flag(), soft_mask: Some(&mask) };
        let (mut sample, mut shape) = if step == 1 && depth > 0 {
            let mut child = Layer::default();
            let group = Group { isolated: rng.flag(), knockout: rng.flag(), ..Group::default() };
            child.begin_group(layer, AREA, group).unwrap();
            let initial = if group.isolated { Sample::default() } else { r.base() };
            let mut inner = Reference { initial, visible: initial, knockout: group.knockout, ..Reference::default() };
            draw(&mut child, &mut inner, rng, depth - 1, max);
            layer.end_group(&child, &blend).unwrap();
            (inner.remove(), inner.shape)
        } else {
            let (f, clip, a) = (rng.value(), rng.value(), rng.value());
            let rgba = [rng.value() * a, rng.value() * a, rng.value() * a, a];
            paint(layer, &partial(f), Some(&partial(clip)), &Solid(rgba), &blend).unwrap();
            let shape = f as f64 * clip as f64;
            let color = if a == 0. { [0.; 3] } else { std::array::from_fn(|i| rgba[i] as f64 / a as f64) };
            (Sample { color, alpha: a as f64 * shape }, shape)
        };
        let factor = blend.alpha as f64 * mask_value as f64;
        if blend.shape_alpha {
            shape *= factor;
        }
        sample.alpha *= factor;
        r.put(sample, shape, mode);
        let expected = r.remove();
        let mut actual = layer.rgba(-1, 4).map(f64::from).to_vec();
        actual.push(layer.shape().unwrap()[0] as f64);
        let [red, green, blue] = expected.color.map(|c| c * expected.alpha);
        let want = [red, green, blue, expected.alpha, r.shape];
        for (&v, w) in actual.iter().zip(want) {
            let error = (v - w).abs();
            assert!(error < 1e-5, "{mode:?} nivel {depth} {actual:?} != {want:?}");
            *max = max.max(error);
        }
    }
}

#[test]
fn nested_groups() {
    let mut rng = Rng(812091);
    let mut max = 0.;
    let mut layer = Layer::default();
    for i in 0..10000 {
        layer.reset_with_shape(AREA).unwrap();
        draw(&mut layer, &mut Reference::default(), &mut rng, i % 5, &mut max);
    }
    eprintln!("10 000 pilas, 90 000 pasos, error máximo {max:e}");
}

#[test]
fn all_modes() {
    let mut rng = Rng(821);
    let mut max: f64 = 0.;
    for m in MODES {
        for i in 0..4096 {
            let b = if i < 2 { [i as f32; 3] } else { [rng.value(), rng.value(), rng.value()] };
            let s = if i < 2 { [1. - i as f32; 3] } else { [rng.value(), rng.value(), rng.value()] };
            let expected = blend(m, b.map(f64::from), s.map(f64::from));
            let actual = m.blend(b, s);
            for (v, w) in actual.into_iter().zip(expected) {
                let error = (v as f64 - w).abs();
                assert!(error < 1e-5, "{m:?} {b:?} {s:?} {v} != {w}");
                max = max.max(error);
            }
        }
    }
    eprintln!("65 536 fusiones, error máximo {max:e}");
}

#[test]
fn translucent_backdrops() {
    let mut rng = Rng(117);
    let mut max: f64 = 0.;
    let mut layer = Layer::new(AREA).unwrap();
    let full = Coverage::full(AREA);
    for mode in MODES {
        for _ in 0..2048 {
            layer.reset(AREA).unwrap();
            let mut sample = || {
                let a = rng.value();
                let p = [rng.value() * a, rng.value() * a, rng.value() * a, a];
                let color = if a == 0. { [0.; 3] } else { std::array::from_fn(|i| p[i] as f64 / a as f64) };
                (Solid(p), Sample { color, alpha: a as f64 })
            };
            let (back, b) = sample();
            let (src, mut s) = sample();
            let alpha = rng.value();
            let shape = rng.value();
            paint(&mut layer, &full, None, &back, &Blend::default()).unwrap();
            paint(&mut layer, &partial(shape), None, &src, &Blend { mode, alpha, ..Blend::default() }).unwrap();
            s.alpha *= shape as f64 * alpha as f64;
            let result = b.composite(s, mode);
            let [r, g, b] = result.color.map(|c| c * result.alpha);
            let expected = [r, g, b, result.alpha];
            let actual = layer.rgba(-1, 4);
            for (v, w) in actual.into_iter().zip(expected) {
                let error = (v as f64 - w).abs();
                assert!(error < 1e-5, "{mode:?} {actual:?} != {expected:?}");
                max = max.max(error);
            }
        }
    }
    eprintln!("32 768 fondos translúcidos, error máximo {max:e}");
}

#[test]
fn dodge_and_burn_extremes() {
    // ISO 32000-2, §11.3.5.2: negro con blanco en Dodge sigue negro; blanco con negro en Burn sigue blanco.
    assert_eq!(ColorDodge.blend([0., 0., 0.5], [1., 0.5, 1.]), [0., 0., 1.]);
    assert_eq!(ColorBurn.blend([1., 1., 0.5], [0., 0.5, 0.]), [1., 1., 0.]);
}
