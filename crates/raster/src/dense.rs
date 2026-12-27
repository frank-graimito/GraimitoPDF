//! Bandas con tantos cruces que el arreglo exacto no compensa: integración por sublíneas.
//!
//! Cada píxel se mide dos veces: con `L` sublíneas horizontales, integradas en toda su longitud, y con `L` verticales.
//! Los cortes de cada arista se calculan en f64 y se agrupan en casillas (256, 512 o 1024 por píxel) para obtener
//! las vueltas sin ordenar. Si se repiten en todas las sublíneas del haz se integran una sola vez, sin casillas.
//! Una arista casi paralela a unas sublíneas se mide mal con ellas y bien con las otras: las dos medidas se ponderan por
//! el inverso de su varianza, estimada con las diferencias entre sublíneas vecinas y suavizada en un entorno.
//! Los cortes perpendiculares al haz señalan el detalle que puede quedar entre las sublíneas del otro eje.
use crate::edges::Edge;
use crate::fill::BAND;
use gr_base::{FillRule, Result, try_vec};
use std::ops::Range;

/// Columnas por tesela.
const TILE: usize = 16;
/// Radio del entorno en el que se suaviza la varianza.
const SMOOTH: usize = 4;

type Lanes<const L: usize> = [i16; L];

/// Arista vista por un haz de sublíneas: las corta de la `l0` a la `l1`, la primera en `u` y cada una `du` más allá (en
/// 2^-32 de píxel, a lo largo de la sublínea).
#[derive(Clone, Copy)]
struct Ray {
    u: i64,
    du: i64,
    l0: u32,
    l1: u32,
    d: i32,
}

/// Cortes seguidos dentro de un mismo píxel.
#[derive(Clone, Copy, Default)]
struct Hit {
    u: u32,
    du: u32,
    d: i16,
    lane: u8,
    n: u8,
}

/// Primera sublínea en `v` o más allá. La misma cuenta para todos los extremos: contornos cerrados cuadran siempre.
fn lane<const L: usize>(v: f64) -> u32 {
    (v * L as f64 - 0.5).ceil().max(0.0) as u32
}

impl Ray {
    fn new<const L: usize>((v0, u0): (f64, f64), (v1, u1): (f64, f64), nu: usize, lines: u32, d: i32) -> Option<Ray> {
        let (l0, l1) = (lane::<L>(v0), lane::<L>(v1).min(lines));
        if l0 >= l1 {
            return None;
        }
        let k = (u1 - u0) / (v1 - v0);
        let (lo, hi) = (u0.min(u1), u0.max(u1));
        let at = |l: u32| {
            let v = (l as f64 + 0.5) / L as f64;
            let u = (u0 + (v - v0) * k).clamp(lo, hi);
            ((u * 4294967296.0) as i64).clamp(0, ((nu as i64) << 32) - 1)
        };
        let (a, b) = (at(l0), at(l1 - 1));
        let n = (l1 - l0 - 1).max(1) as i64;
        Some(Ray { u: a, du: (b - a) / n, l0, l1, d })
    }

    /// Los cortes que caen en los píxeles `c0..c1`, con `u` relativa a `c0`.
    fn window(self, c0: usize, c1: usize) -> Option<Ray> {
        let (a, b, s) = ((c0 as i64) << 32, (c1 as i64) << 32, self.du.abs());
        let n = (self.l1 - self.l0) as i64;
        let u = self.u;
        // Cuántos quedan antes de la ventana y cuántos hasta que sale de ella.
        let (skip, stop) = match self.du.signum() {
            0 => (if u < a { n } else { 0 }, if u < b { n } else { 0 }),
            1 => ((a - u + s - 1).max(0) / s, (b - u + s - 1).max(0) / s),
            _ => (if u >= b { (u - b) / s + 1 } else { 0 }, if u >= a { (u - a) / s + 1 } else { 0 }),
        };
        let (skip, stop) = (skip, stop.min(n));
        (skip < stop).then(|| Ray {
            u: u + self.du * skip - a,
            l1: self.l0 + stop as u32,
            l0: self.l0 + skip as u32,
            ..self
        })
    }

