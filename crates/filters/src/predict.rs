use crate::Decoded;
use gr_base::{pool, try_vec};
use std::sync::Mutex;

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
use crate::predictor_neon::{self, LANES};
#[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
const LANES: usize = 1;

/// Una fila Average o Paeth, con la de encima.
pub(crate) struct Lane<'a> {
    pub row: &'a mut [u8],
    pub above: &'a [u8],
}

#[derive(Clone, Copy, Debug)]
pub struct PredictorParams {
    pub predictor: u8,
    pub colors: usize,
    pub bits_per_component: usize,
    pub columns: usize,
}
impl Default for PredictorParams {
    fn default() -> Self {
        Self { predictor: 1, colors: 1, bits_per_component: 8, columns: 1 }
    }
}
impl From<&PredictorParams> for PredictorParams {
    fn from(p: &PredictorParams) -> Self {
        *p
    }
}

/// El vecino más parecido a `a + b - c`; si empatan, `a` y luego `b`. Sin saltos: con ruido, ninguno se acierta.
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (lo, hi) = (a.min(b), a.max(b));
    let t = 3 * c as i16 - a as i16 - b as i16;
    let v = if t <= lo as i16 { hi } else { c };
    if t >= hi as i16 { lo } else { v }
}
/// Reconstruye una fila PNG in situ. Una fila anterior vacía equivale a ceros.
pub fn png_row(kind: u8, row: &mut [u8], prev: &[u8], stride: usize) -> bool {
    if stride == 0 || (!prev.is_empty() && prev.len() < row.len()) {
        return false;
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    let done = match kind {
        1 => match stride {
            1 => predictor_neon::sub::<1>(row),
            2 => predictor_neon::sub::<2>(row),
            3 => predictor_neon::sub::<3>(row),
            4 => predictor_neon::sub::<4>(row),
            6 => predictor_neon::sub::<6>(row),
            8 => predictor_neon::sub::<8>(row),
            _ => 0,
        },
        3 | 4 if !prev.is_empty() => {
            predictor_neon::lanes(&mut [Lane { row: &mut *row, above: prev }], (kind == 4) as usize, stride)
        }
        _ => 0,
    };
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
    let done = 0;
    png_rest(kind, row, prev, stride, done)
}
/// La fila desde el byte `done`, con lo anterior ya deshecho.
fn png_rest(kind: u8, row: &mut [u8], prev: &[u8], stride: usize, done: usize) -> bool {
    match kind {
        0 => {}
        1 => {
            for i in stride.max(done)..row.len() {
                row[i] = row[i].wrapping_add(row[i - stride])
            }
        }
        2 => {
            for (v, &b) in row[done..].iter_mut().zip(prev.get(done..).unwrap_or(&[])) {
                *v = v.wrapping_add(b)
            }
        }
        // Con píxeles de un byte manda la vuelta por la memoria: el de la izquierda y el de encima van en registros.
        4 if stride == 1 && done == 0 && !prev.is_empty() => {
            let (mut a, mut c) = (0, 0);
            for (v, &b) in row.iter_mut().zip(prev) {
                *v = v.wrapping_add(paeth(a, b, c));
                (a, c) = (*v, b);
            }
        }
        3 | 4 => {
            for i in done..row.len() {
                let a = if i >= stride { row[i - stride] } else { 0 };
                let b = prev.get(i).copied().unwrap_or(0);
                let c = if i >= stride && !prev.is_empty() { prev[i - stride] } else { 0 };
                let delta = if kind == 3 { ((a as u16 + b as u16) / 2) as u8 } else { paeth(a, b, c) };
                row[i] = row[i].wrapping_add(delta);
            }
        }
        _ => return false,
    }
    true
}
/// Filas seguidas que dependen cada una de la de encima, y ninguna de otro grupo.
struct Group<'a> {
    data: &'a mut [u8],
    above: &'a [u8],
    /// Dónde empieza la fila que toca, con su byte de tipo.
    at: usize,
}
impl Group<'_> {
    /// Fila que toca y la de encima, sin los bytes de tipo.
    fn row(&mut self, line: usize) -> (u8, &mut [u8], &[u8]) {
        let (done, rest) = self.data.split_at_mut(self.at);
        let above = if done.is_empty() { self.above } else { &done[done.len() - line..] };
        (rest[0], &mut rest[1..line + 1], above)
    }
    /// Deshace filas hasta dar con una Average o Paeth, que se lleva aparte; `false` si no queda ninguna.
    fn advance(&mut self, line: usize, stride: usize) -> bool {
        while self.at < self.data.len() {
            let (kind, row, above) = self.row(line);
            if matches!(kind, 3 | 4) && !above.is_empty() {
                return true;
            }
            png_row(kind, row, above, stride);
            self.at += line + 1;
        }
        false
    }
}
/// Deshace en el sitio filas PNG de `line` bytes seguidas, cada una tras su byte de tipo, que se queda donde está.
/// `above` es la fila anterior, ya deshecha, o nada si es la primera. Un tipo desconocido se deja como está. Lo que
/// sobre de una fila entera no se toca. `false` si las medidas no valen.
pub fn png_rows(data: &mut [u8], line: usize, stride: usize, above: &[u8]) -> bool {
    let Some(pitch) = line.checked_add(1).filter(|_| line > 0 && stride > 0) else { return false };
    if !above.is_empty() && above.len() != line {
        return false;
    }
    let whole = data.len() / pitch * pitch;
    let mut rest = &mut data[..whole];
    let mut above = above;
    // Cada None o Sub empieza un grupo: van hasta `LANES` a la vez.
    let mut next = move || {
        if rest.is_empty() {
            return None;
        }
        let len = (pitch..rest.len()).step_by(pitch).find(|&i| rest[i] <= 1).unwrap_or(rest.len());
        let (data, tail) = std::mem::take(&mut rest).split_at_mut(len);
        rest = tail;
        Some(Group { data, above: std::mem::take(&mut above), at: 0 })
    };
    let mut groups: Vec<Group> = Vec::with_capacity(LANES);
    loop {
        groups.retain_mut(|g| g.advance(line, stride));
        while groups.len() < LANES {
            let Some(mut g) = next() else { break };
            if g.advance(line, stride) {
                groups.push(g);
            }
        }
        if groups.is_empty() {
            return true;
        }
        let mut lanes = Vec::with_capacity(LANES);
        let mut kinds = [0; LANES];
        for (g, k) in groups.iter_mut().zip(&mut kinds) {
            let (kind, row, above) = g.row(line);
            *k = kind;
            lanes.push(Lane { row, above });
        }
        #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
        let done = {
            let paeth = kinds.iter().enumerate().map(|(i, &k)| ((k == 4) as usize) << i).sum();
            predictor_neon::lanes(&mut lanes, paeth, stride)
        };
        #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
        let done = 0;
        for (l, &k) in lanes.iter_mut().zip(&kinds) {
            png_rest(k, l.row, l.above, stride, done);
        }
        groups.iter_mut().for_each(|g| g.at += pitch);
    }
}
fn tiff(row: &mut [u8], samples: usize, p: PredictorParams) {
    let bits = p.bits_per_component;
    match bits {
        8 => {
            png_row(1, row, &[], p.colors);
        }
        16 => {
            for i in p.colors..row.len() / 2 {
                let j = 2 * (i - p.colors);
                let v = u16::from_be_bytes([row[j], row[j + 1]]);
                let x = u16::from_be_bytes([row[i * 2], row[i * 2 + 1]]);
                row[2 * i..2 * i + 2].copy_from_slice(&v.wrapping_add(x).to_be_bytes());
            }
        }
        _ => {
            let per = 8 / bits;
            let mask = (1u8 << bits) - 1;
            let shift = |i: usize| (per - 1 - i % per) * bits;
            for i in p.colors..samples.min(row.len().saturating_mul(per)) {
                let j = i - p.colors;
                let delta = (row[j / per] >> shift(j)) & mask;
                let v = (row[i / per] >> shift(i)).wrapping_add(delta) & mask;
                row[i / per] = (row[i / per] & !(mask << shift(i))) | (v << shift(i));
            }
        }
    }
}
fn rows(src: &[u8], out: &mut [u8], width: usize, stride: usize) {
    let mut prev: &[u8] = &[];
    for (line, row) in src.chunks(width + 1).zip(out.chunks_mut(width)) {
        row.copy_from_slice(&line[1..]);
        png_row(line[0], row, prev, stride);
        prev = row;
    }
}
/// Deshace en el sitio el predictor TIFF de cada fila entera de `data`. `false` si los parámetros no valen.
pub fn tiff_rows(data: &mut [u8], p: PredictorParams) -> bool {
    let samples = p.colors.checked_mul(p.columns).filter(|&n| n > 0);
    let bits = samples.and_then(|n| n.checked_mul(p.bits_per_component));
    let (Some(samples), Some(bits), 1 | 2 | 4 | 8 | 16) = (samples, bits, p.bits_per_component) else { return false };
    data.chunks_exact_mut(bits.div_ceil(8)).for_each(|row| tiff(row, samples, p));
    true
}
pub fn predictor(data: &[u8], params: impl Into<PredictorParams>) -> Decoded {
    let p = params.into();
    let mut result = Decoded::default();
    if p.predictor == 1 {
        result.complete = result.append(data, data.len()).is_some();
        return result;
    }
    if p.colors == 0 || p.columns == 0 || !matches!(p.bits_per_component, 1 | 2 | 4 | 8 | 16) {
        return result;
    }
    let Some(samples) = p.colors.checked_mul(p.columns) else { return result };
    let Some(bits) = samples.checked_mul(p.bits_per_component) else { return result };
    let width = bits.div_ceil(8);
    let stride = (p.colors * p.bits_per_component).div_ceil(8);
    if p.predictor == 2 {
        let len = data.len() as u64;
        // Con muestras de menos de un byte se va una a una. Y cinco nanosegundos por fila, que puede ser de un byte.
        let each = match p.bits_per_component {
            8 => len / 4,
            16 => len,
            bits => 28 / bits as u64 * len,
        };
        result.cost = each + 5 * (len / width as u64);
        if result.append(data, data.len()).is_none() {
            return result;
        }
        for row in result.data.chunks_mut(width) {
            tiff(row, samples, p)
        }
        result.complete = data.len().is_multiple_of(width);
    } else if (10..=15).contains(&p.predictor) {
        let pitch = width + 1;
        // Lo que cuesta un byte de cada tipo de fila, en dieciseisavos de nanosegundo: Average y Paeth van uno a uno.
        let slow = if stride <= 2 { 32 } else { 16 };
        let mut n = 0usize;
        for r in data.chunks(pitch).take_while(|r| r[0] <= 4) {
            n += 1;
            result.cost += 5 + [1, 4, 1, slow, slow][r[0] as usize] * r.len() as u64 / 16;
        }
        let size = data.len().min(n.saturating_mul(pitch));
        let Ok(mut out) = try_vec(size - n, 0u8) else { return result };
        let src = &data[..size];
        // Cada grupo empieza con None o Sub, salvo el primero, cuya fila anterior es cero.
        let workers = if size >= 262144 { pool::threads() } else { 1 };
        if workers == 1 {
            rows(src, &mut out, width, stride)
        } else {
            let group = n.div_ceil(workers);
            let mut jobs = Vec::new();
            let mut first = 0;
            let mut dst = &mut out[..];
            for i in 1..n {
                if i - first >= group && src[i * pitch] <= 1 {
                    let (head, tail) = dst.split_at_mut((i - first) * width);
                    jobs.push((&src[first * pitch..i * pitch], Mutex::new(head)));
                    dst = tail;
                    first = i;
                }
            }
            jobs.push((&src[first * pitch..], Mutex::new(dst)));
            pool::run(jobs.len(), |i| {
                let (input, output) = &jobs[i];
                rows(input, &mut output.lock().unwrap_or_else(|e| e.into_inner()), width, stride);
            });
        }
        result.data = out;
        result.complete = size == data.len() && size.is_multiple_of(pitch);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize, mut seed: u64) -> Vec<u8> {
        std::iter::repeat_with(|| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 56) as u8
        })
        .take(n)
        .collect()
    }

    /// Lo vectorial da lo mismo que lo escalar: cada tipo, tamaño de píxel y longitud, y grupos entrelazados.
    #[test]
    fn png_vector_matches_scalar() {
        for stride in 1..=8 {
            for len in (1..70).chain([997, 4099]) {
                let line = noise(len, len as u64);
                // Vecinos parecidos además de ruido, para que Paeth elija las tres ramas y empate.
                let above: Vec<u8> = noise(len, 7).iter().map(|v| if len % 2 == 0 { v & 3 } else { *v }).collect();
                for kind in 0..=5 {
                    for above in [&above[..], &[]] {
                        let (mut a, mut b) = (line.clone(), line.clone());
                        assert_eq!(png_row(kind, &mut a, above, stride), png_rest(kind, &mut b, above, stride, 0));
                        assert_eq!(a, b, "tipo {kind}, píxel {stride}, longitud {len}");
                        if kind == 4 && stride == 1 && !above.is_empty() {
                            // Con el primero ya hecho, por el camino general.
                            let mut b = line.clone();
                            b[0] = b[0].wrapping_add(above[0]);
                            png_rest(4, &mut b, above, 1, 1);
                            assert_eq!(a, b, "un byte por píxel, longitud {len}");
                        }
                    }
                }
                let mut rows = noise((len + 1) * 40 + len / 2, len as u64 + 1);
                let kinds = noise(40, stride as u64);
                rows.iter_mut()
                    .step_by(len + 1)
                    .zip(&kinds)
                    .for_each(|(r, k)| *r = if len % 3 == 0 { 4 } else { k % 6 });
                let mut expected = rows.clone();
                let mut last = above.clone();
                for r in expected.chunks_exact_mut(len + 1) {
                    png_rest(r[0], &mut r[1..], &last, stride, 0);
                    last.copy_from_slice(&r[1..]);
                }
                assert!(png_rows(&mut rows, len, stride, &above));
                assert!(rows == expected, "grupos, píxel {stride}, longitud {len}");
            }
        }
    }

    /// Paeth con todas las combinaciones de vecinos.
    #[test]
    fn paeth_exhaustive() {
        for a in 0..=255u8 {
            // Píxel 0: vale `a`. Píxel 1: `c` encima a la izquierda y `b` encima.
            for b in 0..=255u8 {
                let above: Vec<u8> = (0..=255u8).flat_map(|c| [c, c, c, b, b, b]).chain([0; 16]).collect();
                let mut row: Vec<u8> = vec![0; above.len()];
                for c in 0..256 {
                    // El píxel par anula lo anterior: el filtro suma la predicción, que se resta aquí.
                    let left = if c == 0 { 0 } else { paeth(a, b, (c - 1) as u8) };
                    let up_left = if c == 0 { 0 } else { b };
                    row[6 * c..6 * c + 3].fill(a.wrapping_sub(paeth(left, c as u8, up_left)));
                }
                let mut slow = row.clone();
                png_row(4, &mut row, &above, 3);
                png_rest(4, &mut slow, &above, 3, 0);
                assert!(row == slow, "{a} {b}");
            }
        }
    }
}
