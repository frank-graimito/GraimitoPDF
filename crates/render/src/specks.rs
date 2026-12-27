//! Lotes de figuras que no llegan al píxel. Una página de millones de puntos no necesita un trazado, una orden
//! y una cobertura para cada uno: van seguidos en un vector, cada uno se reduce a la tinta de los pocos
//! píxeles que toca (`gr_raster::dab`) y las bandas los componen píxel a píxel.
//!
//! Las figuras seguidas del mismo color y recorte se funden como una sola región: su cobertura es la de la
//! unión. Esa tinta espera en la banda (`Pending`) hasta que se pinta otra cosa, así que el resultado no
//! depende de cómo se repartan en lotes, en trozos de contenido o en épocas.
use crate::interp::Tiny;
use gr_base::{Coverage, FillRule, IRect, Matrix, Path, Point, Rgba, Seg, pool};
use gr_comp::Layer;
use gr_raster::{Cap, Cell};
use std::collections::HashMap;
use std::sync::Arc;

/// Lado máximo, en píxeles, de una figura diminuta.
pub(crate) const TINY: f64 = 1.0;
/// Puntos de un contorno: con más ya no compensa.
const MAX_POINTS: usize = 64;
/// Memoria que se cobra por cada punto y por cada figura o cadena.
pub(crate) const SPECK: (u64, u64) = (size_of::<Point>() as u64, 24);
/// Figuras por lote: la unidad de trabajo que se reparte entre los hilos.
pub(crate) const BATCH: usize = 1 << 12;
/// Cadenas por tarea al repartir un lote de texto: las letras que se dibujan por partes cuestan mucho más que un punto.
const STRINGS: usize = 1 << 9;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Fill(FillRule),
    /// Trazo de un solo segmento.
    Line {
        width: f64,
        cap: Cap,
    },
    /// Cadenas de cuerpo ilegible, con el ancho del trazo si además del relleno llevan uno de la misma tinta.
    Text {
        pen: Option<f64>,
    },
}

/// Figuras opacas y Normal con la misma matriz y el mismo recorte. Los puntos, en espacio de usuario.
#[derive(Clone)]
pub struct Specks {
    pub kind: Kind,
    pub ctm: Matrix,
    pub pts: Vec<Point>,
    /// Dónde acaba en `pts` cada figura. En un texto hay un punto por cadena, y es dónde acaba en `bytes`.
    pub ends: Vec<u32>,
    /// Color desde la figura de cada índice; siempre hay uno desde la 0.
    pub inks: Vec<(u32, Rgba)>,
    /// Solo en un texto: la fuente, las cadenas, y la parte lineal de Tm y el cuerpo desde cada una.
    pub font: Option<Arc<Tiny>>,
    pub bytes: Vec<u8>,
    pub forms: Vec<(u32, [f64; 5])>,
    /// Los píxeles, si ya se han calculado: entonces de lo anterior solo valen `inks`, la matriz y la clase.
    pub(crate) done: Option<Arc<Dabs>>,
}

/// Añade a `out` un relleno pequeño de un solo contorno, con las curvas ya en cuerdas. `false`, con `out` como
/// estaba, si no lo es. El aplanado es relativo a cada curva: no depende de la escala.
pub(crate) fn outline(path: &Path, out: &mut Vec<Point>) -> bool {
    let from = out.len();
    let mut closed = false;
    let ok = path.len() <= MAX_POINTS
        && path.segs().enumerate().all(|(i, s)| {
            let ok = (i == 0) == matches!(s, Seg::Move(_)) && !closed;
            match s {
                Seg::Move(p) | Seg::Line(p) => out.push(p),
                Seg::Curve(a, b, p) => {
                    if let Some(&o) = out.last() {
                        curve([o, a, b, p], out)
                    }
                }
                Seg::Close => closed = true,
            }
            ok
        })
        && out.len() - from <= MAX_POINTS;
    if !ok {
        out.truncate(from);
    }
    ok
}

