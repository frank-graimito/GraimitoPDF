//! Mosaicos dentro de mosaicos, a puntos: el color de cada píxel es la media de `GRID`² puntos regulares, y el de un
//! punto se busca bajando de celda en celda, sin dibujar ninguna. Una textura por piso promedia lo ya promediado.
//!
//! Hace falta saber qué hay en cada punto de una celda sin mirar lo de debajo: figuras opacas de color liso o de otro
//! mosaico, y casillas que parten el plano y, las de dentro, sin huecos. Con cualquier otra cosa, o si hay más puntos
//! de los que caben en el presupuesto, se dibuja como los demás mosaicos.
use super::{Tiling, pt, same, shift};
use crate::group::covers;
use crate::interp::Interp;
use crate::nested::PART;
use crate::tape::{Mark, Order, Shape};
use gr_base::{Budget, Error, FillRule, IRect, Matrix, Paint, Path, Point, Rect, Result, Rgba, Seg, Solid};
use std::collections::HashMap;
use std::sync::Arc;

/// Puntos por píxel y eje.
const GRID: usize = 16;
/// Lado de una celda, en píxeles, por debajo del cual vale su color medio: no llega a dos puntos, y tomar uno suelto
/// sería ruido.
const FINEST: f64 = 2.0 / GRID as f64;
/// Lado mayor de la rejilla en la que se interpreta una celda, y tolerancia al aplanar sus curvas.
const SIDE: f64 = 4096.0;
const FLAT: f64 = 0.05;
/// Cuadros por eje de una celda en los que se apunta qué se ve, y muestras por eje para su color medio.
const BINS: usize = 64;
const MEAN: usize = 500;
/// En `Cell::bins`: no hay nada, y pasa algún borde.
const EMPTY: u16 = CROSS - 1;
const CROSS: u16 = 1 << 15;
/// Celdas distintas, figuras de una y operadores y aristas por fila de cuadros de todas ellas.
const MAX_CELLS: usize = 256;
const MAX_LAYERS: usize = 64;
const MAX_PATH: usize = 512;
const MAX_EDGES: u64 = 256;
/// Trabajo de bajar un punto un piso, y el de mirar en él dos aristas.
const FLOOR: u64 = 6;
/// Píxeles por eje en los que se prueba lo que cuestan todos, y trabajo de los de una página.
const TRIALS: usize = 32;
const MAX_WORK: u64 = 16_000_000_000;

/// Arista con `y0 <= y1`: `k` es lo que avanza `x` por unidad de `y`, y `d`, las vueltas que suma.
#[derive(Clone, Copy)]
struct Edge {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    k: f64,
    d: i32,
}

/// Una figura: sus aristas, repetidas en cada fila de cuadros que tocan.
struct Zone {
    rule: FillRule,
    rows: Vec<Vec<Edge>>,
}

/// Lo que se ve donde coinciden todas las `zones`: la figura y sus recortes.
struct Layer {
    zones: Vec<Zone>,
    ink: Ink,
}

enum Ink {
    Flat(Rgba),
    /// Otra celda, la matriz que lleva a su rejilla y lo que mide respecto a esta.
    Cell(usize, Matrix, f64),
}

pub(crate) struct Cell {
    /// Esquina y lados de la casilla, en su rejilla: la del patrón, ampliada y sin mover, para que cerca del origen no se
    /// pierda precisión por muchos pisos que se bajen.
    at: Point,
    size: Point,
    /// La primera de `layers`, de arriba abajo, que asoma en cada cuadro.
    bins: Vec<u16>,
    layers: Vec<Layer>,
    mean: Rgba,
    /// Aristas que puede tener que mirar un punto en cada fila de cuadros.
    edges: Vec<u64>,
}

type Key = (u32, Option<[u32; 3]>);

#[derive(Default)]
pub(crate) struct State {
    /// Los mosaicos que usa la celda que se está interpretando para esto: quedan sin resolver.
    pub(super) open: Option<Vec<Arc<Tiling>>>,
    /// Las celdas de cada mosaico ya visto, él el primero; `None` si no se puede.
    cells: HashMap<Key, Option<Arc<Vec<Cell>>>>,
    work: u64,
}

