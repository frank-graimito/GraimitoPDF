//! Máscaras de muestras por píxel: qué puntos de la rejilla de [`Samples`] caen dentro de una figura, en una `u64`
//! por cada píxel que se pide.
//!
//! No sustituyen al área exacta de [`crate::fill`]: sirven donde en un píxel coinciden bordes de varias figuras y hace
//! falta saber *dónde* cubre cada una, no solo cuánto, para no multiplicar coberturas que no son independientes.
use crate::samples::{GRID, Samples};
use gr_base::{Error, FillRule, IRect, Path, Result};

const SUB: usize = GRID as usize;

/// Memoria de trabajo compartida por las figuras de una banda.
#[derive(Default)]
pub struct Masks {
    samples: Samples,
    spans: Vec<(i32, i32)>,
    left: Vec<f32>,
    right: Vec<f32>,
}

impl Masks {
    /// Una `u64` por píxel de `at` (ordenados por filas y, dentro de cada una, por `x`): el bit `8·j + i` dice si el
    /// punto `((i + ½)/8, (j + ½)/8)` del píxel queda dentro de `path` según `rule`. Una muestra que cae justo en un
    /// borde es de la figura que queda a su derecha: dos figuras que comparten un borde se reparten las muestras sin
    /// dejar ninguna ni pisarse.
    ///
    /// Se hace por tandas de filas seguidas ([`groups`]), cada una con su caja: lo que el contorno tiene lejos de los
    /// píxeles pedidos no se aplana. El coste es el del contorno por cada tanda, más el de sus filas.
    pub fn set(&mut self, path: &Path, rule: FillRule, at: &[(i32, i32)], out: &mut Vec<u64>) -> Result<()> {
        out.clear();
        out.try_reserve(at.len()).map_err(|_| Error::Limit("memoria de muestras"))?;
        out.resize(at.len(), 0);
        if path.is_empty() {
            return Ok(());
        }
        let mut from = 0;
        for group in groups(at) {
            self.rows(path, rule, group, &mut out[from..from + group.len()])?;
            from += group.len();
        }
        Ok(())
    }

    fn rows(&mut self, path: &Path, rule: FillRule, at: &[(i32, i32)], out: &mut [u64]) -> Result<()> {
        let (Some(first), Some(last)) = (at.first(), at.last()) else { return Ok(()) };
        let (x0, x1) = at.iter().fold((i32::MAX, i32::MIN), |(a, b), p| (a.min(p.0), b.max(p.0)));
        let area = IRect::new(x0, first.1, x1.saturating_add(1), last.1.saturating_add(1));
        let (w, h) = (area.width(), area.height());
        if w == 0 || h == 0 {
            return Ok(());
        }
        let cols = (SUB * w).min(i32::MAX as usize) as i32;
        // Todo el ancho del área está vivo en todas las filas de muestras.
        let Self { samples: s, spans, left, right } = self;
        if left.len().min(right.len()) < SUB * h {
            *left = gr_base::try_vec(SUB * h, 0.0)?;
            *right = gr_base::try_vec(SUB * h, cols as f32)?;
        } else {
            right[..SUB * h].fill(cols as f32);
        }
        s.set(path, area);
        let cut = s.cut(rule, &left[..SUB * h], &right[..SUB * h]);
        let mut from = 0;
        for line in at.chunk_by(|a, b| a.1 == b.1) {
            let masks = &mut out[from..from + line.len()];
            from += line.len();
            let row = (line[0].1 as i64 - area.y0 as i64).clamp(0, h as i64 - 1) as usize;
            for (sub, j) in (SUB * row..SUB * (row + 1)).enumerate() {
                // Fuera de las filas que devuelve `cut`, o si `spans` no encuentra nada que quitar, todo queda dentro.
                if !cut.contains(&j) || !s.spans(j, rule, spans) {
                    masks.iter_mut().for_each(|m| *m |= 0xFF << (SUB * sub));
                    continue;
                }
                for &(a, b) in spans.iter() {
                    let (a, b) = (a.clamp(0, cols) as usize, b.clamp(0, cols) as usize);
                    if a < b {
                        span(line, masks, x0, a, b, SUB * sub);
                    }
                }
            }
        }
        crate::fill::spend(s.work);
        Ok(())
    }
}

/// Calcula una sola tanda sin conservar la memoria de trabajo.
pub fn masks(path: &Path, rule: FillRule, at: &[(i32, i32)], out: &mut Vec<u64>) -> Result<()> {
    Masks::default().set(path, rule, at, out)
}

/// Las tandas de filas seguidas de una lista de píxeles ordenada por filas.
pub fn groups(at: &[(i32, i32)]) -> impl Iterator<Item = &[(i32, i32)]> {
    at.chunk_by(|a, b| b.1 as i64 - a.1 as i64 <= 1)
}

