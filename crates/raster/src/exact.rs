//! Área exacta de una banda de filas.
//!
//! Cada fila se parte en alturas donde las aristas ni empiezan, ni acaban, ni se cortan. En cada una basta ordenarlas
//! por `x` y contar vueltas: solo las que separan dentro de fuera suman o restan el área que tienen a su derecha. Con
//! muchas aristas la fila se divide además en franjas verticales, y así el coste depende de los cruces de cada zona y no
//! de los de la fila entera.
use crate::edges::Edge;
use gr_base::{Error, FULL, FillRule, Result, Span};

/// Por debajo de esto un píxel está vacío, y por encima de `1 - EPS`, lleno.
pub const EPS: f64 = 1e-6;
/// Alturas más finas que esto no se separan: su área no se ve.
const SLIVER: f64 = 1e-12;
/// Aristas por fila hasta las que no compensa dividirla en franjas.
const FEW: usize = 12;

/// Filas terminadas: `ends[i]` es el número de tramos acumulados al acabar la fila `i`.
#[derive(Default)]
pub struct Rows {
    pub ends: Vec<u32>,
    pub spans: Vec<Span>,
    pub values: Vec<f32>,
}

/// Dónde se vuelca una fila ya acumulada.
pub trait Sink {
    /// `len` píxeles de cobertura `v` desde `x`, de izquierda a derecha y sin solaparse.
    fn run(&mut self, x: usize, len: usize, v: f64);
    /// Fila acabada.
    fn end(&mut self) -> Result<()>;
    /// Una fila igual que la última.
    fn again(&mut self) -> Result<()>;
}

impl Sink for Rows {
    #[inline]
    fn run(&mut self, x: usize, len: usize, v: f64) {
        Rows::run(self, x, len, v)
    }
    fn end(&mut self) -> Result<()> {
        Rows::end(self)
    }
    fn again(&mut self) -> Result<()> {
        self.repeat(1)
    }
}

impl Rows {
    pub fn truncate(&mut self, rows: usize, spans: usize, values: usize) {
        self.ends.truncate(rows);
        self.spans.truncate(spans);
        self.values.truncate(values);
    }

    /// Añade `len` píxeles de cobertura `v` desde `x` a la fila abierta.
    pub fn run(&mut self, x: usize, len: usize, v: f64) {
        if len == 0 || v <= EPS {
            return;
        }
        let first = self.ends.last().map_or(0, |&n| n as usize);
        let full = v >= 1.0 - EPS;
        let at = if full { FULL } else { self.values.len() as u32 };
        if !full {
            self.values.resize(self.values.len() + len, v as f32);
        }
        if self.spans.len() > first
            && let Some(s) = self.spans.last_mut()
            && s.x as usize + s.len as usize == x
            && (s.at == FULL) == full
            && (full || s.at + s.len == at)
        {
            s.len += len as u32;
            return;
        }
        self.spans.push(Span { x: x as i32, len: len as u32, at });
    }

    /// Cierra la fila.
    pub fn end(&mut self) -> Result<()> {
        if self.spans.len() >= FULL as usize || self.values.len() >= FULL as usize {
            return Err(Error::Limit("cobertura"));
        }
        self.ends.push(self.spans.len() as u32);
        Ok(())
    }

    /// Repite `times` veces la última fila cerrada compartiendo sus valores.
    pub fn repeat(&mut self, times: usize) -> Result<()> {
        let n = self.ends.len();
        let a = if n > 1 { self.ends[n - 2] as usize } else { 0 };
        let b = self.ends[n - 1] as usize;
        for _ in 0..times {
            self.spans.extend_from_within(a..b);
            self.end()?;
        }
        Ok(())
    }
}

/// Trozo de arista dentro de una fila.
#[derive(Clone, Copy)]
struct Seg {
    xa: f64,
    ya: f64,
    xb: f64,
    yb: f64,
    k: f64,
    d: i32,
    /// +1 si a su derecha empieza el interior, -1 si acaba, 0 si no es frontera; vale desde la altura `since`.
    role: i32,
    since: f64,
}

