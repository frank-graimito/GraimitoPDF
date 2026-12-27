//! Cobertura binaria en una rejilla regular de 8 × 8 muestras por píxel. Es peor que el área exacta para una figura, pero
//! las muestras se pueden intersecar: con miles de recortes casi iguales, multiplicar áreas no vale.
use crate::edges::{point, steps};
use gr_base::{FillRule, IRect, Path, Point, Seg};

/// Muestras por píxel y eje. La `i` está en `(i + 0.5) / GRID`.
pub const GRID: i32 = 8;
/// Aplanado, en píxeles: muy por debajo de lo que separa dos muestras.
const TOL: f64 = 0.01;

/// Cruces por fila que caben sin salir de su sitio.
const NEAR: usize = 7;
/// Con más aristas que estas, los cruces se reparten de píxel en píxel: si van de arriba abajo, los de todas las filas juntas son
/// cientos de megas en cada hilo.
const MANY: usize = 1 << 12;

/// Una arista sobre las filas `rows.0..rows.1`: cruza la fila `j` en `x + slope · j`, en muestras desde la izquierda del
/// área y contando que la muestra `i` está en `i`.
#[derive(Clone, Copy)]
struct Edge {
    rows: (u32, u32),
    x: f64,
    slope: f64,
    turn: i32,
}

impl Edge {
    /// Primera muestra a la derecha del cruce con la fila `j`.
    fn at(&self, j: usize) -> i32 {
        (self.x + self.slope * j as f64).ceil().clamp(-1e8, 1e8) as i32
    }
}

/// Primera muestra a la derecha de cada cruce, con el sentido en el bit bajo.
#[derive(Clone, Copy, Default)]
struct Row {
    n: u32,
    at: [i32; NEAR],
}

/// Un cruce de la fila `j`, de modo que ordenados quedan por filas.
fn far(j: usize, at: i32) -> u64 {
    (j as u64) << 32 | (at as u32 ^ 1 << 31) as u64
}

/// Cruces de un contorno con las filas de muestras de un área.
#[derive(Default)]
pub struct Samples {
    edges: Vec<Edge>,
    rows: Vec<Row>,
    /// Los que no caben en su fila, con ella delante ([`far`]).
    more: Vec<u64>,
    /// Filas cuyos cruces están repartidos, y la última que hay que repartir.
    ready: std::ops::Range<usize>,
    last: usize,
    /// Unidades de [`crate::spent`] de recorrer las aristas de la última figura y de repartir y ordenar sus cruces.
    pub(crate) work: u64,
    sorted: bool,
    /// Por fila: vueltas a la izquierda de lo vivo, cuántas aristas lo atraviesan y la última de ellas.
    turns: Vec<i32>,
    busy: Vec<u32>,
    edge: Vec<u32>,
    height: usize,
    origin: (f64, f64),
}

/// Una arista (cruce con la primera fila, pendiente, sentido, número) contra lo vivo de sus filas. Función aparte
/// para que el compilador sepa que los trozos no se pisan, y vectorice.
#[inline(never)]
fn pass(
    (x, slope, turn, id): (f32, f32, i32, u32),
    turns: &mut [i32],
    busy: &mut [u32],
    edge: &mut [u32],
    left: &[f32],
    right: &[f32],
) {
    // Holgura para el redondeo de f32: ante la duda se mira con exactitud.
    const SLACK: f32 = 1.0 / 64.0;
    let n = turns.len();
    let (busy, edge, left, right) = (&mut busy[..n], &mut edge[..n], &left[..n], &right[..n]);
    for i in 0..n {
        let x = x + slope * i as i32 as f32;
        // Con máscaras y no con condiciones: un salto por fila impide vectorizar.
        let before = -((x <= left[i] - SLACK) as i32);
        let across = !(before | -((x >= right[i] + SLACK) as i32)) as u32;
        turns[i] += turn & before;
        busy[i] = busy[i].wrapping_sub(across);
        edge[i] = (edge[i] & !across) | (id & across);
    }
}

