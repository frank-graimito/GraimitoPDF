//! Mosaicos dentro de mosaicos, a puntos: el color de cada píxel es la media de `GRID`² puntos regulares, y el de un
//! punto se busca bajando de celda en celda, sin dibujar ninguna. Una textura por piso promedia lo ya promediado.
//!
//! Hace falta saber qué hay en cada punto de una celda sin mirar lo de debajo: figuras opacas de color liso o de otro
//! mosaico, y casillas que parten el plano y, las de dentro, sin huecos. Con cualquier otra cosa, o si hay más puntos
//! de los que caben en [`MAX_WORK`], se dibuja como los demás mosaicos.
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
/// Lado de una celda, en píxeles, por debajo del cual vale su color medio: no llega a ocho puntos, y con tan pocos lo que
/// saldría es ruido.
const FINEST: f64 = 8.0 / GRID as f64;
/// Diferencia media de color con la que los puntos regulares no valen: véase [`spot`].
const ALIKE: f32 = 2.0 / 255.0;
/// Lado mayor de la rejilla en la que se interpreta una celda, tolerancia al aplanar sus curvas y distancia a la que un
/// borde es el de la casilla.
const SIDE: f64 = 4096.0;
const FLAT: f64 = 0.05;
const NEAR: f64 = 1e-6;
/// Cuadros por eje de una celda en los que se apunta qué se ve, y muestras por eje para su color medio.
const BINS: usize = 64;
const MEAN: usize = 500;
/// Cuántas veces menor que su celda tiene que ser un mosaico de dentro para que en ese color medio valga el suyo.
const SMALL: f64 = 8.0;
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
/// Píxeles por eje en los que se prueba lo que cuestan todos.
const TRIALS: usize = 16;
/// Trabajo de los puntos de una página, contado como en [`Budget::spread`], y memoria de sus celdas. Van aparte de lo de la
/// página, que tiene que llegarle igual que si no los hubiera.
const MAX_WORK: u64 = 4_000_000_000;
const MAX_BYTES: u64 = 64 << 20;
/// Hilos con los que se cuenta, y filas que pueden ir en una sola banda.
const TEAM: usize = 4;
const TALL: usize = 64;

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
    /// La media es el color de todos los puntos de la celda.
    uniform: bool,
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
    /// Lo que se lleva gastado de [`MAX_WORK`] y de [`MAX_BYTES`].
    work: u64,
    bytes: u64,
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
    /// Con los puntos de [`spot`] en vez de los regulares.
    even: bool,
}