impl Seg {
    fn at(&self, y: f64) -> f64 {
        if y <= self.ya {
            self.xa
        } else if y >= self.yb {
            self.xb
        } else {
            (self.xa + (y - self.ya) * self.k).clamp(self.left(), self.right())
        }
    }
    fn left(&self) -> f64 {
        self.xa.min(self.xb)
    }
    fn right(&self) -> f64 {
        self.xa.max(self.xb)
    }
}

/// Acumulador de una fila: `acc` guarda diferencias de cobertura, y `bits` qué píxeles se han tocado.
#[derive(Default)]
pub(crate) struct Acc {
    acc: Vec<f64>,
    bits: Vec<u64>,
}

impl Acc {
    /// Sitio para filas de `w` píxeles.
    pub(crate) fn room(&mut self, w: usize) -> Result<()> {
        // Una fila toca como mucho hasta `w + 1`; lo demás es para que `line` no tenga que mirarlo.
        if self.acc.len() < w + 3 {
            self.acc = gr_base::try_vec(w + 3, 0.0)?;
            self.bits = gr_base::try_vec(w / 64 + 2, 0)?;
        }
        Ok(())
    }

    #[inline]
    fn add(&mut self, i: usize, v: f64) {
        self.acc[i] += v;
        self.bits[i >> 6] |= 1 << (i & 63);
    }

    /// Área a la derecha del segmento, con signo `role`.
    ///
    /// Que una arista quepa en un píxel o pase al siguiente no lo adivina el procesador, y fallar costaba más que las
    /// dos cuentas juntas: se hacen las dos y se elige.
    #[inline]
    pub(crate) fn line(&mut self, x0: f64, x1: f64, dy: f64) {
        let (l, r) = if x0 < x1 { (x0, x1) } else { (x1, x0) };
        let i = l as usize;
        let (x, e) = (i as f64, i as f64 + 1.0);
        if r > e + 1.0 {
            return self.long(l, r, dy);
        }
        let one = r <= e;
        let v = dy * (0.5 * (l + r) - x);
        let s = dy / (r - l);
        let t = s * (e - l);
        let near = t * (0.5 * (l + e) - x);
        let u = s * (r - e);
        let far = u * 0.5 * (r - e);
        let pick = |a: f64, b: f64| if one { a } else { b };
        let acc = &mut self.acc[i..i + 3];
        acc[0] += pick(dy - v, t - near);
        acc[1] += pick(v, near + u - far);
        acc[2] += pick(0.0, far);
        let (at, touched) = (i & 63, 3 | (!one as u64) << 2);
        let bits = &mut self.bits[i >> 6..(i >> 6) + 2];
        bits[0] |= touched << at;
        bits[1] |= touched >> 1 >> (63 - at);
    }

    /// [`Acc::line`] de un segmento que pasa por tres píxeles o más.
    fn long(&mut self, l: f64, r: f64, dy: f64) {
        let i = l as usize;
        let e = i as f64 + 1.0;
        let s = dy / (r - l);
        let last = r.ceil() as usize - 1;
        let t = s * (e - l);
        let v = t * (0.5 * (l + e) - i as f64);
        self.add(i, t - v);
        let mut carry = v;
        for j in i + 1..last {
            self.add(j, carry + 0.5 * s);
            carry = 0.5 * s;
        }
        let (l, i) = (last as f64, last);
        let t = s * (r - l);
        let v = t * 0.5 * (r - l);
        self.add(i, carry + t - v);
        self.add(i + 1, v);
    }

