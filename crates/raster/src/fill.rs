//! Relleno: aristas, reparto por bandas y montaje de la cobertura.
use crate::dense::Dense;
use crate::edges::{Edge, Edges, Ends};
use crate::exact::{Exact, PAIRS, Rows, settle, untangle};
use gr_base::{Coverage, Error, FillRule, IRect, Path, Point, Result, Seg, pool};
use std::cell::Cell;
use std::ops::Range;
use std::sync::{Mutex, PoisonError};

/// Filas por banda. Fijo: el resultado no puede depender de cuántos hilos haya.
pub const BAND: usize = 32;
/// Trabajo por píxel a partir del cual una banda deja el camino exacto.
const BUDGET: u64 = 384;
/// Unidades de [`spent`] de cada operación de `Exact::work` y de cada píxel que recorre una arista densa, de cada píxel de una
/// banda densa, de cada arista en ella, por corta que sea, y de juntar y ordenar las de un trazado con más de [`LONG`].
const EXACT: u64 = 6;
const DENSE: u64 = 256;
const SHORT: u64 = 64;
const SORT: u64 = 32;
/// Media de aristas por píxel con la que ni se intenta.
const CROWD: f64 = 12.0;
/// Recorrido de las aristas (filas más columnas) que hace grande a una banda.
const HUGE: f64 = 4e6;
/// Si además se concentran muchos cruces por píxel, la tinta puede quedar entre sublíneas
/// en ambos ejes. Afinar solo ahí, sin aumentar la rejilla del compositor, y solo con [`fill_fine`]: cuesta ocho veces más.
const CROSSES: f64 = 128.0;
const FINE: usize = 64;
/// Trabajo (filas y columnas que recorren las aristas) por debajo del cual no se reparte.
const SERIAL: f64 = 30_000.0;
/// Aristas hasta las que se prueba si el contorno es simple (glifos, figuras sueltas).
const SMALL: usize = 3072;
/// Aristas desde las que compensa resolver por separado los contornos que no se tocan, y hasta las que se copian.
const SEVERAL: Range<usize> = 128..1 << 16;
/// Aristas a partir de las que se buscan repetidas.
const MANY: usize = 4096;

#[derive(Default)]
struct Scratch {
    edges: Vec<Edge>,
    exact: Exact,
    dense: Dense<32>,
    coarse: Dense<8>,
    flat: Vec<f32>,
    rows: Rows,
    turns: Vec<i32>,
    keys: Vec<u64>,
    contours: Vec<Contour>,
    groups: Vec<usize>,
    cuts: Vec<(usize, f64, f64)>,
}

/// Aristas de un contorno, su caja y el grupo de los que se tocan con él.
#[derive(Clone)]
struct Contour {
    edges: Range<usize>,
    x: (f64, f64),
    y: (f64, f64),
    group: usize,
}

/// Un trazado largo partido por contornos, para que quien lo rellena por trozos de página no lo recorra entero
/// cada vez.
pub struct Split {
    /// Contornos seguidos y las alturas que ocupan.
    parts: Vec<(Path, f64, f64)>,
}

/// Operadores desde los que se parte un trazado, los de cada trozo y hasta los que se admite tenerlo dos veces.
const LONG: usize = 512;
const PART: usize = 64;
const COPY: usize = 1 << 20;

impl Split {
    /// `None` si no compensa.
    pub fn new(path: &Path) -> Option<Split> {
        if !(LONG..COPY).contains(&path.len()) {
            return None;
        }
        let mut parts = Vec::new();
        let mut part = Path::new();
        let mut close = |p: &mut Path| {
            let b = p.bounds();
            // Una copia ocupa lo justo; lo que ha crecido poco a poco, hasta el doble.
            parts.push((p.clone(), b.y0, b.y1));
            p.clear();
        };
        for s in path.segs() {
            match s {
                Seg::Move(p) => {
                    if part.len() >= PART {
                        close(&mut part);
                    }
                    part.move_to(p);
                }
                Seg::Line(p) => part.line_to(p),
                Seg::Curve(a, b, p) => part.curve_to(a, b, p),
                Seg::Close => part.close(),
            }
        }
        close(&mut part);
        (parts.len() > 1).then_some(Split { parts })
    }

    /// Como [`fill`] con el trazado entero.
    pub fn fill(&self, rule: FillRule, area: IRect) -> Result<Coverage> {
        // Lo que no se pueda comparar (NaN) entra.
        let out = |p: &&(Path, f64, f64)| !(p.2 <= area.y0 as f64 || p.1 >= area.y1 as f64);
        outline(self.parts.iter().filter(out).map(|p| &p.0), rule, area, false)
    }
}

/// Como [`fill`], con más sublíneas en las bandas donde se amontonan los cruces. Antes hay que mirar lo que cuesta:
/// [`fine_cost`].
pub fn fill_fine(path: &Path, rule: FillRule, area: IRect) -> Result<Coverage> {
    if area.is_empty() { blank(area) } else { outline(std::iter::once(path), rule, area, true) }
}

