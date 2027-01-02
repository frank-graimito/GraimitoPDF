//! Mallas de triángulos y de parches (ISO 32000-1, §8.7.4.5.5 a .8).
//!
//! Los datos se quedan como vienen en el fichero: [`Mesh`] solo añade un índice con la caja de cada trozo de
//! unos cientos de triángulos, y cada banda vuelve a leer los que la tocan. Así una malla de 18 millones de
//! triángulos ocupa lo que su flujo más unos pocos MB.
//!
//! **Costuras.** Los vértices se redondean a 1/4096 de píxel y el relleno decide en enteros exactos si el
//! centro de un píxel cae a un lado u otro de cada arista; el que cae justo encima es de uno solo de los dos
//! vecinos. Los parches se trocean en rejilla, y cuántos trozos lleva cada borde depende solo de ese borde:
//! dos parches que lo comparten usan los mismos puntos aunque por dentro se troceen distinto.
//!
//! **Orden.** Manda el último triángulo que cubre el píxel. Los colores se interpolan en su espacio (o el
//! parámetro de la función) y se convierten una sola vez, al acabar la banda.
use crate::color::ColorSpace;
use crate::shade::{Frame, Look, Ramp, ToShading, opaque};
use gr_base::{Budget, Error, IRect, Matrix, Paint, Point, Result, Rgba, pool, try_vec};
use std::sync::Mutex;

const BAD: Error = Error::Syntax("malla");
/// Bits de fracción de píxel de los vértices.
const FRAC: u32 = 12;
const ONE: i64 = 1 << FRAC;
/// Por debajo de esto (2^17 píxeles) las cuentas del relleno caben en `i64`; si no, van en `i128`.
const SMALL: i64 = 1 << 29;
/// Los vértices más lejanos se quedan aquí.
const FAR: f64 = (1i64 << 50) as f64;
const MAX_COMPS: usize = 32;
/// Filas por banda y elementos por trozo del índice.
const ROWS: usize = 32;
const CELLS: usize = 256;
const PATCHES: usize = 32;
/// Un parche se parte como mucho en 2^9 por lado.
const MAX_LEVEL: u32 = 9;
/// Lo que puede apartarse la rejilla de la superficie, en píxeles.
const TOLERANCE: f64 = 0.05;

/// Lo que cuestan las cosas, medido en un hilo, en unidades de [`Budget`]: leer un vértice; cada fila de la caja de un
/// triángulo, toque o no algún centro, y si es de los enormes; y una casilla de la rejilla de un parche.
const VERTEX: u64 = 4;
const ROW: u64 = 6;
const HUGE_ROW: u64 = 54;
const CELL: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeshKind {
    /// Tipo 4: triángulos sueltos o en tira.
    Free { flag_bits: u8 },
    /// Tipo 5: retícula con `columns` vértices por fila.
    Lattice { columns: usize },
    /// Tipo 6: parches de Coons.
    Coons { flag_bits: u8 },
    /// Tipo 7: parches de producto tensorial.
    Tensor { flag_bits: u8 },
}

/// Flujo de una malla, ya sin filtros, con las claves de su diccionario.
#[derive(Debug, Clone)]
pub struct MeshSpec {
    pub kind: MeshKind,
    pub coord_bits: u8,
    pub comp_bits: u8,
    /// `xmin xmax ymin ymax c1min c1max …`
    pub decode: Vec<f64>,
    pub data: Vec<u8>,
}

/// Vértice en unidades de 1/4096 de píxel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Pos {
    x: i64,
    y: i64,
}

fn snap(p: Point) -> Pos {
    let f = |v: f64| (v * ONE as f64).round().clamp(-FAR, FAR) as i64; // NaN da 0
    Pos { x: f(p.x), y: f(p.y) }
}

/// Primer píxel cuyo centro está en `v` o después.
fn first(v: i64) -> i64 {
    (v + ONE / 2 - 1) >> FRAC
}

/// Píxeles con el centro dentro de la caja de unos vértices.
#[derive(Debug, Clone, Copy)]
struct Span {
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
}

impl Span {
    const EMPTY: Span = Span { x0: i64::MAX, y0: i64::MAX, x1: i64::MIN, y1: i64::MIN };

    fn add(&mut self, p: Pos) {
        self.x0 = self.x0.min(p.x);
        self.y0 = self.y0.min(p.y);
        self.x1 = self.x1.max(p.x);
        self.y1 = self.y1.max(p.y);
    }

    /// De unidades de vértice a píxeles, semiabierta.
    fn pixels(self) -> IRect {
        if self.x0 > self.x1 {
            return IRect::new(0, 0, 0, 0);
        }
        let i = |v: i64| v.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        IRect::new(i(first(self.x0)), i(first(self.y0)), i(first(self.x1 + 1)), i(first(self.y1 + 1)))
    }
}

/// Trozo del índice: dónde se empieza a leer y qué caja ocupa.
struct Chunk {
    pixels: IRect,
    /// Primer vértice, primera celda o primer byte, según el tipo.
    at: usize,
    count: usize,
    /// Tipo 4: vértices del triángulo anterior.
    before: [usize; 3],
}

/// Parche: puntos de control en píxeles, `p[i][j]` con `i` a lo largo de `u`, y colores de las esquinas
/// (0,0), (0,3), (3,3) y (3,0).
#[derive(Clone)]
struct Patch {
    p: [[Point; 4]; 4],
    c: [[f32; MAX_COMPS]; 4],
}

/// Orden en que el flujo da los puntos: el borde y, en el tipo 7, los cuatro de dentro.
const ORDER: [(usize, usize); 16] = [
    (0, 0),
    (0, 1),
    (0, 2),
    (0, 3),
    (1, 3),
    (2, 3),
    (3, 3),
    (3, 2),
    (3, 1),
    (3, 0),
    (2, 0),
    (1, 0),
    (1, 1),
    (1, 2),
    (2, 2),
    (2, 1),
];