/// En qué celda se está, cómo se llega a ella desde los píxeles y cuántos mide.
#[derive(Clone, Copy)]
struct Place {
    cell: usize,
    m: Matrix,
    long: f64,
}

struct Dots {
    cells: Arc<Vec<Cell>>,
    root: Place,
    cost: u64,
}

fn key(t: &Tiling) -> Key {
    (t.stream.id.num, t.color.map(|c| c.map(f32::to_bits)))
}

/// Del espacio del patrón a la rejilla de su celda.
fn grid(t: &Tiling) -> Matrix {
    let k = SIDE / t.step[0].max(t.step[1]);
    Matrix::new(k, 0.0, 0.0, k, 0.0, 0.0)
}

/// Lo más que estira `m`.
fn norm(m: &Matrix) -> f64 {
    let s = (m.a * m.a + m.b * m.b + m.c * m.c + m.d * m.d) / 2.0;
    (s + (s * s - m.det() * m.det()).max(0.0).sqrt()).sqrt()
}

impl Zone {
    fn new(path: &Path, rule: FillRule, area: &Rect) -> Zone {
        let mut zone = Zone { rule, rows: vec![Vec::new(); BINS] };
        let tall = (area.y1 - area.y0) / BINS as f64;
        let mut line = |p: Point, q: Point| {
            if p == q {
                return;
            }
            let (a, b, d) = if p.y > q.y { (q, p, -1) } else { (p, q, 1) };
            let k = if a.y < b.y { (b.x - a.x) / (b.y - a.y) } else { 0.0 };
            let edge = Edge { x0: a.x, y0: a.y, x1: b.x, y1: b.y, k, d };
            let row = |y: f64| ((y - area.y0) / tall).clamp(0.0, BINS as f64);
            let rows = row(a.y).floor() as usize..row(b.y).ceil() as usize;
            zone.rows[rows].iter_mut().for_each(|r| r.push(edge));
        };
        let (mut start, mut cur) = (Point::default(), Point::default());
        for s in path.segs() {
            match s {
                Seg::Move(p) => {
                    line(cur, start);
                    (start, cur) = (p, p);
                }
                Seg::Line(p) => line(std::mem::replace(&mut cur, p), p),
                Seg::Curve(a, b, p) => {
                    let c = [cur, a, b, p];
                    let n = gr_raster::steps(&c, FLAT).min(256.0) as usize;
                    for i in 1..=n {
                        let q = if i == n { p } else { gr_raster::point(&c, i as f64 / n as f64) };
                        line(std::mem::replace(&mut cur, q), q);
                    }
                }
                Seg::Close => line(std::mem::replace(&mut cur, start), start),
            }
        }
        line(cur, start);
        zone
    }

    #[inline(always)]
    fn contains(&self, row: usize, x: f64, y: f64) -> bool {
        let left = |e: &&Edge| e.y0 <= y && y < e.y1 && e.x0 + (y - e.y0) * e.k <= x;
        let turns: i32 = self.rows[row].iter().filter(left).map(|e| e.d).sum();
        if self.rule == FillRule::EvenOdd { turns & 1 != 0 } else { turns != 0 }
    }

    /// ¿Pasa algún borde por dentro de este trozo de la fila?
    fn cuts(&self, row: usize, r: &Rect) -> bool {
        self.rows[row].iter().any(|e| {
            let at = |y: f64| e.x0 + (y - e.y0) * e.k;
            let (a, b) = if e.y0 < e.y1 { (at(e.y0.max(r.y0)), at(e.y1.min(r.y1))) } else { (e.x0, e.x1) };
            e.y0 < r.y1 && e.y1 > r.y0 && a.min(b) < r.x1 && a.max(b) > r.x0
        })
    }
}

