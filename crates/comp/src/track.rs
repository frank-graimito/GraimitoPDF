//! Píxeles en conflicto: aquellos donde coinciden bordes de varias figuras, o de una figura y de su recorte.
//! Con un solo borde, el área exacta ya es la respuesta. Con dos bordes que solo se cruzan, el producto de
//! coberturas acierta de media. Falla cuando los bordes son el mismo: dos figuras que se reparten el píxel
//! (sus coberturas suman 1 y el producto deja ver el fondo) o un relleno recortado por su propia figura (la
//! misma cobertura dos veces). Esos se apuntan aquí mientras se pinta, y quien dibuja los repasa después
//! por muestras.
use super::Layer;
use gr_base::{Coverage, FULL, IRect, Result, Rgba, Span};
use std::cell::Cell;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Por debajo de esto (o por encima de su complemento) una cobertura no cuenta como borde: el error de
/// tratarla como independiente no llega a un cuarto de nivel.
const EDGE: f32 = 1. / 1024.;
/// Cuánto pueden apartarse de 1 las coberturas de figuras que comparten un borde, o entre sí las de un
/// relleno y su recorte: lo que desajustan coordenadas escritas con tres o cuatro decimales. Dos bordes sin
/// relación caen dentro de cada criterio por azar una vez de cada 128, y cada marca de esas cuesta aplanar
/// otra vez dos figuras para no ganar nada.
/// ponytail: una costura con dos decimales (hasta 0,03 px de hueco) se queda como a escala 1; para cogerla
/// sin marcas fortuitas, aceptar hasta 1/32 solo si el píxel vecino de la misma figura repite el desajuste.
const SAME: f32 = 1. / 256.;
/// Las coberturas se recuerdan en 4.096 avos: caben en 16 bits y el redondeo queda muy por debajo de `SAME`.
const UNIT: u32 = 1 << 12;
const TIE: u32 = (SAME * UNIT as f32) as u32;
/// En `Seen::owner`, junto a la figura: el píxel ya está apuntado.
const MARK: u32 = 1 << 31;

/// Memoria de las coberturas guardadas, en bytes por píxel de la banda. Una página que la agota tiene tantas
/// figuras a medias por píxel que repasarla costaría más que dibujarla: se deja de apuntar.
const KEEP: usize = 128;
/// Y lo más que un hilo se queda de ellas, en bytes, para la banda siguiente.
const SPARE: usize = 4 << 20;

/// Lo que se apunta al dibujar una banda con [`Layer::track`].
#[derive(Default)]
pub struct Conflicts {
    /// Píxeles donde coinciden bordes de varias figuras, o de una figura y de su recorte: al salir de
    /// [`Layer::conflicts`], ordenados por filas y, dentro de cada una, por `x`.
    pub marks: Vec<(i32, i32)>,
    /// Lo que había en cada uno de ellos antes de empezar a apuntar.
    pub under: Vec<Rgba>,
    /// Veces que un borde coincidió con otro.
    pub events: u64,
    /// Las figuras pintadas, en el orden en que se pintaron.
    pub figures: Vec<Figure>,
    /// Sus coberturas, una tras otra: filas, tramos y valores. Pedir memoria para cada una costaba más que
    /// todo lo demás que se hace al apuntar; estas tres listas las hereda la banda siguiente del hilo.
    kept: Kept,
}

type Kept = (Vec<u32>, Vec<Span>, Vec<f32>);

/// Una figura pintada mientras se apuntaba.
pub struct Figure {
    /// El número que le dio [`Layer::label`].
    pub label: u32,
    area: IRect,
    /// Dónde está en `Conflicts::kept` cada parte de su cobertura.
    at: [Range<usize>; 3],
    /// Su cobertura de meseta (ver `Tracker::begin`).
    top: f32,
}

/// La cobertura exacta de una figura, sin su recorte, tal como la da un `Coverage`.
pub struct Exact<'a> {
    pub area: IRect,
    rows: &'a [u32],
    spans: &'a [Span],
    values: &'a [f32],
}