/// Cuerdas de una curva cuyo tamaño no llega al píxel: 1/50 de su propio tamaño basta.
pub(crate) fn curve(c: [Point; 4], out: &mut Vec<Point>) {
    let [p, a, b, q] = c;
    if (a == p || a == q) && (b == p || b == q) {
        return out.push(q); // es un segmento
    }
    let size = [a, b, q].iter().fold(0.0f64, |m, v| m.max((v.x - p.x).abs()).max((v.y - p.y).abs()));
    let n = gr_raster::steps(&c, 0.02 * size).min(16.0) as u32;
    for i in 1..n {
        out.push(gr_raster::point(&c, i as f64 / n as f64));
    }
    out.push(q);
}

/// Los puntos de `m l`, si el trazado es solo eso.
pub(crate) fn segment(path: &Path) -> Option<[Point; 2]> {
    if path.len() != 2 {
        return None;
    }
    let mut s = path.segs();
    match (s.next(), s.next()) {
        (Some(Seg::Move(p)), Some(Seg::Line(q))) => Some([p, q]),
        _ => None,
    }
}

/// ¿Cabe en un píxel lo que mide `w × h` en espacio de usuario, con el grosor incluido?
pub(crate) fn fits(kind: Kind, ctm: &Matrix, w: f64, h: f64) -> bool {
    let grow = match kind {
        Kind::Fill(_) => 0.0,
        // Media diagonal del extremo cuadrado a cada lado; el redondo ocupa menos.
        Kind::Line { width, .. } if width > 0.0 => width * std::f64::consts::SQRT_2,
        Kind::Line { .. } | Kind::Text { .. } => return false,
    };
    let (w, h) = (w + grow, h + grow);
    ctm.a.abs() * w + ctm.c.abs() * h <= TINY && ctm.b.abs() * w + ctm.d.abs() * h <= TINY
}

/// Tinta de un píxel por fundir con la de otros lotes.
type Loose = (i32, i32, Cell);

/// Un lote reducido a píxeles, cada lista ordenada por filas. La primera y la última racha de un color pueden
/// seguir en los lotes vecinos; las de en medio ya son cobertura.
pub(crate) struct Dabs {
    head: Vec<Loose>,
    /// La primera racha de los trozos que siguen, si el lote se hizo a trozos (ver [`Specks::spread`]).
    more: Vec<Vec<Loose>>,
    /// (x, y, color en `inks`, cobertura).
    body: Vec<(i32, i32, u32, f32)>,
    tail: Vec<Loose>,
    pub bounds: IRect,
    /// El trabajo que ha dado, si es un texto: ver [`Specks::work`].
    pub work: u64,
}

/// Junta por píxel la tinta de una racha.
#[derive(Default)]
struct Merger {
    at: HashMap<(i32, i32), u32, std::hash::BuildHasherDefault<Mix>>,
    cells: Vec<Loose>,
    /// El último píxel: el siguiente suele ser el mismo.
    last: usize,
}

/// Mezcla de coordenadas de píxel: no hay nada hostil que ganar chocando, y se llama millones de veces.
#[derive(Default)]
struct Mix(u64);