    /// Vuelca la fila y deja el acumulador a cero.
    #[inline]
    pub(crate) fn flush(&mut self, w: usize, out: &mut impl Sink) -> Result<()> {
        let (mut sum, mut pos) = (0.0f64, 0usize);
        // Solo las palabras de esta fila: las hay de figuras anteriores más anchas.
        for (k, b) in self.bits[..(w + 2).div_ceil(64)].iter_mut().enumerate() {
            let mut m = std::mem::take(b);
            while m != 0 {
                let i = k * 64 + m.trailing_zeros() as usize;
                m &= m - 1;
                if i > pos {
                    out.run(pos, i - pos, sum);
                }
                sum += self.acc[i];
                self.acc[i] = 0.0;
                if i < w {
                    out.run(i, 1, sum);
                }
                pos = i + 1;
            }
        }
        if pos < w {
            out.run(pos, w - pos, sum);
        }
        out.end()
    }
}

fn inside(rule: FillRule, w: i32) -> bool {
    match rule {
        FillRule::NonZero => w != 0,
        FillRule::EvenOdd => w & 1 != 0,
    }
}

/// Parejas por arista que se comparan como mucho en cada banda.
pub const PAIRS: usize = 16;
/// Distancia a la que dos aristas se tocan.
const TOUCH: f64 = 1e-9;

/// Si ninguna arista toca a otra salvo en vértices comunes, las vueltas a cada lado no cambian en toda su longitud: deja
/// en `d` su papel de frontera (-1, 0 o 1) y devuelve `true`. Si se cortan o se rozan, o hay más de `most` parejas por
/// arista, no toca nada. `edges` va ordenado por `y0`.
pub fn settle(edges: &mut [Edge], rule: FillRule, turns: &mut Vec<i32>, most: usize) -> bool {
    turns.clear();
    turns.resize(edges.len(), 0);
    let mut pairs = 0;
    for i in 0..edges.len() {
        let s = edges[i];
        let ks = (s.x1 - s.x0) / (s.y1 - s.y0);
        let (sl, sr) = (s.x0.min(s.x1), s.x0.max(s.x1));
        let ms = 0.5 * (s.y0 + s.y1);
        for (j, t) in edges.iter().enumerate().skip(i + 1) {
            if t.y0 >= s.y1 {
                break;
            }
            pairs += 1;
            let (tl, tr) = (t.x0.min(t.x1), t.x0.max(t.x1));
            // ¿Está `s` a la izquierda de `t`?
            let before = if sr < tl - TOUCH {
                true
            } else if tr < sl - TOUCH {
                false
            } else {
                let (a, b) = (s.y0.max(t.y0), s.y1.min(t.y1)); // `a` es siempre `t.y0`
                if t.y0 == t.y1 {
                    let x = s.x0 + (a - s.y0) * ks;
                    if a > s.y0 && x > tl - TOUCH && x < tr + TOUCH {
                        return false;
                    }
                    continue;
                }
                let kt = (t.x1 - t.x0) / (t.y1 - t.y0);
                let p = s.x0 + (a - s.y0) * ks - t.x0;
                let q = if s.y1 == t.y1 { s.x1 - t.x1 } else { s.x0 + (b - s.y0) * ks - (t.x0 + (b - t.y0) * kt) };
                if (p.abs() <= TOUCH && s.y0 != t.y0) || (q.abs() <= TOUCH && s.y1 != t.y1) {
                    return false;
                }
                if (p < -TOUCH && q > TOUCH) || (p > TOUCH && q < -TOUCH) {
                    return false;
                }
                p + q <= 0.0
            };
            if before {
                let mt = 0.5 * (t.y0 + t.y1);
                turns[j] += if mt < s.y1 { s.d } else { 0 };
            } else {
                turns[i] += if ms >= t.y0 && ms < t.y1 { t.d } else { 0 };
            }
        }
        if pairs > most * edges.len() + 256 {
            return false;
        }
    }
    for (e, t) in edges.iter_mut().zip(turns) {
        e.d = inside(rule, *t + e.d) as i32 - inside(rule, *t) as i32;
    }
    true
}