impl Exact<'_> {
    /// Tramos de la fila `y` (vacío si cae fuera).
    pub fn row(&self, y: i32) -> &[Span] {
        let i = (y as i64 - self.area.y0 as i64) as usize;
        match (self.rows.get(i), self.rows.get(i.wrapping_add(1))) {
            (Some(&a), Some(&b)) if y >= self.area.y0 => &self.spans[a as usize..b as usize],
            _ => &[],
        }
    }

    /// Valores de un tramo; `None` si está lleno.
    pub fn values(&self, s: &Span) -> Option<&[f32]> {
        (s.at != FULL).then(|| &self.values[s.at as usize..][..s.len as usize])
    }
}

impl Conflicts {
    pub fn exact(&self, f: &Figure) -> Exact<'_> {
        let [rows, spans, values] = f.at.clone();
        Exact { area: f.area, rows: &self.kept.0[rows], spans: &self.kept.1[spans], values: &self.kept.2[values] }
    }
}

impl Drop for Conflicts {
    fn drop(&mut self) {
        let (mut rows, mut spans, mut values) = std::mem::take(&mut self.kept);
        // Una banda desmedida no deja su memoria ocupada para siempre.
        if 4 * rows.capacity() + 12 * spans.capacity() + 4 * values.capacity() <= SPARE {
            rows.clear();
            spans.clear();
            values.clear();
            // Al acabar un hilo, su memoria puede haberse ido ya.
            _ = KEPT.try_with(|k| k.set((rows, spans, values)));
        }
    }
}

/// Lo que se recuerda de un píxel con algún borde, en 8 bytes: la última figura que dejó uno (y `MARK` si
/// ya está apuntado), la suma de las coberturas parciales que ha recibido y la última.
#[derive(Clone, Copy, Default)]
struct Seen {
    owner: u32,
    sum: u16,
    last: u16,
}

thread_local! {
    /// La rejilla de la última banda de este hilo y el mapa de sus píxeles con algún borde: así no se piden
    /// cada vez, y la rejilla no hay que borrarla (solo vale donde el mapa lo dice).
    static GRID: Cell<(Vec<Seen>, Vec<u64>)> = const { Cell::new((Vec::new(), Vec::new())) };
    /// Las listas de `Conflicts::kept` de la última banda, vacías.
    static KEPT: Cell<Kept> = const { Cell::new((Vec::new(), Vec::new(), Vec::new())) };
}

/// Lo comparten la capa de la banda y las de sus grupos: todas pintan sobre los mismos píxeles.
pub(super) struct Tracker {
    area: IRect,
    /// Las palabras compartidas (ver `owners`), una tras otra.
    grid: Vec<Seen>,
    /// Un bit por píxel: tiene algún borde, y por tanto algo en `grid`. El primero de cada píxel, que es lo
    /// corriente, se escribe sin leer la rejilla, que no cabe en la caché cercana; este mapa sí.
    edged: Vec<u64>,
    /// Por palabra (64 píxeles seguidos de la banda, los de cada elemento de `edged`), la figura que la tiene
    /// para ella sola (su puesto en `found.figures`, más uno); 0 si nadie ha dejado bordes en ella; o `MARK`
    /// y su puesto en `grid` si es compartida. Lo corriente (un texto) es que una figura comparta con otras
    /// muy pocas: en las suyas no hay nada que apuntar, y si luego llega otra, sus bordes salen de la
    /// cobertura guardada (`settle`).
    owners: Vec<u32>,
    /// Palabras compartidas: las que tienen sitio en `grid`.
    shared: usize,
    /// La figura en curso: su puesto en `found.figures`, más uno.
    me: u32,
    found: Conflicts,
    /// Marcas de la primera y la última fila que cuadran hasta el redondeo.
    rim: HashSet<(i32, i32)>,
    bytes: usize,
    /// Se agotó la memoria: ya no se apunta nada.
    off: bool,
}

pub(super) type Shared = Arc<Mutex<Tracker>>;

