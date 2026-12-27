//! Figuras que no pasan de un píxel de lado. Tocan como mucho 2 × 2 píxeles, así que no hace falta barrer nada: el área
//! de cada uno sale exacta sumando trapecios, y una rejilla de 16 × 16 muestras por píxel dice qué parte de la tinta de
//! muchas figuras del mismo color cae encima de otra. Todo se acumula en enteros: el resultado no depende del orden en
//! que se junten.
use crate::Cap;
use gr_base::{FillRule, Matrix, Point};

/// Muestras por píxel y eje.
const GRID: usize = 16;
/// Un píxel entero en las unidades de `Cell::area`.
const ONE: f64 = 4294967296.0;

/// Tinta de un mismo color acumulada en un píxel.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Cell {
    /// Suma de áreas, solapes incluidos, en 2^-32 de píxel.
    area: u64,
    /// Suma de muestras tapadas por cada figura.
    hits: u64,
    /// Muestras tapadas por alguna.
    mask: [u64; 4],
}

impl Cell {
    /// Tinta sin forma conocida: solo su área.
    pub fn ink(area: f64) -> Cell {
        Cell { area: (area.clamp(0.0, 1.0) * ONE) as u64, ..Cell::default() }
    }

    pub fn add(&mut self, o: &Cell) {
        self.area = self.area.saturating_add(o.area);
        self.hits += o.hits;
        self.mask = std::array::from_fn(|i| self.mask[i] | o.mask[i]);
    }

    pub fn is_empty(&self) -> bool {
        self.area == 0 && self.hits == 0
    }

    /// Área de la unión: la suma de áreas por la fracción de muestras que no se repiten.
    pub fn coverage(&self) -> f32 {
        let union: u32 = self.mask.iter().map(|m| m.count_ones()).sum();
        // Sin solape vale el área exacta, también si las muestras no ven el margen de una figura suelta.
        // Así da igual si el lote necesitó calcular su máscara o solo su área.
        if union as usize == GRID * GRID && self.hits > union as u64 {
            return 1.0;
        }
        let once = if self.hits > union as u64 { union as f64 / self.hits as f64 } else { 1.0 };
        ((self.area as f64 / ONE * once) as f32).min(1.0)
    }
}

/// Una figura: su píxel superior izquierdo y los de `2 × 2` a partir de él, por filas.
pub struct Dab {
    pub x: i32,
    pub y: i32,
    pub cells: [Cell; 4],
}

/// Fases de la rejilla de muestras: la figura se coloca en ella a 1/4 de muestra.
const PHASES: usize = 4;
/// Los vértices se redondean a esta fracción de píxel: así dos figuras iguales en sitios distintos lo son bit a bit.
const FINE: f64 = 65536.0;

/// Forma de una figura, relativa a su primer punto. Se puede poner en muchos sitios: las muestras que tapa se calculan
/// una vez por fase.
#[derive(Default)]
pub struct Stamp {
    rule: FillRule,
    p: Vec<Point>,
    /// Los de la que se acaba de pedir, para compararla con la de antes.
    new: Vec<Point>,
    lo: Point,
    hi: Point,
    simple: bool,
    area: u64,
    masks: [Mask; PHASES * PHASES],
    /// Qué fases están ya en `masks`.
    ready: u16,
}

/// Muestras tapadas: filas desde `row`, con el bit 0 en la columna `col`.
#[derive(Clone, Copy, Default)]
struct Mask {
    row: i32,
    col: i32,
    rows: [u32; GRID + 2],
    /// Filas hasta la última con algo: casi todas las figuras no tapan ninguna muestra.
    used: usize,
}