/// Malla leída e indexada.
pub struct Mesh {
    kind: MeshKind,
    /// Con 8 ceros detrás, para leer de 64 en 64 bits.
    data: Vec<u8>,
    /// Bytes de verdad.
    len: usize,
    flag_bits: u32,
    coord_bits: u32,
    comp_bits: u32,
    /// Valores por vértice: los componentes, o uno si hay función.
    comps: usize,
    decode: Vec<[f64; 2]>,
    /// Bytes por vértice (tipos 4 y 5).
    stride: usize,
    to_device: Matrix,
    chunks: Vec<Chunk>,
    /// Tipos 6 y 7: parche anterior a cada trozo.
    carry: Vec<Option<Patch>>,
    space: ColorSpace,
    ramp: Option<Ramp>,
    frame: Frame,
    to: Option<ToShading>,
    /// Lo que se ha cobrado por el índice.
    held: u64,
}

impl Mesh {
    /// Instrucciones de función por píxel resuelto.
    pub fn cost(&self) -> u64 {
        self.ramp.as_ref().map_or_else(|| self.space.batch_cost(), Ramp::cost)
    }

    /// Memoria que cobró [`Self::new`], para devolverla con ella.
    pub fn held(&self) -> u64 {
        self.held
    }

    /// `ctm` y `base`, como en [`crate::Shading::new`]. `budget` paga el índice: de un flujo de medio giga, el de sus parches
    /// son varios más.
    pub fn new(look: &Look, spec: MeshSpec, ctm: &Matrix, base: &Matrix, budget: &Budget) -> Result<Self> {
        let ramp = if look.functions.is_empty() { None } else { Some(Ramp::new(look, 1)?) };
        let comps = if ramp.is_some() { 1 } else { look.space.comps() };
        let MeshSpec { kind, coord_bits, comp_bits, decode, mut data } = spec;
        let flag_bits = match kind {
            MeshKind::Free { flag_bits: f } | MeshKind::Coons { flag_bits: f } | MeshKind::Tensor { flag_bits: f } => {
                if !matches!(f, 2 | 4 | 8) {
                    return Err(BAD);
                }
                f as u32
            }
            MeshKind::Lattice { columns } => {
                if columns < 2 {
                    return Err(BAD);
                }
                0
            }
        };
        if !(1..=32).contains(&coord_bits) || !(1..=16).contains(&comp_bits) || comps > MAX_COMPS {
            return Err(BAD);
        }
        let decode = decode.get(..4 + 2 * comps).filter(|d| d.iter().all(|v| v.is_finite())).ok_or(BAD)?;
        let decode = decode.as_chunks::<2>().0.to_vec();
        let len = data.len();
        data.try_reserve_exact(8).map_err(|_| Error::Limit("memoria"))?;
        data.extend([0; 8]);
        let (coord_bits, comp_bits) = (coord_bits as u32, comp_bits as u32);
        let stride = (flag_bits + 2 * coord_bits + comps as u32 * comp_bits).div_ceil(8) as usize;
        let mut mesh = Mesh {
            kind,
            data,
            len,
            flag_bits,
            coord_bits,
            comp_bits,
            comps,
            decode,
            stride,
            to_device: ctm.then(base),
            chunks: Vec::new(),
            carry: Vec::new(),
            space: look.space.clone(),
            ramp,
            frame: Frame::new(look),
            to: ToShading::new(ctm, base),
            held: 0,
        };
        match kind {
            MeshKind::Free { .. } => mesh.index_free(budget)?,
            MeshKind::Lattice { columns } => mesh.index_lattice(columns, budget)?,
            _ => mesh.index_patches(budget)?,
        }
        Ok(mesh)
    }

    /// `n` bits (hasta 32) desde el bit `at`.
    #[inline]
    fn bits(&self, at: usize, n: u32) -> u32 {
        let word = self.data.get(at / 8..at / 8 + 8).map_or(0, |b| u64::from_be_bytes(b.try_into().unwrap_or([0; 8])));
        ((word << (at % 8)) >> (64 - n)) as u32
    }

    #[inline]
    fn point(&self, at: usize) -> Point {
        let max = ((1u64 << self.coord_bits) - 1) as f64;
        let f = |i: usize| {
            let [lo, hi] = self.decode[i];
            lo + self.bits(at + i * self.coord_bits as usize, self.coord_bits) as f64 * (hi - lo) / max
        };
        self.to_device.apply(Point { x: f(0), y: f(1) })
    }

    #[inline]
    fn color(&self, at: usize, out: &mut [f32]) {
        let max = ((1u64 << self.comp_bits) - 1) as f64;
        for (i, (o, [lo, hi])) in out.iter_mut().zip(&self.decode[2..]).enumerate() {
            *o = (lo + self.bits(at + i * self.comp_bits as usize, self.comp_bits) as f64 * (hi - lo) / max) as f32;
        }
    }

    #[inline]
    fn vertex(&self, i: usize) -> Pos {
        snap(self.point(i * self.stride * 8 + self.flag_bits as usize))
    }

    #[inline]
    fn vertex_color<const C: usize>(&self, i: usize) -> [f32; C] {
        let mut c = [0.0; C];
        self.color(i * self.stride * 8 + (self.flag_bits + 2 * self.coord_bits) as usize, &mut c);
        c
    }

    /// Leer un parche: sus puntos y los colores de sus esquinas.
    fn patch_cost(&self) -> u64 {
        80 + 8 * self.comps as u64
    }

    fn hold(&mut self, bytes: usize, budget: &Budget) -> Result<()> {
        budget.take(bytes as u64)?;
        self.held += bytes as u64;
        Ok(())
    }