impl Cell {
    /// `layers`, de arriba abajo. `None`: demasiado para mirarlo en cada punto.
    fn new(area: Rect, layers: Vec<Layer>) -> Option<Cell> {
        let edges = |r: usize| layers.iter().flat_map(|l| &l.zones).map(|z| z.rows[r].len() as u64).sum();
        let edges: Vec<u64> = (0..BINS).map(edges).collect();
        if edges.iter().any(|&n| n > MAX_EDGES) {
            return None;
        }
        let size = pt(area.x1 - area.x0, area.y1 - area.y0);
        let (w, h) = (size.x / BINS as f64, size.y / BINS as f64);
        let look = |n: usize| {
            let (row, x, y) = (n / BINS, area.x0 + (n % BINS) as f64 * w, area.y0 + (n / BINS) as f64 * h);
            let bin = Rect { x0: x, y0: y, x1: x + w, y1: y + h };
            let seen = layers.iter().enumerate().find_map(|(i, l)| {
                let mut mark = i as u16;
                for z in &l.zones {
                    if z.cuts(row, &bin) {
                        mark |= CROSS;
                    } else if !z.contains(row, x + w / 2.0, y + h / 2.0) {
                        return None;
                    }
                }
                Some(mark)
            });
            seen.unwrap_or(EMPTY)
        };
        let bins = (0..BINS * BINS).map(look).collect();
        Some(Cell { at: pt(area.x0, area.y0), size, bins, layers, mean: [0.0; 4], edges })
    }

    /// Casilla en la que cae el punto.
    #[inline(always)]
    fn tile(&self, p: Point) -> (f64, f64) {
        (((p.x - self.at.x) / self.size.x).floor(), ((p.y - self.at.y) / self.size.y).floor())
    }

    /// Fila y número del cuadro de un punto de la primera casilla.
    #[inline(always)]
    fn bin(&self, p: Point) -> (usize, usize) {
        let at = |v: f64, size: f64| ((v / size * BINS as f64) as usize).min(BINS - 1);
        let row = at(p.y - self.at.y, self.size.y);
        (row, row * BINS + at(p.x - self.at.x, self.size.x))
    }

    /// Lo que se ve en un punto de la primera casilla. A `tick` se le dice lo que cuesta.
    #[inline(always)]
    fn hit(&self, p: Point, tick: &mut impl FnMut(u64)) -> usize {
        let (row, bin) = self.bin(p);
        let mark = self.bins[bin];
        if mark & CROSS == 0 {
            tick(FLOOR);
            return mark as usize;
        }
        tick(FLOOR + self.edges[row] / 2);
        let from = (mark & !CROSS) as usize;
        let own = |l: &Layer| l.zones.iter().all(|z| z.contains(row, p.x, p.y));
        self.layers[from..].iter().position(own).map_or(EMPTY as usize, |i| from + i)
    }
}

impl Dots {
    /// Baja de una vez mientras todo `r`, en píxeles, caiga en un mismo sitio sin bordes: dónde se queda, o su color.
    fn enter(&self, mut at: Place, r: &Rect) -> std::result::Result<Place, Rgba> {
        loop {
            let cell = &self.cells[at.cell];
            if at.long < FINEST {
                return Err(cell.mean);
            }
            let r = r.transform(&at.m);
            let (lo, hi) = (pt(r.x0, r.y0), pt(r.x1, r.y1));
            let (i, j) = cell.tile(lo);
            let back = pt(-i * cell.size.x, -j * cell.size.y);
            let bin = cell.bin(pt(lo.x + back.x, lo.y + back.y));
            // También descarta lo que no sea un número.
            if (i, j) != cell.tile(hi) || bin != cell.bin(pt(hi.x + back.x, hi.y + back.y)) {
                return Ok(at);
            }
            let mark = cell.bins[bin.1];
            if mark == EMPTY {
                return Err([0.0; 4]);
            }
            match cell.layers.get(mark as usize).map(|l| &l.ink) {
                None => return Ok(at),
                Some(Ink::Flat(c)) => return Err(*c),
                Some(Ink::Cell(k, m, size)) => {
                    at = Place { cell: *k, m: at.m.then(&shift(back)).then(m), long: at.long * size };
                }
            }
        }
    }