impl Stamp {
    /// Cambia la forma por la del polígono (cerrado, en píxeles) de vértices `p`. `false` si mide más de un píxel de
    /// lado o no es finito.
    pub fn set(&mut self, p: impl Iterator<Item = Point>, rule: FillRule) -> bool {
        self.new.clear();
        // Todo de una pasada: son pocos vértices, y cada bucle más acaba en un salto que no se adivina. Si la figura cabe,
        // redondeados así ni las sumas ni los productos pierden nada: da igual el orden.
        let (mut lo, mut hi) = (Point { x: f64::MAX, y: f64::MAX }, Point { x: f64::MIN, y: f64::MIN });
        let (mut sum, mut twice, mut a) = (Point::default(), 0.0, Point::default());
        self.new.extend(p.map(|q| {
            let b = Point { x: (q.x * FINE).round() / FINE, y: (q.y * FINE).round() / FINE };
            lo = Point { x: lo.x.min(b.x), y: lo.y.min(b.y) };
            hi = Point { x: hi.x.max(b.x), y: hi.y.max(b.y) };
            sum = Point { x: sum.x + b.x, y: sum.y + b.y };
            // La arista desde el origen de la primera no suma nada.
            twice += a.x * b.y - a.y * b.x;
            a = b;
            b
        }));
        if rule == self.rule && self.new == self.p {
            return self.fits();
        }
        std::mem::swap(&mut self.p, &mut self.new);
        self.rule = rule;
        self.ready = 0;
        (self.lo, self.hi) = (lo, hi);
        if !self.fits() {
            return false;
        }
        let (n, b) = (self.p.len() as f64, self.p[0]);
        self.simple = is_simple(&self.p, Point { x: sum.x / n, y: sum.y / n });
        twice += a.x * b.y - a.y * b.x;
        self.area = (0.5 * twice.abs() * ONE) as u64;
        true
    }

    fn fits(&self) -> bool {
        // Quien llama midió antes de redondear.
        const SIDE: f64 = 1.0 + 1e-3;
        !self.p.is_empty() && self.hi.x - self.lo.x <= SIDE && self.hi.y - self.lo.y <= SIDE
    }

    /// Deposita la figura con su primer punto en `o`. Con `union` se anotan también las muestras; sin él solo sirve
    /// para una figura suelta. `None` si cae lejísimos.
    pub fn dab(&mut self, o: Point, union: bool) -> Option<Dab> {
        let (x0, y0) = (o.x + self.lo.x, o.y + self.lo.y);
        let (ox, oy) = (x0.floor(), y0.floor());
        if !(ox.abs() < 1e9 && oy.abs() < 1e9) {
            return None;
        }
        let mut d = Dab { x: ox as i32, y: oy as i32, cells: [Cell::default(); 4] };
        let at = Point { x: o.x - ox, y: o.y - oy };
        if union || !self.simple {
            self.sample(at, &mut d.cells);
        }
        if !self.simple {
            // Se corta a sí misma: la suma con signo no es su área.
            for c in &mut d.cells {
                c.area = c.hits << 24;
            }
        } else if at.x + self.hi.x <= 1.0 && at.y + self.hi.y <= 1.0 {
            d.cells[0].area = self.area;
        } else {
            for (c, a) in d.cells.iter_mut().zip(areas(&self.p, at)) {
                c.area = (a.abs().min(1.0) * ONE) as u64;
            }
        }
        Some(d)
    }