    fn push(&mut self, chunk: Chunk) -> Result<()> {
        self.chunks.try_reserve(1).map_err(|_| Error::Limit("memoria"))?;
        self.chunks.push(chunk);
        Ok(())
    }

    /// Recorre hasta `count` triángulos del tipo 4 desde el vértice `at`, con `t` como triángulo anterior.
    /// Devuelve por dónde va y el último triángulo.
    fn free(
        &self,
        mut at: usize,
        count: usize,
        mut t: [usize; 3],
        mut f: impl FnMut([usize; 3], [Pos; 3]) -> Result<()>,
    ) -> Result<(usize, [usize; 3])> {
        let total = self.len / self.stride;
        let mut p = t.map(|i| if i < total { self.vertex(i) } else { Pos::default() });
        for _ in 0..count {
            if at >= total {
                break;
            }
            // El primer triángulo (at = 0) no tiene a quién pegarse.
            let flag = if at == 0 { 0 } else { self.bits(at * self.stride * 8, self.flag_bits) & 3 };
            if flag == 0 {
                if at + 3 > total {
                    at = total;
                    break;
                }
                t = [at, at + 1, at + 2];
                p = t.map(|i| self.vertex(i));
                at += 3;
            } else {
                let keep = if flag == 1 { 1 } else { 0 };
                (t, p) = ([t[keep], t[2], at], [p[keep], p[2], self.vertex(at)]);
                at += 1;
            }
            f(t, p)?;
        }
        Ok((at, t))
    }

    fn index_free(&mut self, budget: &Budget) -> Result<()> {
        let (mut at, mut before) = (0, [0; 3]);
        while at < self.len / self.stride {
            let (mut span, mut count) = (Span::EMPTY, 0);
            let (next, last) = self.free(at, CELLS, before, |_, p| {
                p.iter().for_each(|&p| span.add(p));
                count += 1;
                Ok(())
            })?;
            budget.work((next - at) as u64 * (VERTEX + 2))?;
            self.hold(size_of::<Chunk>(), budget)?;
            self.push(Chunk { pixels: span.pixels(), at, count, before })?;
            (at, before) = (next, last);
        }
        Ok(())
    }

    /// Tramos de celdas de una misma fila que hay en `from..to`: `(fila, primera columna, celdas)`.
    fn lattice_runs(columns: usize, from: usize, to: usize) -> impl Iterator<Item = (usize, usize, usize)> {
        let wide = columns - 1;
        let mut k = from;
        std::iter::from_fn(move || {
            (k < to).then(|| {
                let (row, col) = (k / wide, k % wide);
                let n = (wide - col).min(to - k);
                k += n;
                (row, col, n)
            })
        })
    }

    fn index_lattice(&mut self, columns: usize, budget: &Budget) -> Result<()> {
        let rows = self.len / self.stride / columns;
        let cells = rows.saturating_sub(1) * (columns - 1);
        // Dos vértices por celda, y entre cuatro hilos.
        budget.work(cells as u64 * VERTEX / 2)?;
        self.hold(cells.div_ceil(CELLS) * size_of::<Chunk>(), budget)?;
        let this = &*self;
        // De 64 en 64 trozos, para no crear una tarea por cada uno.
        const GROUP: usize = 64 * CELLS;
        let groups = pool::map(cells.div_ceil(GROUP), |g| {
            let end = ((g + 1) * GROUP).min(cells);
            let mut out = Vec::with_capacity(64);
            for at in (g * GROUP..end).step_by(CELLS) {
                let to = (at + CELLS).min(end);
                let mut span = Span::EMPTY;
                for (row, col, n) in Self::lattice_runs(columns, at, to) {
                    for first in [row * columns + col, (row + 1) * columns + col] {
                        (first..=first + n).for_each(|i| span.add(this.vertex(i)));
                    }
                }
                out.push(Chunk { pixels: span.pixels(), at, count: to - at, before: [0; 3] });
            }
            out
        });
        self.chunks = groups.into_iter().flatten().collect();
        Ok(())
    }

    /// Lee el parche que empieza en el byte `at`. `None` al acabarse los datos.
    fn patch(&self, at: usize, before: Option<&Patch>) -> Option<(Patch, usize)> {
        let points = if matches!(self.kind, MeshKind::Tensor { .. }) { 16 } else { 12 };
        let flag = if before.is_some() { self.bits(at * 8, self.flag_bits) & 3 } else { 0 };
        let mut q = Patch { p: [[Point::default(); 4]; 4], c: [[0.0; MAX_COMPS]; 4] };
        let (mut from, mut corner) = (0, 0);
        if let (Some(b), 1..) = (before, flag) {
            // El primer borde es el segundo, tercero o cuarto del anterior.
            let (edge, ends): ([(usize, usize); 4], _) = match flag {
                1 => ([(0, 3), (1, 3), (2, 3), (3, 3)], [1, 2]),
                2 => ([(3, 3), (3, 2), (3, 1), (3, 0)], [2, 3]),
                _ => ([(3, 0), (2, 0), (1, 0), (0, 0)], [3, 0]),
            };
            q.p[0] = edge.map(|(i, j)| b.p[i][j]);
            (q.c[0], q.c[1]) = (b.c[ends[0]], b.c[ends[1]]);
            (from, corner) = (4, 2);
        }
        let mut bit = at * 8 + self.flag_bits as usize;
        let size = (points - from) * 2 * self.coord_bits as usize + (4 - corner) * self.comps * self.comp_bits as usize;
        let next = (bit + size).div_ceil(8);
        if next > self.len {
            return None;
        }
        for &(i, j) in &ORDER[from..points] {
            q.p[i][j] = self.point(bit);
            bit += 2 * self.coord_bits as usize;
        }
        for c in &mut q.c[corner..] {
            self.color(bit, &mut c[..self.comps]);
            bit += self.comps * self.comp_bits as usize;
        }
        if points == 12 {
            // Un parche de Coons es uno tensorial con estos puntos de dentro (§8.7.4.5.8).
            let p = q.p;
            let mix = |f: fn(Point) -> f64, w: [(usize, usize); 8]| {
                let v = w.map(|(i, j)| f(p[i][j]));
                (-4.0 * v[0] + 6.0 * (v[1] + v[2]) - 2.0 * (v[3] + v[4]) + 3.0 * (v[5] + v[6]) - v[7]) / 9.0
            };
            for (i, j) in [(1, 1), (1, 2), (2, 1), (2, 2)] {
                // `a` y `b`: la esquina más cercana; `c` y `d`: la opuesta.
                let (a, b) = (if i == 1 { 0 } else { 3 }, if j == 1 { 0 } else { 3 });
                let (c, d) = (3 - a, 3 - b);
                let w = [(a, b), (a, j), (i, b), (a, d), (c, b), (c, j), (i, d), (c, d)];
                q.p[i][j] = Point { x: mix(|p| p.x, w), y: mix(|p| p.y, w) };
            }
        }
        Some((q, next))
    }

