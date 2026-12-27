//! Repaso por muestras de los píxeles en conflicto.
//!
//! Con un solo borde por píxel, la cobertura por área es exacta. Con bordes de varias figuras (o de una figura
//! y su recorte), multiplicar coberturas supone que son independientes y no lo son: dos mitades que comparten
//! un borde dejan ver el fondo, un recorte igual al relleno lo aclara. `gr_comp::paint` apunta esos píxeles
//! mientras la banda se dibuja a escala 1 (`Layer::track`); aquí se vuelven a componer, solo ellos, con 8 × 8
//! muestras: cada figura es una máscara de 64 bits por píxel (`gr_raster::masks`), el recorte es un AND, la
//! pintura se evalúa una vez en el centro del píxel y se compone muestra a muestra. Al final, la media.
//!
//! El compositor es el mismo: las muestras de cada píxel marcado son una fila de 64 «píxeles» de una capa
//! aparte, así que modos, grupos, knockout y máscaras suaves valen tal cual, por muestra.
//!
//! La máscara solo dice dónde; cuánto lo dice el área exacta, que el compositor guardó al pintar. Donde una
//! figura cubre un píxel entero no hace falta máscara. Donde lo cubre a medias y las dos no concuerdan dentro
//! de lo que pueden desviarse dos bordes rectos en esta rejilla (1/16 cada uno), la figura tiene ahí detalle más
//! fino que las muestras (una línea fina, un ovillo de aristas) y en ese píxel se reparte uniforme, como a escala 1.
//! Lo mismo si aplanarla otra vez cuesta mucho más que lo que se va a componer con ella.
use super::{Blend, CMYK, EDGE, Group, How, MAX_CLIPS_CACHED, Mark, Prepared, Tape};
use gr_base::{Budget, Coverage, Error, FULL, FillRule, IRect, Paint, Result, Rgba, Span, try_vec};
use gr_comp::{Conflicts, Layer, Mask};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

/// Muestras por píxel.
const N: usize = (gr_raster::GRID * gr_raster::GRID) as usize;
/// Píxeles que se repasan juntos: 4 MB de muestras por capa.
const CHUNK: usize = 4096;
/// Trabajo del repaso por píxel de la banda (la unidad es componer una muestra). Pasado de ahí la banda se
/// queda como salió a escala 1: es lo que costaría componerla entera cuatro veces a 8 × 8.
const CAP: u64 = 8 * N as u64;
/// Lo que puede separarse del área exacta la cuenta de muestras de una figura con dos bordes rectos en el píxel
/// (una tira, una esquina): 1/16 por borde.
const TRUST: f32 = 1.0 / 8.0 + 1e-4;
/// Lo que pueden diferir las áreas de una raya pintada dos veces.
const SAME: f32 = 1.0 / 256.0;
/// Trabajo de aplanar una figura que compensa por cada píxel que la necesita: el de componerlo 64 veces.
const WORTH: u64 = 64 * N as u64;

/// La pintura de una orden en la capa de muestras: la fila `j` es el píxel `j`, con un solo color.
struct Flat<'a> {
    colors: &'a [Rgba],
    first: usize,
    paint: &'a dyn Paint,
}

impl Paint for Flat<'_> {
    fn row(&self, _x: i32, y: i32, out: &mut [Rgba]) {
        out.fill(self.colors.get((y as usize).wrapping_sub(self.first)).copied().unwrap_or_default());
    }

    fn solid(&self) -> Option<Rgba> {
        self.paint.solid()
    }

    fn opaque(&self) -> bool {
        self.paint.opaque()
    }
}