/// El punto `n` de los `side`² que se reparten un cuadrado de lado 1: uno por casilla, y no hay dos a la misma altura ni en
/// la misma vertical. De los regulares, que se miran por parecerse a los de otros lectores, sí: una raya más fina que su
/// paso cae entre dos y, si la celda mide un número justo de ellos, desaparece de todos los píxeles.
#[inline(always)]
fn spot(n: usize, side: usize) -> Point {
    let (i, j, k) = ((n % side) as f64, (n / side) as f64, side as f64);
    pt((i + (j + 0.5) / k) / k, (j + (i + 0.5) / k) / k)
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
        // Lo que llega al borde de la casilla lo pasa: al restar casillas, un punto puede quedar justo en él o al otro lado.
        let past = |v: f64, lo: f64, hi: f64| match v {
            v if (v - lo).abs() < NEAR => lo - NEAR,
            v if (v - hi).abs() < NEAR => hi + NEAR,
            v => v,
        };
        let past = |p: Point| pt(past(p.x, area.x0, area.x1), past(p.y, area.y0, area.y1));
        let mut line = |p: Point, q: Point| {
            let (p, q) = (past(p), past(q));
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
        Some(Cell { at: pt(area.x0, area.y0), size, bins, layers, mean: [0.0; 4], uniform: false, edges })
    }

    /// Una misma capa tapa todos los cuadros sin que pase ningún borde por ellos.
    /// Ni EMPTY ni los índices con CROSS son índices de capa.
    fn solid(&self, cells: &[Cell]) -> Option<Rgba> {
        let mark = self.bins[0];
        let layer = self.layers.get(mark as usize)?;
        if !self.bins.iter().all(|&b| b == mark) {
            return None;
        }
        match layer.ink {
            Ink::Flat(c) => Some(c),
            Ink::Cell(i, ..) => cells[i].uniform.then_some(cells[i].mean),
        }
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

/// El color en un punto, que ya viene en la rejilla de la celda `at`.
#[inline(always)]
fn color(cells: &[Cell], mut at: usize, mut p: Point, mut long: f64, tick: &mut impl FnMut(u64)) -> Rgba {
    loop {
        let cell = &cells[at];
        if cell.uniform || long < FINEST {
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

impl Dots {
    /// Baja de una vez mientras todo `r`, en píxeles, caiga en un mismo sitio sin bordes: dónde se queda, o su color.
    fn enter(&self, mut at: Place, r: &Rect) -> std::result::Result<Place, Rgba> {
        loop {
            let cell = &self.cells[at.cell];
            if cell.uniform || at.long < FINEST {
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

    /// El color de un píxel.
    #[inline(always)]
    fn pixel(&self, x: f64, y: f64, even: bool, tick: &mut impl FnMut(u64)) -> Rgba {
        let at = match self.enter(self.root, &Rect { x0: x, y0: y, x1: x + 1.0, y1: y + 1.0 }) {
            Ok(at) => at,
            Err(color) => return color,
        };
        let mut sum = [0f32; 4];
        for n in 0..GRID * GRID {
            let part = |k: usize| (k as f64 + 0.5) / GRID as f64;
            let p = if even { spot(n, GRID) } else { pt(part(n % GRID), part(n / GRID)) };
            let c = color(&self.cells, at.cell, at.m.apply(pt(x + p.x, y + p.y)), at.long, tick);
            sum = std::array::from_fn(|k| sum[k] + c[k]);
        }
        sum.map(|v| v / (GRID * GRID) as f32)
    }

    /// Elige los puntos y dice lo que cuestan los de todo `seen`, mirando unos cuantos píxeles con unos y con otros. Lo que
    /// cuesta esto va a `spent`. `None`: no caben en `left`.
    fn trial(&mut self, seen: IRect, left: u64, spent: &mut u64) -> Option<u64> {
        let mut far = 0.0;
        for n in 0..TRIALS * TRIALS {
            let p = spot(n, TRIALS);
            let x = seen.x0 as f64 + (p.x * seen.width() as f64).floor();
            let y = seen.y0 as f64 + (p.y * seen.height() as f64).floor();
            let [a, b] = [false, true].map(|even| self.pixel(x, y, even, &mut |n| *spent += n));
            far += (0..4).map(|k| (a[k] - b[k]).abs()).fold(0.0, f32::max);
            *spent += 32;
            if *spent > left / 16 {
                return None;
            }
        }
        self.even = far > ALIKE * (TRIALS * TRIALS) as f32;
        // Una banda no se reparte entre hilos.
        let team = (seen.height() / TALL).clamp(1, TEAM);
        let each = spent.div_ceil(2 * (TRIALS * TRIALS) as u64);
        Some(each.saturating_mul((seen.width() * seen.height()) as u64) / team as u64).filter(|w| *w <= left)
    }
}

impl Paint for Dots {
    fn row(&self, x: i32, y: i32, out: &mut [Rgba]) {
        for (i, o) in out.iter_mut().enumerate() {
            *o = self.pixel((x as i64 + i as i64) as f64, y as f64, self.even, &mut |_| {});
        }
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
        if self.fx.dots.work >= MAX_WORK {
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
                let (tape, bytes) = (self.on_tape(), self.fx.dots.bytes);
                let cells = match if nests { self.dot_cells(t) } else { Ok(None) } {
                    Err(Error::Limit(_)) => None,
                    c => c?.map(Arc::new),
                };
                // Las cintas de las celdas ya no están, y si no ha salido, ellas tampoco.
                self.budget.give(self.on_tape().saturating_sub(tape));
                if cells.is_none() {
                    self.fx.dots.bytes = bytes;
                }
                self.budget.take(128)?;
                self.fx.dots.cells.insert(key(t), cells.clone());
                cells
            }
        };
        let Some(cells) = cells else { return Ok(None) };
        let root = Place { cell: 0, m: t.inv.then(&grid(t)), long: norm(&t.m) * t.step[0].max(t.step[1]) };
        let mut dots = Dots { cells, root, even: false };
        // Muy ampliada, la página entera cae dentro de una celda de un piso hondo: se empieza ahí.
        let r = Rect { x0: seen.x0 as f64, y0: seen.y0 as f64, x1: seen.x1 as f64, y1: seen.y1 as f64 };
        dots.root = match dots.enter(root, &r) {
            Ok(at) => at,
            Err(color) => return Ok(Some(Arc::new(Solid(color)))),
        };
        let mut spent = 0;
        let work = dots.trial(seen, MAX_WORK.saturating_sub(self.fx.dots.work), &mut spent);
        self.fx.dots.work += spent + work.unwrap_or(0);
        Ok(work.map(|_| Arc::new(dots) as Arc<dyn Paint>))
    }

    /// La celda de `t` y las de todos los mosaicos que lleva dentro, cada una una vez.
    fn dot_cells(&mut self, t: &Arc<Tiling>) -> Result<Option<Vec<Cell>>> {
        let mut list = vec![t.clone()];
        let mut index = HashMap::from([(key(t), 0)]);
        let mut cells = Vec::new();
        let from = self.budget.used().1;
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
            // Interpretarlas sí lo paga la página, que quizá tenga que volver a hacerlo.
            let work = self.budget.used().1 - from;
            if list.len() > MAX_CELLS || work > MAX_WORK / 8 {
                return Ok(None);
            }
        }
        if cells.len() < 2 {
            return Ok(None);
        }
        // El color medio de cada una, mirando también dentro de las que lleva: de una que no le quepa se ve solo un trozo.
        let before = self.fx.dots.work;
        let own = Budget::new(0, MAX_WORK.saturating_sub(before) / 4);
        let mut left: Vec<usize> = (0..cells.len()).collect();
        while !left.is_empty() {
            let inner = |l: &Layer| matches!(l.ink, Ink::Cell(k, ..) if left.contains(&k));
            let Some(n) = left.iter().rposition(|&i| !cells[i].layers.iter().any(inner)) else {
                return Ok(None); // se contienen unos a otros
            };
            let i = left.remove(n);
            if let Some(c) = cells[i].solid(&cells) {
                cells[i].mean = c;
                cells[i].uniform = true;
                continue;
            }
            let (at, size) = (cells[i].at, cells[i].size);
            let rows = own.spread(MEAN, |row, work: &Budget| {
                let (mut sum, mut spent) = ([0f64; 4], 0);
                for n in row * MEAN..(row + 1) * MEAN {
                    let p = spot(n, MEAN);
                    let p = pt(at.x + p.x * size.x, at.y + p.y * size.y);
                    let c = color(&cells, i, p, FINEST * SMALL, &mut |n| spent += n);
                    sum = std::array::from_fn(|k| sum[k] + c[k] as f64);
                }
                work.work(spent)?;
                Ok(sum)
            });
            self.fx.dots.work = before + own.used().1;
            let all = (MEAN * MEAN) as f64;
            let sum = rows?.iter().fold([0.0; 4], |s, r| std::array::from_fn(|k| s[k] + r[k]));
            if i > 0 && sum[3] != all {
                return Ok(None); // por un hueco se vería lo de debajo
            }
            cells[i].mean = sum.map(|v| (v / all) as f32);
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
            segs += path.len();
            // Punto a punto: la caja de un trazado no cuenta los que no son un número.
            let near = |p: &Point| p.x.abs() < 1e9 && p.y.abs() < 1e9;
            let near = |s: Seg| match s {
                Seg::Move(p) | Seg::Line(p) => near(&p),
                Seg::Curve(a, b, p) => [a, b, p].iter().all(near),
                Seg::Close => true,
            };
            (segs <= MAX_PATH && path.segs().all(near)).then(|| Zone::new(&path, rule, &area))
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
        let zones: usize = cell.layers.iter().map(|l| l.zones.len()).sum();
        let bytes = size_of_val(&cell.bins[..])
            + size_of_val(&cell.layers[..])
            + (size_of::<Zone>() + BINS * size_of::<Vec<Edge>>()) * zones;
        self.fx.dots.bytes += bytes as u64 + 2 * size_of::<Edge>() as u64 * edges;
        self.budget.work(BINS as u64 * edges)?;
        Ok((self.fx.dots.bytes <= MAX_BYTES).then_some(cell))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Al restar casillas, un punto puede quedar justo en el borde de la suya o al otro lado: lo que llega al borde lo tapa.
    #[test]
    fn the_rim_of_a_cell_has_no_gap() {
        let area = Rect { x0: 0.0, y0: 0.0, x1: 4096.0, y1: 3072.3 };
        let layer = |rects: &[[f64; 4]]| {
            let mut path = Path::new();
            rects.iter().for_each(|[x, y, w, h]| path.rect(*x, *y, *w, *h));
            Layer { zones: vec![Zone::new(&path, FillRule::EvenOdd, &area)], ink: Ink::Flat([1.0; 4]) }
        };
        // El marco obliga a mirar las aristas en todos los cuadros del borde.
        let whole = [0.0, 0.0, 4096.0, 3072.3];
        let cell = Cell::new(area, vec![layer(&[whole, [9.0, 9.0, 4000.0, 3000.0]]), layer(&[whole])]).unwrap();
        for x in [-1e-12, 0.0, 2000.0, 4096.0] {
            for y in [-1e-12, 0.0, 1500.0, 3072.3] {
                assert!(cell.hit(pt(x, y), &mut |_| {}) < 2, "{x} {y}");
            }
        }
    }
}