/// Parte las aristas de `edges[from..]` donde se cortan o se rozan, para que [`settle`] las
/// admita. Mueve los puntos como mucho [`TOUCH`]. `false` si hay más de `most` parejas por arista o demasiados cortes.
pub fn untangle(edges: &mut Vec<Edge>, from: usize, cuts: &mut Vec<(usize, f64, f64)>, most: usize) -> bool {
    cuts.clear();
    let g = &edges[from..];
    let mut pairs = 0;
    for (i, s) in g.iter().enumerate() {
        let ks = (s.x1 - s.x0) / (s.y1 - s.y0);
        let (sl, sr) = (s.x0.min(s.x1), s.x0.max(s.x1));
        for (j, t) in g.iter().enumerate().skip(i + 1) {
            if t.y0 >= s.y1 {
                break;
            }
            pairs += 1;
            if sr < t.x0.min(t.x1) - TOUCH || t.x0.max(t.x1) < sl - TOUCH {
                continue;
            }
            let (a, b) = (t.y0, s.y1.min(t.y1));
            if a == b {
                // Una horizontal no suma área, pero al cruzarla cambian las vueltas.
                let x = s.x0 + (a - s.y0) * ks;
                if a > s.y0 && x > t.x0.min(t.x1) - TOUCH && x < t.x0.max(t.x1) + TOUCH {
                    let near = [t.x0, t.x1].into_iter().find(|v| (v - x).abs() <= TOUCH);
                    cuts.push((i, a, near.unwrap_or(x)));
                }
                continue;
            }
            let kt = (t.x1 - t.x0) / (t.y1 - t.y0);
            let p = s.x0 + (a - s.y0) * ks - t.x0;
            let q = if s.y1 == t.y1 { s.x1 - t.x1 } else { s.x0 + (b - s.y0) * ks - (t.x0 + (b - t.y0) * kt) };
            if p.abs() <= TOUCH && s.y0 != t.y0 {
                cuts.push((i, t.y0, t.x0));
            }
            if q.abs() <= TOUCH && s.y1 != t.y1 {
                cuts.push(if s.y1 < t.y1 { (j, s.y1, s.x1) } else { (i, t.y1, t.x1) });
            }
            if (p < -TOUCH && q > TOUCH) || (p > TOUCH && q < -TOUCH) {
                let y = a + (b - a) * (p / (p - q));
                let x = s.x0 + (y - s.y0) * ks;
                cuts.extend([(i, y, x), (j, y, x)]);
            }
        }
        if pairs > most * g.len() + 256 || cuts.len() > 4 * g.len() + 256 {
            return false;
        }
    }
    cuts.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    for &(i, y, x) in cuts.iter().rev() {
        // De abajo arriba: lo que queda en `i` es siempre lo de encima del corte.
        let e = &mut edges[from + i];
        if y > e.y0 && y < e.y1 {
            let below = Edge { x0: x, y0: y, ..*e };
            (e.x1, e.y1) = (x, y);
            edges.push(below);
        }
    }
    edges[from..].sort_unstable_by(|a, b| a.y0.total_cmp(&b.y0));
    true
}

/// Memoria de trabajo reutilizable.
#[derive(Default)]
pub struct Exact {
    acc: Acc,
    active: Vec<u32>,
    /// Horizontales de la fila.
    flat: Vec<u32>,
    row: Vec<Seg>,
    segs: Vec<Seg>,
    events: Vec<(f64, i32)>,
    ys: Vec<f64>,
    order: Vec<(f64, u32)>,
    head: Vec<u32>,
    next: Vec<(u32, u32)>,
    turns: Vec<i32>,
    pub work: u64,
}

impl Exact {
    fn room(&mut self, w: usize) -> Result<()> {
        self.acc.room(w)
    }

