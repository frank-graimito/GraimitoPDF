//! Perfiles ICC de matriz, gris y tablas.
mod lut;
use gr_base::{Error, Result, try_vec};

const BAD: Error = Error::Syntax("perfil ICC");

/// Curva de reproducción de tono: del valor de dispositivo a luz lineal.
#[derive(Debug, Clone)]
pub(crate) enum Curve {
    /// `g a b c d e f` de `parametricCurveType`, ya completados.
    Formula([f64; 7]),
    Table(Vec<f32>),
}

impl Curve {
    pub fn eval(&self, x: f64) -> f64 {
        let y = match self {
            Curve::Formula([g, a, b, c, d, e, f]) => {
                if x >= *d {
                    (a * x + b).max(0.0).powf(*g) + e
                } else {
                    c * x + f
                }
            }
            Curve::Table(t) => {
                let u = x * (t.len() - 1) as f64;
                let i = (u as usize).min(t.len() - 1);
                let (a, b) = (t[i] as f64, t[(i + 1).min(t.len() - 1)] as f64);
                a + (b - a) * (u - i as f64)
            }
        };
        if y.is_finite() { y.clamp(0.0, 1.0) } else { 0.0 }
    }
}

#[derive(Debug)]
pub(crate) enum Profile {
    Grid(Vec<u8>),
    /// Curvas y columnas X, Y, Z (ya en D50) de los tres colorantes.
    Rgb([Curve; 3], [[f64; 3]; 3]),
    /// Curva y si da L* en vez de luminancia.
    Gray(Curve, bool),
}

fn u32_at(d: &[u8], at: usize) -> Result<u32> {
    let b = d.get(at..at.checked_add(4).ok_or(BAD)?).ok_or(BAD)?;
    Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn fixed(d: &[u8], at: usize) -> Result<f64> {
    Ok(u32_at(d, at)? as i32 as f64 / 65536.0)
}

fn tag<'a>(d: &'a [u8], name: &[u8; 4]) -> Result<&'a [u8]> {
    let n = (u32_at(d, 128)? as usize).min(1024);
    for i in 0..n {
        let at = 132 + 12 * i;
        if d.get(at..at + 4).ok_or(BAD)? == name {
            let (from, len) = (u32_at(d, at + 4)? as usize, u32_at(d, at + 8)? as usize);
            return d.get(from..from.checked_add(len).ok_or(BAD)?).ok_or(BAD);
        }
    }
    Err(BAD)
}

fn curve(t: &[u8]) -> Result<Curve> {
    match t.get(..4).ok_or(BAD)? {
        b"curv" => {
            let n = u32_at(t, 8)? as usize;
            let raw = t.get(12..n.checked_mul(2).and_then(|b| b.checked_add(12)).ok_or(BAD)?).ok_or(BAD)?;
            let word = |i: usize| u16::from_be_bytes([raw[2 * i], raw[2 * i + 1]]);
            Ok(match n {
                0 => Curve::Formula([1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
                1 => Curve::Formula([word(0) as f64 / 256.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
                _ => {
                    let mut v = try_vec(n, 0.0)?;
                    v.iter_mut().enumerate().for_each(|(i, y)| *y = word(i) as f32 / 65535.0);
                    Curve::Table(v)
                }
            })
        }
        b"para" => {
            let kind = u32_at(t, 8)? >> 16;
            let count = *[1, 3, 4, 5, 7].get(kind as usize).ok_or(BAD)?;
            let mut p = [0.0; 7];
            for (i, v) in p.iter_mut().enumerate().take(count) {
                *v = fixed(t, 12 + 4 * i)?;
            }
            let [g, a, b, c, d, e, f] = p;
            Ok(Curve::Formula(match kind {
                0 => [g, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
                // Tipos 1 y 2: por debajo de −b/a vale 0 (o c).
                1 | 2 if a == 0.0 => return Err(BAD),
                1 => [g, a, b, 0.0, -b / a, 0.0, 0.0],
                2 => [g, a, b, 0.0, -b / a, c, c],
                3 => [g, a, b, c, d, 0.0, 0.0],
                _ => [g, a, b, c, d, e, f],
            }))
        }
        _ => Err(BAD),
    }
}

/// Lee un perfil de `n` componentes. Error si está roto, si es de otro espacio.
pub(crate) fn parse(d: &[u8], n: usize) -> Result<Profile> {
    if d.get(36..40) != Some(b"acsp") {
        return Err(BAD);
    }
    match (n, &d[16..20], &d[20..24]) {
        (3, b"RGB ", pcs @ (b"XYZ " | b"Lab ")) if tag(d, b"A2B1").is_ok() || tag(d, b"A2B0").is_ok() => {
            Ok(Profile::Grid(lut::grid::<3>(d, pcs == b"Lab ")?))
        }
        (4, b"CMYK", pcs @ (b"XYZ " | b"Lab ")) => Ok(Profile::Grid(lut::grid::<4>(d, pcs == b"Lab ")?)),
        (3, b"RGB ", b"XYZ ") => {
            let mut m = [[0.0; 3]; 3];
            for (col, name) in [b"rXYZ", b"gXYZ", b"bXYZ"].into_iter().enumerate() {
                let t = tag(d, name)?;
                for (row, line) in m.iter_mut().enumerate() {
                    line[col] = fixed(t, 8 + 4 * row)?;
                }
            }
            Ok(Profile::Rgb([curve(tag(d, b"rTRC")?)?, curve(tag(d, b"gTRC")?)?, curve(tag(d, b"bTRC")?)?], m))
        }
        (1, b"GRAY", pcs) => Ok(Profile::Gray(curve(tag(d, b"kTRC")?)?, pcs == b"Lab ")),
        _ => Err(Error::Unsupported("espacio del perfil ICC")),
    }
}