/// Trabajo que [`fill_fine`] añade al de [`fill`] en cada banda de `step` filas al rellenar `area`; vacío si en ninguna. Es lo
/// que cuesta de verdad, así que quien lo pide lo cuenta aparte: `fill_fine` no lo suma a [`spent`].
pub fn fine_cost(path: &Path, area: IRect, step: usize) -> Vec<u64> {
    // Casi ningún trazado llega, ni sumando los lados que unen sus puntos y otro tanto por los que lo cierran.
    let far = |(all, from): (f64, Point), p: Point| (all + (p.x - from.x).abs() + (p.y - from.y).abs(), p);
    let (all, _) = path.segs().fold((0.0, Point::default()), |at, s| match s {
        Seg::Move(p) => (at.0, p),
        Seg::Line(p) => far(at, p),
        Seg::Curve(a, b, p) => far(far(far(at, a), b), p),
        Seg::Close => at,
    });
    let mut edges = Vec::new();
    if area.is_empty() || 2.0 * all < HUGE || Edges::add(path, area, &mut edges, &mut Vec::new()).is_err() {
        return Vec::new();
    }
    let n = merge(&mut edges);
    spend(SORT * edges.len() as u64);
    // Las bandas en las que lo parte `cover`: cada una de `step` filas, de BAND en BAND desde donde empieza la figura.
    let (top, end) = (area.y0 as usize, area.y1 as usize);
    let page = |b: usize| ((b * step).max(top)..((b + 1) * step).min(end)).step_by(BAND);
    let mut cuts: Vec<usize> = (top / step..end.div_ceil(step)).flat_map(page).collect();
    cuts.push(end);
    let mut load = vec![0.0; cuts.len() - 1];
    for e in &edges[..n] {
        let (y0, y1) = (e.y0 + top as f64, e.y1.min(area.height() as f64) + top as f64);
        let slope = (e.x1 - e.x0).abs() / (e.y1 - e.y0).max(1e-300);
        let first = cuts.partition_point(|&c| c as f64 <= y0).max(1) - 1;
        for (load, c) in load.iter_mut().zip(cuts.windows(2)).skip(first).take_while(|(_, c)| (c[0] as f64) < y1) {
            *load += (y1.min(c[1] as f64) - y0.max(c[0] as f64)) * (1.0 + slope);
        }
    }
    let mut cost = vec![0; end.div_ceil(step)];
    for (load, c) in load.into_iter().zip(cuts.windows(2)) {
        let pixels = area.width() * (c[1] - c[0]);
        if load >= HUGE.max(CROSSES * pixels as f64) {
            cost[c[0] / step] += (FINE / 8 - 1) as u64 * scan(pixels, load);
        }
    }
    cost
}

/// Barrer una banda densa.
fn scan(pixels: usize, load: f64) -> u64 {
    DENSE * pixels as u64 + EXACT * load as u64
}

/// Rellena los contornos de `paths`, que son uno detrás de otro el mismo trazado.
fn outline<'a>(paths: impl Iterator<Item = &'a Path>, rule: FillRule, area: IRect, fine: bool) -> Result<Coverage> {
    let (mut edges, mut ends) = EDGES.take();
    edges.clear();
    ends.clear();
    let mut r = Ok(());
    for p in paths {
        r = r.and_then(|()| Edges::add(p, area, &mut edges, &mut ends));
    }
    let r = r.and_then(|()| cover(&mut edges, &ends, rule, area, fine));
    if edges.capacity() <= 1 << 16 && ends.capacity() <= 1 << 16 {
        EDGES.set((edges, ends));
    }
    r
}