/// Deja en `busy` un 0 si no hay nada que quitar en la fila y, si no, uno más de las aristas que la atraviesan.
/// Devuelve el mayor.
#[inline(never)]
fn settle(rule: FillRule, turns: &[i32], busy: &mut [u32], left: &[f32], right: &[f32]) -> u32 {
    let n = busy.len();
    let (turns, left, right) = (&turns[..n], &left[..n], &right[..n]);
    let bits = if rule == FillRule::EvenOdd { 1 } else { -1 };
    let mut most = 0;
    for j in 0..n {
        let out = (busy[j] != 0) | (turns[j] & bits == 0);
        let keep = -((out & (left[j] < right[j])) as i32) as u32;
        busy[j] = (busy[j] + 1) & keep;
        most = most.max(busy[j]);
    }
    most
}

fn inside(rule: FillRule, turns: i32) -> bool {
    if rule == FillRule::EvenOdd { turns & 1 != 0 } else { turns != 0 }
}

impl Samples {
    /// Recorre `path` (en píxeles) por las filas de `area`.
    pub fn set(&mut self, path: &Path, area: IRect) {
        self.edges.clear();
        self.height = area.height() * GRID as usize;
        self.origin = (area.x0 as f64, area.y0 as f64);
        let (top, bottom) = (area.y0 as f64, area.y1 as f64);
        let (mut start, mut cur) = (Point::default(), Point::default());
        for s in path.segs() {
            match s {
                Seg::Move(p) => {
                    self.line(cur, start);
                    (start, cur) = (p, p);
                }
                Seg::Line(p) => {
                    self.line(cur, p);
                    cur = p;
                }
                Seg::Curve(a, b, p) => {
                    self.curve([cur, a, b, p], top, bottom);
                    cur = p;
                }
                Seg::Close => {
                    self.line(cur, start);
                    cur = start;
                }
            }
        }
        self.line(cur, start);
    }

    /// Parte la curva por la mitad hasta que cada trozo son pocas cuerdas, y solo aplana los que tocan el área.
    fn curve(&mut self, c: [Point; 4], top: f64, bottom: f64) {
        const CHORDS: f64 = 8.0;
        let mid = |p: Point, q: Point| Point { x: 0.5 * (p.x + q.x), y: 0.5 * (p.y + q.y) };
        let mut stack = [(c, 0); 13];
        let mut n = 1;
        while n > 0 {
            n -= 1;
            let (c, depth) = stack[n];
            let (lo, hi) = c.iter().fold((f64::MAX, f64::MIN), |r, p| (r.0.min(p.y), r.1.max(p.y)));
            if !(lo < bottom && hi > top) {
                continue;
            }
            let chords = steps(&c, TOL);
            if chords <= CHORDS || depth == 12 {
                let k = chords.min(CHORDS) as u32;
                let mut cur = c[0];
                for i in 1..=k {
                    let q = if i == k { c[3] } else { point(&c, i as f64 / k as f64) };
                    self.line(cur, q);
                    cur = q;
                }
                continue;
            }
            let [p, a, b, q] = c;
            let (pa, ab, bq) = (mid(p, a), mid(a, b), mid(b, q));
            let (l, r) = (mid(pa, ab), mid(ab, bq));
            let m = mid(l, r);
            stack[n] = ([m, r, bq, q], depth + 1);
            stack[n + 1] = ([p, pa, l, m], depth + 1);
            n += 2;
        }
    }

    fn line(&mut self, p: Point, q: Point) {
        let k = GRID as f64;
        let (a, b, turn) = if p.y <= q.y { (p, q, 1) } else { (q, p, -1) };
        let (y0, y1) = ((a.y - self.origin.1) * k - 0.5, (b.y - self.origin.1) * k - 0.5);
        // Los NaN acaban en un rango vacío.
        let rows = (y0.ceil().max(0.0) as u32, (y1.ceil().max(0.0) as u32).min(self.height as u32));
        if rows.0 < rows.1 {
            let slope = (b.x - a.x) * k / (y1 - y0);
            self.edges.push(Edge { rows, x: (a.x - self.origin.0) * k - 0.5 - y0 * slope, slope, turn });
        }
    }