    /// Los cortes con sublíneas desde la `l`, numeradas a partir de ella.
    fn from(self, l: u32) -> Option<Ray> {
        let l0 = self.l0.max(l);
        (l0 < self.l1).then(|| Ray { u: self.u + self.du * (l0 - self.l0) as i64, l0: l0 - l, l1: self.l1 - l, ..self })
    }
}

#[derive(Default)]
pub struct Dense<const L: usize> {
    rays: Vec<Ray>,
    active: Vec<Ray>,
    hits: Vec<Hit>,
    /// Vueltas de cada sublínea vertical en el borde superior de la banda.
    above: Vec<i16>,
    /// `list[tiles[t]..tiles[t + 1]]`: aristas de la tesela `t`.
    tiles: Vec<u32>,
    list: Vec<u32>,
    bins: Vec<Lanes<L>>,
    /// Cobertura y varianza horizontales, y luego verticales.
    maps: [Vec<f32>; 4],
    sums: Vec<f32>,
}

impl<const L: usize> Dense<L> {
    /// Si guarda más memoria de la que conviene dejar en un hilo parado.
    pub fn bulky(&self) -> bool {
        self.hits.capacity() > 1 << 16 || self.list.capacity() > 1 << 18
    }

    /// Cobertura de las filas `y0..y1`, densa, en `out` (`w` valores por fila). `ranges`: los trozos de `edges` que
    /// pueden tocar la banda. Devuelve el trabajo adicional de ordenar cortes.
    pub fn band<R: Iterator<Item = Range<usize>> + Clone>(
        &mut self,
        edges: &[Edge],
        ranges: R,
        (y0, y1): (usize, usize),
        w: usize,
        rule: FillRule,
        out: &mut Vec<f32>,
    ) -> Result<u64> {
        let mut work = 0u64;
        let h = y1 - y0;
        for m in &mut self.maps {
            m.clear();
            m.extend(try_vec(w * h, 0.0f32)?);
        }
        let (top, bot) = (y0 as f64, y1 as f64);
        // Trozo de arista dentro de la banda, con `y` relativa a ella.
        let clip = |e: &Edge| {
            let k = (e.x1 - e.x0) / (e.y1 - e.y0);
            let (lo, hi) = (e.x0.min(e.x1), e.x0.max(e.x1));
            let at = |y: f64| (e.x0 + (y - e.y0) * k).clamp(lo, hi);
            let (ya, xa) = if e.y0 >= top { (e.y0, e.x0) } else { (top, at(top)) };
            let (yb, xb) = if e.y1 <= bot { (e.y1, e.x1) } else { (bot, at(bot)) };
            (xa, ya - top, xb, yb - top)
        };
        let live = ranges.flatten().filter(|&i| edges[i].y1 > top);

        // Aristas repartidas por teselas de `TILE` columnas, para que cada una quepa en la caché: contar, repartir.
        let tiles = w.div_ceil(TILE);
        let across = |xa: f64, xb: f64| {
            let of = |x: f64| (x as usize / TILE).min(tiles - 1);
            of(xa.min(xb))..of(xa.max(xb)) + 1
        };
        // Las sublíneas verticales empiezan con las vueltas que hay en el borde superior de la banda.
        self.above.clear();
        self.above.resize(w * L + 1, 0);
        self.tiles.clear();
        self.tiles.resize(tiles + 2, 0);
        for i in live.clone() {
            let (xa, ya, xb, yb) = clip(&edges[i]);
            if ya <= 0.0 && yb > 0.0 {
                let l = (lane::<L>(xa) as usize).min(w * L);
                self.above[l] = self.above[l].wrapping_add(edges[i].d as i16);
            }
            across(xa, xb).for_each(|t| self.tiles[t + 2] += 1);
        }
        let mut t = 0i16;
        for v in &mut self.above {
            t = t.wrapping_add(*v);
            *v = t;
        }
        for i in 2..tiles + 2 {
            self.tiles[i] =
                self.tiles[i].checked_add(self.tiles[i - 1]).ok_or(gr_base::Error::Limit("aristas por banda"))?;
        }
        let total = self.tiles[tiles + 1] as usize;
        if self.list.len() < total {
            self.list = Vec::new();
            self.list = try_vec(total, 0)?;
        }
        for i in live {
            let (xa, _, xb, _) = clip(&edges[i]);
            for t in across(xa, xb) {
                let at = &mut self.tiles[t + 1];
                self.list[*at as usize] = i as u32;
                *at += 1;
            }
        }

        let mut beside = vec![0i16; h * L]; // vueltas en el borde izquierdo de la tesela
        for t in 0..tiles {
            let (c0, c1) = (t * TILE, ((t + 1) * TILE).min(w));
            let list = self.tiles[t] as usize..self.tiles[t + 1] as usize;
            self.rays.clear();
            self.rays.try_reserve(list.len()).map_err(|_| gr_base::Error::Limit("memoria de aristas"))?;
            for &i in &self.list[list.clone()] {
                let e = &edges[i as usize];
                let (xa, ya, xb, yb) = clip(e);
                let r = Ray::new::<L>((ya, xa), (yb, xb), w, (h * L) as u32, e.d);
                self.rays.extend(r.and_then(|r| r.window(c0, c1)));
            }
            work += self.pass((c1 - c0, h), &mut beside, (c0, w, false), rule)?;

            self.rays.clear();
            let (l0, l1) = ((c0 * L) as u32, (c1 * L) as u32);
            for &i in &self.list[list] {
                let e = &edges[i as usize];
                let (xa, ya, xb, yb) = clip(e);
                if yb <= 0.0 || (ya == yb && ya >= h as f64) {
                    continue;
                }
                let r = if xa < xb {
                    Ray::new::<L>((xa, ya), (xb, yb), h, l1, -e.d)
                } else {
                    Ray::new::<L>((xb, yb), (xa, ya), h, l1, e.d)
                };
                self.rays.extend(r.and_then(|r| r.from(l0)));
            }
            let mut above = std::mem::take(&mut self.above);
            work += self.pass((h, c1 - c0), &mut above[c0 * L..c1 * L], (c0, w, true), rule)?;
            self.above = above;
        }

        self.smooth(w, h);
        let [ch, vh, cv, vv] = &self.maps;
        out.clear();
        out.extend((0..w * h).map(|i| {
            let (a, b) = (vh[i] + 1e-12, vv[i] + 1e-12);
            ((ch[i] * b + cv[i] * a) / (a + b)).clamp(0.0, 1.0)
        }));
        Ok(work)
    }