    fn index_patches(&mut self, budget: &Budget) -> Result<()> {
        let (mut at, mut before) = (0, None);
        loop {
            let (start, first) = (at, before.clone());
            let (mut span, mut count) = (Span::EMPTY, 0);
            while count < PATCHES {
                let Some((q, next)) = self.patch(at, before.as_ref()) else { break };
                q.p.as_flattened().iter().for_each(|&p| span.add(snap(p)));
                (at, before) = (next, Some(q));
                count += 1;
            }
            if count == 0 {
                return Ok(());
            }
            budget.work(count as u64 * self.patch_cost())?;
            self.hold(size_of::<Chunk>() + size_of::<Option<Patch>>(), budget)?;
            self.carry.try_reserve(1).map_err(|_| Error::Limit("memoria"))?;
            self.carry.push(first);
            self.push(Chunk { pixels: span.pixels(), at: start, count, before: [0; 3] })?;
        }
    }

    /// Solo aquí puede haber píxeles distintos del fondo.
    pub fn bounds(&self) -> IRect {
        self.chunks
            .iter()
            .map(|c| c.pixels)
            .filter(|r| !r.is_empty())
            .reduce(|a, b| IRect::new(a.x0.min(b.x0), a.y0.min(b.y0), a.x1.max(b.x1), a.y1.max(b.y1)))
            .unwrap_or(IRect::new(0, 0, 0, 0))
    }

    /// Dibuja la parte de la malla que cae en `area`, en paralelo. Los píxeles no dependen de cómo se reparta
    /// la página en áreas; `budget` paga por triángulo, por fila que se mira y por píxel pintado.
    pub fn raster(&self, area: IRect, budget: &Budget) -> Result<MeshPaint> {
        let wide = area.width();
        let size = wide.checked_mul(area.height()).ok_or(Error::Limit("memoria"))?;
        let mut px = try_vec(size, [0u16; 4])?;
        if size > 0 {
            let strips: Vec<_> = px.chunks_mut(wide * ROWS).map(Mutex::new).collect();
            budget.spread(strips.len(), |i, budget| {
                let y0 = area.y0 + (i * ROWS) as i32;
                let part = IRect { y0, y1: area.y1.min(y0.saturating_add(ROWS as i32)), ..area };
                let mut out = strips[i].lock().unwrap_or_else(|e| e.into_inner());
                match self.comps {
                    0..=1 => self.strip::<1>(part, &mut out, budget),
                    2..=3 => self.strip::<3>(part, &mut out, budget),
                    4 => self.strip::<4>(part, &mut out, budget),
                    _ => self.strip::<MAX_COMPS>(part, &mut out, budget),
                }
            })?;
        }
        // Con caja, el fondo solo llega hasta ella.
        let boxed = self.to.filter(|_| self.frame.boxed()).map(|to| (self.frame, to));
        let outside = if self.frame.boxed() { [0.0; 4] } else { self.frame.outside() };
        Ok(MeshPaint { area, px, outside, boxed: boxed.filter(|(f, _)| f.outside()[3] > 0.0) })
    }

    fn strip<const C: usize>(&self, area: IRect, out: &mut [[u16; 4]], budget: &Budget) -> Result<()> {
        let mut s = Strip::<C> { area, px: try_vec(area.width() * area.height(), [f32::NAN; C])?, painted: 0, work: 0 };
        let (mut top, mut low) = (Vec::new(), Vec::new());
        for (k, chunk) in self.chunks.iter().enumerate() {
            if chunk.pixels.intersect(area).is_empty() {
                continue;
            }
            let work = match self.kind {
                // Una celda son dos vértices nuevos y dos triángulos.
                MeshKind::Free { .. } => 2 * VERTEX,
                MeshKind::Lattice { .. } => 3 * VERTEX,
                _ => self.patch_cost(),
            };
            match self.kind {
                MeshKind::Free { .. } => {
                    self.free(chunk.at, chunk.count, chunk.before, |t, p| {
                        s.fill(p, || t.map(|i| self.vertex_color(i)));
                        Ok(())
                    })?;
                }
                MeshKind::Lattice { columns } => {
                    for (row, col, n) in Self::lattice_runs(columns, chunk.at, chunk.at + chunk.count) {
                        let (a, b) = (row * columns + col, (row + 1) * columns + col);
                        for (line, first) in [(&mut top, a), (&mut low, b)] {
                            line.clear();
                            line.extend((first..=first + n).map(|i| self.vertex(i)));
                        }
                        for i in 0..n {
                            let (a, b) = (a + i, b + i);
                            s.fill([top[i], top[i + 1], low[i]], || [a, a + 1, b].map(|i| self.vertex_color(i)));
                            s.fill([top[i + 1], low[i], low[i + 1]], || {
                                [a + 1, b, b + 1].map(|i| self.vertex_color(i))
                            });
                        }
                    }
                }
                _ => {
                    let (mut at, mut before) = (chunk.at, self.carry[k].clone());
                    for _ in 0..chunk.count {
                        let Some((q, next)) = self.patch(at, before.as_ref()) else { break };
                        let mut span = Span::EMPTY;
                        q.p.as_flattened().iter().for_each(|&p| span.add(snap(p)));
                        if !span.pixels().intersect(area).is_empty() {
                            let grid = Grid::<C>::new(&q, self.color_twist(&q), span.pixels());
                            grid.fill(&mut s, budget)?;
                        }
                        (at, before) = (next, Some(q));
                    }
                }
            }
            // Cada píxel que se pinta interpola todos sus componentes.
            let painted = std::mem::take(&mut s.painted) * (C as u64).max(4);
            budget.work(work * chunk.count as u64 + std::mem::take(&mut s.work) + painted)?;
        }
        self.resolve(&s, out);
        Ok(())
    }