/// Los contornos que no se tocan no cambian las vueltas unos de otros: resuelve por separado cada grupo de los que
/// sí (ver [`settle`]) y deja todas las aristas ordenadas por altura. `false` si alguno no se deja; entonces `edges`
/// tiene las mismas de antes en otro orden.
fn apart(edges: &mut Vec<Edge>, ends: &[(usize, bool)], w: f64, rule: FillRule, s: &mut Scratch) -> bool {
    let Scratch { contours, groups, turns, edges: own, cuts, .. } = s;
    contours.clear();
    let mut from = 0;
    for &(to, beyond) in ends {
        if to > from {
            let mut c = Contour {
                edges: from..to,
                x: (f64::INFINITY, f64::NEG_INFINITY),
                y: (f64::INFINITY, f64::NEG_INFINITY),
                group: 0,
            };
            for e in &edges[from..to] {
                c.x = (c.x.0.min(e.x0).min(e.x1), c.x.1.max(e.x0).max(e.x1));
                c.y = (c.y.0.min(e.y0), c.y.1.max(e.y1));
            }
            if beyond {
                c.x.1 = w;
            }
            contours.push(c);
        }
        from = to;
    }
    contours.sort_unstable_by(|a, b| a.x.0.total_cmp(&b.x.0));
    // Grupos unidos: cada uno apunta a otro anterior o a sí mismo.
    groups.clear();
    groups.extend(0..contours.len());
    fn root(groups: &mut [usize], mut i: usize) -> usize {
        while groups[i] != i {
            groups[i] = groups[groups[i]];
            i = groups[i];
        }
        i
    }
    let mut pairs = 0;
    for i in 0..contours.len() {
        for j in i + 1..contours.len() {
            let (a, b) = (&contours[i], &contours[j]);
            if b.x.0 >= a.x.1 {
                break;
            }
            pairs += 1;
            if a.y.0 < b.y.1 && b.y.0 < a.y.1 {
                let (a, b) = (root(groups, i), root(groups, j));
                groups[a.max(b)] = a.min(b);
            }
        }
        if pairs > 16 * edges.len() {
            return false;
        }
    }
    for (i, c) in contours.iter_mut().enumerate() {
        c.group = root(groups, i);
    }
    contours.sort_unstable_by_key(|c| (c.group, c.edges.start));
    own.clear();
    for g in contours.chunk_by(|a, b| a.group == b.group) {
        let from = own.len();
        g.iter().for_each(|c| own.extend_from_slice(&edges[c.edges.clone()]));
        let g = &mut own[from..];
        g.sort_unstable_by(|a, b| a.y0.total_cmp(&b.y0));
        let fine = settle(g, rule, turns, PAIRS)
            || untangle(own, from, cuts, PAIRS) && settle(&mut own[from..], rule, turns, PAIRS);
        if !fine {
            return false;
        }
    }
    std::mem::swap(edges, own);
    edges.sort_unstable_by(|a, b| a.y0.total_cmp(&b.y0));
    true
}

thread_local! {
    static SPARE: Cell<Option<Coverage>> = const { Cell::new(None) };
    static EDGES: Cell<(Vec<Edge>, Ends)> = const { Cell::new((Vec::new(), Vec::new())) };
    static SCRATCH: Cell<Option<Box<Scratch>>> = const { Cell::new(None) };
    static SPENT: Cell<u64> = const { Cell::new(0) };
}

/// Lo que han costado los rellenos de este hilo desde la última vez que se preguntó, en unidades de 1,5 ns de
/// procesador, sin contar los contornos sencillos. Es trabajo contado: no depende de los hilos ni de lo que se recuerde.
pub fn spent() -> u64 {
    SPENT.take()
}

pub(crate) fn spend(n: u64) {
    SPENT.set(SPENT.get().saturating_add(n));
}

/// Contornos repetidos en formularios, cabeceras y texto. El índice sólo
/// elige un candidato: se comprueban todos los puntos ya transformados,
/// la regla y el recorte exacto de la banda. Hasta 512 entradas de 16 KiB.
struct Entry {
    path: Path,
    rule: FillRule,
    cov: Coverage,
    spent: u64,
}

static CACHE: [Mutex<Option<Entry>>; 512] = [const { Mutex::new(None) }; 512];

fn slot(path: &Path, area: IRect) -> Option<&'static Mutex<Option<Entry>>> {
    if !(8..=256).contains(&path.len()) || area.height() > 256 {
        return None;
    }
    use std::hash::{DefaultHasher, Hasher};
    let mut hash = DefaultHasher::new();
    hash.write_i32(area.x0);
    hash.write_i32(area.y0);
    hash.write_usize(path.len());
    if let Some(Seg::Move(p)) = path.segs().next() {
        hash.write_u64(p.x.to_bits());
        hash.write_u64(p.y.to_bits());
    }
    // No copiar el trazado y la cobertura de cada letra a una fase que nunca se repite.
    // Una colisión solo adelanta la admisión: para servirla se sigue comparando la figura entera.
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: [AtomicU64; 8192] = [const { AtomicU64::new(0) }; 8192];
    let key = hash.finish();
    let seen = &LAST[key as usize % LAST.len()];
    if seen.load(Ordering::Relaxed) != key {
        seen.store(key, Ordering::Relaxed);
        return None;
    }
    Some(&CACHE[key as usize % CACHE.len()])
}

/// Cobertura de `path` (ya en píxeles de dispositivo) dentro de `area`: el área de cada píxel en la que la regla da
/// dentro. Los subpaths abiertos se cierran. Los puntos con NaN se ignoran y los infinitos se saturan.
pub fn fill(path: &Path, rule: FillRule, area: IRect) -> Result<Coverage> {
    if area.is_empty() || path.is_empty() {
        return blank(area);
    }
    if let Some((a, b)) = as_rect(path) {
        return rect(a, b, area);
    }
    let slot = slot(path, area);
    if let Some(slot) = slot
        && let Ok(entry) = slot.try_lock()
        && let Some(e) = &*entry
        && e.cov.area == area
        && e.rule == rule
        && e.path == *path
    {
        spend(e.spent);
        return Ok(e.cov.clone());
    }
    let before = SPENT.get();
    let r = outline(std::iter::once(path), rule, area, false);
    if let (Some(slot), Ok(cov)) = (slot, &r)
        && path.len() * 49 + cov.rows.len() * 4 + cov.values.len() * 4 + cov.spans.len() * 12 <= 16 << 10
        && let Ok(mut entry) = slot.try_lock()
    {
        *entry = Some(Entry { path: path.clone(), rule, cov: cov.clone(), spent: SPENT.get() - before });
    }
    r
}

