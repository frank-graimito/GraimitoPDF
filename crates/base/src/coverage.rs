use crate::IRect;

/// `Span::at` de un tramo totalmente cubierto: no guarda valores.
pub const FULL: u32 = u32::MAX;

/// Tramo horizontal de `len` píxeles desde `x`. Si `at == FULL`, cobertura 1 en todos;
/// si no, `values[at..at + len]`, cada uno en 0..=1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub x: i32,
    pub len: u32,
    pub at: u32,
}

/// Cobertura dispersa de una figura dentro de `area`. Es la moneda común entre rasterizador, recortes y
/// compositor.
///
/// Invariantes: `rows.len() == area.height() + 1`; los tramos de la fila `y` son
/// `spans[rows[y - y0]..rows[y - y0 + 1]]`, ordenados por `x`, sin solaparse y dentro de `area`.
/// Lo que no está en ningún tramo vale 0.
#[derive(Debug, Clone, PartialEq)]
pub struct Coverage {
    pub area: IRect,
    pub rows: Vec<u32>,
    pub spans: Vec<Span>,
    pub values: Vec<f32>,
}

impl Coverage {
    /// Rectángulo lleno.
    pub fn full(area: IRect) -> Self {
        let (w, h) = (area.width() as u32, area.height());
        if w == 0 {
            return Self::empty(area);
        }
        Coverage {
            area,
            rows: (0..=h as u32).collect(),
            spans: vec![Span { x: area.x0, len: w, at: FULL }; h],
            values: Vec::new(),
        }
    }

    pub fn empty(area: IRect) -> Self {
        Coverage { area, rows: vec![0; area.height() + 1], spans: Vec::new(), values: Vec::new() }
    }

    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    /// Tramos de la fila `y` (vacío si cae fuera).
    pub fn row(&self, y: i32) -> &[Span] {
        if y < self.area.y0 || y >= self.area.y1 {
            return &[];
        }
        let i = (y - self.area.y0) as usize;
        &self.spans[self.rows[i] as usize..self.rows[i + 1] as usize]
    }

    /// Valores de un tramo; `None` si está lleno.
    pub fn values(&self, s: &Span) -> Option<&[f32]> {
        (s.at != FULL).then(|| &self.values[s.at as usize..s.at as usize + s.len as usize])
    }

    /// Escribe la fila `y` densa en `out`, que empieza en la columna `x0`. Para pruebas y rutas simples.
    pub fn dense_row(&self, y: i32, x0: i32, out: &mut [f32]) {
        out.fill(0.0);
        let end = x0 as i64 + out.len() as i64;
        for s in self.row(y) {
            let (a, b) = ((s.x as i64).max(x0 as i64), (s.x as i64 + s.len as i64).min(end));
            if a >= b {
                continue;
            }
            let dst = &mut out[(a - x0 as i64) as usize..(b - x0 as i64) as usize];
            match self.values(s) {
                None => dst.fill(1.0),
                Some(v) => {
                    let k = (a - s.x as i64) as usize;
                    dst.copy_from_slice(&v[k..k + dst.len()]);
                }
            }
        }
    }

    /// Comprueba los invariantes; para `debug_assert!` y pruebas.
    pub fn is_valid(&self) -> bool {
        self.rows.len() == self.area.height() + 1
            && self.rows[0] == 0
            && self.rows.windows(2).all(|w| w[0] <= w[1])
            && self.rows.last().is_some_and(|&n| n as usize == self.spans.len())
            && (self.area.y0..self.area.y1).all(|y| {
                let mut x = self.area.x0 as i64;
                self.row(y).iter().all(|s| {
                    let ok = s.len > 0
                        && s.x as i64 >= x
                        && (s.at == FULL || s.at as usize + s.len as usize <= self.values.len());
                    x = s.x as i64 + s.len as i64;
                    ok && x <= self.area.x1 as i64
                })
            })
            && self.values.iter().all(|v| (0.0..=1.0).contains(v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_and_dense_rows() {
        let area = IRect::new(-2, 5, 6, 7);
        assert!(Coverage::full(area).is_valid() && Coverage::empty(area).is_valid());
        let c = Coverage {
            area,
            rows: vec![0, 2, 2],
            spans: vec![Span { x: -2, len: 2, at: 0 }, Span { x: 1, len: 3, at: FULL }],
            values: vec![0.25, 0.5],
        };
        assert!(c.is_valid());
        let mut r = [9.0; 4];
        c.dense_row(5, -1, &mut r);
        assert_eq!(r, [0.5, 0.0, 1.0, 1.0]);
        c.dense_row(6, -1, &mut r);
        assert_eq!(r, [0.0; 4]);
        assert!(c.row(99).is_empty());
        let mut bad = c.clone();
        bad.spans[1].x = -1;
        assert!(!bad.is_valid());
    }
}