    fn sample(&mut self, at: Point, cells: &mut [Cell; 4]) {
        let (x, y) = (at.x * GRID as f64, at.y * GRID as f64);
        let (bx, by) = (x.floor(), y.floor());
        let phase = |f: f64| ((f * PHASES as f64) as usize).min(PHASES - 1);
        let (fx, fy) = (phase(x - bx), phase(y - by));
        let i = fy * PHASES + fx;
        if self.ready & 1 << i == 0 {
            let mid = |f: usize| (f as f64 + 0.5) / PHASES as f64;
            let rule = if self.simple { FillRule::EvenOdd } else { self.rule };
            let mut m = samples(&self.p, (mid(fx), mid(fy)), self.lo, rule);
            m.used = m.rows.iter().rposition(|&r| r != 0).map_or(0, |j| j + 1);
            self.masks[i] = m;
            self.ready |= 1 << i;
        }
        let m = &self.masks[i];
        let (row, col) = (m.row + by as i32, m.col + bx as i32);
        for (j, &bits) in m.rows[..m.used].iter().enumerate() {
            let j = row + j as i32;
            if bits == 0 || !(0..2 * GRID as i32).contains(&j) {
                continue;
            }
            let bits = if col >= 0 { (bits as u64) << col.min(32) } else { bits as u64 >> -col.max(-32) };
            let j = j as usize;
            for c in 0..2 {
                let bits = bits >> (c * GRID) & 0xFFFF;
                let cell = &mut cells[j / GRID * 2 + c];
                cell.hits += bits.count_ones() as u64;
                cell.mask[j % GRID / 4] |= bits << (j % 4 * GRID);
            }
        }
    }
}

/// Áreas con signo de `p`, desplazado a `o`, en los 2 × 2 píxeles que empiezan en el origen.
fn areas(p: &[Point], o: Point) -> [f64; 4] {
    // Diferencias por columna: el área de un píxel es la suma de las suyas y las de su izquierda.
    let mut acc = [[0.0f64; 3]; 2];
    let mut piece = |x0: f64, y0: f64, x1: f64, y1: f64, r: usize| {
        let mut put = |x0: f64, x1: f64, dy: f64, c: usize| {
            let v = dy * (0.5 * (x0 + x1) - c as f64);
            acc[r][c] += dy - v;
            acc[r][c + 1] += v;
        };
        let dy = y1 - y0;
        if x0 <= 1.0 && x1 <= 1.0 {
            put(x0, x1, dy, 0);
        } else if x0 >= 1.0 && x1 >= 1.0 {
            put(x0, x1, dy, 1);
        } else {
            let t = dy * (1.0 - x0) / (x1 - x0);
            let (l, r) = if x0 < 1.0 { (0, 1) } else { (1, 0) };
            put(x0, 1.0, t, l);
            put(1.0, x1, dy - t, r);
        }
    };
    let mut a = p[p.len() - 1];
    a = Point { x: a.x + o.x, y: a.y + o.y };
    for b in p {
        let b = Point { x: b.x + o.x, y: b.y + o.y };
        if a.y <= 1.0 && b.y <= 1.0 {
            piece(a.x, a.y, b.x, b.y, 0);
        } else if a.y >= 1.0 && b.y >= 1.0 {
            piece(a.x, a.y, b.x, b.y, 1);
        } else {
            let x = a.x + (1.0 - a.y) * (b.x - a.x) / (b.y - a.y);
            let (t, u) = if a.y < 1.0 { (0, 1) } else { (1, 0) };
            piece(a.x, a.y, x, 1.0, t);
            piece(x, 1.0, b.x, b.y, u);
        }
        a = b;
    }
    let [t, b] = acc;
    [t[0], t[0] + t[1], b[0], b[0] + b[1]]
}

/// ¿Se ve todo el contorno desde su centro, `c`, dando una sola vuelta? Entonces no se corta a sí mismo.
fn is_simple(p: &[Point], c: Point) -> bool {
    let (mut left, mut right, mut turns) = (false, false, 0);
    let mut a = p[p.len() - 1];
    for &b in p {
        let k = (a.x - c.x) * (b.y - c.y) - (a.y - c.y) * (b.x - c.x);
        left |= k > 0.0;
        right |= k < 0.0;
        turns += ((a.y < c.y) != (b.y < c.y)) as u32;
        a = b;
    }
    !(left && right) && turns <= 2
}