pub(super) fn lock(t: &Shared) -> MutexGuard<'_, Tracker> {
    t.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Tracker {
    /// Gasta memoria de la que hay para guardar coberturas. `false`: se acabó, y ya no se apunta nada.
    fn spend(&mut self, bytes: usize) -> bool {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.off || self.bytes / KEEP > self.area.width() * self.area.height() {
            self.off = true;
            self.found = Conflicts::default();
        }
        !self.off
    }

    /// La meseta es la tinta de una pasada, aunque dos se crucen y cubran más.
    pub(super) fn begin(&mut self, (label, tint): (u32, Option<f32>), figure: &Coverage) -> f32 {
        let size = 4 * figure.rows.len() + 12 * figure.spans.len() + 4 * figure.values.len();
        let serial = self.found.figures.len() as u32 + 1;
        if !self.spend(size) || serial >= MARK {
            self.off = true;
            return 1.;
        }
        self.me = serial;
        let top = tint.unwrap_or(1.).clamp(f32::MIN_POSITIVE, 1.);
        let (rows, spans, values) = &mut self.found.kept;
        let at = [rows.len(), spans.len(), values.len()];
        rows.extend_from_slice(&figure.rows);
        spans.extend_from_slice(&figure.spans);
        values.extend_from_slice(&figure.values);
        let at = [at[0]..rows.len(), at[1]..spans.len(), at[2]..values.len()];
        self.found.figures.push(Figure { label, area: figure.area, at, top });
        top
    }

    /// La palabra `w` era solo de la figura `k`: si esta tiene bordes en ella antes del píxel `limit`, los
    /// apunta y la palabra pasa a ser compartida (`true`). Salen de su cobertura sin recortar: puede apuntar
    /// de más donde su recorte la quitaba, y eso solo da algún píxel más que repasar.
    fn settle(&mut self, k: u32, w: usize, limit: usize) -> bool {
        let Tracker { area: a, grid, edged, owners, shared, found, off, .. } = self;
        let Some(f) = found.figures.get(k as usize - 1) else { return false };
        let (c, width) = (found.exact(f), a.width().max(1));
        let (mut i, end) = (w * 64, (w * 64 + 64).min(limit).min(width * a.height()));
        let mut base = None;
        while i < end {
            // La palabra puede acabar una fila y empezar la siguiente: un trozo de fila cada vez.
            let next = end.min((i / width + 1) * width);
            let (y, x0) = (a.y0 + (i / width) as i32, a.x0 + (i % width) as i32);
            let (x1, spans) = (x0 + (next - i) as i32, c.row(y));
            for s in &spans[spans.partition_point(|s| s.x.saturating_add(s.len as i32) <= x0)..] {
                if s.x >= x1 {
                    break;
                }
                let Some(values) = c.values(s) else { continue };
                for x in s.x.max(x0)..s.x.saturating_add(s.len as i32).min(x1) {
                    let v = values[(x - s.x) as usize] / f.top;
                    if v > EDGE && v < 1. - EDGE {
                        if base.is_none() {
                            base = slot(grid, owners, shared, w);
                        }
                        let Some(base) = base else {
                            *off = true;
                            return true;
                        };
                        let (j, v) = ((i + (x - x0) as usize) & 63, (v * UNIT as f32 + 0.5) as u16);
                        edged[w] |= 1 << j;
                        grid[base + j] = Seen { owner: k, sum: v, last: v };
                    }
                }
            }
            i = next;
        }
        base.is_some()
    }

    /// Un tramo de la figura en curso, con los valores que da `coverage::runs`; alguno ha de traer.
    pub(super) fn note(&mut self, x: i32, y: i32, n: usize, p: Option<&[f32]>, q: Option<&[f32]>, top: f32) {
        if self.off {
            return;
        }
        let a = self.area;
        debug_assert!(x >= a.x0 && y >= a.y0 && y < a.y1 && x as i64 + n as i64 <= a.x1 as i64);
        let start = (y - a.y0) as usize * a.width() + (x - a.x0) as usize;
        let partial = |v: f32| v > EDGE && v < 1. - EDGE;
        let (p, q, inv) = (p.map(|v| &v[..n]), q.map(|v| &v[..n]), 1. / top);
        let (both, me) = (p.is_some() && q.is_some(), self.me);
        let mut to = 0;
        while to < n {
            // Palabra a palabra.
            let (w, from) = ((start + to) >> 6, to);
            to = n.min(to + 64 - ((start + to) & 63));
            let Some(&owner) = self.owners.get(w) else { return };
            if owner & MARK == 0 {
                // Sola en la palabra, una figura no coincide con nadie; con su recorte sí puede.
                if q.is_none() && (owner == 0 || owner == me) {
                    self.owners[w] = me;
                    continue;
                }
                let limit = if owner == me { start + from } else { usize::MAX };
                if owner == 0 || !self.settle(owner, w, limit) {
                    if q.is_none() {
                        self.owners[w] = me;
                        continue;
                    }
                    self.off = slot(&mut self.grid, &mut self.owners, &mut self.shared, w).is_none();
                }
                if self.off {
                    return;
                }
            }
            let base = (self.owners[w] & !MARK) as usize * 64;
            let Tracker { grid, edged, found, rim, .. } = self;
            let (Some(seen), Some(word)) = (grid.get_mut(base..base + 64), edged.get_mut(w)) else { return };
            for j in from..to {
                let (f, c) = (p.map_or(1., |v| v[j] * inv), q.map_or(1., |v| v[j]));
                // Lo que la figura cubre de verdad en este píxel.
                let own = f.min(1.) * c;
                if !partial(own) {
                    continue;
                }
                let own = (own * UNIT as f32 + 0.5) as u32;
                let (first, s) = (1 << ((start + j) & 63), &mut seen[(start + j) & 63]);
                if *word & first == 0 {
                    *word |= first;
                    *s = Seen { owner: me, sum: 0, last: 0 };
                }
                let (sum, last) = ((s.sum as u32 + own).min(u16::MAX as u32), s.last as u32);
                // El mismo borde dos veces: en el relleno y en su recorte. O en figuras que entre todas llenan el
                // píxel: la suma llega a un entero; la última pareja, a 1, aunque antes pasara por aquí otro borde. O
                // en dos figuras con la misma cobertura, una tapando a la otra (dos rellenos bajo un mismo recorte): el
                // producto deja asomar la de abajo.
                let other = s.owner & !MARK != me;
                let hit = |tie: u32| {
                    let whole = || sum > UNIT / 2 && (sum + tie) % UNIT <= 2 * tie;
                    let same = both && partial(f) && partial(c) && (f - c).abs() <= tie as f32 / UNIT as f32;
                    same || other && (whole() || (last + own).abs_diff(UNIT) <= tie || last.abs_diff(own) <= tie)
                };
                if hit(TIE) {
                    found.events += 1;
                    if (y == a.y0 || y == a.y1 - 1) && hit(1) {
                        rim.insert((x + j as i32, y));
                    }
                    if s.owner & MARK == 0 {
                        found.marks.push((x + j as i32, y));
                    }
                    s.owner = MARK;
                }
                *s = Seen { owner: me | (s.owner & MARK), sum: sum as u16, last: own as u16 };
            }
        }
    }
}