    /// Cuánto se aparta el color de un parche de ser lineal, relativo a su intervalo.
    fn color_twist(&self, q: &Patch) -> f64 {
        (0..self.comps)
            .map(|i| {
                let [lo, hi] = self.decode[2 + i];
                let c = |k: usize| q.c[k][i] as f64;
                let twist = ((c(0) + c(2)) - (c(1) + c(3))).abs() / (hi - lo).abs();
                if twist.is_finite() { twist } else { 0.0 }
            })
            .fold(0.0, f64::max)
    }

    /// Convierte los valores interpolados de la banda y aplica caja y fondo.
    fn resolve<const C: usize>(&self, s: &Strip<C>, out: &mut [[u16; 4]]) {
        const BATCH: usize = 256;
        let wide = s.area.width();
        let outside = self.frame.outside().map(quantize);
        let mut cols = vec![0.0; self.comps * BATCH];
        let (mut at, mut colors, mut scratch) = ([0u16; BATCH], [[0.0; 3]; BATCH], Vec::new());
        for (k, (out, src)) in out.chunks_mut(BATCH).zip(s.px.chunks(BATCH)).enumerate() {
            let mut n = 0;
            for (i, v) in src.iter().enumerate() {
                out[i] = outside;
                if self.frame.boxed() {
                    let i = k * BATCH + i;
                    let (x, y) = (s.area.x0 + (i % wide) as i32, s.area.y0 + (i / wide) as i32);
                    if !self.to.is_some_and(|to| self.frame.covers(to.center(x, y))) {
                        out[i % BATCH] = [0; 4];
                        continue;
                    }
                }
                if v[0].is_nan() {
                    continue;
                }
                for (c, &v) in v[..self.comps].iter().enumerate() {
                    cols[c * BATCH + n] = v as f64;
                }
                at[n] = i as u16;
                n += 1;
            }
            let cols: Vec<&[f64]> = cols.as_chunks::<BATCH>().0.iter().map(|c| &c[..n]).collect();
            match &self.ramp {
                Some(ramp) => ramp.colors(&cols, &mut colors[..n], &mut scratch),
                None => self.space.convert(&cols, &mut colors[..n]),
            }
            for (&i, &c) in at[..n].iter().zip(&colors) {
                out[i as usize] = opaque(c).map(quantize);
            }
        }
    }
}

pub(crate) fn quantize(v: f32) -> u16 {
    (v * 65535.0 + 0.5) as u16
}

/// Banda con los valores interpolados del último triángulo que cubre cada píxel; NaN donde no hay ninguno.
struct Strip<const C: usize> {
    area: IRect,
    px: Vec<[f32; C]>,
    painted: u64,
    /// Lo que cuesta lo que se ha mirado, sin contar los píxeles pintados.
    work: u64,
}

macro_rules! fill_with {
    ($name:ident, $int:ty) => {
        /// Rellena `p`, con los vértices girando de modo que `area2 > 0`, en los píxeles `r`.
        fn $name(&mut self, p: [Pos; 3], c: [[f32; C]; 3], r: IRect) {
            let p = p.map(|p| (p.x as $int, p.y as $int));
            let one = ONE as $int;
            let start = (r.x0 as $int * one + one / 2, r.y0 as $int * one + one / 2);
            // Lados bc, ca y ab: `e` vale 0 sobre el lado y crece hacia dentro; `dx` y `dy` son sus pasos por
            // píxel. Un centro justo sobre el lado entra solo si el interior queda a la derecha (o debajo).
            let side = |(ax, ay): ($int, $int), (bx, by): ($int, $int)| {
                let (dx, dy) = (ay - by, bx - ax);
                let e = dy * (start.1 - ay) + dx * (start.0 - ax);
                let owns = dx > 0 || (dx == 0 && dy > 0);
                (e, dx * one, dy * one, if owns { 0 } else { 1 })
            };
            let s = [side(p[1], p[2]), side(p[2], p[0]), side(p[0], p[1])];
            let area2 = (p[1].0 - p[0].0) * (p[2].1 - p[0].1) - (p[1].1 - p[0].1) * (p[2].0 - p[0].0);
            let scale = 1.0 / area2 as f64;
            let (mut db, mut dc) = ([0.0; C], [0.0; C]);
            for i in 0..C {
                (db[i], dc[i]) = ((c[1][i] - c[0][i]) as f64, (c[2][i] - c[0][i]) as f64);
            }
            let wide = self.area.width();
            for j in 0..r.height() {
                let e = s.map(|(e, _, dy, _)| e + dy * j as $int);
                let (mut from, mut to) = (0, r.width());
                if to > 12 {
                    // Tramo exacto por división; en los triángulos menudos sale más caro que probar.
                    for (e, &(_, dx, _, own)) in e.into_iter().zip(&s) {
                        let need = own - e; // dx·i ≥ need
                        if dx > 0 {
                            from = from.max(need.div_euclid(dx) + (need.rem_euclid(dx) > 0) as $int);
                        } else if dx < 0 {
                            to = to.min((-need).div_euclid(-dx).saturating_add(1).clamp(0, to as $int) as usize);
                        } else if need > 0 {
                            to = 0;
                        }
                    }
                }
                let from = (from.max(0)).min(to as $int) as usize;
                let at = (r.y0 - self.area.y0) as usize * wide + (r.x0 - self.area.x0) as usize + j * wide;
                let mut e = [0, 1, 2].map(|k| e[k] + s[k].1 * from as $int);
                for px in &mut self.px[at + from..at + to] {
                    if e[0] >= s[0].3 && e[1] >= s[1].3 && e[2] >= s[2].3 {
                        let (wb, wc) = (e[1] as f64 * scale, e[2] as f64 * scale);
                        for i in 0..C {
                            px[i] = (c[0][i] as f64 + wb * db[i] + wc * dc[i]) as f32;
                        }
                        self.painted += 1;
                    }
                    (0..3).for_each(|k| e[k] += s[k].1);
                }
            }
        }
    };
}