/// Muestras que tapa `p`, de esquina `lo`, con su origen en `o` (en muestras).
fn samples(p: &[Point], o: (f64, f64), lo: Point, rule: FillRule) -> Mask {
    const N: f64 = GRID as f64;
    const W: usize = GRID + 2;
    let (col, row) = ((lo.x * N + o.0).floor(), (lo.y * N + o.1).floor());
    let mut m = Mask { row: row as i32, col: col as i32, rows: [0; W], used: 0 };
    let put = |q: Point| Point { x: q.x * N + o.0 - col, y: q.y * N + o.1 - row };
    let mut a = put(p[p.len() - 1]);
    // Cada cruce de una fila cambia lo que hay desde su columna: con la regla par, voltea bits.
    let mut cross = |f: &mut dyn FnMut(usize, usize, i16)| {
        for &b in p {
            let b = put(b);
            let (t, u, d) = if a.y <= b.y { (a, b, 1) } else { (b, a, -1) };
            let (j0, j1) = ((t.y - 0.5).ceil().max(0.0) as usize, ((u.y - 0.5).ceil().max(0.0) as usize).min(W));
            if j0 < j1 {
                let k = (u.x - t.x) / (u.y - t.y);
                for j in j0..j1 {
                    let x = t.x + (j as f64 + 0.5 - t.y) * k;
                    f(j, ((x - 0.5).ceil().max(0.0) as usize).min(W), d);
                }
            }
            a = b;
        }
    };
    if rule == FillRule::EvenOdd {
        cross(&mut |j, i, _| m.rows[j] ^= u32::MAX << i);
        m.rows.iter_mut().for_each(|r| *r &= (1 << W) - 1);
    } else {
        let mut turns = [[0i16; W + 1]; W];
        cross(&mut |j, i, d| turns[j][i] += d);
        for (row, t) in m.rows.iter_mut().zip(&turns) {
            let mut w = 0;
            for (i, d) in t[..W].iter().enumerate() {
                w += d;
                *row |= ((w != 0) as u32) << i;
            }
        }
    }
    m
}

/// Lados de un remate redondo entero.
const ROUND: usize = 16;