struct Pass<'a> {
    tape: &'a Tape,
    pre: &'a Prepared,
    masks: &'a HashMap<usize, Mask>,
    budget: &'a Budget,
    work: u64,
    cap: u64,
    /// Capas de muestras: la de la banda y una por grupo abierto.
    layers: Vec<Layer>,
    raster: gr_raster::Masks,
    solid: Vec<u64>,
    faint: Vec<u64>,
    cover: Coverage,
    colors: Vec<Rgba>,
    /// Píxeles de la tanda que cubre la orden en curso, con su área exacta.
    hits: Vec<(usize, f32)>,
    /// De ellos, los que cubre a medias: los que necesitan máscara.
    want: Vec<(i32, i32)>,
    /// Recorte más fino que la rejilla: conservar la cobertura inicial de estos píxeles.
    keep: Vec<bool>,
    /// Lo último que se pintó en cada píxel de la tanda, si lo cubre a medias: sus muestras, su área y su puesto en la cinta.
    last: Vec<(u64, f32, usize)>,
    /// Figuras que la orden en curso repite.
    twins: Vec<usize>,
}

/// Sustituye en `layers[0]`, recién dibujada por `Tape::draw` con `Layer::track`, los píxeles en conflicto: lo
/// que la cinta ha pintado en ellos se vuelve a componer, por muestras, sobre lo que había antes.
/// Si son tantos que el repaso no cabe en su tope de trabajo contado, la banda se queda como está.
pub(super) fn refine(
    tape: &Tape,
    pre: &Prepared,
    layers: &mut [Layer],
    masks: &HashMap<usize, Mask>,
    budget: &Budget,
) -> Result<()> {
    let area = layers[0].area();
    let Some(found) = layers[0].conflicts() else { return Ok(()) };
    let Conflicts { marks, under, events, .. } = &found;
    let cap = CAP * (area.width() * area.height()) as u64;
    // Cada borde sobre el de otra figura es, como poco, una figura más que componer en ese píxel.
    if marks.is_empty() || events.saturating_mul(N as u64) > cap {
        return Ok(());
    }
    let mut pass = Pass {
        tape,
        pre,
        masks,
        budget,
        work: 0,
        cap,
        layers: Vec::new(),
        raster: gr_raster::Masks::default(),
        solid: Vec::new(),
        faint: Vec::new(),
        cover: Coverage::empty(IRect::new(0, 0, 0, 0)),
        colors: Vec::new(),
        hits: Vec::new(),
        want: Vec::new(),
        keep: Vec::new(),
        last: Vec::new(),
        twins: Vec::new(),
    };
    let mut done = Vec::new();
    done.try_reserve(marks.len()).map_err(|_| Error::Limit("memoria de muestras"))?;
    for (slots, under) in marks.chunks(CHUNK).zip(under.chunks(CHUNK)) {
        if !pass.chunk(slots, under, &found, &mut done)? || pass.work > cap {
            return Ok(());
        }
    }
    for (&(x, y), &rgba) in marks.iter().zip(&done) {
        if let Some(rgba) = rgba {
            layers[0].set(x, y, rgba);
        }
    }
    Ok(())
}

/// Los píxeles de una tanda, ordenados por filas, y dónde empieza cada fila de su caja.
struct Slots<'a> {
    at: &'a [(i32, i32)],
    bbox: IRect,
    rows: Vec<usize>,
}

impl<'a> Slots<'a> {
    fn new(at: &'a [(i32, i32)]) -> Self {
        let (x0, x1) = at.iter().fold((i32::MAX, i32::MIN), |(a, b), s| (a.min(s.0), b.max(s.0 + 1)));
        let bbox = IRect::new(x0, at[0].1, x1, at[at.len() - 1].1 + 1);
        let rows = (bbox.y0..=bbox.y1).map(|y| at.partition_point(|s| s.1 < y)).collect();
        Slots { at, bbox, rows }
    }

    /// Índices de los píxeles de la fila `y` (dentro de la caja) con `x0 <= x < x1`.
    fn span(&self, y: i32, x0: i32, x1: i32) -> std::ops::Range<usize> {
        let (lo, hi) = (self.rows[(y - self.bbox.y0) as usize], self.rows[(y - self.bbox.y0) as usize + 1]);
        if lo == hi {
            return lo..lo;
        }
        let line = &self.at[lo..hi];
        lo + line.partition_point(|s| s.0 < x0)..lo + line.partition_point(|s| s.0 < x1)
    }