    /// Filas `y0..y1` de aristas que ya pasaron por [`settle`]: basta acumular las que son frontera.
    pub fn plain(&mut self, edges: &[Edge], (y0, y1): (usize, usize), w: usize, out: &mut Rows) -> Result<()> {
        self.room(w)?;
        self.active.clear();
        let (mut next, mut still) = (0, false);
        for y in y0..y1 {
            let (top, bot) = (y as f64, (y + 1) as f64);
            while next < edges.len() && edges[next].y0 < bot {
                if edges[next].d != 0 && edges[next].y0 < edges[next].y1 {
                    self.active.push(next as u32);
                    still = false;
                }
                next += 1;
            }
            if self.active.is_empty() {
                out.end()?;
                continue;
            }
            if still && self.active.iter().all(|&i| edges[i as usize].y1 >= bot) {
                out.repeat(1)?;
                continue;
            }
            still = true;
            let mut n = 0;
            for i in 0..self.active.len() {
                let id = self.active[i];
                let e = &edges[id as usize];
                let k = (e.x1 - e.x0) / (e.y1 - e.y0);
                let at = |y: f64| (e.x0 + (y - e.y0) * k).clamp(e.x0.min(e.x1), e.x0.max(e.x1));
                let (ya, xa) = if e.y0 >= top { (e.y0, e.x0) } else { (top, at(top)) };
                let (yb, xb) = if e.y1 <= bot { (e.y1, e.x1) } else { (bot, at(bot)) };
                self.acc.line(xa, xb, (yb - ya) * e.d as f64);
                still &= e.x0 == e.x1 && ya == top && e.y1 > bot;
                self.active[n] = id;
                n += (e.y1 > bot) as usize;
            }
            self.active.truncate(n);
            self.acc.flush(w, out)?;
        }
        Ok(())
    }

    /// Filas `y0..y1` de `edges` (ordenadas por `y0`), de `w` píxeles. Devuelve `false`, con `out` como estaba, si el
    /// trabajo contado pasa de `budget` por píxel.
    pub fn band(
        &mut self,
        edges: &[Edge],
        (y0, y1): (usize, usize),
        w: usize,
        rule: FillRule,
        budget: u64,
        out: &mut Rows,
    ) -> Result<bool> {
        let mark = (out.ends.len(), out.spans.len(), out.values.len());
        self.room(w)?;
        self.active.clear();
        self.work = 0;
        let mut next = 0;
        let mut still = false; // la fila anterior y esta son verticales completas idénticas
        for y in y0..y1 {
            let (top, bot) = (y as f64, (y + 1) as f64);
            let mut same = still;
            self.flat.clear();
            while next < edges.len() && edges[next].y0 < bot {
                let e = &edges[next];
                if e.y0 < e.y1 {
                    self.active.push(next as u32);
                    same = false;
                } else if e.y0 > top {
                    self.flat.push(next as u32);
                }
                next += 1;
            }
            if self.active.is_empty() {
                out.end()?;
                still = false;
                continue;
            }
            if same && self.active.iter().all(|&i| edges[i as usize].y1 >= bot) {
                out.repeat(1)?;
                continue;
            }
            self.row.clear();
            still = true;
            for &i in &self.active {
                let e = &edges[i as usize];
                let k = (e.x1 - e.x0) / (e.y1 - e.y0);
                let (lo, hi) = (e.x0.min(e.x1), e.x0.max(e.x1));
                let at = |y: f64| (e.x0 + (y - e.y0) * k).clamp(lo, hi);
                let (ya, xa) = if e.y0 >= top { (e.y0, e.x0) } else { (top, at(top)) };
                let (yb, xb) = if e.y1 <= bot { (e.y1, e.x1) } else { (bot, at(bot)) };
                still &= e.x0 == e.x1 && ya == top && yb == bot;
                if ya < yb {
                    self.row.push(Seg { xa, ya, xb, yb, k, d: e.d, role: 0, since: 0.0 });
                }
            }
            let n = self.active.len();
            self.active.retain(|&i| edges[i as usize].y1 > bot);
            still &= self.active.len() == n;
            self.work += 2 * self.row.len() as u64;
            let limit = budget * w as u64 * (y - y0 + 4) as u64;
            if self.row.len() <= FEW {
                std::mem::swap(&mut self.row, &mut self.segs);
                self.events.clear();
                self.strip(0, (0, w), w, (top, bot), rule, limit);
            } else {
                // Las horizontales no aportan área, pero cambian las vueltas del borde de las franjas que cruzan.
                for &i in &self.flat {
                    let e = &edges[i as usize];
                    self.row.push(Seg { xa: e.x0, ya: e.y0, xb: e.x1, yb: e.y1, k: 0.0, d: e.d, role: 0, since: 0.0 });
                }
                self.strips(w, (top, bot), rule, limit);
            }
            if self.work > limit {
                self.acc.acc.fill(0.0);
                self.acc.bits.fill(0);
                out.truncate(mark.0, mark.1, mark.2);
                return Ok(false);
            }
            self.acc.flush(w, out)?;
        }
        Ok(true)
    }