/// Contorno del trazo de un segmento, de `(0, 0)` a `d`, con grosor `width` y pasado por la parte lineal de `m`. Vacío si
/// no pinta nada: longitud cero sin remate redondo.
pub fn line_outline(d: Point, width: f64, cap: Cap, m: &Matrix, out: &mut Vec<Point>) {
    out.clear();
    let len = d.x.hypot(d.y);
    if len == 0.0 && cap != Cap::Round {
        return;
    }
    let r = 0.5 * width;
    let (ux, uy) = if len > 0.0 { (d.x / len * r, d.y / len * r) } else { (r, 0.0) };
    let mut put = |x: f64, y: f64| out.push(m.apply_vec(Point { x, y }));
    match cap {
        Cap::Round => {
            // Dos medios polígonos regulares con el área del círculo.
            let step = std::f64::consts::TAU / ROUND as f64;
            let grow = (step / step.sin()).sqrt();
            for (end, sign) in [(d, 1.0), (Point::default(), -1.0)] {
                for i in 0..=ROUND / 2 {
                    if len == 0.0 && i == ROUND / 2 {
                        continue; // el disco no repite el vértice de unión
                    }
                    let (s, c) = (i as f64 * step - std::f64::consts::FRAC_PI_2).sin_cos();
                    let (s, c) = (s * grow * sign, c * grow * sign);
                    put(end.x + ux * c - uy * s, end.y + uy * c + ux * s);
                }
            }
        }
        _ => {
            let (ex, ey) = if cap == Cap::Square { (ux, uy) } else { (0.0, 0.0) };
            put(-ex + uy, -ey - ux);
            put(d.x + ex + uy, d.y + ey - ux);
            put(d.x + ex - uy, d.y + ey + ux);
            put(-ex - uy, -ey + ux);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gr_base::{IRect, Path};

    fn noise(s: &mut u64) -> f64 {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        (*s >> 11) as f64 / (1u64 << 53) as f64
    }

    fn dab(p: &[Point], rule: FillRule, union: bool) -> Dab {
        let mut s = Stamp::default();
        assert!(s.set(p.iter().map(|q| Point { x: q.x - p[0].x, y: q.y - p[0].y }), rule));
        s.dab(p[0], union).unwrap()
    }

    /// Polígonos al azar, muchos con cortes, contra el relleno general.
    #[test]
    fn matches_the_general_fill() {
        let mut s = 7;
        let (mut exact, mut crossed, mut bias) = (0, 0, 0.0);
        for i in 0..20_000 {
            let n = 3 + i % 6;
            let o = Point { x: 5.0 + noise(&mut s), y: 5.0 + noise(&mut s) };
            let p: Vec<_> =
                (0..n).map(|_| Point { x: o.x + 0.9 * noise(&mut s), y: o.y + 0.9 * noise(&mut s) }).collect();
            let mut path = Path::new();
            path.move_to(p[0]);
            p[1..].iter().for_each(|q| path.line_to(*q));
            let rule = if i % 2 == 0 { FillRule::NonZero } else { FillRule::EvenOdd };
            let want = crate::fill(&path, rule, IRect::new(0, 0, 12, 12)).unwrap();
            let c = p.iter().fold(Point::default(), |s, q| Point { x: s.x + q.x / n as f64, y: s.y + q.y / n as f64 });
            let simple = is_simple(&p, c);
            let tol = if simple { 1e-4 } else { 0.12 };
            if simple {
                exact += 1
            } else {
                crossed += 1
            }
            for union in [false, true] {
                let d = dab(&p, rule, union);
                let mut row = [0.0; 2];
                for j in 0..2 {
                    want.dense_row(d.y + j, d.x, &mut row);
                    for c in 0..2 {
                        let got = d.cells[j as usize * 2 + c].coverage();
                        bias += (got - row[c]) as f64;
                        assert!((got - row[c]).abs() < tol, "{i} {rule:?} {got} {row:?} {p:?}");
                    }
                }
            }
        }
        // Las muestras de una figura que se corta tienen ruido, pero no sesgo.
        assert!(exact > 3000 && crossed > 3000 && (bias / 80_000.0).abs() < 1e-3, "{bias}");
    }

    #[test]
    fn single_almost_full_pixel() {
        let p = [(0.01, 0.01), (0.99, 0.01), (0.99, 0.99), (0.01, 0.99)].map(|(x, y)| Point { x, y });
        let coverage = |union| dab(&p, FillRule::NonZero, union).cells[0].coverage();
        assert!((coverage(false) - 0.98 * 0.98).abs() < 1e-4);
        assert_eq!(coverage(true), coverage(false));
    }

    /// Discos repetidos no oscurecen, y una trama que lo cubre todo da el píxel lleno.
    #[test]
    fn union_of_many() {
        let mut o = Vec::new();
        line_outline(Point::default(), 0.24, Cap::Round, &Matrix::IDENTITY, &mut o);
        let area = std::f64::consts::PI * 0.0144;
        let at = |x: f64, y: f64| o.iter().map(|p| Point { x: p.x + x, y: p.y + y }).collect::<Vec<_>>();
        let mut c = Cell::default();
        for _ in 0..5 {
            c.add(&dab(&at(0.4, 0.5), FillRule::NonZero, true).cells[0]);
        }
        assert!((c.coverage() as f64 - area).abs() < 1e-3);
        let mut c = Cell::default();
        for i in 0..400 {
            let d = dab(&at((i % 20) as f64 * 0.075 - 0.2, (i / 20) as f64 * 0.075 - 0.2), FillRule::NonZero, true);
            if (0..=1).contains(&-d.x) && (0..=1).contains(&-d.y) {
                c.add(&d.cells[(-d.y * 2 - d.x) as usize]);
            }
        }
        assert_eq!(c.coverage(), 1.0);
        line_outline(Point::default(), 0.24, Cap::Square, &Matrix::IDENTITY, &mut o);
        assert!(o.is_empty() && !Stamp::default().set(o.iter().copied(), FillRule::NonZero));
    }
}
