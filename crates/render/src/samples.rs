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
//!
//! No se repasan los bordes de figuras de un solo color, aunque el resultado sea menos exacto: los demás lectores multiplican
//! coberturas, y la raya tenue que eso deja a lo largo de un borde compartido se ve en todos (`DECISIONS.md`, «0.1.8»). Sí
//! donde ninguno la deja o donde el error es grande: véase [`Pass::asked`].
use super::{Blend, EDGE, Group, How, MAX_CLIPS_CACHED, Mark, Order, Prepared, Tape, lock};
use gr_base::{Budget, Coverage, Error, FULL, FillRule, IRect, Paint, Path, Result, Rgba, Span, pool, try_vec};
use gr_comp::{Conflicts, Layer, Mask};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};

/// Muestras por píxel.
const N: usize = (gr_raster::GRID * gr_raster::GRID) as usize;
/// Píxeles que se repasan juntos: 4 MB de muestras por capa.
const CHUNK: usize = 4096;
/// Píxeles seguidos de una tanda que se componen aparte de los demás: 512 KB de muestras por capa.
const STRIPE: usize = 512;
/// Píxeles cubiertos y operadores que se apuntan antes de sacar las máscaras y componer.
const PLAN: usize = 1 << 17;
/// Con menos no se pide ayuda: avisar a otro hilo cuesta más.
const SHARE: usize = 1 << 11;
/// Trabajo del repaso por píxel de la banda (la unidad es componer una muestra). Pasado de ahí la banda se
/// queda como salió a escala 1: es lo que costaría componerla entera cuatro veces a 8 × 8.
const CAP: u64 = 8 * N as u64;
/// Trabajo del repaso de toda la página si sus bandas son bajas: lo que cuesta [`CAP`] en cuatro millones de píxeles.
const PAGE: u64 = 1 << 31;
/// Operadores de una figura sencilla.
const SHORT: usize = 512;
/// Lo que puede separarse del área exacta la cuenta de muestras de una figura con dos bordes rectos en el píxel
/// (una tira, una esquina): 1/16 por borde.
const TRUST: f32 = 1.0 / 8.0 + 1e-4;
/// Lo que pueden diferir las áreas de una raya pintada dos veces.
const SAME: f32 = 1.0 / 256.0;
/// Trabajo de aplanar una figura que compensa por cada píxel que la necesita: el de componerlo 64 veces.
const WORTH: u64 = 64 * N as u64;

/// Lo que da una pintura en un píxel: su color y su forma (`Paint::shape`).
type Color = (Rgba, f32);

/// La pintura de una orden en la capa de muestras: la fila `j` es el píxel `j`, con un solo color.
struct Flat<'a> {
    colors: &'a [Color],
    first: usize,
    paint: &'a dyn Paint,
}

impl Flat<'_> {
    fn at(&self, y: i32) -> Color {
        self.colors.get((y as usize).wrapping_sub(self.first)).copied().unwrap_or_default()
    }
}

impl Paint for Flat<'_> {
    fn row(&self, _x: i32, y: i32, out: &mut [Rgba]) {
        out.fill(self.at(y).0);
    }

    fn shape(&self, _x: i32, y: i32, out: &mut [Rgba]) -> bool {
        out.fill([self.at(y).1; 4]);
        true
    }

    fn solid(&self) -> Option<Rgba> {
        self.paint.solid()
    }

    fn opaque(&self) -> bool {
        self.paint.opaque()
    }
}