/// Devuelve al hilo la memoria de una cobertura ya pintada. No retener las grandes.
pub fn recycle(c: Coverage) {
    if c.rows.capacity() <= 512 && c.spans.capacity() <= 2048 && c.values.capacity() <= 8192 {
        SPARE.set(Some(c));
    }
}

pub(crate) fn blank(area: IRect) -> Result<Coverage> {
    if let Some(mut c) = SPARE.take() {
        c.area = area;
        c.spans.clear();
        c.values.clear();
        c.rows.clear();
        c.rows.try_reserve(area.height() + 1).map_err(|_| Error::Limit("filas de cobertura"))?;
        c.rows.resize(area.height() + 1, 0);
        return Ok(c);
    }
    Ok(Coverage { area, rows: gr_base::try_vec(area.height() + 1, 0)?, spans: Vec::new(), values: Vec::new() })
}

/// Esquinas opuestas si el path es un único rectángulo de lados paralelos a los ejes.
pub fn as_rect(path: &Path) -> Option<(Point, Point)> {
    if !(4..=6).contains(&path.len()) {
        return None;
    }
    let mut p = [Point::default(); 5];
    let mut n = 0;
    for (i, s) in path.segs().enumerate() {
        match s {
            Seg::Move(q) if i == 0 => p[0] = q,
            Seg::Line(q) if i == n && n < 5 => p[n] = q,
            Seg::Close if i + 1 == path.len() => continue,
            _ => return None,
        }
        n += 1;
    }
    let ok = (n == 4 || (n == 5 && p[4] == p[0]))
        && p[..4].iter().all(|q| q.x.is_finite() && q.y.is_finite())
        && ((p[0].y == p[1].y && p[1].x == p[2].x && p[2].y == p[3].y && p[3].x == p[0].x)
            || (p[0].x == p[1].x && p[1].y == p[2].y && p[2].x == p[3].x && p[3].y == p[0].y));
    ok.then_some((p[0], p[2]))
}

fn rect(a: Point, b: Point, area: IRect) -> Result<Coverage> {
    let mut c = blank(area)?;
    let side = |a: f64, b: f64, lo: i32, hi: i32| {
        let n = hi as f64 - lo as f64;
        ((a.min(b) - lo as f64).clamp(0.0, n), (a.max(b) - lo as f64).clamp(0.0, n))
    };
    let ((x0, x1), (y0, y1)) = (side(a.x, b.x, area.x0, area.x1), side(a.y, b.y, area.y0, area.y1));
    let mut s = SCRATCH.take().unwrap_or_default();
    let rows = &mut s.rows;
    rows.truncate(0, 0, 0);
    if x0 < x1 && y0 < y1 {
        // Parte de [a, b] dentro del píxel `i`.
        let part = |a: f64, b: f64, i: usize| (b.min(i as f64 + 1.0) - a.max(i as f64)).max(0.0);
        let (i0, i1) = (x0 as usize, (x1.ceil() as usize).max(x0 as usize + 1));
        let row = |v: f64, rows: &mut Rows| {
            rows.run(i0, 1, v * part(x0, x1, i0));
            if i1 - i0 > 2 {
                rows.run(i0 + 1, i1 - i0 - 2, v);
            }
            if i1 - i0 > 1 {
                rows.run(i1 - 1, 1, v * part(x0, x1, i1 - 1));
            }
            rows.end()
        };
        let (j0, j1) = (y0 as usize, (y1.ceil() as usize).max(y0 as usize + 1));
        let mut j = j0;
        while j < j1 {
            let v = part(y0, y1, j);
            row(v, rows)?;
            j += 1;
            // Las filas enteras comparten valores.
            if v == 1.0 {
                let whole = (y1 as usize).max(j);
                rows.repeat(whole - j)?;
                j = whole;
            }
        }
        lay(&mut c, j0, rows, area.x0);
    }
    SCRATCH.set(Some(s));
    Ok(finish(c))
}

/// Pega en `c` filas terminadas a partir de la fila `at`.
fn lay(c: &mut Coverage, at: usize, r: &Rows, x0: i32) {
    let (s, v) = (c.spans.len() as u32, c.values.len() as u32);
    for (d, e) in c.rows[at + 1..].iter_mut().zip(&r.ends) {
        *d = s + e;
    }
    c.spans.extend(r.spans.iter().map(|p| gr_base::Span {
        x: p.x + x0,
        len: p.len,
        at: if p.at == gr_base::FULL { p.at } else { p.at + v },
    }));
    c.values.extend_from_slice(&r.values);
}