    /// Reparte la fila en franjas verticales y resuelve cada una con las vueltas que le entran por la izquierda.
    fn strips(&mut self, w: usize, ys: (f64, f64), rule: FillRule, limit: u64) {
        let lo = self.row.iter().fold(f64::INFINITY, |m, s| m.min(s.left()));
        let hi = self.row.iter().fold(0.0f64, |m, s| m.max(s.right()));
        let x0 = (lo as usize).min(w - 1);
        let wide = (hi as usize + 1).min(w) - x0;
        let step = (wide * 4 / self.row.len()).max(1).next_power_of_two();
        let n = wide.div_ceil(step);
        let of = |x: f64| ((x as usize).saturating_sub(x0) / step).min(n - 1);
        self.turns.clear();
        self.turns.resize(n + 1, 0);
        self.head.clear();
        self.head.resize(n, u32::MAX);
        self.next.clear();
        for (i, s) in self.row.iter().enumerate() {
            let (a, b) = (of(s.left()), of(s.right()));
            if s.ya <= ys.0 {
                self.turns[of(s.xa) + 1] += s.d;
            }
            for h in &mut self.head[a..=b] {
                self.next.push((i as u32, *h));
                *h = self.next.len() as u32 - 1;
            }
            self.work += (b - a) as u64;
            if self.work > limit {
                return;
            }
        }
        let mut turns = 0;
        for j in 0..n {
            turns += self.turns[j];
            let c0 = x0 + j * step;
            let c1 = if j + 1 == n { w } else { c0 + step };
            self.segs.clear();
            self.events.clear();
            let mut at = self.head[j];
            while at != u32::MAX {
                let (i, next) = self.next[at as usize];
                at = next;
                self.cut(self.row[i as usize], j > 0, j + 1 < n, c0 as f64, c1 as f64);
            }
            self.strip(turns, (c0, c1), w, ys, rule, limit);
            if self.work > limit {
                return;
            }
        }
    }

    /// Recorta un trozo a la franja `c0..c1` y anota dónde cruza el borde izquierdo.
    fn cut(&mut self, mut s: Seg, left: bool, right: bool, c0: f64, c1: f64) {
        let o = s;
        // La misma cuenta en las dos franjas vecinas: el corte cae en el mismo sitio.
        let cross = |c: f64| (o.ya + (c - o.xa) * ((o.yb - o.ya) / (o.xb - o.xa))).clamp(o.ya, o.yb);
        if left {
            if o.xa < c0 && o.xb >= c0 {
                (s.xa, s.ya) = (c0, cross(c0));
                self.events.push((s.ya, -s.d));
            } else if o.xb < c0 && o.xa >= c0 {
                (s.xb, s.yb) = (c0, cross(c0));
                self.events.push((s.yb, s.d));
            }
        }
        if right {
            if o.xa < c1 && o.xb >= c1 {
                (s.xb, s.yb) = (c1, cross(c1));
            } else if o.xb < c1 && o.xa >= c1 {
                (s.xa, s.ya) = (c1, cross(c1));
            }
        }
        if s.ya < s.yb {
            self.segs.push(s);
        }
    }