/// Hace sitio en la rejilla a la palabra `w`, que pasa a ser compartida, y dice dónde empieza. `None`: no hay
/// memoria.
fn slot(grid: &mut Vec<Seen>, owners: &mut [u32], shared: &mut usize, w: usize) -> Option<usize> {
    let base = *shared * 64;
    if grid.len() < base + 64 {
        grid.try_reserve(64).ok()?;
        grid.resize(base + 64, Seen::default());
    }
    owners[w] = MARK | *shared as u32;
    *shared += 1;
    Some(base)
}

fn bit(bits: &[u64], i: usize) -> bool {
    bits.get(i >> 6).is_some_and(|w| w >> (i & 63) & 1 == 1)
}

impl Layer {
    /// Empieza a apuntar los conflictos de esta capa y de los grupos que se abran sobre ella. `reset` lo deja.
    /// `over`: la capa ya tiene algo pintado, que hay que recordar para volver a componer encima.
    pub fn track(&mut self, over: bool) -> Result<()> {
        let n = self.area.width() * self.area.height();
        self.before.clear();
        if over {
            self.before.try_reserve(n).map_err(|_| gr_base::Error::Limit("memoria de conflictos"))?;
        }
        self.due = over;
        let (grid, mut edged) = GRID.take();
        super::reset_vec(&mut edged, super::n_bits(self.area), 0)?;
        super::reset_vec(&mut self.dabs, super::n_bits(self.area), 0)?;
        let mut found = Conflicts::default();
        found.kept = KEPT.take();
        let owners = gr_base::try_vec(super::n_bits(self.area), 0)?;
        let tracker = Tracker {
            area: self.area,
            grid,
            edged,
            owners,
            shared: 0,
            me: 0,
            found,
            rim: HashSet::new(),
            bytes: 0,
            off: false,
        };
        self.tracker = Some(Arc::new(Mutex::new(tracker)));
        Ok(())
    }