    /// Primero y último (sin incluir) entre los que están todos los que caen en `r`; `None` si no cae ninguno.
    fn touch(&self, r: IRect) -> Option<(usize, usize)> {
        let r = r.intersect(self.bbox);
        let (mut a, mut b) = (usize::MAX, 0);
        for y in r.y0..r.y1 {
            let found = self.span(y, r.x0, r.x1);
            if !found.is_empty() {
                (a, b) = (a.min(found.start), found.end);
            }
        }
        (a < b).then_some((a, b))
    }
}

/// Añade a la fila en curso de `c` los tramos de las muestras de `full` (enteras) y de `tint` (con valor `v`).
fn spans(c: &mut Coverage, full: u64, tint: u64, v: f32) {
    let mut left = full | tint;
    while left != 0 {
        let s = left.trailing_zeros();
        let whole = full >> s & 1 == 1;
        let len = (!((if whole { full } else { tint }) >> s)).trailing_zeros();
        let at = if whole {
            FULL
        } else {
            c.values.extend(std::iter::repeat_n(v, len as usize));
            (c.values.len() - len as usize) as u32
        };
        c.spans.push(Span { x: s as i32, len, at });
        left = if s + len >= 64 { 0 } else { left >> (s + len) << (s + len) };
    }
}

impl Pass<'_> {
    /// Compone los píxeles de `at` (ordenados por filas) sobre lo que había en cada uno, `under`, y añade a
    /// `done` el color de cada uno. `false` si se pasó el tope.
    fn chunk(
        &mut self,
        at: &[(i32, i32)],
        under: &[Rgba],
        found: &Conflicts,
        done: &mut Vec<Option<Rgba>>,
    ) -> Result<bool> {
        let (tape, pre) = (self.tape, self.pre);
        self.keep.clear();
        self.keep.resize(at.len(), false);
        self.last.clear();
        self.last.resize(at.len(), Default::default());
        let slots = &Slots::new(at);
        let bbox = slots.bbox;
        if self.layers.is_empty() {
            self.layers.push(Layer::default());
        }
        self.layers[0].reset(IRect::new(0, 0, N as i32, at.len() as i32))?;
        for (j, &rgba) in under.iter().enumerate().filter(|u| *u.1 != [0.0; 4]) {
            (0..N as i32).for_each(|i| self.layers[0].set(i, j as i32, rgba));
        }
        let mut clips: HashMap<u32, Rc<Vec<u64>>> = HashMap::new();
        let mut masks: HashMap<usize, Mask> = HashMap::new();
        // Grupos abiertos; `None`, los que no tocan ningún píxel de estos y no tienen capa.
        let mut open: Vec<Option<(&Group, std::ops::Range<usize>)>> = Vec::new();
        let mut depth = 0;
        let mut marks = tape.marks.iter().enumerate().peekable();
        // Solo las órdenes que pintaron algo en la banda, y al final las marcas que queden.
        for figure in found.figures.iter().map(Some).chain([None]) {
            let i = figure.map_or(tape.orders.len(), |f| f.label as usize);
            while let Some((at, (_, mark))) = marks.next_if(|(_, (at, _))| *at as usize <= i) {
                match mark {
                    Mark::Begin(group) => {
                        let Some((a, b)) = slots.touch(pre.groups[at]) else {
                            open.push(None);
                            continue;
                        };
                        if self.layers.len() < depth + 2 {
                            self.layers.push(Layer::default());
                        }
                        let (parents, children) = self.layers.split_at_mut(depth + 1);
                        let space = if group.cmyk { gr_comp::Space::Cmyk(CMYK) } else { gr_comp::Space::Rgb };
                        let (isolated, knockout, blind) = (group.isolated, group.knockout, group.blind);
                        let spec = gr_comp::Group { isolated, knockout, space, blind };
                        children[0].begin_group(&parents[depth], IRect::new(0, a as i32, N as i32, b as i32), spec)?;
                        self.work += 2 * (N * (b - a)) as u64;
                        self.last[a..b].fill(Default::default());
                        open.push(Some((group, a..b)));
                        depth += 1;
                    }
                    Mark::End => {
                        if let Some(Some((group, touched))) = open.pop() {
                            self.last[touched].fill(Default::default());
                            let b = &group.blend;
                            let key = self.mask(b, slots, &mut masks)?;
                            let soft_mask = key.map(|k| &masks[&k]);
                            let blend =
                                gr_comp::Blend { mode: b.mode, alpha: b.alpha, shape_alpha: b.shape_alpha, soft_mask };
                            let (parents, children) = self.layers.split_at_mut(depth);
                            parents[depth - 1].end_group(&children[0], &blend)?;
                            depth -= 1;
                        }
                    }
                    Mark::Skip => {}
                }
            }
            let (Some(exact), Some(order)) = (figure.map(|f| found.exact(f)), tape.orders.get(i)) else { continue };
            self.work += 1;
            if self.work > self.cap {
                return Ok(false);
            }
            // Qué píxeles de la tanda cubrió la orden al dibujarse, y cuáles a medias.
            let seen = exact.area.intersect(bbox);
            self.hits.clear();
            let mut edges = IRect::new(i32::MAX, i32::MAX, i32::MIN, i32::MIN);
            for y in seen.y0..seen.y1 {
                if slots.rows[(y - bbox.y0) as usize] == slots.rows[(y - bbox.y0) as usize + 1] {
                    continue;
                }
                for s in exact.row(y) {
                    let values = exact.values(s);
                    self.work += 1;
                    for j in slots.span(y, s.x, s.x.saturating_add(s.len as i32)) {
                        let x = at[j].0;
                        let area = values.map_or(1.0, |v| v[(x - s.x) as usize]);
                        if area > 0.0 {
                            self.hits.push((j, area));
                        }
                        if area > 0.0 && area < 1.0 {
                            edges =
                                IRect::new(edges.x0.min(x), edges.y0.min(y), edges.x1.max(x + 1), edges.y1.max(y + 1));
                        }
                    }
                }
            }
            let (Some(&(a, _)), Some(&(b, _))) = (self.hits.first(), self.hits.last()) else { continue };
            let b = b + 1;
            let clip = match order.clip {
                Some(c) => Some(self.clip(c, slots, &mut clips)?),
                None => None,
            };
            // Dónde cubre la figura los píxeles que cubre a medias. Los guiones integrados cubren su contorno
            // con la parte pintada de su periodo.
            let (path, rule, _, how) = pre.shapes[i].as_ref().map_err(Clone::clone)?;
            // De una figura aplanada no se guardó el contorno colocado, ni de las que no cupieron.
            let placed;
            let (path, n) = match how {
                How::Flat(..) => {
                    placed = order.placed(&pre.m, edges)?;
                    (&placed, placed.len())
                }
                How::Dashed(d) => (path, d.2),
                How::Later(n) => (path, *n),
                _ => (path, path.len()),
            };
            self.want.clear();
            self.want.extend(self.hits.iter().filter(|h| h.1 < 1.0).map(|h| at[h.0]));
            let partial = self.want.len() as u64;
            let cost = 8 * (n * gr_raster::groups(&self.want).count()) as u64;
            // La tinta de un trazo finísimo no es un área: no tiene contorno que muestrear.
            let sampled =
                partial > 0 && cost <= WORTH * partial && !matches!(how, How::Ink(_) | How::Cover(_) | How::Dabs(_));
            let (mut tint, mut whole) = (0.0, true);
            self.faint.clear();
            if sampled {
                self.work += cost + 8 * partial;
                if let How::Dashed(d) = how {
                    let (solid, faint, alpha) = gr_raster::stroke_parts(&order.path, &d.0, &d.1, edges)?;
                    self.budget.work(gr_raster::spent())?;
                    self.work += 8 * ((solid.len() + faint.len()) * gr_raster::groups(&self.want).count()) as u64;
                    if self.work > self.cap {
                        return Ok(false);
                    }
                    self.raster.set(&solid, FillRule::NonZero, &self.want, &mut self.solid)?;
                    self.raster.set(&faint, FillRule::NonZero, &self.want, &mut self.faint)?;
                    (tint, whole) = (alpha as f32, faint.is_empty());
                } else if let How::Later(n) = how {
                    let made = tape.redo(pre, order, *n, edges)?;
                    self.budget.work(gr_raster::spent() + EDGE * made.0.len() as u64)?;
                    self.raster.set(&made.0, *rule, &self.want, &mut self.solid)?;
                } else {
                    self.raster.set(path, *rule, &self.want, &mut self.solid)?;
                }
            }
            self.budget.work(gr_raster::spent())?;
            self.work += (N * self.hits.len()) as u64;
            if self.work > self.cap {
                return Ok(false);
            }
            let c = &mut self.cover;
            c.area = IRect::new(0, a as i32, N as i32, b as i32);
            c.rows.clear();
            c.spans.clear();
            c.values.clear();
            let blend = &order.blend;
            let solid = order.paint.solid();
            let direct = solid.filter(|_| depth == 0 && blend.mode == gr_comp::Mode::Normal && blend.smask.is_none());
            if solid.is_none() {
                self.colors.clear();
                self.colors.resize(b - a, [0.0; 4]);
            }
            // La misma raya otra vez: mismo color, misma área y las mismas muestras que lo último que se pintó en algún
            // píxel, sin que el recorte le quite nada. Se reparte uniforme en todos los que comparten, como en los demás
            // lectores: las muestras las unirían en una sola y, si es más fina que la rejilla, con menos tinta que al
            // pintarla una vez. Dos rayas vecinas pueden cubrir la misma área, pero no las mismas muestras.
            let cut = |j: usize| clip.as_ref().map_or(u64::MAX, |k| k[j]);
            self.twins.clear();
            if sampled && whole && solid.is_some() {
                for (&(j, area), &mask) in self.hits.iter().filter(|h| h.1 < 1.0).zip(&self.solid) {
                    let (seen, before, twin) = self.last[j];
                    if mask != 0
                        && mask == seen
                        && mask & !cut(j) == 0
                        && (area - before).abs() <= SAME
                        && !self.twins.contains(&twin)
                        && tape.orders[twin].paint.solid() == solid
                    {
                        self.twins.push(twin);
                    }
                }
            }
            let mut k = 0;
            for &(j, area) in &self.hits {
                if direct.is_none() {
                    c.rows.resize(j - a + 1, c.spans.len() as u32);
                }
                let (x, y) = at[j];
                let cut = cut(j);
                let (mut full, mut some, mut v) = (cut, 0, 0.0);
                // Lo que no se ve no cuenta como pintado, y lo que tapa el píxel entero borra lo de antes.
                let (seen, before, twin) = self.last[j];
                if cut != 0 {
                    self.last[j] = Default::default();
                }
                if area < 1.0 {
                    (full, some, v) = (0, cut, area);
                    k += 1;
                    if sampled {
                        let solid = self.solid[k - 1];
                        let faint = self.faint.get(k - 1).map_or(0, |f| f & !solid);
                        let count = solid.count_ones() as f32 + tint * faint.count_ones() as f32;
                        // Aceptar también el cero: compensar solo las rayas que caen entre muestras
                        // sesgaría la media hacia las que sí tocan una fila entera.
                        let inside = solid & !cut == 0;
                        if cut != 0 && inside {
                            self.last[j] = (solid, area, i);
                        }
                        if inside && solid == seen && (area - before).abs() <= SAME && self.twins.contains(&twin) {
                            // Entera dentro del recorte: su área ya es lo que se ve.
                            some = if solid == 0 { cut } else { u64::MAX };
                        } else if (count / N as f32 - area).abs() <= TRUST {
                            (full, some, v) = (solid & cut, faint & cut, tint);
                        }
                    }
                }
                if full | some != 0 {
                    if let Some(color) = direct {
                        self.layers[0].paint_samples(j, color, blend.alpha, full, some, v);
                        continue;
                    }
                    spans(c, full, some, v);
                    if solid.is_none() {
                        order.paint.row(x, y, std::slice::from_mut(&mut self.colors[j - a]));
                    }
                }
            }
            if c.spans.is_empty() {
                continue;
            }
            c.rows.resize(b - a + 1, c.spans.len() as u32);
            let key = self.mask(blend, slots, &mut masks)?;
            let soft_mask = key.map(|k| &masks[&k]);
            let blend =
                gr_comp::Blend { mode: blend.mode, alpha: blend.alpha, shape_alpha: blend.shape_alpha, soft_mask };
            let source = Flat { colors: &self.colors, first: a, paint: &*order.paint };
            gr_comp::paint(&mut self.layers[depth], &self.cover, None, &source, &blend)?;
        }
        let samples = self.layers[0].pixels().ok_or(Error::Syntax("capa de muestras"))?;
        for (j, row) in samples.as_chunks::<N>().0.iter().enumerate() {
            let mut sum = [0.0f64; 4];
            for p in row {
                for (s, v) in sum.iter_mut().zip(p) {
                    *s += *v as f64;
                }
            }
            done.push((!self.keep[j]).then(|| sum.map(|s| (s / N as f64) as f32)));
        }
        Ok(true)
    }

    /// La máscara suave de un estado de fusión, ya dibujada en la banda y
    /// repartida por las muestras de cada píxel.
    fn mask(&mut self, b: &Blend, slots: &Slots, masks: &mut HashMap<usize, Mask>) -> Result<Option<usize>> {
        let Some(sm) = &b.smask else { return Ok(None) };
        let key = Arc::as_ptr(sm) as usize;
        if let std::collections::hash_map::Entry::Vacant(e) = masks.entry(key) {
            // El repaso no puede gastar el presupuesto del dibujo. Si la banda expulsó la máscara,
            // conservamos los píxeles de escala 1 en vez de volver a ejecutar su cinta.
            let Some(whole) = self.masks.get(&key) else {
                self.work = self.cap + 1;
                return Ok(None);
            };
            self.work += (slots.at.len() * N) as u64;
            e.insert(whole.spread(slots.at, N)?);
        }
        Ok(Some(key))
    }

    /// Muestras de cada píxel de `slots` que deja pasar el recorte `id`: las de su figura y las de todos sus
    /// antepasados, intersecadas como regiones. Como `Tape::clip`: sin recursión y recordando solo el pedido.
    fn clip(&mut self, id: u32, slots: &Slots, cache: &mut HashMap<u32, Rc<Vec<u64>>>) -> Result<Rc<Vec<u64>>> {
        let bbox = slots.bbox;
        let slots = slots.at;
        let mut chain = Vec::new();
        let mut at = Some(id);
        let mut mask = None;
        while let Some(i) = at {
            if let Some(m) = cache.get(&i) {
                mask = Some(m.to_vec());
                break;
            }
            chain.push(i);
            at = self.tape.clips.get(i as usize).ok_or(Error::Limit("recorte"))?.parent;
        }
        let mut mask = match mask {
            Some(m) => m,
            None => try_vec(slots.len(), u64::MAX)?,
        };
        for &i in chain.iter().rev() {
            let (path, rule, bounds, _) = self.pre.clips[i as usize].as_ref().map_err(Clone::clone)?;
            let part = bounds.intersect(bbox);
            self.work += (path.len() + part.width() * part.height()) as u64;
            self.work += 8 * (path.len() * gr_raster::groups(slots).count()) as u64 + 9 * slots.len() as u64;
            if self.work > self.cap {
                break; // quien llama lo ve y deja la banda
            }
            self.raster.set(path, *rule, slots, &mut self.solid)?;
            let exact = gr_raster::fill(path, *rule, part)?;
            for (j, &(x, y)) in slots.iter().enumerate() {
                let row = exact.row(y);
                let k = row.partition_point(|s| s.x + s.len as i32 <= x);
                if let Some(s) = row.get(k).filter(|s| s.x <= x)
                    && let Some(v) = exact.values(s)
                {
                    let area = v[(x - s.x) as usize];
                    let count = self.solid[j].count_ones();
                    self.keep[j] |= area > 0. && (count == 0 || (count as f32 / N as f32 - area).abs() > TRUST);
                }
            }
            mask.iter_mut().zip(&self.solid).for_each(|(m, s)| *m &= s);
        }
        let mask = Rc::new(mask);
        if cache.len() >= MAX_CLIPS_CACHED {
            cache.clear();
        }
        cache.insert(id, mask.clone());
        Ok(mask)
    }
}