/// Lo que hay que componer en una tanda, ya decidido.
enum Step<'a> {
    /// Un grupo y los píxeles que toca.
    Begin(&'a Group, Range<usize>),
    /// Y la clave de su máscara suave.
    End(&'a Group, Range<usize>, Option<usize>),
    Paint(Draw<'a>),
}

/// Con qué se sabe dónde cubre una figura los píxeles que cubre a medias.
enum Outline<'a> {
    Path(Cow<'a, Path>, FillRule),
    /// Ya muestreado: el de un contorno que no cabe guardar.
    Samples(Vec<u64>),
}

struct Draw<'a> {
    order: &'a Order,
    /// Dónde están en [`Pass::hits`] los píxeles que cubre y en [`Pass::want`] los que cubre a medias.
    hits: Range<usize>,
    want: Range<usize>,
    /// Desde dónde está en [`Pass::cuts`] lo que deja pasar su recorte en cada uno de `hits`.
    clip: Option<usize>,
    /// Desde dónde está en [`Pass::colors`] su pintura en cada uno de `hits`, si no es de un color.
    colors: usize,
    mask: Option<usize>,
    /// El contorno que se muestrea, si se muestrea, y lo que en un trazo con guiones se tinta con `tint`.
    outline: Option<Outline<'a>>,
    faint: Path,
    tint: f32,
}

/// Unos cuantos píxeles seguidos de la tanda, con sus capas de muestras: la de la banda y una por grupo abierto.
#[derive(Default)]
struct Stripe {
    at: Range<usize>,
    layers: Vec<Layer>,
    /// Grupos abiertos, y si tocan algún píxel de estos: los que no, no tienen capa.
    open: Vec<bool>,
    depth: usize,
    cover: Option<Coverage>,
    colors: Vec<Color>,
}

/// Un píxel de la tanda que cubre una orden, con su área exacta y el sitio en `want` si lo cubre a medias.
type Hit = (u32, f32, u32);

struct Pass<'a> {
    tape: &'a Tape,
    pre: &'a Prepared,
    masks: &'a HashMap<usize, Mask>,
    budget: &'a Budget,
    work: u64,
    cap: u64,
    stripes: Vec<Mutex<Stripe>>,
    raster: gr_raster::Masks,
    solid: Vec<u64>,
    steps: Vec<Step<'a>>,
    /// Los de cada orden, seguidos.
    hits: Vec<Hit>,
    /// Los que cubre a medias: los que necesitan máscara.
    want: Vec<(i32, i32)>,
    /// Muestras que deja pasar el recorte de cada figura que tiene.
    cuts: Vec<u64>,
    /// Lo que dan las pinturas en los píxeles que se ven. Las evalúa el hilo de la banda: una [`crate::texture::Strips`]
    /// dibuja, y cobra, la franja en cada hilo que se la pide.
    colors: Vec<Color>,
    /// Operadores de los contornos de `steps`.
    size: usize,
    /// Recorte más fino que la rejilla: conservar la cobertura inicial de estos píxeles.
    keep: Vec<bool>,
    /// Con menos de 2 tampoco se tocan. Suma 1 cada imagen, sombreado o casilla que cubre el píxel a medias, 2 si es el
    /// recorte lo que lo parte (las teselas de una imagen no dejan ver la costura) y 2 un trazo de guiones más finos que él.
    asked: Vec<u8>,
    /// Lo último que se pintó en cada píxel de la tanda, si lo cubre a medias: sus muestras, su área y su orden.
    last: Vec<(u64, f32, Option<&'a Order>)>,
}

/// Una imagen, un sombreado, una textura o parte de una casilla pegada a otra.
fn textured(tape: &Tape, i: usize) -> bool {
    let joint = tape.joints.get(tape.joints.partition_point(|r| r.end <= i));
    joint.is_some_and(|r| r.start <= i) || tape.orders.get(i).is_some_and(|o| o.paint.solid().is_none())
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
    let (w, h) = (area.width(), area.height());
    let mut cap = CAP * (w * h) as u64;
    // En una banda baja, los bordes que se pisan pueden estar todos juntos: lo de 64 filas, si pueden gastarlo todas. Con una
    // figura de miles de líneas no: ahí las muestras dan ruido, y el área no.
    let short = |i: usize| tape.orders[i].path.len() <= SHORT;
    let all = || (0..tape.orders.len()).all(short);
    if pre.within(area).map_or_else(all, |l| l.iter().all(|&i| short(i as usize))) {
        cap = cap.max((CAP * (w * 64) as u64).min(PAGE / pre.page.height().div_ceil(h) as u64));
    }
    // Cada borde sobre el de otra figura es, como poco, una figura más que componer en ese píxel.
    if marks.is_empty() || events.saturating_mul(N as u64) > cap {
        return Ok(());
    }
    let asks = |i: usize| textured(tape, i) || matches!(pre.shapes.get(i), Some(Ok((.., How::Dashed(_)))));
    if !found.figures.iter().any(|f| asks(f.label as usize)) {
        return Ok(());
    }
    // El repaso vuelve a componer en RGB. No debe sustituir los bordes fundidos en tintas.
    if tape.marks.iter().any(|(_, m)| matches!(m,crate::Mark::Begin(g) if g.cmyk)) {
        return Ok(());
    }
    let mut pass = Pass {
        tape,
        pre,
        masks,
        budget,
        work: 0,
        cap,
        stripes: Vec::new(),
        raster: gr_raster::Masks::default(),
        solid: Vec::new(),
        steps: Vec::new(),
        hits: Vec::new(),
        want: Vec::new(),
        cuts: Vec::new(),
        colors: Vec::new(),
        size: 0,
        keep: Vec::new(),
        asked: Vec::new(),
        last: Vec::new(),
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

impl Stripe {
    /// Empieza de nuevo sobre lo que había en cada píxel de la tanda.
    fn start(&mut self, under: &[Rgba]) -> Result<()> {
        self.open.clear();
        self.depth = 0;
        if self.layers.is_empty() {
            self.layers.push(Layer::default());
        }
        let Range { start, end } = self.at;
        self.layers[0].reset(IRect::new(0, start as i32, N as i32, end as i32))?;
        for j in self.at.clone().filter(|&j| under[j] != [0.0; 4]) {
            self.layers[0].fill_samples(j - start, under[j]);
        }
        Ok(())
    }

    /// Compone lo que `steps` pinta en estos píxeles. `samples`: por cada píxel cubierto a medias, sus muestras de
    /// dentro, las que solo se tintan y si es la misma raya otra vez.
    fn compose(
        &mut self,
        steps: &[Step],
        (hits, cuts, colors): (&[Hit], &[u64], &[Color]),
        samples: &[(u64, u64, bool)],
        masks: &HashMap<usize, Mask>,
    ) -> Result<()> {
        for step in steps {
            let hidden = self.open.last() == Some(&false);
            let d = match step {
                Step::Begin(group, r) => {
                    let (a, b) = (r.start.max(self.at.start), r.end.min(self.at.end));
                    self.open.push(!hidden && a < b);
                    if hidden || a >= b {
                        continue;
                    }
                    if self.layers.len() < self.depth + 2 {
                        self.layers.push(Layer::default());
                    }
                    let (parents, children) = self.layers.split_at_mut(self.depth + 1);
                    let (isolated, knockout, blind) = (group.isolated, group.knockout, group.blind);
                    let spec = gr_comp::Group { isolated, knockout, blind };
                    let area = IRect::new(0, a as i32, N as i32, b as i32);
                    children[0].begin_group(&parents[self.depth], area, spec)?;
                    self.depth += 1;
                    continue;
                }
                Step::End(group, _, mask) => {
                    if self.open.pop() == Some(true) {
                        let (parents, children) = self.layers.split_at_mut(self.depth);
                        parents[self.depth - 1].end_group(&children[0], &blend(&group.blend, *mask, masks))?;
                        self.depth -= 1;
                    }
                    continue;
                }
                Step::Paint(_) if hidden => continue,
                Step::Paint(d) => d,
            };
            let hits = &hits[d.hits.clone()];
            let first = hits.partition_point(|h| (h.0 as usize) < self.at.start);
            let hits = &hits[first..];
            let hits = &hits[..hits.partition_point(|h| (h.0 as usize) < self.at.end)];
            let (Some(a), Some(b)) = (hits.first(), hits.last()) else { continue };
            let (a, b) = (a.0 as usize, b.0 as usize + 1);
            let order = d.order;
            let c = self.cover.get_or_insert_with(|| Coverage::empty(IRect::new(0, 0, 0, 0)));
            c.area = IRect::new(0, a as i32, N as i32, b as i32);
            c.rows.clear();
            c.spans.clear();
            c.values.clear();
            let own = &order.blend;
            let solid = order.paint.solid();
            let direct = solid.filter(|_| self.depth == 0 && own.mode == gr_comp::Mode::Normal && own.smask.is_none());
            if solid.is_none() {
                self.colors.clear();
                self.colors.resize(b - a, Color::default());
            }
            let cuts = d.clip.map(|k| &cuts[k + first..]);
            let colors = if solid.is_none() { &colors[d.colors + first..] } else { &[] };
            for (n, &(j, area, k)) in hits.iter().enumerate() {
                let j = j as usize;
                if direct.is_none() {
                    c.rows.resize(j - a + 1, c.spans.len() as u32);
                }
                let cut = cuts.map_or(u64::MAX, |c| c[n]);
                let (mut full, mut some, mut v) = (cut, 0, 0.0);
                if area < 1.0 {
                    (full, some, v) = (0, cut, area);
                    if d.outline.is_some() {
                        let (solid, faint, again) = samples[k as usize];
                        let faint = faint & !solid;
                        let count = solid.count_ones() as f32 + d.tint * faint.count_ones() as f32;
                        // Aceptar también el cero: compensar solo las rayas que caen entre muestras
                        // sesgaría la media hacia las que sí tocan una fila entera.
                        if again {
                            // Entera dentro del recorte: su área ya es lo que se ve.
                            some = if solid == 0 { cut } else { u64::MAX };
                        } else if (count / N as f32 - area).abs() <= TRUST {
                            (full, some, v) = (solid & cut, faint & cut, d.tint);
                        }
                    }
                }
                if full | some != 0 {
                    if let Some(color) = direct {
                        self.layers[0].paint_samples(j - self.at.start, color, own.alpha, full, some, v);
                        continue;
                    }
                    spans(c, full, some, v);
                    if solid.is_none() {
                        self.colors[j - a] = colors[n];
                    }
                }
            }
            if c.spans.is_empty() {
                continue;
            }
            c.rows.resize(b - a + 1, c.spans.len() as u32);
            let source = Flat { colors: &self.colors, first: a, paint: &*order.paint };
            gr_comp::paint(&mut self.layers[self.depth], c, None, &source, &blend(own, d.mask, masks))?;
        }
        Ok(())
    }
}

/// `f(0..n)` en orden, con ayuda si `share`.
fn each<T: Send>(share: bool, n: usize, f: impl Fn(usize) -> Result<T> + Sync) -> Result<Vec<T>> {
    if share { pool::map_open(n, f).into_iter().collect() } else { (0..n).map(f).collect() }
}

fn blend<'a>(b: &Blend, mask: Option<usize>, masks: &'a HashMap<usize, Mask>) -> gr_comp::Blend<'a> {
    let soft_mask = mask.and_then(|k| masks.get(&k));
    gr_comp::Blend { mode: b.mode, alpha: b.alpha, shape_alpha: b.shape_alpha, soft_mask }
}

impl<'a> Pass<'a> {
    /// Compone los píxeles de `at` (ordenados por filas) sobre lo que había en cada uno, `under`, y añade a
    /// `done` el color de cada uno. `false` si se pasó el tope.
    ///
    /// Primero se decide en orden qué toca cada figura y se cuenta el trabajo; las máscaras de cada una y lo que se
    /// compone en cada [`Stripe`] ya no dependen de nada de al lado. Una banda puede tener casi todo el repaso de la
    /// página, y así le ayudan los hilos que ya han acabado las suyas.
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
        self.asked.clear();
        self.asked.resize(at.len(), 0);
        self.last.clear();
        self.last.resize(at.len(), Default::default());
        let slots = &Slots::new(at);
        let bbox = slots.bbox;
        let count = at.len().div_ceil(STRIPE);
        self.stripes.resize_with(count.max(self.stripes.len()), Default::default);
        for (n, stripe) in self.stripes[..count].iter_mut().enumerate() {
            let stripe = stripe.get_mut().unwrap_or_else(PoisonError::into_inner);
            stripe.at = n * STRIPE..at.len().min((n + 1) * STRIPE);
            stripe.start(under)?;
        }
        let mut clips: HashMap<u32, Rc<Vec<u64>>> = HashMap::new();
        let mut masks: HashMap<usize, Mask> = HashMap::new();
        // Grupos abiertos; `None`, los que no tocan ningún píxel de estos.
        let mut open: Vec<Option<(&Group, Range<usize>)>> = Vec::new();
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
                        self.work += 2 * (N * (b - a)) as u64;
                        self.steps.push(Step::Begin(group, a..b));
                        open.push(Some((group, a..b)));
                    }
                    Mark::End => {
                        if let Some(Some((group, touched))) = open.pop() {
                            let mask = self.mask(&group.blend, slots, &mut masks)?;
                            self.steps.push(Step::End(group, touched, mask));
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
            let (hits, want) = (self.hits.len(), self.want.len());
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
                            self.hits.push((j as u32, area, self.want.len() as u32));
                        }
                        if area > 0.0 && area < 1.0 {
                            self.want.push((x, y));
                            edges =
                                IRect::new(edges.x0.min(x), edges.y0.min(y), edges.x1.max(x + 1), edges.y1.max(y + 1));
                        }
                    }
                }
            }
            if self.hits.len() == hits {
                continue;
            }
            let clip = match order.clip {
                Some(c) => Some(self.clip(c, slots, &mut clips)?),
                None => None,
            };
            // Dónde cubre la figura los píxeles que cubre a medias. Los guiones integrados cubren su contorno
            // con la parte pintada de su periodo.
            let (path, rule, _, how) = pre.shapes[i].as_ref().map_err(Clone::clone)?;
            // De una figura aplanada no se guardó el contorno colocado, ni de las que no cupieron.
            let path = match how {
                How::Flat(..) => Cow::Owned(order.placed(&pre.m, edges)?),
                _ => Cow::Borrowed(path),
            };
            let n = match how {
                How::Dashed(d) => d.2,
                How::Later(n) => *n,
                _ => path.len(),
            };
            let half = &self.want[want..];
            let partial = half.len() as u64;
            let groups = gr_raster::groups(half).count();
            let cost = 8 * (n * groups) as u64;
            // La tinta de un trazo finísimo no es un área: no tiene contorno que muestrear.
            let sampled =
                partial > 0 && cost <= WORTH * partial && !matches!(how, How::Ink(_) | How::Cover(_) | How::Dabs(_));
            let (mut outline, mut faint, mut tint) = (None, Path::new(), 0.0);
            if sampled {
                self.work += cost + 8 * partial;
                if let How::Dashed(d) = how {
                    let (solid, rest, alpha) = gr_raster::stroke_parts(&order.path, &d.0, &d.1, edges)?;
                    self.budget.work(gr_raster::spent())?;
                    self.work += 8 * ((solid.len() + rest.len()) * groups) as u64;
                    if self.work > self.cap {
                        return Ok(false);
                    }
                    outline = Some(Outline::Path(Cow::Owned(solid), FillRule::NonZero));
                    (faint, tint) = (rest, alpha as f32);
                } else if let How::Later(n) = how {
                    // Enorme: se suelta enseguida, y con él el turno.
                    let mut samples = Vec::new();
                    let made = tape.redo(pre, order, *n, edges)?;
                    self.budget.work(gr_raster::spent() + EDGE * made.0.len() as u64)?;
                    self.raster.set(&made.0, *rule, half, &mut samples)?;
                    outline = Some(Outline::Samples(samples));
                } else {
                    outline = Some(Outline::Path(path, *rule));
                }
            }
            self.budget.work(gr_raster::spent())?;
            self.work += (N * (self.hits.len() - hits)) as u64;
            if self.work > self.cap {
                return Ok(false);
            }
            let clip = clip.map(|c| {
                self.cuts.extend(self.hits[hits..].iter().map(|h| c[h.0 as usize]));
                self.cuts.len() - (self.hits.len() - hits)
            });
            // Recortada del todo no pide ni su máscara, que puede no estar.
            if let Some(k) = clip
                && self.cuts[k..].iter().all(|c| *c == 0)
            {
                self.cuts.truncate(k);
                self.hits.truncate(hits);
                self.want.truncate(want);
                continue;
            }
            let colors = self.colors.len();
            let textured = textured(tape, i);
            if textured || matches!(how, How::Dashed(_)) {
                for (n, &(j, area, _)) in self.hits[hits..].iter().enumerate() {
                    let more = match clip.map_or(u64::MAX, |k| self.cuts[k + n]) {
                        0 => 0,
                        u64::MAX if textured => (area < 1.0) as u8,
                        _ => 2,
                    };
                    let asked = &mut self.asked[j as usize];
                    *asked = asked.saturating_add(more);
                }
            }
            if order.paint.solid().is_none() {
                for (n, h) in self.hits[hits..].iter().enumerate() {
                    let (mut color, mut form) = ([[0.0; 4]], [[0.0; 4]]);
                    if clip.is_none_or(|k| self.cuts[k + n] != 0) {
                        let (x, y) = at[h.0 as usize];
                        order.paint.row(x, y, &mut color);
                        if !order.paint.shape(x, y, &mut form) {
                            form = color;
                        }
                    }
                    self.colors.push((color[0], form[0][3]));
                }
            }
            let mask = self.mask(&order.blend, slots, &mut masks)?;
            let kept = match &outline {
                Some(Outline::Path(p, _)) => p.len(),
                Some(Outline::Samples(s)) => s.len(),
                None => 0,
            };
            self.size += kept + faint.len() + 8;
            let (hits, want) = (hits..self.hits.len(), want..self.want.len());
            self.steps.push(Step::Paint(Draw { order, hits, want, clip, colors, mask, outline, faint, tint }));
            if self.size + self.hits.len() > PLAN {
                self.compose(count, &masks)?;
            }
        }
        self.compose(count, &masks)?;
        for stripe in &self.stripes[..count] {
            let stripe = &*lock(stripe);
            let kept = stripe.at.clone().map(|j| (j, self.keep[j] || self.asked[j] < 2));
            done.extend(kept.map(|(j, k)| (!k).then(|| stripe.layers[0].mean_samples(j - stripe.at.start))));
        }
        Ok(true)
    }

    /// Hace lo apuntado en `steps` y lo olvida.
    fn compose(&mut self, stripes: usize, masks: &HashMap<usize, Mask>) -> Result<()> {
        let (steps, hits, want, budget) = (&self.steps, &self.hits, &self.want, self.budget);
        let share = self.size + hits.len() >= SHARE;
        // Las muestras de cada figura en los píxeles que cubre a medias, las de dentro y las que solo se tintan: como `want`.
        let part = steps.len().div_ceil(4 * pool::threads()).max(8);
        let spare = Mutex::new(vec![std::mem::take(&mut self.raster)]);
        let made = each(share, steps.len().div_ceil(part), |i| {
            gr_raster::spent(); // lo de otros no es de esta banda
            let mut raster = lock(&spare).pop().unwrap_or_default();
            let (mut made, mut solid, mut faint) = (Vec::new(), Vec::new(), Vec::new());
            for step in &steps[i * part..steps.len().min((i + 1) * part)] {
                let Step::Paint(d) = step else { continue };
                let want = &want[d.want.clone()];
                solid.clear();
                faint.clear();
                match &d.outline {
                    Some(Outline::Path(path, rule)) => raster.set(path, *rule, want, &mut solid)?,
                    Some(Outline::Samples(s)) => solid.extend_from_slice(s),
                    None => {}
                }
                if !d.faint.is_empty() {
                    raster.set(&d.faint, FillRule::NonZero, want, &mut faint)?;
                }
                budget.work(gr_raster::spent())?;
                let get = |v: &[u64], k: usize| v.get(k).copied().unwrap_or(0);
                made.extend((0..want.len()).map(|k| (get(&solid, k), get(&faint, k), false)));
            }
            lock(&spare).push(raster);
            Ok(made)
        })?;
        let mut samples = made.concat();
        // La misma raya otra vez: mismo color, misma área y las mismas muestras que lo último que se pintó en algún
        // píxel, sin que el recorte le quite nada. Se reparte uniforme en todos los que comparten, como en los demás
        // lectores: las muestras las unirían en una sola y, si es más fina que la rejilla, con menos tinta que al
        // pintarla una vez. Dos rayas vecinas pueden cubrir la misma área, pero no las mismas muestras.
        let mut twins: HashSet<*const Order> = HashSet::new();
        for step in steps {
            let d = match step {
                Step::Begin(_, r) | Step::End(_, r, _) => {
                    self.last[r.clone()].fill(Default::default());
                    continue;
                }
                Step::Paint(d) => d,
            };
            let hits = &hits[d.hits.clone()];
            let cut = |n: usize| d.clip.map_or(u64::MAX, |k| self.cuts[k + n]);
            let solid = d.order.paint.solid();
            twins.clear();
            if d.outline.is_some() && d.faint.is_empty() && solid.is_some() {
                let half = hits.iter().enumerate().filter(|(_, h)| h.1 < 1.0);
                twins.extend(half.filter_map(|(n, &(j, area, k))| {
                    let (seen, before, twin) = self.last[j as usize];
                    let mask = samples[k as usize].0;
                    let same = mask != 0 && mask == seen && mask & !cut(n) == 0 && (area - before).abs() <= SAME;
                    twin.filter(|t| same && t.paint.solid() == solid).map(std::ptr::from_ref)
                }));
            }
            for (n, &(j, area, k)) in hits.iter().enumerate() {
                // Lo que no se ve no cuenta como pintado, y lo que tapa el píxel entero borra lo de antes.
                let cut = cut(n);
                if cut == 0 {
                    continue;
                }
                let (seen, before, twin) = std::mem::take(&mut self.last[j as usize]);
                if area < 1.0 && d.outline.is_some() && samples[k as usize].0 & !cut == 0 {
                    let (mask, _, again) = &mut samples[k as usize];
                    *again = *mask == seen
                        && (area - before).abs() <= SAME
                        && twin.is_some_and(|t| twins.contains(&std::ptr::from_ref(t)));
                    self.last[j as usize] = (*mask, area, Some(d.order));
                }
            }
        }
        each(share, stripes, |i| {
            lock(&self.stripes[i]).compose(steps, (hits, &self.cuts, &self.colors), &samples, masks)
        })?;
        self.raster = lock(&spare).pop().unwrap_or_default();
        self.steps.clear();
        self.hits.clear();
        self.want.clear();
        self.cuts.clear();
        self.colors.clear();
        self.size = 0;
        Ok(())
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