/// Las filas posteriores a la última escrita no añaden tramos.
fn finish(mut c: Coverage) -> Coverage {
    let n = c.spans.len() as u32;
    for r in c.rows.iter_mut().rev().take_while(|r| **r != n) {
        *r = n;
    }
    debug_assert!(c.is_valid());
    c
}

/// Las aristas de una curva llegan en orden de trazado. Ordenar claves
/// compactas y mover cada arista una vez evita intercambiar 40 bytes en
/// cada comparación. La comprobación final incluye los bits bajos de y.
fn sort_edges(edges: &mut [Edge], s: &mut Scratch) {
    if edges.len() >= 64 && edges.len() <= 4096 {
        s.keys.clear();
        s.keys.extend(edges.iter().enumerate().map(|(i, e)| (e.y0.abs().to_bits() & !4095) | i as u64));
        s.keys.sort_unstable();
        s.edges.clear();
        s.edges.extend(s.keys.iter().map(|key| edges[(key & 4095) as usize]));
        edges.copy_from_slice(&s.edges);
        if edges.is_sorted_by(|a, b| a.y0.total_cmp(&b.y0).is_le()) {
            return;
        }
    }
    edges.sort_unstable_by(|a, b| a.y0.total_cmp(&b.y0));
}

fn cover(edges: &mut Vec<Edge>, ends: &[(usize, bool)], rule: FillRule, area: IRect, fine: bool) -> Result<Coverage> {
    let mut c = blank(area)?;
    let (w, h) = (area.width(), area.height());
    if edges.is_empty() {
        return Ok(c);
    }
    if edges.len() > LONG {
        spend(SORT * edges.len() as u64);
    }
    let of = |e: &Edge| (e.y0 as usize / BAND).min((h - 1) / BAND);
    let (mut lo, mut hi, mut size) = (f64::INFINITY, 0.0f64, 0.0);
    for e in edges.iter() {
        (lo, hi) = (lo.min(e.y0), hi.max(e.y1));
        size += e.y1 - e.y0 + (e.x1 - e.x0).abs() + 1.0;
    }
    let (b0, b1) = (lo as usize / BAND, (hi.ceil() as usize).min(h).div_ceil(BAND));
    if b0 >= b1 {
        return Ok(c);
    }
    let serial = size < SERIAL;
    // Con pocas filas no hay bandas entre las que repartir.
    if SEVERAL.contains(&edges.len()) && ends.len() > 1 && h <= 2 * BAND {
        let mut s = SCRATCH.take().unwrap_or_default();
        let ok = apart(edges, ends, w as f64, rule, &mut s);
        if ok {
            s.rows.truncate(0, 0, 0);
            let y0 = lo as usize;
            s.exact.plain(edges, (y0, (hi.ceil() as usize).min(h)), w, &mut s.rows)?;
            lay(&mut c, y0, &s.rows, area.x0);
        }
        SCRATCH.set(Some(s));
        if ok {
            return Ok(finish(c));
        }
    }
    if edges.len() <= SMALL && serial {
        let mut s = SCRATCH.take().unwrap_or_default();
        sort_edges(edges, &mut s);
        // El contorno de un trazo se cruza consigo mismo en cada esquina: partirlo ahí cuesta menos que resolver sus filas.
        if settle(edges, rule, &mut s.turns, PAIRS)
            || edges.len() < SEVERAL.start
                && untangle(edges, 0, &mut s.cuts, PAIRS)
                && settle(edges, rule, &mut s.turns, PAIRS)
        {
            s.rows.truncate(0, 0, 0);
            let y0 = lo as usize;
            s.exact.plain(edges, (y0, (hi.ceil() as usize).min(h)), w, &mut s.rows)?;
            lay(&mut c, y0, &s.rows, area.x0);
            SCRATCH.set(Some(s));
            return Ok(finish(c));
        }
        SCRATCH.set(Some(s));
    }
    let each = |n: usize, f: &(dyn Fn(usize) + Sync)| if serial { (0..n).for_each(f) } else { pool::run(n, f) };

    // Aristas agrupadas por la banda en que empiezan; de cada grupo, hasta qué altura llega.
    if b1 - b0 > 1 {
        edges.sort_unstable_by_key(of);
    }
    let mut groups: Vec<Mutex<(&mut [Edge], f64)>> = Vec::with_capacity(b1 - b0);
    let mut sizes = Vec::with_capacity(b1 - b0);
    let mut rest = &mut edges[..];
    for b in b0..b1 {
        let n = if b + 1 == b1 { rest.len() } else { rest.partition_point(|e| of(e) <= b) };
        let (a, z) = rest.split_at_mut(n);
        groups.push(Mutex::new((a, 0.0)));
        sizes.push(n);
        rest = z;
    }
    // Al mirar lo que cuesta afinar se han fundido.
    let many = fine || sizes.iter().sum::<usize>() >= MANY;
    each(groups.len(), &|i| {
        let mut g = groups[i].lock().unwrap_or_else(PoisonError::into_inner);
        if many {
            let n = merge(g.0);
            let s = std::mem::take(&mut g.0);
            g.0 = &mut s[..n];
        } else {
            g.0.sort_unstable_by(|a, b| a.y0.total_cmp(&b.y0));
        }
        g.1 = g.0.iter().fold(0.0, |m, e| m.max(e.y1));
    });
    // Al fundir repetidas quedan huecos al final de cada grupo: se guardan los trozos que valen.
    let mut from = 0;
    let groups: Vec<(Range<usize>, f64)> = groups
        .into_iter()
        .zip(sizes)
        .map(|(g, size)| {
            let (s, reach) = g.into_inner().unwrap_or_else(PoisonError::into_inner);
            from += size;
            (from - size..from - size + s.len(), reach)
        })
        .collect();
    let edges = &edges[..];

    let band = |i: usize, s: &mut Scratch| -> Result<u64> {
        let b = b0 + i;
        let (y0, y1) = (b * BAND, ((b + 1) * BAND).min(h));
        let (top, bot) = (y0 as f64, y1 as f64);
        let near = groups[..=i].iter().filter(|g| g.1 > top).map(|g| g.0.clone());
        let live = near.clone().flat_map(|r| &edges[r]).filter(|e| e.y1 > top);
        let (load, count) = live.clone().fold((0.0, 0), |(load, n), e| {
            let dy = e.y1.min(bot) - e.y0.max(top);
            (load + dy + (e.x1 - e.x0).abs() * (dy / (e.y1 - e.y0).max(1e-300)).min(1.0), n + 1)
        });
        let Scratch { edges: own, exact, dense, coarse, flat, rows, .. } = s;
        let mut work = 0;
        if load < CROWD * (w * (y1 - y0)) as f64 {
            own.clear();
            for e in live {
                if own.len() == own.capacity() {
                    own.try_reserve(own.len().max(64)).map_err(|_| Error::Limit("memoria de aristas"))?;
                }
                own.push(*e);
            }
            let ok = exact.band(own, (y0, y1), w, rule, BUDGET, rows)?;
            work = EXACT * exact.work;
            if ok {
                return Ok(work);
            }
        }
        let pixels = w * (y1 - y0);
        work += scan(pixels, load) + SHORT * count;
        let sorted = if load < HUGE {
            dense.band(edges, near, (y0, y1), w, rule, flat)?
        } else if fine && load >= CROSSES * pixels as f64 {
            // Frente a las ocho sublíneas de una banda grande, se repiten los cortes y el
            // barrido de casillas, pero el reparto de aristas se hace una sola vez. Lo cuenta
            // quien lo pide ([`fine_cost`]).
            Dense::<FINE>::default().band(edges, near, (y0, y1), w, rule, flat)?
        } else {
            coarse.band(edges, near, (y0, y1), w, rule, flat)?
        };
        // Comprobar si se repiten los cortes en cada eje y ordenar los que se integran sin casillas.
        work = work.saturating_add(EXACT * sorted + 2 * pixels as u64);
        for row in flat.chunks_exact(w) {
            for (x, v) in row.iter().enumerate() {
                rows.run(x, 1, *v as f64);
            }
            rows.end()?;
        }
        Ok(work)
    };
    if serial {
        let mut s = SCRATCH.take().unwrap_or_default();
        s.rows.truncate(0, 0, 0);
        let r = (0..groups.len()).try_for_each(|i| band(i, &mut s).map(spend));
        r?; // tras un error no se reutiliza la memoria a medias
        lay(&mut c, b0 * BAND, &s.rows, area.x0);
        SCRATCH.set(Some(s));
        return Ok(finish(c));
    }
    let parts = pool::map(groups.len(), |i| {
        let mut s = SCRATCH.take().unwrap_or_default();
        s.rows = Rows::default();
        let r = band(i, &mut s).map(|work| (std::mem::take(&mut s.rows), work));
        // Tras una banda enorme, esa memoria no se queda en el hilo.
        if r.is_ok() && s.edges.capacity() <= 1 << 16 && !s.dense.bulky() && !s.coarse.bulky() {
            SCRATCH.set(Some(s));
        }
        r
    });
    for (i, p) in parts.into_iter().enumerate() {
        let (p, work) = p?;
        spend(work);
        if c.spans.len() + p.spans.len() >= u32::MAX as usize || c.values.len() + p.values.len() >= u32::MAX as usize {
            return Err(Error::Limit("cobertura"));
        }
        lay(&mut c, (b0 + i) * BAND, &p, area.x0);
    }
    Ok(finish(c))
}

