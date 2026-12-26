//! ICC.1:2010 §§10.8–10.10. Las tablas de entrada se consultan sobre los
//! bytes prestados del perfil. Solo se conserva la rejilla final en sRGB.
use super::{BAD, Curve, curve, fixed, tag, u32_at};
use crate::color::{cube, dot, encode, from_xyz};
use gr_base::{Result, try_vec};

const WHITE: [f64; 3] = [0.9642, 1.0, 0.8249];

#[derive(Default)]
enum Transfer<'a> {
    #[default]
    Unit,
    Formula(Curve),
    Table(&'a [u8], usize),
}

fn sample(data: &[u8], width: usize, i: usize) -> f64 {
    if width == 1 {
        data[i] as f64 / 255.0
    } else {
        u16::from_be_bytes([data[2 * i], data[2 * i + 1]]) as f64 / 65535.0
    }
}

impl Transfer<'_> {
    fn eval(&self, x: f64) -> f64 {
        let x = x.clamp(0., 1.);
        match self {
            Self::Unit => x,
            Self::Formula(c) => c.eval(x),
            Self::Table(t, w) => {
                let u = x * (t.len() / w - 1) as f64;
                let i = (u as usize).min(t.len() / w - 2);
                let a = sample(t, *w, i);
                a + (sample(t, *w, i + 1) - a) * (u - i as f64)
            }
        }
    }
}

fn word(t: &[u8], i: usize) -> Result<usize> {
    Ok(u16::from_be_bytes(t.get(i..i + 2).ok_or(BAD)?.try_into().map_err(|_| BAD)?) as usize)
}

fn curves<'a>(t: &'a [u8], offset: usize, out: &mut [Transfer<'a>]) -> Result<()> {
    let mut at = u32_at(t, offset)? as usize;
    if at == 0 {
        return Ok(());
    }
    if at < 32 || !at.is_multiple_of(4) {
        return Err(BAD);
    }
    for dest in out {
        let d = t.get(at..).ok_or(BAD)?;
        let len = match d.get(..4).ok_or(BAD)? {
            b"curv" => {
                let n = u32_at(d, 8)? as usize;
                let end = n.checked_mul(2).and_then(|v| v.checked_add(12)).ok_or(BAD)?;
                *dest =
                    if n >= 2 { Transfer::Table(d.get(12..end).ok_or(BAD)?, 2) } else { Transfer::Formula(curve(d)?) };
                end
            }
            b"para" => {
                *dest = Transfer::Formula(curve(d)?);
                12 + 4 * [1, 3, 4, 5, 7][word(d, 8)?]
            }
            _ => return Err(BAD),
        };
        at += len.next_multiple_of(4);
    }
    Ok(())
}