    /// Mide `nv` líneas de `nu` píxeles de una tesela con `self.rays`. `turns`: vueltas de cada sublínea al entrar y, a
    /// la vuelta, al salir. La tesela empieza en la columna `x0` de mapas de `w` columnas.
    fn pass(
        &mut self,
        (nu, nv): (usize, usize),
        turns: &mut [i16],
        (x0, w, vertical): (usize, usize, bool),
        rule: FillRule,
    ) -> Result<u64> {
        let mut work = 0u64;
        let Dense { rays, active, hits, bins, maps, .. } = self;
        let [ch, vh, cv, vv] = maps;
        let (cov, var, other, mu, mv) = if vertical { (cv, vv, vh, w, 1) } else { (ch, vh, vv, 1, w) };
        rays.sort_unstable_by_key(|r| r.l0 / L as u32);
        active.clear();
        let mut next = 0;
        for v in 0..nv {
            let end = ((v + 1) * L) as u32;
            while next < rays.len() && rays[next].l0 < end {
                active.push(rays[next]);
                next += 1;
            }
            // Cortes agrupados por píxel. Una arista deja como mucho uno en cada píxel: cada grupo tiene sitio de sobra,
            // y solo se toca la memoria que se usa.
            let room = active.len();
            if hits.len() < room * nu {
                *hits = Vec::new();
                *hits = try_vec((room + room / 4) * nu, Hit::default())?;
            }
            let mut lens = [0u32; BAND];
            let mut n = 0;
            for i in 0..room {
                let mut r = active[i];
                hits_of::<L>(&r, end, |cell, hit| {
                    let l = &mut lens[cell % BAND];
                    hits[cell * room + *l as usize] = hit;
                    *l += 1;
                });
                r.u += r.du * (r.l1.min(end) - r.l0) as i64;
                r.l0 = end;
                active[n] = r;
                n += (r.l1 > end) as usize;
            }
            active.truncate(n);
            let mut t: Lanes<L> = [0; L];
            t.copy_from_slice(&turns[v * L..(v + 1) * L]);
            for u in 0..nu {
                let hits = &mut hits[u * room..u * room + lens[u] as usize];
                let i = x0 + u * mu + v * mv;
                if hits.is_empty() {
                    // Uniforme a lo largo de cada sublínea.
                    let c = t.map(|t| if is_in(rule, t) { 1.0 } else { 0.0 });
                    let (mean, variance) = stats(&c);
                    cov[i] = mean;
                    var[i] += variance;
                    continue;
                }
                // Con las mismas vueltas a la entrada y los mismos cortes, todas dan lo
                // mismo. Redondear bordes equidistantes puede sesgarlos todos a la vez.
                if hits.iter().all(|h| h.n as usize == L && h.du == 0) && t.iter().all(|&d| d == t[0]) {
                    work += hits.len() as u64 * u64::from(1 + hits.len().ilog2());
                    let (ink, d) = repeated(hits, t[0], rule);
                    t.fill(d);
                    cov[i] = ink;
                    // El otro haz puede caer siempre en la misma fase. Un borde de
                    // fase uniforme tiene varianza 1/(12 L²) al medirlo con paso 1/L.
                    other[i] += hits.len() as f32 * (1.0 / (12 * L * L) as f32);
                    continue;
                }
                let (mean, variance) = binned(hits, bins, &mut t, rule);
                cov[i] = mean;
                var[i] += variance;
            }
            turns[v * L..(v + 1) * L].copy_from_slice(&t);
        }
        Ok(work)
    }