impl<const C: usize> Strip<C> {
    #[inline]
    fn fill(&mut self, p: [Pos; 3], colors: impl FnOnce() -> [[f32; C]; 3]) {
        let mut b = Span::EMPTY;
        p.iter().for_each(|&p| b.add(p));
        // Muchos triángulos menudos no llegan a ningún centro.
        let r = b.pixels().intersect(self.area);
        if r.is_empty() {
            return;
        }
        let small = b.x0 > -SMALL && b.y0 > -SMALL && b.x1 < SMALL && b.y1 < SMALL;
        let turn = |a: Pos, b: Pos, c: Pos| {
            if small {
                ((b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)).signum()
            } else {
                let w = |v: i64| v as i128;
                (w(b.x - a.x) * w(c.y - a.y) - w(b.y - a.y) * w(c.x - a.x)).signum() as i64
            }
        };
        let turn = turn(p[0], p[1], p[2]);
        if turn == 0 {
            return;
        }
        // Los colores de tres vértices, y las filas de la caja: una astilla de esquina a esquina no pinta nada y las tiene todas.
        self.work += 6 * C as u64 + r.height() as u64 * if small { ROW } else { HUGE_ROW };
        let c = colors();
        let (p, c) = if turn > 0 { (p, c) } else { ([p[0], p[2], p[1]], [c[0], c[2], c[1]]) };
        if small { self.fill_small(p, c, r) } else { self.fill_large(p, c, r) }
    }

    fill_with!(fill_small, i64);
    fill_with!(fill_large, i128);
}

/// Un parche troceado en `2^level` por lado.
struct Grid<'a, const C: usize> {
    q: &'a Patch,
    level: u32,
    /// Bordes u = 0, u = 1, v = 0 y v = 1: puntos de control y su propio nivel.
    edges: [([Point; 4], u32); 4],
}

/// Peso de los cuatro puntos de una cúbica de Bézier.
fn bernstein(t: f64) -> [f64; 4] {
    let s = 1.0 - t;
    [s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t]
}

fn curve(p: &[Point; 4], t: f64) -> Point {
    let w = bernstein(t);
    let f = |v: [f64; 4]| v[0] * w[0] + v[1] * w[1] + v[2] * w[2] + v[3] * w[3];
    Point { x: f(p.map(|p| p.x)), y: f(p.map(|p| p.y)) }
}

/// Menor `k` con `4^k ≥ v`.
fn level(v: f64) -> u32 {
    (0..MAX_LEVEL).find(|k| (1u64 << (2 * k)) as f64 >= v).unwrap_or(MAX_LEVEL)
}

/// Cuánto hay que partir una cúbica para que las cuerdas no se aparten más de `TOLERANCE`. Da lo mismo en los
/// dos sentidos.
fn curve_level(p: &[Point; 4]) -> u32 {
    let bend = |a: Point, b: Point, c: Point| ((a.x + c.x) - 2.0 * b.x).hypot((a.y + c.y) - 2.0 * b.y);
    level(0.75 * bend(p[0], p[1], p[2]).max(bend(p[1], p[2], p[3])) / TOLERANCE)
}

/// Punto `i` de `2^k` de un borde, con los mismos bits se recorra como se recorra.
fn edge_point(p: &[Point; 4], i: usize, k: u32) -> Pos {
    let n = 1usize << k;
    let key = |p: &[Point; 4]| p.map(|p| [p.x, p.y]);
    let back = [p[3], p[2], p[1], p[0]];
    let (p, i) = if key(p) > key(&back) { (&back, n - i) } else { (p, i) };
    snap(match i {
        0 => p[0],
        i if i == n => p[3],
        i => curve(p, i as f64 / n as f64),
    })
}

impl<'a, const C: usize> Grid<'a, C> {
    fn new(q: &'a Patch, color_twist: f64, pixels: IRect) -> Self {
        let p = &q.p;
        let across = |j: usize| [p[0][j], p[1][j], p[2][j], p[3][j]];
        let edges = [p[0], p[3], across(0), across(3)].map(|e| (e, curve_level(&e)));
        // Celda no afín partida en dos triángulos: se aparta un cuarto de su torsión.
        let twist = ((p[0][0].x + p[3][3].x) - (p[0][3].x + p[3][0].x))
            .hypot((p[0][0].y + p[3][3].y) - (p[0][3].y + p[3][0].y));
        let color = level(256.0 * color_twist).min(level((pixels.width().max(pixels.height()) as f64).powi(2)));
        let inside = [p[1], p[2], across(1), across(2)].iter().map(curve_level).max().unwrap_or(0);
        let own = level(twist / (4.0 * TOLERANCE)).max(color).max(inside);
        Grid { q, level: edges.iter().fold(own, |l, e| l.max(e.1)), edges }
    }