    /// El color en un punto, que ya viene en la rejilla de la celda `at`.
    #[inline(always)]
    fn color(&self, mut at: usize, mut p: Point, mut long: f64, tick: &mut impl FnMut(u64)) -> Rgba {
        loop {
            let cell = &self.cells[at];
            if long < FINEST {
                return cell.mean;
            }
            let (i, j) = cell.tile(p);
            p = pt(p.x - i * cell.size.x, p.y - j * cell.size.y);
            match cell.layers.get(cell.hit(p, tick)).map(|l| &l.ink) {
                None => return [0.0; 4],
                Some(Ink::Flat(c)) => return *c,
                Some(Ink::Cell(k, m, size)) => (at, p, long) = (*k, m.apply(p), long * size),
            }
        }
    }

    /// Lo que cuesta un píxel de `seen`, de media en unos cuantos.
    fn trial(&self, seen: IRect) -> u64 {
        let mut work = 0;
        for n in 0..TRIALS * TRIALS {
            let part = |k: usize, len: usize| ((k * len + len / 2) / TRIALS) as f64;
            let x = seen.x0 as f64 + part(n % TRIALS, seen.width());
            let y = seen.y0 as f64 + part(n / TRIALS, seen.height());
            if let Ok(at) = self.enter(self.root, &Rect { x0: x, y0: y, x1: x + 1.0, y1: y + 1.0 }) {
                // Los cuatro de en medio, por los de su cuarto.
                for (u, v) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
                    let quarter = (GRID * GRID / 4) as u64;
                    self.color(at.cell, at.m.apply(pt(x + u, y + v)), at.long, &mut |n| work += n * quarter);
                }
            }
        }
        work / (TRIALS * TRIALS) as u64 + 16
    }
}

impl Paint for Dots {
    fn row(&self, x: i32, y: i32, out: &mut [Rgba]) {
        for (i, o) in out.iter_mut().enumerate() {
            let (x, y) = ((x as i64 + i as i64) as f64, y as f64);
            let at = match self.enter(self.root, &Rect { x0: x, y0: y, x1: x + 1.0, y1: y + 1.0 }) {
                Ok(at) => at,
                Err(color) => {
                    *o = color;
                    continue;
                }
            };
            let mut sum = [0f32; 4];
            for n in 0..GRID * GRID {
                let part = |k: usize| (k as f64 + 0.5) / GRID as f64;
                let p = at.m.apply(pt(x + part(n % GRID), y + part(n / GRID)));
                let c = self.color(at.cell, p, at.long, &mut |_| {});
                sum = std::array::from_fn(|k| sum[k] + c[k]);
            }
            *o = sum.map(|v| v / (GRID * GRID) as f32);
        }
    }

    fn cost(&self) -> u64 {
        self.cost
    }
}