    /// Número de la figura que va a pintar el siguiente `paint` en esta capa: es el que la acompaña en
    /// [`Conflicts::figures`]. `tint` indica la cobertura del interior de una pasada
    /// (guiones más finos que el píxel, integrados): el interior de una tinta así no es un borde. Lo que se
    /// pinte sin número deja sus píxeles fuera del repaso.
    pub fn label(&mut self, figure: usize, tint: Option<f32>) {
        self.label = Some((figure as u32, tint));
    }

    /// Lo apuntado desde `track`, y deja de apuntar. `None` si no se apuntaba o si eran tantas figuras a
    /// medias que se dejó de hacerlo.
    ///
    /// Una marca sin otra al lado se descarta: un borde compartido las deja en fila, y una suelta es casi
    /// siempre una coincidencia fortuita de dos bordes que se cruzan, que no gana nada y cuesta aplanar otra
    /// vez las dos figuras. En la primera y la última fila, si cuadra hasta el redondeo, no se descarta: su vecina
    /// puede estar en la banda de al lado, y la costura se vería. Tampoco se da por conflicto un píxel pintado además con `dab` o sin número: esa
    /// tinta no está entre las figuras y quien lo repasara la perdería.
    pub fn conflicts(&mut self) -> Option<Conflicts> {
        let t = self.tracker.take()?;
        let mut t = lock(&t);
        let (a, dabs) = (t.area, std::mem::take(&mut self.dabs));
        let mut found = (!t.off).then(|| std::mem::take(&mut t.found));
        if let Some(found) = &mut found {
            let at = |x: i32, y: i32| (y - a.y0) as usize * a.width() + (x - a.x0) as usize;
            let marked = |x: i32, y: i32| {
                let inside = x >= a.x0 && x < a.x1 && y >= a.y0 && y < a.y1;
                // Con el bit puesto, la palabra es compartida y tiene su sitio en la rejilla.
                let cell = |i: usize| (t.owners[i >> 6] & !MARK) as usize * 64 + (i & 63);
                inside && bit(&t.edged, at(x, y)) && t.grid[cell(at(x, y))].owner & MARK != 0
            };
            let near = |x: i32, y: i32| (-1..=1).any(|i| (-1..=1).any(|j| (i, j) != (0, 0) && marked(x + i, y + j)));
            found.marks.retain(|&(x, y)| (near(x, y) || t.rim.contains(&(x, y))) && !bit(&dabs, at(x, y)));
            found.marks.sort_unstable_by_key(|&(x, y)| (y, x));
            // Sin copia, o nadie ha pintado encima (lo de antes sigue ahí) o no había nada.
            let before = |i: usize| {
                if self.due { self.pixel(i).rgba } else { self.before.get(i).copied().unwrap_or_default() }
            };
            found.under = found.marks.iter().map(|&(x, y)| before(at(x, y))).collect();
        }
        // Los grupos que sigan abiertos comparten este cuaderno: que no apunten más.
        t.off = true;
        self.due = false;
        GRID.set((std::mem::take(&mut t.grid), std::mem::take(&mut t.edged)));
        found
    }