    /// Acumula el área interior de una franja. `turns`: vueltas en su esquina superior izquierda. Con miles de trozos que se
    /// cortan todos con todos el trabajo va con su cubo: al pasar de `limit` lo deja a medias, que la banda ya no vale.
    fn strip(
        &mut self,
        turns: i32,
        (c0, c1): (usize, usize),
        w: usize,
        (top, bot): (f64, f64),
        rule: FillRule,
        limit: u64,
    ) {
        let Exact { acc, segs, events, ys, order, work, .. } = self;
        ys.clear();
        ys.push(top);
        ys.extend(events.iter().map(|e| e.0));
        if segs.len() > 1 {
            segs.sort_unstable_by(|a, b| a.left().total_cmp(&b.left()));
        }
        for (i, s) in segs.iter().enumerate() {
            if s.ya > top {
                ys.push(s.ya);
            }
            if s.yb < bot {
                ys.push(s.yb);
            }
            let right = s.right();
            for t in &segs[i + 1..] {
                *work += 1;
                if t.left() >= right {
                    break;
                }
                let (a, b) = (s.ya.max(t.ya), s.yb.min(t.yb));
                if a < b {
                    let (p, q) = (s.at(a) - t.at(a), s.at(b) - t.at(b));
                    if (p < 0.0) != (q < 0.0) && p.abs().max(q.abs()) > 1e-9 {
                        ys.push(a + (b - a) * (p / (p - q)));
                    }
                }
            }
            if *work > limit {
                return;
            }
        }
        ys.push(bot);
        if ys.len() > 2 {
            ys.sort_unstable_by(f64::total_cmp);
            events.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        }
        order.clear();
        order.extend((0..segs.len() as u32).map(|i| (0.0, i)));
        let (mut a, mut turns, mut ev) = (top, turns, 0);
        for &b in &ys[1..] {
            if b - a < SLIVER {
                continue;
            }
            let mid = 0.5 * (a + b);
            while ev < events.len() && events[ev].0 <= mid {
                turns += events[ev].1;
                ev += 1;
            }
            // El orden de la altura anterior casi vale: inserción.
            let mut n = 0;
            for j in 0..order.len() {
                let i = order[j].1;
                let s = &mut segs[i as usize];
                if s.yb <= mid {
                    if s.role != 0 {
                        acc.line(s.at(s.since), s.xb, (s.yb - s.since) * s.role as f64);
                        s.role = 0;
                    }
                    continue;
                }
                let x = s.at(mid);
                let mut m = n;
                while m > 0 && order[m - 1].0 > x {
                    order[m] = order[m - 1];
                    m -= 1;
                }
                order[m] = (x, i);
                *work += 1 + (n - m) as u64;
                n += 1;
            }
            order.truncate(n);
            if *work > limit {
                return;
            }
            let mut t = turns;
            let mut now = inside(rule, t);
            if now {
                acc.add(c0, b - a);
            }
            for &(_, i) in order.iter() {
                let s = &mut segs[i as usize];
                if s.ya >= mid {
                    continue;
                }
                t += s.d;
                let then = inside(rule, t);
                let role = then as i32 - now as i32;
                now = then;
                if role != s.role {
                    if s.role != 0 {
                        acc.line(s.at(s.since), s.at(a), (a - s.since) * s.role as f64);
                    }
                    s.role = role;
                    s.since = a;
                }
            }
            if now && c1 < w {
                acc.add(c1, a - b);
            }
            a = b;
        }
        for s in segs.iter() {
            if s.role != 0 {
                let y = s.yb.min(a);
                acc.line(s.at(s.since), s.at(y), (y - s.since) * s.role as f64);
            }
        }
    }
}