    /// Media de las varianzas en una ventana cuadrada, sin salir de la banda.
    fn smooth(&mut self, w: usize, h: usize) {
        let Dense { maps, sums, .. } = self;
        for m in [1, 3] {
            let map = &mut maps[m];
            sums.clear();
            sums.resize(w * h, 0.0);
            for y in 0..h {
                for z in y.saturating_sub(SMOOTH)..(y + SMOOTH + 1).min(h) {
                    let (dst, src) = (&mut sums[y * w..(y + 1) * w], &map[z * w..(z + 1) * w]);
                    dst.iter_mut().zip(src).for_each(|(d, s)| *d += s);
                }
            }
            for y in 0..h {
                let rows = (y + SMOOTH + 1).min(h) - y.saturating_sub(SMOOTH);
                let (dst, src) = (&mut map[y * w..(y + 1) * w], &sums[y * w..(y + 1) * w]);
                for (x, d) in dst.iter_mut().enumerate() {
                    let win = &src[x.saturating_sub(SMOOTH)..(x + SMOOTH + 1).min(w)];
                    *d = win.iter().sum::<f32>() / (rows * win.len()) as f32;
                }
            }
        }
    }
}

fn is_in(rule: FillRule, t: i16) -> bool {
    match rule {
        FillRule::NonZero => t != 0,
        FillRule::EvenOdd => t & 1 != 0,
    }
}

/// Media y varianza de un píxel con cortes, y en `t` las vueltas a la salida. En su propia función: dentro de
/// [`Dense::pass`] el compilador no vectoriza el barrido y una mancha con millones de cortes tarda más del doble.
#[inline(never)]
fn binned<const L: usize>(hits: &[Hit], bins: &mut Vec<Lanes<L>>, t: &mut Lanes<L>, rule: FillRule) -> (f32, f32) {
    let bits = (hits.len() as u32 * 4).next_power_of_two().trailing_zeros().clamp(8, 10);
    if bins.len() < 1 << 10 {
        bins.resize(1 << 10, [0; L]);
    }
    let bins = &mut bins[..1 << bits];
    let mask = bins.len() - 1;
    for h in hits {
        let mut u = h.u;
        for l in h.lane as usize..(h.lane + h.n) as usize {
            // SAFETY: `mask` es la longitud menos 1 y las sublíneas de un corte no pasan de `L`.
            unsafe {
                let b = bins.get_unchecked_mut((u >> (32 - bits)) as usize & mask).get_unchecked_mut(l);
                *b = b.wrapping_add(h.d);
            }
            u = u.wrapping_add(h.du);
        }
    }
    let n = match rule {
        FillRule::NonZero => scan(bins, t, |t| (t != 0) as i16),
        FillRule::EvenOdd => scan(bins, t, |t| t & 1),
    };
    let k = 1.0 / bins.len() as f32;
    stats(&n.map(|n| n as f32 * k))
}