/// Ordena por altura y funde las aristas idénticas sumando sus vueltas; las de ida y vuelta se anulan.
fn merge(e: &mut [Edge]) -> usize {
    let key = |e: &Edge| [e.y0, e.x0, e.y1, e.x1];
    e.sort_unstable_by(|a, b| {
        let (p, q) = (key(a), key(b));
        (0..4).map(|i| p[i].total_cmp(&q[i])).find(|o| o.is_ne()).unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut n = 0;
    for i in 0..e.len() {
        if n > 0 && key(&e[n - 1]) == key(&e[i]) {
            e[n - 1].d = e[n - 1].d.saturating_add(e[i].d);
            continue;
        }
        if n > 0 && e[n - 1].d == 0 {
            n -= 1;
        }
        e[n] = e[i];
        n += 1;
    }
    if n > 0 && e[n - 1].d == 0 { n - 1 } else { n }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuse_checks_rule_geometry_and_clip() {
        let path = |shift| {
            let mut p = Path::new();
            for _ in 0..12 {
                for x in 0..3 {
                    p.rect(f64::from(x), 0., 0.75 + shift, 4.);
                }
            }
            p
        };
        let a = IRect::new(0, 0, 4, 4);
        let b = IRect::new(0, 0, 2, 4);
        let original = fill(&path(0.), FillRule::NonZero, a).unwrap();
        assert!(!original.is_empty());
        // La segunda llamada ya puede guardar la entrada y la tercera servirla.
        assert_eq!(original, fill(&path(0.), FillRule::NonZero, a).unwrap());
        assert_eq!(original, fill(&path(0.), FillRule::NonZero, a).unwrap());
        assert!(fill(&path(0.), FillRule::EvenOdd, a).unwrap().is_empty());
        assert_ne!(original, fill(&path(0.125), FillRule::NonZero, a).unwrap());
        assert_eq!(fill(&path(0.), FillRule::NonZero, b).unwrap().area, b);
    }

    #[test]
    fn recycled_coverage_starts_empty() {
        let mut p = Path::new();
        p.rect(0.25, 0.25, 7.5, 6.5);
        let a = IRect::new(0, 0, 8, 8);
        let original = fill(&p, FillRule::NonZero, a).unwrap();
        for height in [1, 21, 8] {
            recycle(original.clone());
            let b = IRect::new(-1, -3, 10, height);
            assert_eq!(fill(&Path::new(), FillRule::NonZero, b).unwrap(), Coverage::empty(b));
        }
        recycle(original.clone());
        assert_eq!(fill(&p, FillRule::NonZero, a).unwrap(), original);
    }

    #[test]
    fn sort_close_edges() {
        let mut edges: Vec<_> = (0..100u64)
            .rev()
            .map(|i| {
                let y0 = f64::from_bits(1f64.to_bits() + i);
                Edge { x0: i as f64, y0, x1: 2., y1: 3., d: 1 }
            })
            .collect();
        sort_edges(&mut edges, &mut Scratch::default());
        assert!(edges.windows(2).all(|p| p[0].y0 < p[1].y0));
    }

    fn noise(s: &mut u64) -> f64 {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        (*s >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Partido por contornos y resuelto por grupos sale lo mismo que ordenando cada fila entera.
    #[test]
    fn split_and_groups_match_the_whole() {
        let mut s = 7;
        for (rule, side) in [(FillRule::NonZero, 9.0), (FillRule::EvenOdd, 9.0), (FillRule::NonZero, 60.0)] {
            // Anillos con un hueco dentro, unos separados, otros que se tocan o se cruzan.
            let mut p = Path::new();
            for _ in 0..400 {
                let (x, y) = (noise(&mut s) * 500.0 - 20.0, noise(&mut s) * 200.0 - 20.0);
                for (o, d) in [(0.0, 1.0), (0.25 * side, -1.0)] {
                    let (a, b) = (o, side - o);
                    let q = |u: f64, v: f64| Point { x: x + u, y: y + if d > 0.0 { v } else { side - v } };
                    p.move_to(q(a, 0.5 * side));
                    p.curve_to(q(a, a), q(0.5 * side, a), q(0.6 * side, a));
                    p.line_to(q(b, 0.4 * side));
                    p.line_to(q(0.5 * side, b));
                    p.close();
                }
            }
            // Y uno que lo rodea todo: de él solo queda la arista izquierda, la derecha no influye.
            p.move_to(Point { x: -50.0, y: -50.0 });
            for (x, y) in [(900.0, -50.0), (900.0, 400.0), (-50.0, 400.0)] {
                p.line_to(Point { x, y });
            }
            let split = Split::new(&p).unwrap();
            for y in [0, 40, 130] {
                let area = IRect::new(3, y, 460, y + 48);
                let (got, whole) = (split.fill(rule, area).unwrap(), fill(&p, rule, area).unwrap());
                let mut edges = Vec::new();
                Edges::build(&p, area, &mut edges).unwrap();
                edges.sort_unstable_by(|a, b| a.y0.total_cmp(&b.y0));
                let (w, mut rows, mut c) = (area.width(), Rows::default(), blank(area).unwrap());
                assert!(Exact::default().band(&edges, (0, 48), w, rule, u64::MAX >> 20, &mut rows).unwrap());
                lay(&mut c, 0, &rows, area.x0);
                let mut lines = [vec![0.0; w], vec![0.0; w], vec![0.0; w]];
                for y in area.y0..area.y1 {
                    [&got, &whole, &c].iter().zip(&mut lines).for_each(|(c, l)| c.dense_row(y, area.x0, l));
                    for x in 0..w {
                        let (a, b, c) = (lines[0][x], lines[1][x], lines[2][x]);
                        assert!((a - c).abs() < 1e-5 && (b - c).abs() < 1e-5, "{x} {y}: {a} {b} {c}");
                    }
                }
            }
        }
    }

    #[test]
    fn fine_lines_resolve_a_crosshatch() {
        // Rayas en ambos ejes: cada familia tapa media celda. La intersección
        // vale un cuarto y solo cuenta con la regla no nula.
        let mut path = Path::new();
        for i in 0..8 {
            let x = i as f64 / 8.0;
            path.rect(x, 0.0, 1.0 / 16.0, 1.0);
            path.rect(0.0, x, 1.0, 1.0 / 16.0);
        }
        let mut edges = Vec::new();
        Edges::build(&path, IRect::new(0, 0, 1, 1), &mut edges).unwrap();
        for (rule, expected) in [(FillRule::NonZero, 0.75), (FillRule::EvenOdd, 0.5)] {
            let mut flat = Vec::new();
            Dense::<FINE>::default().band(&edges, std::iter::once(0..edges.len()), (0, 1), 1, rule, &mut flat).unwrap();
            assert!((flat[0] - expected).abs() < 1e-5, "{flat:?}");
        }
    }

    /// Las sublíneas contra el arreglo exacto, con ~40 aristas por píxel que cruzan una página de 1008 px.
    #[test]
    fn sublines_match_exact_area() {
        let mut s = 99;
        let mut p = Path::new();
        for _ in 0..20_000 {
            let mut q = || Point { x: noise(&mut s) * 1008.0, y: noise(&mut s) * 1008.0 };
            let (a, b) = (q(), q());
            let l = (b.x - a.x).hypot(b.y - a.y);
            p.move_to(a);
            p.line_to(b);
            p.line_to(Point { x: b.x + (a.y - b.y) / l * 0.024, y: b.y + (b.x - a.x) / l * 0.024 });
        }
        for rule in [FillRule::NonZero, FillRule::EvenOdd] {
            let (mut sum, mut bias, mut max, mut n) = (0.0, 0.0, 0.0f64, 0.0);
            for k in 0..4 {
                let area = IRect::new(300 + 70 * k, 500, 316 + 70 * k, 516);
                let mut e = Vec::new();
                Edges::build(&p, area, &mut e).unwrap();
                e.sort_unstable_by(|a, b| a.y0.total_cmp(&b.y0));
                let (mut rows, mut flat) = (Rows::default(), Vec::new());
                assert!(Exact::default().band(&e, (0, 16), 16, rule, u64::MAX >> 20, &mut rows).unwrap());
                Dense::<32>::default().band(&e, std::iter::once(0..e.len()), (0, 16), 16, rule, &mut flat).unwrap();
                let mut c = blank(area).unwrap();
                lay(&mut c, 0, &rows, area.x0);
                let mut row = [0.0; 16];
                for (y, got) in (area.y0..area.y1).zip(flat.as_chunks::<16>().0) {
                    c.dense_row(y, area.x0, &mut row);
                    for (a, b) in got.iter().zip(&row) {
                        let d = (a - b) as f64;
                        (sum, bias, max, n) = (sum + d.abs(), bias + d, max.max(d.abs()), n + 1.0);
                    }
                }
            }
            println!("{rule:?}: medio {:.5}, sesgo {:.6}, máximo {max:.4}", sum / n, bias / n);
            assert!(sum / n < 0.003 && (bias / n).abs() < 0.0005 && max < 0.02);
        }
    }

    /// Lo que cuesta un relleno se cuenta igual si sale de la caché que si se hace, y crece con las aristas.
    #[test]
    fn spent_counts_the_same_from_the_cache() {
        let star = |n: usize| {
            let mut p = Path::new();
            p.move_to(gr_base::Point { x: 1.5, y: 1.5 });
            (1..n).for_each(|i| {
                p.line_to(gr_base::Point { x: (i * 37 % 61) as f64 + 0.5, y: (i * 23 % 59) as f64 + 0.25 })
            });
            p.close();
            p
        };
        let cost = |p: &Path| {
            spent();
            fill(p, FillRule::EvenOdd, IRect::new(0, 0, 64, 64)).unwrap();
            spent()
        };
        let small = star(40);
        let first = cost(&small);
        assert!(first > 0);
        assert_eq!(cost(&small), first);
        assert!(cost(&star(400)) > 2 * first);
    }
}