impl std::hash::Hasher for Mix {
    fn finish(&self) -> u64 {
        self.0 ^ (self.0 >> 29)
    }
    fn write(&mut self, bytes: &[u8]) {
        bytes.iter().for_each(|&b| self.write_i32(b as i32));
    }
    fn write_i32(&mut self, v: i32) {
        self.0 = (self.0.rotate_left(17) ^ v as u32 as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

impl Merger {
    fn add(&mut self, x: i32, y: i32, c: &Cell) {
        if let Some(l) = self.cells.get_mut(self.last)
            && (l.0, l.1) == (x, y)
        {
            return l.2.add(c);
        }
        let n = self.cells.len() as u32;
        let i = *self.at.entry((x, y)).or_insert(n);
        self.last = i as usize;
        if i == n {
            self.cells.push((x, y, *c));
        } else {
            self.cells[i as usize].2.add(c);
        }
    }

    fn take(&mut self) -> Vec<Loose> {
        self.at.clear();
        std::mem::take(&mut self.cells)
    }
}

impl Specks {
    pub(crate) fn new(kind: Kind, ctm: Matrix) -> Specks {
        Specks {
            kind,
            ctm,
            pts: Vec::new(),
            ends: Vec::new(),
            inks: Vec::new(),
            font: None,
            bytes: Vec::new(),
            forms: Vec::new(),
            done: None,
        }
    }

    /// Cierra la figura cuyos puntos se acaban de añadir.
    pub(crate) fn finish(&mut self, ink: Rgba) {
        if self.inks.last().is_none_or(|l| l.1 != ink) {
            self.inks.push((self.ends.len() as u32, ink));
        }
        self.ends.push(if matches!(self.kind, Kind::Text { .. }) { self.bytes.len() } else { self.pts.len() } as u32);
    }

    /// Cierra una cadena que empieza en `at`.
    pub(crate) fn string(&mut self, at: Point, form: [f64; 5], text: &[u8], ink: Rgba) {
        if self.forms.last().is_none_or(|l| l.1 != form) {
            self.forms.push((self.ends.len() as u32, form));
        }
        self.pts.push(at);
        self.bytes.extend_from_slice(text);
        self.finish(ink);
    }

    /// Trabajo de repartir sus letras: el mismo que cadena a cadena, en unidades de `Budget`.
    pub(crate) fn work(&self) -> u64 {
        let Some(font) = &self.font else { return 0 };
        let (mut start, mut form, mut sum) = (0, 0, 0);
        for (i, &end) in self.ends.iter().enumerate() {
            while self.forms.get(form + 1).is_some_and(|n| n.0 as usize <= i) {
                form += 1;
            }
            sum += font.work(&self.bytes[start..end as usize], &self.forms[form].1, &self.ctm);
            start = end as usize;
        }
        sum
    }

    /// Como [`Specks::dabs`], entre varios hilos si son muchas cadenas de un color. Cada trozo es como un lote seguido del
    /// anterior: [`Pending`] los une igual.
    pub(crate) fn spread(&self, m: &Matrix, page: IRect) -> Dabs {
        let n = self.ends.len();
        if n <= STRINGS || self.inks.len() != 1 || !matches!(self.kind, Kind::Text { .. }) {
            return self.dabs(m, page);
        }
        let parts = pool::map_open(n.div_ceil(STRINGS), |i| self.part(i * STRINGS..n.min((i + 1) * STRINGS), m, page));
        let whole = parts.into_iter().reduce(|mut all, part| {
            all.bounds = crate::tape::union(all.bounds, part.bounds);
            all.more.push(part.head);
            all
        });
        Dabs { work: self.work(), ..whole.unwrap_or_else(|| self.dabs(m, page)) }
    }

    /// Lo que aporta a cada píxel de `page` con la matriz `m`.
    pub(crate) fn dabs(&self, m: &Matrix, page: IRect) -> Dabs {
        Dabs { work: self.work(), ..self.part(0..self.ends.len(), m, page) }
    }

    /// Lo que aportan las figuras `figs`; si no son todas, tienen que ser de un solo color.
    fn part(&self, figs: std::ops::Range<usize>, m: &Matrix, page: IRect) -> Dabs {
        let mut out = Dabs {
            head: Vec::new(),
            more: Vec::new(),
            body: Vec::new(),
            tail: Vec::new(),
            bounds: IRect::new(i32::MAX, i32::MAX, i32::MIN, i32::MIN),
            work: 0,
        };
        let mut merger = Merger::default();
        if let Kind::Text { .. } = self.kind {
            // Una cadena ilegible suele caer en un píxel que no ha tocado ninguna.
            merger.at.reserve(figs.len());
        }
        let mut stamp = gr_raster::Stamp::default();
        let (mut shape, mut delta, mut small) = (Vec::new(), None, false);
        let b = &mut out.bounds;
        let mut form = self.forms.partition_point(|f| f.0 as usize <= figs.start).saturating_sub(1);
        for (r, &(from, _)) in self.inks.iter().enumerate() {
            let to = self.inks.get(r + 1).map_or(self.ends.len(), |n| n.0 as usize);
            let edge = r == 0 || r + 1 == self.inks.len();
            // Una figura sola entre otras de otro color no se une con nada.
            let union = edge || to - from as usize > 1 || matches!(self.kind, Kind::Text { .. });
            let mut put = |x: i32, y: i32, c: &Cell| {
                if c.is_empty() || x < page.x0 || y < page.y0 || x >= page.x1 || y >= page.y1 {
                    return;
                }
                *b = IRect::new(b.x0.min(x), b.y0.min(y), b.x1.max(x + 1), b.y1.max(y + 1));
                if union { merger.add(x, y, c) } else { out.body.push((x, y, r as u32, c.coverage())) }
            };
            for f in figs.start.max(from as usize)..figs.end.min(to) {
                let start = if f == 0 { 0 } else { self.ends[f - 1] as usize };
                let end = self.ends[f] as usize;
                if let (Some(font), Kind::Text { pen }) = (&self.font, self.kind) {
                    while self.forms.get(form + 1).is_some_and(|n| n.0 as usize <= f) {
                        form += 1;
                    }
                    font.dabs(&self.bytes[start..end], self.pts[f], &self.forms[form].1, pen, m, |x, y, c| {
                        put(x, y, &c)
                    });
                    continue;
                }
                let pts = &self.pts[start..end];
                let o = pts[0];
                let ok = match self.kind {
                    Kind::Fill(rule) => {
                        stamp.set(pts.iter().map(|p| m.apply_vec(Point { x: p.x - o.x, y: p.y - o.y })), rule)
                    }
                    Kind::Line { width, cap } => {
                        let d = pts.get(1).map(|q| Point { x: q.x - o.x, y: q.y - o.y });
                        if delta != d {
                            shape.clear();
                            d.into_iter().for_each(|d| gr_raster::line_outline(d, width, cap, m, &mut shape));
                            delta = d;
                            small = stamp.set(shape.iter().copied(), FillRule::NonZero);
                        }
                        small
                    }
                    Kind::Text { .. } => false,
                };
                let Some(d) = (if ok { stamp.dab(m.apply(o), union) } else { None }) else { continue };
                for (i, c) in d.cells.iter().enumerate() {
                    put(d.x + (i & 1) as i32, d.y + (i >> 1) as i32, c);
                }
            }
            if r == 0 {
                out.head = merger.take();
            } else if edge {
                out.tail = merger.take();
            } else if union {
                out.body.extend(merger.take().into_iter().map(|(x, y, c)| (x, y, r as u32, c.coverage())));
            }
        }
        if out.bounds.is_empty() {
            out.bounds = IRect::new(0, 0, 0, 0);
        }
        by_row(&mut out.head, out.bounds, |c| c.1);
        by_row(&mut out.body, out.bounds, |c| c.1);
        by_row(&mut out.tail, out.bounds, |c| c.1);
        out
    }
}

/// Ordena por filas, que están todas entre las de `bounds`, sin cambiar el orden dentro de cada una.
fn by_row<T: Copy>(v: &mut Vec<T>, bounds: IRect, y: impl Fn(&T) -> i32) {
    let Some(&first) = v.first() else { return };
    let mut at = vec![0u32; bounds.height() + 1];
    v.iter().for_each(|c| at[(y(c) - bounds.y0) as usize + 1] += 1);
    for i in 1..at.len() {
        at[i] += at[i - 1];
    }
    let mut out = vec![first; v.len()];
    for c in v.iter() {
        let to = &mut at[(y(c) - bounds.y0) as usize];
        out[*to as usize] = *c;
        *to += 1;
    }
    *v = out;
}

/// Las entradas de `v`, ordenado por filas, que caen entre `y0` e `y1`.
fn rows<T>(v: &[T], y: impl Fn(&T) -> i32, y0: i32, y1: i32) -> &[T] {
    &v[v.partition_point(|c| y(c) < y0)..v.partition_point(|c| y(c) < y1)]
}

/// Recorte de un lote: su número, por si el siguiente tiene el mismo, y su cobertura.
pub(crate) type Clipped = (Option<u32>, Option<Arc<Coverage>>);

/// Tinta de una banda que aún puede unirse con la de las figuras que vengan. La racha acaba donde cambian el color o el
/// recorte, toque o no lo siguiente a esta banda: así no depende de dónde se corten los lotes.
#[derive(Default)]
pub(crate) struct Pending {
    color: Rgba,
    clip: Clipped,
    /// El recorte ya no existe en la cinta: nada puede volver a tenerlo.
    orphan: bool,
    merger: Merger,
}

fn dab(layer: &mut Layer, clip: Option<&Coverage>, x: i32, y: i32, color: Rgba, v: f32) {
    let clip = clip.map_or(1.0, |c| {
        let row = c.row(y);
        let i = row.partition_point(|s| s.x + s.len as i32 <= x);
        row.get(i).filter(|s| s.x <= x).map_or(0.0, |s| c.values(s).map_or(1.0, |v| v[(x - s.x) as usize]))
    });
    if clip > 0.0 {
        layer.dab(x, y, color, v * clip);
    }
}

impl Pending {
    /// Pinta lo que estaba en espera. Hay que llamarla antes de pintar en la capa cualquier otra cosa.
    pub(crate) fn flush(&mut self, layer: &mut Layer) {
        for (x, y, c) in self.merger.take() {
            dab(layer, self.clip.1.as_deref(), x, y, self.color, c.coverage());
        }
    }

    /// Los recortes tienen números nuevos: `moved` da el de cada uno que sigue vivo.
    pub(crate) fn renumber(&mut self, moved: &[Option<u32>]) {
        if let Some(c) = &mut self.clip.0 {
            match moved.get(*c as usize).copied().flatten() {
                Some(n) => *c = n,
                None => self.orphan = true,
            }
        }
    }

    fn wait(&mut self, layer: &mut Layer, cells: &[Loose], color: Rgba, clip: &Clipped) {
        if self.orphan || self.color != color || self.clip.0 != clip.0 {
            self.flush(layer);
            (self.color, self.orphan) = (color, false);
        }
        if self.merger.cells.is_empty() {
            self.clip = clip.clone();
        }
        cells.iter().for_each(|(x, y, c)| self.merger.add(*x, *y, c));
    }

    /// Compone la parte de un lote que cae en `layer`. Si no cae nada, la cobertura del recorte puede faltar.
    pub(crate) fn apply(&mut self, d: &Dabs, inks: &[(u32, Rgba)], layer: &mut Layer, clip: Clipped) {
        let IRect { y0, mut y1, .. } = layer.area();
        // El lote no toca el recorte en esta banda. Conservamos los cambios de racha, sin encolar tinta.
        if clip.0.is_some() && clip.1.is_none() {
            y1 = y0;
        }
        let (Some(first), Some(last)) = (inks.first(), inks.last()) else { return };
        for head in std::iter::once(&d.head).chain(&d.more) {
            self.wait(layer, rows(head, |c| c.1, y0, y1), first.1, &clip);
        }
        if inks.len() > 1 {
            self.flush(layer);
            for &(x, y, r, v) in rows(&d.body, |c| c.1, y0, y1) {
                dab(layer, clip.1.as_deref(), x, y, inks[r as usize].1, v);
            }
            self.wait(layer, rows(&d.tail, |c| c.1, y0, y1), last.1, &clip);
        }
    }
}