    /// Copia lo que hay, si se pidió con `track` y aún no se ha hecho: va justo antes de pintar en la capa.
    pub(super) fn snap(&mut self) {
        if std::mem::take(&mut self.due) {
            self.touch(0..self.pixels.len());
            self.before.extend_from_slice(&self.pixels);
        }
    }

    /// Lo que `dab` pintó en el grupo `child` queda pintado también aquí.
    pub(super) fn dabbed(&mut self, child: &Layer) {
        let (a, w) = (self.area, child.area.width());
        if self.dabs.is_empty() {
            return;
        }
        for i in (0..64 * child.dabs.len()).filter(|&i| bit(&child.dabs, i)) {
            let (x, y) = (child.area.x0 + (i % w) as i32, child.area.y0 + (i / w) as i32);
            if x >= a.x0 && x < a.x1 && y >= a.y0 && y < a.y1 {
                let j = self.index(x, y);
                self.dabs[j >> 6] |= 1 << (j & 63);
            }
        }
    }

    /// Sustituye un píxel de una capa RGB sin forma (la de la banda) por un valor ya compuesto.
    pub fn set(&mut self, x: i32, y: i32, rgba: Rgba) {
        let a = self.area;
        if self.space.is_none() && self.shape.is_empty() && x >= a.x0 && x < a.x1 && y >= a.y0 && y < a.y1 {
            let i = self.index(x, y);
            self.touch(i..i + 1);
            self.pixels[i] = rgba;
            // Si estaba ya en la salida, manda este.
            if let Some(w) = self.direct.get_mut(i / super::BLOCK) {
                *w &= !(1 << (i % super::BLOCK));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Blend, paint};
    use gr_base::{Solid, Span};

    /// Una fila de píxeles con las coberturas dadas.
    fn row(values: &[f32]) -> Coverage {
        let (area, len) = (IRect::new(0, 0, values.len() as i32, 1), values.len() as u32);
        Coverage { area, rows: vec![0, 1], spans: vec![Span { x: 0, len, at: 0 }], values: values.to_vec() }
    }

    fn xs(layer: &mut Layer) -> Vec<i32> {
        let mut xs: Vec<i32> = layer.conflicts().unwrap().marks.iter().map(|m| m.0).collect();
        xs.sort_unstable();
        xs
    }

    fn tracked(figures: &[(Coverage, Option<Coverage>)]) -> Layer {
        let mut layer = Layer::new(figures[0].0.area).unwrap();
        layer.track(false).unwrap();
        for (i, (figure, clip)) in figures.iter().enumerate() {
            layer.label(i, None);
            paint(&mut layer, figure, clip.as_ref(), &Solid([0., 0., 0., 1.]), &Blend::default()).unwrap();
        }
        layer
    }

    fn marks(figures: &[(Coverage, Option<Coverage>)]) -> Vec<i32> {
        xs(&mut tracked(figures))
    }

    #[test]
    fn integrated_plateau() {
        let c = row(&[0.25, 0.4375, 0.25]);
        let mut layer = Layer::new(c.area).unwrap();
        layer.track(false).unwrap();
        layer.label(0, Some(0.25));
        paint(&mut layer, &c, None, &Solid([0., 0., 0., 1.]), &Blend::default()).unwrap();
        assert_eq!(layer.conflicts().unwrap().figures[0].top, 0.25);
    }

    #[test]
    fn only_edges_that_coincide_are_marked() {
        // Píxeles 0 y 1: dos mitades que se reparten el píxel. 2: dos bordes sin relación. 3: un solo borde.
        // 4 y 5: tres figuras que entre todas lo llenan.
        let a = (row(&[0.3, 0.4, 0.3, 0.6, 0.2, 0.1]), None);
        let b = (row(&[0.7, 0.6, 0.5, 0.0, 0.5, 0.6]), None);
        let c = (row(&[0.0, 0.0, 0.0, 0.0, 0.3, 0.3]), None);
        assert_eq!(marks(&[a, b, c]), [0, 1, 4, 5]);
        // Una coincidencia suelta, sin otra al lado, no cuenta.
        let inner = |values: &[f32]| {
            let c = row(values);
            (Coverage { area: IRect { y1: 3, ..c.area }, rows: vec![0, 0, 1, 1], ..c }, None)
        };
        assert_eq!(marks(&[inner(&[0.3, 0.3, 0.6]), inner(&[0.7, 0.2, 0.0])]), []);
        // Salvo en el borde de la banda: la de al lado puede estar en la siguiente.
        assert_eq!(marks(&[(row(&[0.3, 0.3, 0.6]), None), (row(&[0.7, 0.2, 0.0]), None)]), [0]);
        assert_eq!(marks(&[(row(&[0.3, 0.3, 0.6]), None), (row(&[0.702, 0.2, 0.0]), None)]), []);
        // Dos figuras con la misma cobertura (el mismo recorte para las dos), en los píxeles 1 y 2.
        let under = || (row(&[1.0, 1.0, 1.0, 0.0]), Some(row(&[1.0, 0.4, 0.7, 0.4])));
        assert_eq!(marks(&[under(), under()]), [1, 2]);
        // El relleno y su recorte con la misma cobertura; con coberturas sin relación, no.
        assert_eq!(marks(&[(row(&[0.4, 0.4, 0.4, 1.0]), Some(row(&[0.4, 0.4, 0.8, 0.5])))]), [0, 1]);
        // Un píxel en conflicto que además pinta `dab`, aquí o en un grupo, no se repasa.
        let mut layer = tracked(&[(row(&[0.3; 4]), None), (row(&[0.7; 4]), None)]);
        layer.dab(1, 0, [1.; 4], 0.5);
        let mut group = Layer::default();
        group.begin_group(&layer, layer.area(), crate::Group::default()).unwrap();
        group.dab(3, 0, [1.; 4], 0.5);
        layer.end_group(&group, &Blend::default()).unwrap();
        assert_eq!(xs(&mut layer), [0, 2]);
        // Tampoco lo que se pinta sin número: no se sabe qué figura es.
        let mut right = row(&[0.5, 1.0]);
        (right.area, right.spans[0].x) = (IRect::new(0, 0, 4, 1), 2);
        let mut layer = tracked(&[(row(&[0.3; 4]), None), (row(&[0.7; 4]), None)]);
        paint(&mut layer, &right, None, &Solid([1.; 4]), &Blend::default()).unwrap();
        assert_eq!(xs(&mut layer), [0, 1]);
        // Lo apuntado en una banda no cuenta en la siguiente, aunque reutilice la rejilla.
        assert_eq!(marks(&[(row(&[0.3; 4]), None)]), []);
        // Lo que había antes de apuntar, en cada píxel marcado.
        let mut layer = Layer::new(IRect::new(0, 0, 4, 1)).unwrap();
        paint(&mut layer, &row(&[1.0, 0.5, 1.0, 1.0]), None, &Solid([0., 0., 1., 1.]), &Blend::default()).unwrap();
        layer.track(true).unwrap();
        for (i, v) in [0.3, 0.7].into_iter().enumerate() {
            layer.label(i, None);
            paint(&mut layer, &row(&[v; 4]), None, &Solid([1., 0., 0., 1.]), &Blend::default()).unwrap();
        }
        let found = layer.conflicts().unwrap();
        assert_eq!(found.marks, [(0, 0), (1, 0), (2, 0), (3, 0)]);
        assert_eq!(found.under[..2], [[0., 0., 1., 1.], [0., 0., 0.5, 0.5]]);
        // Las coberturas guardadas, una por figura y en orden.
        let found = tracked(&[(row(&[0.3; 4]), None), (row(&[0.7; 4]), None)]).conflicts().unwrap();
        let kept: Vec<_> = found.figures.iter().map(|f| (f.label, found.exact(f).values[0])).collect();
        assert_eq!(kept, [(0, 0.3), (1, 0.7)]);
    }
}