    /// Busca las filas en las que la figura no contiene todo lo vivo, que va de `left` a `right`: están entre las que
    /// devuelve, y [`Samples::spans`] dice cuáles son. En las demás no hay nada que mirar, y es lo normal: un bucle que el compilador
    /// vectoriza descarta las aristas que pasan de largo.
    pub fn cut(&mut self, rule: FillRule, left: &[f32], right: &[f32]) -> std::ops::Range<usize> {
        let n = self.height;
        self.turns.clear();
        self.turns.resize(n, 0);
        self.busy.clear();
        self.busy.resize(n, 0);
        // Solo cuenta donde `busy` no es 0, y ahí ya se ha escrito.
        self.edge.resize(self.edge.len().max(n), 0);
        self.work = 0;
        for (id, e) in self.edges.iter().enumerate() {
            self.work += 4 + (e.rows.1 - e.rows.0) as u64 / 4;
            let (id, r) = (id as u32, e.rows.0 as usize..e.rows.1 as usize);
            let (x, slope, turn) = ((e.x + e.slope * r.start as f64) as f32, e.slope as f32, e.turn);
            let e = (x, slope, turn, id);
            pass(
                e,
                &mut self.turns[r.clone()],
                &mut self.busy[r.clone()],
                &mut self.edge[r.clone()],
                &left[r.clone()],
                &right[r],
            );
        }
        let most = settle(rule, &self.turns, &mut self.busy, left, right);
        if most == 0 {
            return 0..0;
        }
        let first = self.busy.iter().position(|&b| b != 0).unwrap_or(0);
        let last = self.busy.iter().rposition(|&b| b != 0).map_or(0, |j| j + 1);
        (self.ready, self.last) = (0..0, last);
        first..last
    }

    /// Reparte los cruces por las filas en las que hay más de uno dentro de lo vivo, desde `first`.
    fn cross(&mut self, first: usize) {
        let last = if self.edges.len() > MANY { self.last.min(first + GRID as usize) } else { self.last };
        self.ready = first..last;
        if self.rows.len() < last {
            self.rows.resize(self.height, Row::default());
        }
        self.rows[first..last].iter_mut().for_each(|r| r.n = 0);
        self.more.clear();
        self.sorted = false;
        for e in &self.edges {
            for j in (e.rows.0 as usize).max(first)..(e.rows.1 as usize).min(last) {
                if self.busy[j] <= 2 {
                    continue;
                }
                let (at, row) = (e.at(j) << 1 | (e.turn > 0) as i32, &mut self.rows[j]);
                match row.at.get_mut(row.n as usize) {
                    Some(slot) => (*slot, row.n) = (at, row.n + 1),
                    None => self.more.push(far(j, at)),
                }
            }
        }
        // En la fila casi no cuesta; los demás se ordenan.
        self.work += (self.edges.len() + 8 * self.more.len()) as u64;
    }