    /// Punto `(i, j)` de la rejilla: posición y color. Los del borde se juntan con el más cercano de los que
    /// usa ese borde, de modo que el contorno es exactamente su poligonal.
    fn node(&self, i: usize, j: usize, row: &[Point; 4]) -> (Pos, [f32; C]) {
        let n = 1usize << self.level;
        let on = |e: usize, i: usize| {
            let (p, k) = &self.edges[e];
            let skip = self.level - k;
            let i = (i + ((1 << skip) >> 1)) >> skip;
            (edge_point(p, i, *k), (i << skip) as f64 / n as f64)
        };
        let t = |i: usize| i as f64 / n as f64;
        let (pos, u, v) = if i == 0 || i == n {
            let (p, v) = on((i == n) as usize, j);
            (p, t(i), v)
        } else if j == 0 || j == n {
            let (p, u) = on(2 + (j == n) as usize, i);
            (p, u, t(j))
        } else {
            (snap(curve(row, t(i))), t(i), t(j))
        };
        let mut c = [0.0; C];
        for (k, c) in c.iter_mut().enumerate() {
            let corner = |i: usize| self.q.c[i][k] as f64;
            let a = corner(0) + (corner(3) - corner(0)) * u;
            let b = corner(1) + (corner(2) - corner(1)) * u;
            *c = (a + (b - a) * v) as f32;
        }
        (pos, c)
    }

    /// Descarta subparches por su envolvente de Bézier. Como máximo cinco
    /// particiones por eje (512 → 16). Una máscara por fila de bloques
    /// permite mantener el orden original incluso en parches plegados.
    fn blocks(&self, p: [[Point; 4]; 4], [x, y, size]: [usize; 3], area: IRect, rows: &mut [u32; 32]) -> u64 {
        let n = 1 << self.level;
        let mut span = Span::EMPTY;
        for &v in p.as_flattened() {
            span.add(snap(v));
        }
        // Si un borde tiene menos segmentos que bloques, su punto ajustado
        // puede salir de la envolvente. Basta incluir los dos extremos.
        for (edge, (touch, start)) in
            [(x == 0, y), (x + size == n, y), (y == 0, x), (y + size == n, x)].into_iter().enumerate()
        {
            let (points, k) = &self.edges[edge];
            let skip = self.level - k;
            if touch && 1 << skip > size {
                for i in [start, start + size] {
                    span.add(edge_point(points, (i + (1 << (skip - 1))) >> skip, *k));
                }
            }
        }
        // Un paso de redondeo de margen para la evaluación en Bernstein.
        span.x0 -= 1;
        span.y0 -= 1;
        span.x1 += 1;
        span.y1 += 1;
        if span.pixels().intersect(area).is_empty() {
            return 1;
        }
        if size == 16 {
            rows[y / 16] |= 1 << (x / 16);
            return 1;
        }
        fn half([a, b, c, d]: [Point; 4]) -> [[Point; 4]; 2] {
            let mid = |a: Point, b: Point| Point { x: (a.x + b.x) * 0.5, y: (a.y + b.y) * 0.5 };
            let (ab, bc, cd) = (mid(a, b), mid(b, c), mid(c, d));
            let (l, r) = (mid(ab, bc), mid(bc, cd));
            let m = mid(l, r);
            [[a, ab, l, m], [m, r, cd, d]]
        }
        let h = size / 2;
        let mut cost = 1;
        let split = p.map(half);
        for j in 0..2 {
            let across = std::array::from_fn::<_, 4, _>(|k| half(split.map(|col| col[j][k])));
            for i in 0..2 {
                let child = std::array::from_fn(|k| across.map(|row| row[i][k]));
                cost += self.blocks(child, [x + i * h, y + j * h, h], area, rows);
            }
        }
        cost
    }

    /// En orden v, u. Al dividir solo cambia qué nodos se visitan.
    fn fill(&self, s: &mut Strip<C>, budget: &Budget) -> Result<()> {
        let n = 1usize << self.level;
        let mut rows = [0; 32];
        if n > 32 && self.q.p.as_flattened().iter().all(|p| p.x.abs() < 1e10 && p.y.abs() < 1e10) {
            budget.work(CELL * self.blocks(self.q.p, [0, 0, n], s.area, &mut rows))?;
        } else {
            rows[..n.div_ceil(16)].fill(u32::MAX >> (32 - n.div_ceil(16)));
        }
        let mut low = try_vec(n + 1, (Pos::default(), [0.; C]))?;
        let mut high = low.clone();
        for (r, &mask) in rows.iter().take(n.div_ceil(16)).enumerate() {
            if mask == 0 {
                continue;
            }
            let h = n.min(16);
            budget.work((CELL as usize * h * h) as u64 * mask.count_ones() as u64)?;
            for j in r * 16..=r * 16 + h {
                let row = self.q.p.map(|p| curve(&p, j as f64 / n as f64));
                let mut bits = mask;
                while bits != 0 {
                    let start = bits.trailing_zeros() as usize * 16;
                    bits &= bits - 1;
                    for (i, node) in high[start..=start + h].iter_mut().enumerate() {
                        *node = self.node(start + i, j, &row);
                    }
                    if j == r * 16 {
                        continue;
                    }
                    for i in start..start + h {
                        let [a, b, c, d] = [&low[i], &low[i + 1], &high[i], &high[i + 1]];
                        s.fill([a.0, b.0, c.0], || [a.1, b.1, c.1]);
                        s.fill([b.0, d.0, c.0], || [b.1, d.1, c.1]);
                    }
                }
                std::mem::swap(&mut low, &mut high);
            }
        }
        Ok(())
    }
}