/// Enciende las muestras `a..b` (no vacío, contadas desde `x0`) de una sublínea, que ocupa los 8 bits desde
/// `shift`, en los píxeles pedidos de su fila.
fn span(line: &[(i32, i32)], masks: &mut [u64], x0: i32, a: usize, b: usize, shift: usize) {
    let col = |p: &(i32, i32)| (p.0 as i64 - x0 as i64) as usize;
    let first = line.partition_point(|p| col(p) < a / SUB);
    for (p, m) in line[first..].iter().zip(&mut masks[first..]) {
        let base = col(p) * SUB;
        if base >= b {
            break;
        }
        let (lo, hi) = (a.max(base) - base, b.min(base + SUB) - base);
        *m |= ((0xFF_u64 << lo) & (0xFF >> (SUB - hi))) << shift;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gr_base::Point;

    fn poly(points: &[(f64, f64)]) -> Path {
        let mut p = Path::new();
        p.move_to(Point { x: points[0].0, y: points[0].1 });
        points[1..].iter().for_each(|&(x, y)| p.line_to(Point { x, y }));
        p.close();
        p
    }

    /// Miles de aristas de arriba abajo cruzan todas las filas: se reparten por trozos, dan lo mismo y se cobra ordenarlas.
    #[test]
    fn crowded_rows_are_paid() {
        let n = 5000;
        let x = |i: usize| (i * 37 % 61) as f64 / 7.0;
        let zigzag = poly(&(0..n).map(|i| (x(i), 64.0 * (i % 2) as f64)).collect::<Vec<_>>());
        crate::spent();
        let all = mask(&zigzag, FillRule::EvenOdd, IRect::new(0, 0, 8, 64));
        assert!(crate::spent() > n as u64 * 512 * 7);
        // Cada fila de píxeles por su cuenta: ahí no hay más que un trozo.
        for y in 0..64 {
            let row = mask(&zigzag, FillRule::EvenOdd, IRect::new(0, y, 8, y + 1));
            assert_eq!(row, all[8 * y as usize..][..8]);
        }
    }

    fn mask(path: &Path, rule: FillRule, area: IRect) -> Vec<u64> {
        let at: Vec<_> = (area.y0..area.y1).flat_map(|y| (area.x0..area.x1).map(move |x| (x, y))).collect();
        let mut out = Vec::new();
        masks(path, rule, &at, &mut out).unwrap();
        out
    }

    #[test]
    fn counts_match_the_area_and_shared_edges_split_the_samples() {
        let area = IRect::new(2, 3, 9, 8);
        // Dos triángulos que comparten la diagonal, más grandes que el área: entre los dos, todas las muestras, una vez.
        let (a, b) = (poly(&[(0.0, 0.0), (13.3, 0.0), (0.0, 11.7)]), poly(&[(13.3, 0.0), (13.3, 11.7), (0.0, 11.7)]));
        let (ma, mb) = (mask(&a, FillRule::NonZero, area), mask(&b, FillRule::NonZero, area));
        assert!(ma.iter().zip(&mb).all(|(a, b)| a ^ b == u64::MAX));
        assert!(ma.iter().any(|m| m.count_ones() % 64 != 0));
        // Un rectángulo: la muestra que cae justo en el borde derecho o inferior queda fuera; la primera columna y la
        // primera sublínea, a la izquierda y encima del borde, también.
        let r = poly(&[(3.07, 4.07), (5.5625, 4.07), (5.5625, 6.3125), (3.07, 6.3125)]);
        let m = mask(&r, FillRule::NonZero, area);
        assert_eq!(m.iter().map(|m| m.count_ones()).sum::<u32>(), 19 * 17);
        // El píxel (3, 4): fila 1 y columna 1 del área, de 7 de ancho.
        assert_eq!(m[7 + 1], u64::MAX << 8 & !0x0101_0101_0101_0101);
        // Par-impar: el hueco de dos contornos anidados con el mismo sentido.
        let mut ring = poly(&[(2.0, 3.0), (9.0, 3.0), (9.0, 8.0), (2.0, 8.0)]);
        ring.append(&poly(&[(4.0, 4.0), (6.0, 4.0), (6.0, 6.0), (4.0, 6.0)]));
        let even = mask(&ring, FillRule::EvenOdd, area);
        assert_eq!(even.iter().filter(|&&m| m == 0).count(), 4);
        assert!(mask(&ring, FillRule::NonZero, area).iter().all(|&m| m == u64::MAX));
        // Pedir solo algunos píxeles da lo mismo que pedirlos todos.
        let some = [(3, 4), (8, 4), (5, 7)];
        let mut out = Vec::new();
        masks(&r, FillRule::NonZero, &some, &mut out).unwrap();
        assert!(some.iter().zip(&out).all(|(&(x, y), &o)| o == m[(y - 3) as usize * 7 + (x - 2) as usize]));
    }
}
