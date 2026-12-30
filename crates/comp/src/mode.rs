/// Modos de ISO 32000-1, tablas 136 y 137. Compatible equivale a Normal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

type Rgb = [f32; 3];
// El fondo trae redondeo f32: sin margen, 1 ulp cambia 0 por 1 en estos saltos. No subir a 1e-5.
const EPS: f32 = 1e-6;

pub(crate) fn lum([r, g, b]: Rgb) -> f32 {
    0.30 * r + 0.59 * g + 0.11 * b
}

fn range([r, g, b]: Rgb) -> (f32, f32) {
    (r.min(g).min(b), r.max(g).max(b))
}

fn set_sat(c: Rgb, reference: Rgb) -> Rgb {
    let (a, b) = range(reference);
    let (lo, hi) = range(c);
    if hi - lo <= EPS { [0.; 3] } else { c.map(|v| (v - lo) / (hi - lo) * (b - a)) }
}

fn set_lum(c: Rgb, reference: Rgb) -> Rgb {
    set_lum_to(c, lum(reference), 1.)
}

/// `c` con otra luminosidad, en una escala que acaba en `top`: así vale también con colores premultiplicados.
pub(crate) fn set_lum_to(c: Rgb, to: f32, top: f32) -> Rgb {
    let delta = to - lum(c);
    let mut c = c.map(|v| v + delta);
    let l = lum(c);
    let (lo, hi) = range(c);
    if lo < 0. && l > lo {
        c = c.map(|v| l + (v - l) * l / (l - lo));
    }
    if hi > top && hi > l {
        c = c.map(|v| l + (v - l) * (top - l) / (hi - l));
    }
    c.map(|v| v.max(0.).min(top))
}

fn hard_light(b: f32, s: f32) -> f32 {
    if s <= 0.5 { 2. * b * s } else { 1. - 2. * (1. - b) * (1. - s) }
}

impl Mode {
    /// Colores de dispositivo sin premultiplicar.
    pub fn blend(self, b: Rgb, s: Rgb) -> Rgb {
        match self {
            Self::Hue => set_lum(set_sat(s, b), b),
            Self::Saturation => set_lum(set_sat(b, s), b),
            Self::Color => set_lum(s, b),
            Self::Luminosity => set_lum(b, s),
            _ => std::array::from_fn(|i| self.channel(b[i], s[i])),
        }
    }

    // Para los modos no separables solo se usa con el complemento de K (§11.3.5.3).
    pub(crate) fn channel(self, b: f32, s: f32) -> f32 {
        match self {
            Self::Normal | Self::Luminosity => s,
            Self::Multiply => b * s,
            Self::Screen => b + s - b * s,
            Self::Overlay => hard_light(s, b),
            Self::Darken => b.min(s),
            Self::Lighten => b.max(s),
            // Los extremos siguen ISO 32000-2: el fondo negro (Dodge) o blanco (Burn) manda sobre la fuente.
            Self::ColorDodge => {
                if b <= EPS {
                    0.
                } else if s == 1. {
                    1.
                } else {
                    (b / (1. - s)).min(1.)
                }
            }
            Self::ColorBurn => {
                if b >= 1. - EPS {
                    1.
                } else if s == 0. {
                    0.
                } else {
                    1. - ((1. - b) / s).min(1.)
                }
            }
            Self::HardLight => hard_light(b, s),
            Self::SoftLight => {
                if s <= 0.5 {
                    b - (1. - 2. * s) * b * (1. - b)
                } else {
                    let d = if b <= 0.25 { ((16. * b - 12.) * b + 4.) * b } else { b.sqrt() };
                    b + (2. * s - 1.) * (d - b)
                }
            }
            Self::Difference => (b - s).abs(),
            Self::Exclusion => b + s - 2. * b * s,
            Self::Hue | Self::Saturation | Self::Color => b,
        }
    }
}