impl Interp<'_> {
    /// La pintura a puntos de `t` para los píxeles `seen`. `None`: no lleva otros mosaicos dentro, no se sabe mirar
    /// punto a punto, ocupa poco o cuesta demasiado.
    pub(super) fn dots(&mut self, t: &Arc<Tiling>, seen: IRect) -> Result<Option<Arc<dyn Paint>>> {
        let Some((w, h, _)) = self.target else { return Ok(None) };
        let area = seen.width() * seen.height();
        if self.fx.inside || self.fx.tiled || self.shaped() || self.fx.knockout || area.saturating_mul(PART) < w * h {
            return Ok(None);
        }
        let known = self.fx.dots.cells.get(&key(t)).cloned();
        let cells = match known {
            Some(c) => c,
            None => {
                let nests = match self.doc.at(&t.stream.dict, b"Resources")?.as_dict() {
                    Some(r) => self.doc.at(r, b"Pattern")?.as_dict().is_some_and(|p| p.iter().next().is_some()),
                    None => false,
                };
                let (tape, mem) = (self.on_tape(), self.fx.shared.mem.used().0);
                let cells = match if nests { self.dot_cells(t) } else { Ok(None) } {
                    Err(Error::Limit(_)) => None,
                    c => c?.map(Arc::new),
                };
                // Las cintas de las celdas ya no están, y si no ha salido, ellas tampoco.
                self.budget.give(self.on_tape().saturating_sub(tape));
                if cells.is_none() {
                    self.fx.shared.mem.give(self.fx.shared.mem.used().0 - mem);
                }
                self.budget.take(128)?;
                self.fx.dots.cells.insert(key(t), cells.clone());
                cells
            }
        };
        let Some(cells) = cells else { return Ok(None) };
        let root = Place { cell: 0, m: t.inv.then(&grid(t)), long: norm(&t.m) * t.step[0].max(t.step[1]) };
        let mut dots = Dots { cells, root, cost: 0 };
        // Muy ampliada, la página entera cae dentro de una celda de un piso hondo: se empieza ahí.
        let r = Rect { x0: seen.x0 as f64, y0: seen.y0 as f64, x1: seen.x1 as f64, y1: seen.y1 as f64 };
        dots.root = match dots.enter(root, &r) {
            Ok(at) => at,
            Err(color) => return Ok(Some(Arc::new(Solid(color)))),
        };
        dots.cost = dots.trial(seen);
        let work = dots.cost.saturating_mul(area as u64);
        if work > MAX_WORK - self.fx.dots.work {
            return Ok(None);
        }
        self.fx.dots.work += work;
        Ok(Some(Arc::new(dots)))
    }

    /// La celda de `t` y las de todos los mosaicos que lleva dentro, cada una una vez.
    fn dot_cells(&mut self, t: &Arc<Tiling>) -> Result<Option<Vec<Cell>>> {
        let mut list = vec![t.clone()];
        let mut index = HashMap::from([(key(t), 0)]);
        let mut cells = Vec::new();
        while let Some(t) = list.get(cells.len()).cloned() {
            let Some(cell) = self.dot_cell(&t, &mut |child| {
                let n = *index.entry(key(child)).or_insert(list.len());
                if n == list.len() {
                    list.push(child.clone());
                }
                n
            })?
            else {
                return Ok(None);
            };
            cells.push(cell);
            if list.len() > MAX_CELLS {
                return Ok(None);
            }
        }
        if cells.len() < 2 {
            return Ok(None);
        }
        // El color medio de cada una sale de lo que se ve en ella y del de las de dentro.
        let counts = self.budget.spread(cells.len(), |i, work: &Budget| {
            let cell: &Cell = &cells[i];
            let mut seen = vec![0u32; cell.layers.len() + 1];
            let mut spent = 0;
            let part = |k: usize| (k as f64 + 0.5) / MEAN as f64;
            for n in 0..MEAN * MEAN {
                let (u, v) = (part(n % MEAN), part(n / MEAN));
                let p = pt(cell.at.x + u * cell.size.x, cell.at.y + v * cell.size.y);
                seen[cell.hit(p, &mut |n| spent += n).min(cell.layers.len())] += 1;
            }
            work.work(spent)?;
            Ok(seen)
        })?;
        if counts[1..].iter().any(|c| c.last() != Some(&0)) {
            return Ok(None); // por un hueco se vería lo de debajo
        }
        let mut left: Vec<usize> = (0..cells.len()).collect();
        let mut done = vec![false; cells.len()];
        while !left.is_empty() {
            let before = left.len();
            for n in (0..left.len()).rev() {
                let i = left[n];
                let mut mean = [0f64; 4];
                let ready = cells[i].layers.iter().zip(&counts[i]).all(|(l, &c)| {
                    let (color, ok) = match l.ink {
                        Ink::Flat(c) => (c, true),
                        Ink::Cell(k, ..) => (cells[k].mean, done[k]),
                    };
                    let part = c as f64 / (MEAN * MEAN) as f64;
                    mean = std::array::from_fn(|k| mean[k] + part * color[k] as f64);
                    ok
                });
                if ready {
                    cells[i].mean = mean.map(|v| v as f32);
                    done[i] = true;
                    left.remove(n);
                }
            }
            if left.len() == before {
                return Ok(None); // se contienen unos a otros
            }
        }
        Ok(Some(cells))
    }

    /// Una celda. `child` da el número de la de un mosaico que usa.
    fn dot_cell(&mut self, t: &Tiling, child: &mut dyn FnMut(&Arc<Tiling>) -> usize) -> Result<Option<Cell>> {
        // Las letras no: su dibujo depende del tamaño al que se ven.
        let plain = match self.doc.at(&t.stream.dict, b"Resources")?.as_dict() {
            Some(r) => self.doc.at(r, b"Font")?.is_null(),
            None => false,
        };
        let place = grid(t);
        let area = t.bbox.transform(&place);
        let far = [area.x0, area.y0].iter().any(|v| v.abs() > 2.0 * SIDE);
        if !plain || t.bbox.is_empty() || !t.tight() || far || (area.x1 - area.x0).min(area.y1 - area.y0) < SIDE / 4.0 {
            return Ok(None);
        }
        self.fx.dots.open = Some(Vec::new());
        let tape = self.cell(t, &place);
        let used = self.fx.dots.open.take().unwrap_or_default();
        let tape = tape?;
        let pixels =
            IRect::new(area.x0.floor() as i32, area.y0.floor() as i32, area.x1.ceil() as i32, area.y1.ceil() as i32);
        let mut segs = 0;
        let mut zone = |path: Path, rule: FillRule| {
            let b = path.bounds();
            segs += path.len();
            let near = [b.x0, b.y0, b.x1, b.y1].iter().all(|v| v.abs() < 1e9);
            (near && segs <= MAX_PATH).then(|| Zone::new(&path, rule, &area))
        };
        let mut layer = |o: &Order| -> Result<Option<Layer>> {
            if !o.blend.plain() {
                return Ok(None);
            }
            let ink = if let Some(c) = used.iter().find(|c| same(&o.paint, c)) {
                if c.bbox.is_empty() {
                    return Ok(None);
                }
                let to = grid(c);
                let Some(back) = c.inv.then(&to).invert() else { return Ok(None) };
                Ink::Cell(child(c), c.inv.then(&to), norm(&back))
            } else {
                match o.paint.solid() {
                    Some(c) if c[3] == 1.0 => Ink::Flat(c),
                    _ => return Ok(None),
                }
            };
            let first = match &o.shape {
                Shape::Fill(rule) => zone(o.path.transform(&o.ctm), *rule),
                // Uno finísimo se dibuja con un píxel de ancho, que aquí no se sabe cuánto es.
                Shape::Stroke(s) if s.dash.is_empty() && s.width * o.ctm.det().abs().sqrt() >= 2.0 => {
                    gr_raster::spent(); // lo de otros no es de esta
                    let outline = gr_raster::stroke_outline(&o.path, s, &o.ctm, pixels)?;
                    self.budget.work(gr_raster::spent())?;
                    zone(outline, FillRule::NonZero)
                }
                _ => None,
            };
            let Some(first) = first else { return Ok(None) };
            let mut zones = vec![first];
            let mut at = o.clip;
            while let Some(c) = at.and_then(|i| tape.clips.get(i as usize)) {
                if !covers(&c.path, &c.ctm, pixels) {
                    let Some(z) = zone(c.path.transform(&c.ctm), c.rule) else { return Ok(None) };
                    zones.push(z);
                }
                at = c.parent;
            }
            Ok(Some(Layer { zones, ink }))
        };
        if tape.orders.len() > MAX_LAYERS || tape.marks.iter().any(|m| !matches!(m.1, Mark::Skip)) {
            return Ok(None);
        }
        let mut layers = Vec::new();
        for o in tape.orders.iter().rev() {
            let Some(l) = layer(o)? else { return Ok(None) };
            layers.push(l);
        }
        let Some(cell) = Cell::new(area, layers) else { return Ok(None) };
        let edges: u64 = cell.edges.iter().sum();
        // Lo que ocupan se cuenta como el de las texturas, que es lo que ahorran.
        let bytes = 32 * BINS * BINS + size_of::<Layer>() * cell.layers.len();
        self.fx.shared.mem.take(bytes as u64 + 2 * size_of::<Edge>() as u64 * edges)?;
        self.budget.work(BINS as u64 * edges)?;
        Ok(Some(cell))
    }
}