    /// Tramos `inicio..fin` de muestras de dentro en la fila `j`, en orden y sin tocarse; fuera de lo vivo pueden no
    /// ser exactos. `false` si no hay nada que quitar.
    pub fn spans(&mut self, j: usize, rule: FillRule, out: &mut Vec<(i32, i32)>) -> bool {
        out.clear();
        match self.busy[j] {
            0 => return false,
            1 => return true, // todo fuera
            2 => {
                // Lo normal: una sola arista por medio, y se queda lo de un lado.
                let e = &self.edges[self.edge[j] as usize];
                match (inside(rule, self.turns[j]), inside(rule, self.turns[j] + e.turn)) {
                    (true, true) => return false,
                    (true, false) => out.push((i32::MIN, e.at(j))),
                    (false, true) => out.push((e.at(j), i32::MAX)),
                    (false, false) => {}
                }
                return true;
            }
            _ => {}
        }
        if !self.ready.contains(&j) {
            self.cross(j);
        }
        let row = self.rows[j];
        let mut at = row.at;
        let near = &mut at[..row.n as usize];
        let mut all;
        let row = if near.len() < NEAR {
            near.sort_unstable();
            near
        } else {
            if !self.sorted {
                self.more.sort_unstable();
                self.sorted = true;
            }
            let at = |j: usize| self.more.partition_point(|&m| m < far(j, i32::MIN));
            near.sort_unstable();
            all = near.to_vec();
            all.extend(self.more[at(j)..at(j + 1)].iter().map(|&m| (m as u32 ^ 1 << 31) as i32));
            // Son dos trozos ordenados, y este orden los junta.
            all.sort();
            &mut all[..]
        };
        let (mut turns, mut from) = (0, 0);
        for &at in row.iter() {
            let (x, was) = (at >> 1, inside(rule, turns));
            turns += if at & 1 != 0 { 1 } else { -1 };
            match (was, inside(rule, turns)) {
                (false, true) => match out.last() {
                    Some(l) if l.1 == x => from = out.pop().map_or(x, |l| l.0),
                    _ => from = x,
                },
                (true, false) if x > from => out.push((from, x)),
                _ => {}
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ring_and_a_star() {
        let mut p = Path::new();
        p.rect(1.0, 1.0, 4.0, 4.0);
        p.rect(2.0, 2.0, 1.0, 1.0);
        let mut s = Samples::default();
        let mut out = Vec::new();
        let live = |n: usize, x: f32| (vec![0.0; n], vec![x; n]);
        let (l, r) = live(48, 32.0);
        for (rule, y, want) in [
            (FillRule::NonZero, 20, vec![(8, 40)]),
            (FillRule::EvenOdd, 20, vec![(8, 16), (24, 40)]),
            (FillRule::EvenOdd, 7, vec![]),
            (FillRule::EvenOdd, 8, vec![(8, 40)]),
        ] {
            s.set(&p, IRect::new(0, 0, 4, 6));
            assert!(s.cut(rule, &l, &r).contains(&y));
            assert!(s.spans(y, rule, &mut out));
            out.iter_mut().for_each(|s| *s = (s.0.max(0), s.1.min(40)));
            assert_eq!(out, want);
        }
        // Un círculo cubre lo que dice su área.
        let k = 0.5522847498 * 9.0;
        let at = |x: f64, y: f64| Point { x: 10.0 + x, y: 10.0 + y };
        let mut p = Path::new();
        p.move_to(at(9.0, 0.0));
        p.curve_to(at(9.0, k), at(k, 9.0), at(0.0, 9.0));
        p.curve_to(at(-k, 9.0), at(-9.0, k), at(-9.0, 0.0));
        p.curve_to(at(-9.0, -k), at(-k, -9.0), at(0.0, -9.0));
        p.curve_to(at(k, -9.0), at(9.0, -k), at(9.0, 0.0));
        s.set(&p, IRect::new(0, 0, 20, 20));
        let (l, r) = live(160, 160.0);
        let mut n = 0;
        for j in s.cut(FillRule::NonZero, &l, &r) {
            assert!(s.spans(j, FillRule::NonZero, &mut out));
            n += out.iter().map(|s| s.1.min(160) - s.0.max(0)).sum::<i32>();
        }
        assert!((n as f64 / 64.0 - std::f64::consts::PI * 81.0).abs() < 0.5);
        // Un trozo de dentro no se toca, y muchas vueltas en la misma fila tampoco se pierden.
        let rows = s.cut(FillRule::NonZero, &[70.0; 160], &[90.0; 160]);
        assert_eq!(rows.filter(|&j| s.spans(j, FillRule::NonZero, &mut out)).count(), 16 + 2);
        // Medio círculo: de una sola arista por fila basta un lado.
        for j in s.cut(FillRule::NonZero, &[80.0; 160], &[160.0; 160]) {
            assert!(s.spans(j, FillRule::NonZero, &mut out) && out.iter().all(|s| s.0 == i32::MIN && s.1 < 153));
        }
        let mut p = Path::new();
        (0..10).for_each(|i| p.rect(i as f64, 0.0, 0.5, 2.0));
        s.set(&p, IRect::new(0, 0, 10, 1));
        assert_eq!(s.cut(FillRule::NonZero, &[0.0; 8], &[80.0; 8]).count(), 8);
        s.spans(3, FillRule::NonZero, &mut out);
        assert_eq!(out, (0..10).map(|i| (8 * i, 8 * i + 4)).collect::<Vec<_>>());
    }
}