/// Malla ya dibujada en un área, a 16 bits por canal.
pub struct MeshPaint {
    area: IRect,
    px: Vec<[u16; 4]>,
    outside: Rgba,
    /// La caja y su fondo, si tiene las dos cosas.
    boxed: Option<(Frame, ToShading)>,
}

impl Paint for MeshPaint {
    fn row(&self, x: i32, y: i32, out: &mut [Rgba]) {
        out.fill(self.outside);
        if let Some((frame, to)) = &self.boxed {
            for (i, o) in out.iter_mut().enumerate() {
                if frame.covers(to.center(x.wrapping_add(i as i32), y)) {
                    *o = frame.outside();
                }
            }
        }
        let a = self.area;
        if y < a.y0 || y >= a.y1 {
            return;
        }
        let end = x as i64 + out.len() as i64;
        let (from, to) = ((x as i64).max(a.x0 as i64), end.min(a.x1 as i64));
        if from < to {
            let at = (y - a.y0) as usize * a.width() + (from - a.x0 as i64) as usize;
            let n = (to - from) as usize;
            for (o, p) in out[(from - x as i64) as usize..][..n].iter_mut().zip(&self.px[at..at + n]) {
                *o = p.map(|v| v as f32 / 65535.0);
            }
        }
    }

    fn opaque(&self) -> bool {
        self.outside[3] == 1.0
    }

    fn cost(&self) -> u64 {
        1 + 4 * u64::from(self.boxed.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rng(s: &mut u64) -> f64 {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        (*s >> 11) as f64 / (1u64 << 53) as f64
    }

    fn cover(area: IRect, count: &mut [u32], tri: [Pos; 3]) {
        let mut s = Strip::<1> { area, px: vec![[f32::NAN]; count.len()], painted: 0, work: 0 };
        s.fill(tri, || [[0.25], [0.5], [1.0]]);
        for (n, p) in count.iter_mut().zip(&s.px) {
            if !p[0].is_nan() {
                assert!((0.25..=1.0).contains(&p[0]));
                *n += 1;
            }
        }
    }

    /// Una rejilla deformada que tesela el cuadrado: cada píxel, de un triángulo y solo uno. A escala enorme
    /// también, que es otra ruta de enteros; y con los vértices justo en los centros.
    #[test]
    fn every_pixel_belongs_to_one_triangle() {
        let area = IRect::new(0, 0, 40, 40);
        let mut s = 99;
        for case in 0..60 {
            let far = if case % 3 == 1 { 1e6 } else { 0.0 };
            const N: usize = 9;
            let mut v = [[Pos::default(); N + 1]; N + 1];
            for (j, row) in v.iter_mut().enumerate() {
                for (i, p) in row.iter_mut().enumerate() {
                    let side = |k: usize, r: f64| match k {
                        0 => -1.0 - far,
                        N => 41.0 + far,
                        _ => k as f64 * 40.0 / N as f64 + r,
                    };
                    // Lo justo para que ningún cuadro deje de ser convexo.
                    let mut jitter = || (rng(&mut s) - 0.5) * if case % 3 == 2 { 1.0 } else { 2.0 };
                    let q = Point { x: side(i, jitter()), y: side(j, jitter()) };
                    let half = |v: f64| if case % 3 == 2 { v.floor() + 0.5 } else { v };
                    *p = snap(Point { x: half(q.x), y: half(q.y) });
                }
            }
            let mut count = vec![0; 1600];
            for j in 0..N {
                for i in 0..N {
                    let [a, b, c, d] = [v[j][i], v[j][i + 1], v[j + 1][i], v[j + 1][i + 1]];
                    cover(area, &mut count, [a, b, c]);
                    cover(area, &mut count, [b, c, d]);
                }
            }
            assert!(count.iter().all(|&n| n == 1), "{case}: {:?}", count.iter().position(|&n| n != 1));
        }
    }

    /// Dos parches con un borde común, recorrido en sentidos contrarios y con interiores muy distintos.
    #[test]
    fn shared_edges_are_the_same_polyline() {
        let mut s = 5;
        for _ in 0..2000 {
            let mut p = [Point::default(); 4].map(|_| Point { x: rng(&mut s) * 900.0, y: rng(&mut s) * 900.0 });
            let k = curve_level(&p);
            let one: Vec<Pos> = (0..=1 << k).map(|i| edge_point(&p, i, k)).collect();
            p.reverse();
            assert_eq!(curve_level(&p), k);
            let mut two: Vec<Pos> = (0..=1 << k).map(|i| edge_point(&p, i, k)).collect();
            two.reverse();
            assert_eq!(one, two);
        }
    }
}

#[test]
fn huge_patch_skips_distant_cells() {
    let p = std::array::from_fn(|i| {
        std::array::from_fn(|j| Point { x: (i as f64 - 1.5) * 100000., y: (j as f64 - 1.5) * 100000. })
    });
    let patch = Patch { p, c: [[0.; MAX_COMPS]; 4] };
    let area = IRect::new(-16, -16, 16, 16);
    let mut grid = Grid::<1>::new(&patch, 0., area);
    grid.level = MAX_LEVEL;
    let mut strip = Strip { area, px: vec![[f32::NAN]; 1024], painted: 0, work: 0 };
    // De las 262.144 casillas, menos de 10.000.
    grid.fill(&mut strip, &Budget::new(0, 10_000 * CELL)).unwrap();
    assert_eq!(strip.painted, 1024);
}