/// Tinta de un píxel que todas las sublíneas cortan igual, y las vueltas a la salida.
fn repeated(hits: &mut [Hit], mut d: i16, rule: FillRule) -> (f32, i16) {
    hits.sort_unstable_by_key(|h| h.u);
    let (mut start, mut ink) = (0, 0u64);
    for h in hits.iter() {
        if is_in(rule, d) {
            ink += u64::from(h.u - start);
        }
        d = d.wrapping_add(h.d);
        start = h.u;
    }
    if is_in(rule, d) {
        ink += (1u64 << 32) - u64::from(start);
    }
    (ink as f32 / 4294967296.0, d)
}

/// Casillas interiores de cada sublínea; deja `t` a la salida del píxel y las casillas a cero. Las vueltas van en i16
/// dando la vuelta: solo se confundiría un punto con 65.536 vueltas exactas.
#[inline(always)]
fn scan<const L: usize>(bins: &mut [Lanes<L>], t: &mut Lanes<L>, inside: impl Fn(i16) -> i16) -> Lanes<L> {
    let (mut w, mut n) = (*t, [0i16; L]);
    for b in bins {
        for l in 0..L {
            w[l] = w[l].wrapping_add(b[l]);
            n[l] += inside(w[l]);
        }
        *b = [0; L];
    }
    *t = w;
    n
}

/// Media y varianza de la media, esta última por diferencias entre sublíneas vecinas.
fn stats<const L: usize>(c: &[f32; L]) -> (f32, f32) {
    let mean = c.iter().sum::<f32>() / L as f32;
    let d: f32 = c.windows(2).map(|p| (p[1] - p[0]) * (p[1] - p[0])).sum();
    (mean, d / (2 * (L - 1) * L) as f32)
}

/// Parte por píxeles los cortes de `r` con las sublíneas anteriores a `end`.
#[inline(always)]
fn hits_of<const L: usize>(r: &Ray, end: u32, mut f: impl FnMut(usize, Hit)) {
    let n = r.l1.min(end) - r.l0;
    let lane = (r.l0 % L as u32) as u8;
    let hit = |u: i64, lane: u8, n: u8| Hit { u: u as u32, du: r.du as u32, d: r.d as i16, lane, n };
    let last = r.u + r.du * (n - 1) as i64;
    if r.u >> 32 == last >> 32 {
        return f((r.u >> 32) as usize, hit(r.u, lane, n as u8));
    }
    let (mut u, mut i) = (r.u, 0);
    while i < n {
        let cell = u >> 32;
        let room = if r.du > 0 { ((cell + 1) << 32) - 1 - u } else { u - (cell << 32) };
        let k = ((room / r.du.abs()) as u64 + 1).min((n - i) as u64) as u32;
        f(cell as usize, hit(u, lane + i as u8, k as u8));
        u += r.du * k as i64;
        i += k;
    }
}

/// Si todas las sublíneas paralelas a los dientes caen en la misma fase, su
/// varianza observada es cero aunque pierdan toda la tinta o cubran el hueco.
#[test]
fn periodic_teeth_keep_their_area() {
    use crate::edges::Edges;
    use gr_base::{IRect, Path};

    for vertical in [true, false] {
        for teeth in [16, 32] {
            for phase in [0.0, 0.3] {
                let mut path = Path::new();
                let period = 1.0 / teeth as f64;
                // El borde final cae apenas antes de una casilla: truncarlo desplazaría
                // todos esos bordes en el mismo sentido.
                let width = period * 0.25 - 1e-8;
                for i in 0..16 * teeth {
                    let p = (i as f64 + phase) * period;
                    if vertical {
                        path.rect(p, 0.0, width, 16.0);
                    } else {
                        path.rect(0.0, p, 16.0, width);
                    }
                }
                let mut edges = Vec::new();
                Edges::build(&path, IRect::new(0, 0, 16, 16), &mut edges).unwrap();
                let mut flat = Vec::new();
                Dense::<32>::default()
                    .band(&edges, std::iter::once(0..edges.len()), (0, 16), 16, FillRule::NonZero, &mut flat)
                    .unwrap();
                let area = flat[8 * 16 + 8];
                assert!((area - 0.25).abs() < 0.005, "{teeth}, {phase}, vertical={vertical}: {area}");
            }
        }
    }
}