#[derive(Default)]
struct Lut<'a> {
    input: [Transfer<'a>; 4],
    middle: [Transfer<'a>; 3],
    matrix: Option<[f64; 12]>,
    output: [Transfer<'a>; 4],
    dims: [usize; 4],
    width: usize,
    data: &'a [u8],
    legacy: bool,
}

impl<'a> Lut<'a> {
    fn read(t: &'a [u8], n: usize, m: usize) -> Result<Self> {
        if t.get(8..10) != Some(&[n as u8, m as u8]) {
            return Err(BAD);
        }
        let mut lut = Self::default();
        let size = |dims: &[usize], width: usize| {
            dims.iter().try_fold(m * width, |s, &d| s.checked_mul(d).filter(|_| d >= 2)).ok_or(BAD)
        };
        match &t[..4] {
            b"mft1" | b"mft2" => {
                let wide = t[3] == b'2';
                let (mut at, a, b, w) = if wide { (52, word(t, 48)?, word(t, 50)?, 2) } else { (48, 256, 256, 1) };
                if !(2..=4096).contains(&a) || !(2..=4096).contains(&b) {
                    return Err(BAD);
                }
                lut.legacy = wide;
                lut.width = w;
                lut.dims[..n].fill(*t.get(10).ok_or(BAD)? as usize);
                // La matriz inicial solo opera sobre entradas XYZ.
                for c in &mut lut.input[..n] {
                    *c = Transfer::Table(t.get(at..at + a * w).ok_or(BAD)?, w);
                    at += a * w;
                }
                let len = size(&lut.dims[..n], w)?;
                lut.data = t.get(at..at.checked_add(len).ok_or(BAD)?).ok_or(BAD)?;
                at += len;
                for c in &mut lut.output[..m] {
                    *c = Transfer::Table(t.get(at..at + b * w).ok_or(BAD)?, w);
                    at += b * w;
                }
            }
            b"mAB " if m == 3 => {
                if u32_at(t, 12)? == 0 {
                    return Err(BAD);
                }
                curves(t, 28, &mut lut.input[..n])?;
                curves(t, 20, &mut lut.middle)?;
                curves(t, 12, &mut lut.output[..m])?;
                let matrix = u32_at(t, 16)? as usize;
                if matrix != 0 {
                    let mut a = [0.; 12];
                    for (i, v) in a.iter_mut().enumerate() {
                        *v = fixed(t, matrix + 4 * i)?;
                    }
                    lut.matrix = Some(a);
                }
                let at = u32_at(t, 24)? as usize;
                if at != 0 {
                    let d = t.get(at..).filter(|d| d.len() >= 20).ok_or(BAD)?;
                    for (to, &v) in lut.dims[..n].iter_mut().zip(d) {
                        *to = v as usize;
                    }
                    lut.width = match d[16] {
                        1 => 1,
                        2 => 2,
                        _ => return Err(BAD),
                    };
                    lut.data = d[20..].get(..size(&lut.dims[..n], lut.width)?).ok_or(BAD)?;
                } else if n != 3 {
                    return Err(BAD);
                }
            }
            _ => return Err(BAD),
        }
        Ok(lut)
    }

    fn eval<const N: usize, const M: usize>(&self, mut x: [f64; N]) -> [f64; M] {
        for (c, v) in self.input.iter().zip(&mut x) {
            *v = c.eval(*v);
        }
        let mut out = [0.; M];
        if self.data.is_empty() {
            out.copy_from_slice(&x);
        } else {
            // Tetraedros con diagonal común: un gris sobre la diagonal
            // solo mezcla sus dos extremos. Con cuatro tintas interpolamos
            // entre dos cortes en el primer eje.
            let mut at = 0;
            let mut axis = [(0., 0usize); N];
            let mut stride = 1;
            for i in (0..N).rev() {
                let d = self.dims[i];
                let pos = x[i] * (d - 1) as f64;
                let cell = (pos as usize).min(d - 2);
                at += cell * stride;
                axis[i] = (pos - cell as f64, stride);
                stride *= d;
            }
            let mut add = |corner: usize, w: f64| {
                if w > 0. {
                    for (i, v) in out.iter_mut().enumerate() {
                        *v += w * sample(self.data, self.width, corner * M + i);
                    }
                }
            };
            let (frac, step) = if N == 4 { axis[0] } else { (0., 0) };
            let tetra = &mut axis[N - 3..];
            tetra.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
            let mut left = 1.;
            for &(next, offset) in tetra.iter().chain([(0., 0)].iter()) {
                let w = left - next;
                add(at, w * (1. - frac));
                if N == 4 {
                    add(at + step, w * frac);
                }
                at += offset;
                left = next;
            }
        }
        for (c, v) in self.middle.iter().zip(&mut out) {
            *v = c.eval(*v);
        }
        if let Some(a) = self.matrix {
            let v = [out[0], out[1], out[2]];
            for i in 0..3 {
                out[i] = dot(&[a[3 * i], a[3 * i + 1], a[3 * i + 2]], v) + a[9 + i];
            }
        }
        for (c, v) in self.output.iter().zip(&mut out) {
            *v = c.eval(*v);
        }
        out
    }
}

pub(super) fn grid<const N: usize>(d: &[u8], lab: bool) -> Result<Vec<u8>> {
    let t = tag(d, b"A2B1").or_else(|_| tag(d, b"A2B0"))?;
    let lut = Lut::read(t, N, 3)?;
    let xyz = |v: [f64; N]| {
        let mut p = lut.eval::<N, 3>(v);
        if !lab {
            return p.map(|x| x * 65535. / 32768.);
        }
        if lut.legacy {
            p = p.map(|x| (x * 65535. / 65280.).min(1.));
        }
        let y = (100. * p[0] + 16.) / 116.;
        [WHITE[0] * cube(y + (p[1] * 255. - 128.) / 500.), cube(y), WHITE[2] * cube(y - (p[2] * 255. - 128.) / 200.)]
    };
    // Negro reproducible: en impresoras se lleva el negro neutro del PCS
    // al dispositivo con la tabla perceptual antes de medir su luminancia.
    let mut dark = if N == 4 { [1.; N] } else { [0.; N] };
    if N == 4
        && lab
        && let Ok(back) = tag(d, b"B2A0").and_then(|t| Lut::read(t, 3, 4))
    {
        let neutral = if back.legacy { 32768. / 65535. } else { 128. / 255. };
        dark.copy_from_slice(&back.eval::<3, 4>([0., neutral, neutral]));
    }
    let black = xyz(dark)[1];
    let black = if black < 0.2 { black } else { 0. };
    let to = from_xyz(WHITE)?;
    let steps = if N == 4 { 9usize } else { 17 };
    let mut result = try_vec(3 * steps.pow(N as u32), 0u8)?;
    for (i, pixel) in result.as_chunks_mut::<3>().0.iter_mut().enumerate() {
        let mut index = i;
        let mut v = [0.; N];
        for x in v.iter_mut().rev() {
            *x = (index % steps) as f64 / (steps - 1) as f64;
            index /= steps;
        }
        let mut point = xyz(v);
        for (p, w) in point.iter_mut().zip(WHITE) {
            *p = (*p - black * w) / (1. - black);
        }
        for (c, row) in pixel.iter_mut().zip(&to) {
            *c = (encode(dot(row, point)) * 255. + 0.5) as u8;
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use crate::{ColorSpace, ColorSpec, Defaults};

    // Tres versiones sintéticas del mismo perfil con salida L* constante.
    fn table(format: &[u8; 4], n: usize, white: bool) -> Vec<u8> {
        let mut d = vec![0; if format == b"mAB " { 32 } else { 48 }];
        d[..4].copy_from_slice(format);
        d[8] = n as u8;
        d[9] = 3;
        let wide = format == b"mft2";
        let curve = if wide { vec![0, 0, 255, 255] } else { (0..=255).collect() };
        if format == b"mAB " {
            d[12..16].copy_from_slice(&32u32.to_be_bytes());
            d[24..28].copy_from_slice(&(32u32 + 12 * (3 + n as u32)).to_be_bytes());
            d[28..32].copy_from_slice(&68u32.to_be_bytes());
            d.extend(b"curv\0\0\0\0\0\0\0\0".repeat(3 + n));
            let mut clut = [0; 20];
            clut[..n].fill(2);
            clut[16] = 1;
            d.extend(clut);
        } else {
            d[10] = 2;
            if wide {
                d.extend([0, 2, 0, 2]);
            }
            d.extend(curve.repeat(n));
        }
        let l = if white { 255 } else { 0 };
        for _ in 0..1 << n {
            if wide {
                d.extend([l, 0, 128, 0, 128, 0]);
            } else {
                d.extend([l, 128, 128]);
            }
        }
        if format != b"mAB " {
            d.extend(curve.repeat(3));
        }
        d
    }
    #[test]
    fn neutral_diagonal() {
        let mut data = [255; 24];
        data[..3].fill(0);
        let lut = super::Lut { dims: [2, 2, 2, 0], width: 1, data: &data, ..Default::default() };
        assert_eq!(lut.eval::<3, 3>([0.5; 3]), [0.5; 3]);
    }

    #[test]
    fn tables_and_relative_intent() {
        for n in [3, 4] {
            for kind in [b"mft1", b"mft2", b"mAB "] {
                let mut d = vec![0; 156];
                d[16..20].copy_from_slice(if n == 3 { b"RGB " } else { b"CMYK" });
                d[20..24].copy_from_slice(b"Lab ");
                d[36..40].copy_from_slice(b"acsp");
                for j in 0..2 {
                    let t = table(kind, n, j == 1);
                    let at = 132 + 12 * j;
                    let len = d.len() as u32;
                    d[131] = (j + 1) as u8;
                    d[at..at + 4].copy_from_slice(if j == 0 { b"A2B0" } else { b"A2B1" });
                    d[at + 4..at + 8].copy_from_slice(&len.to_be_bytes());
                    d[at + 8..at + 12].copy_from_slice(&(t.len() as u32).to_be_bytes());
                    d.extend(t);
                    let spec = ColorSpec::Icc { n, profile: d.clone(), range: None, alternate: None };
                    let cs = ColorSpace::new(&spec, &Defaults::default()).unwrap();
                    assert_eq!(cs.to_rgb(&[0.5; 4]).map(|x| (255. * x).round() as u8), [j as u8 * 255; 3]);
                }
            }
        }
    }
}
