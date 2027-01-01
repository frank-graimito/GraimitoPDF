//! Cadenas densas con una sola tinta opaca. Reutilizamos cobertura sólo al
//! trasladar por píxeles enteros o dentro de una misma columna: sin hinting.
use super::super::SEGMENT;
use super::{Blend, Font, Order, Shape};
use gr_base::{Budget, FillRule, IRect, Matrix, Paint, Path, Point, Rect, Result, Rgba, Seg, try_vec};
use gr_doc::{Bytes, Obj};
use gr_raster::Flat;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, atomic::AtomicU64, atomic::Ordering::Relaxed};

/// Algo que se calcula al pintar la primera banda que lo necesita: hacerlo al interpretar iba en serie. Dos bandas a la
/// vez pueden repetirlo, pero ninguna espera a otra.
#[derive(Default)]
struct Lazy(OnceLock<Vec<f32>>);

impl Lazy {
    fn get(&self, make: impl FnOnce() -> Result<Vec<f32>>) -> &[f32] {
        if self.0.get().is_none() {
            // Sin memoria no hay tinta; quien lo lee cuenta con que falte.
            _ = self.0.set(make().unwrap_or_default());
        }
        self.0.get().map_or(&[], |v| v)
    }
}

/// Unidades de `Budget` por arista de una letra: con las demás se cruza, así que va a más con ellas, hasta `HEAVY`.
const EDGE: f64 = 20.;
const HEAVY: f64 = 130.;
/// Y por píxel que recorren, cuando son más de `CROWD` por cada uno de su caja: ninguna letra legible llega.
const LOAD: f64 = 32.;
const CROWD: f64 = 12.;
/// Con más [`price`] en los sellos que estrena una cadena no se adelanta: si la página acaba en un error se espera al encargo
/// que esté en marcha.
const ERRAND: u64 = 1 << 18;
/// Y cuando los sellos adelantados de la página han gastado esto, que nadie ha cobrado aún, no se hace ninguno más: medio
/// segundo de un hilo.
pub(super) const MOST_AHEAD: u64 = 1 << 28;

/// Una letra a un cuerpo: aplanarla no depende de en qué parte del píxel caiga.
struct Letter {
    path: Arc<Path>,
    /// Lo que cuesta cada sello ([`price`]).
    price: u64,
    /// Aplanada, si se puede, y lo que ha costado. Dos hilos a la vez pueden repetirlo.
    flat: OnceLock<(Option<Flat>, u64)>,
}

impl Letter {
    fn flat(&self, m: &Matrix) -> Result<&(Option<Flat>, u64)> {
        if self.flat.get().is_none() {
            gr_raster::spent(); // lo de otros no es de esta letra
            let flat = Flat::new(&self.path, m, FillRule::NonZero)?;
            _ = self.flat.set((flat, gr_raster::spent()));
        }
        self.flat.get().ok_or(gr_base::Error::Limit("letra"))
    }
}

pub(super) struct Stamp {
    key: Key,
    bounds: Rect,
    area: IRect,
    letter: Arc<Letter>,
    m: Matrix,
    values: Lazy,
    /// Lo que ha contado `gr_raster::spent` al dibujarlo.
    spent: AtomicU64,
}

impl Stamp {
    fn new(key: Key, letter: Arc<Letter>, m: Matrix) -> Option<Self> {
        let bounds = letter.path.bounds().transform(&m);
        if !(bounds.x0 >= -64. && bounds.y0 >= -64. && bounds.x1 <= 64. && bounds.y1 <= 64.) {
            return None;
        }
        let area = bounds.pixels(IRect::new(-64, -64, 64, 64));
        Some(Self { key, bounds, area, letter, m, values: Lazy::default(), spent: AtomicU64::new(0) })
    }

    fn values(&self) -> &[f32] {
        self.values.get(|| self.draw())
    }

    fn draw(&self) -> Result<Vec<f32>> {
        let area = self.area;
        let mut values = try_vec(area.width() * area.height(), 0.)?;
        let (k, m) = fine(&self.bounds, &self.m);
        let (mut cov, mut spent) = (None, 0);
        if k == 1 {
            let (flat, cost) = self.letter.flat(&m)?;
            spent = *cost;
            cov = flat.as_ref().map(|f| f.cover(m.e, m.f, area)).transpose()?.flatten();
        }
        let cov = match cov {
            Some(cov) => cov,
            None => {
                let p = self.letter.path.transform(&m);
                let r = p.bounds().pixels(IRect::new(area.x0 * k, area.y0 * k, area.x1 * k, area.y1 * k));
                gr_raster::spent(); // lo de otros no es de esta letra
                let cov = gr_raster::fill(&p, FillRule::NonZero, r)?;
                spent += gr_raster::spent();
                cov
            }
        };
        self.spent.store(spent, Relaxed); // lo cobra `Mask::cost`: no lo hace siempre el mismo hilo
        let r = cov.area;
        let factor = 1. / (k as f32 * k as f32);
        for y in r.y0..r.y1 {
            for span in cov.row(y) {
                let samples = cov.values(span);
                for j in 0..span.len as usize {
                    let row = ((y - area.y0 * k) / k) as usize;
                    let col = (span.x - area.x0 * k) as usize + j;
                    values[row * area.width() + col / k as usize] += samples.map_or(1., |v| v[j]) * factor;
                }
            }
        }
        gr_raster::recycle(cov);
        Ok(values)
    }
}

/// Cuánto se amplía para dibujar un sello de esa caja, y la matriz con la que se hace.
fn fine(bounds: &Rect, m: &Matrix) -> (i32, Matrix) {
    // En cuerpos diminutos la tolerancia de aplanado de la curva no debe
    // comerse la tinta. Integrar áreas, no decidir por muestras puntuales.
    let extent = (bounds.x1 - bounds.x0).max(bounds.y1 - bounds.y0);
    let k = if extent <= 1. { (16. / extent).min(65536.) as i32 } else { 1 };
    (k, m.then(&Matrix::new(k as f64, 0., 0., k as f64, 0., 0.)))
}

/// Trabajo de sacar la cobertura de `path` con la matriz `m` en un solo hilo, además de lo que cuenta `gr_raster::spent`:
/// la de un trazo, con `sides` veces más aristas que su eje.
pub(super) fn price(path: &Path, m: &Matrix, sides: f64) -> u64 {
    let size = |x: f64, y: f64| (x * m.a + y * m.c).abs() + (x * m.b + y * m.d).abs();
    let tol = 1.5 * gr_raster::TOL / size(1., 0.).max(size(0., 1.));
    // Aristas, y píxeles que recorren.
    let (mut edges, mut load, mut at) = (0., 0., Point::default());
    for s in path.segs() {
        let (through, n) = match s {
            Seg::Move(p) | Seg::Line(p) => ([p; 3], 1.),
            Seg::Curve(a, b, p) => ([a, b, p], gr_raster::steps(&[at, a, b, p], tol).min(64.)),
            Seg::Close => continue,
        };
        edges += sides * n;
        for p in through {
            load += size(p.x - at.x, p.y - at.y);
            at = p;
        }
    }
    let b = path.bounds().transform(m);
    let crowd = load - CROWD * (b.x1 - b.x0) * (b.y1 - b.y0);
    (edges * (EDGE + edges / 10.).min(HEAVY) + LOAD * crowd.max(0.)) as u64
}

/// Bytes de contornos que retiene la cinta sin contarlos.
pub(super) const MOST_DRAWN: usize = 512 << 20;
/// Y los de las letras aplanadas de una página, por alto.
pub(super) const MOST_FLATS: usize = 128 << 20;

type Key = (u32, u64, u64);

#[derive(Default)]
pub(super) struct Stamps {
    face: Option<usize>,
    linear: [f64; 4],
    cache: HashMap<Key, Arc<Stamp>>,
    tiny: bool,
    widths: HashMap<u32, (f64, f64)>,
    /// Las ya vistas.
    letters: HashMap<u32, Arc<Letter>>,
    pub(super) last: Option<(Line, f64, Strip)>,
    pixels: usize,
    pub(super) fonts: super::Fonts,
    /// Contornos ya cobrados, por fuente y letra, y cuántos segmentos suman. Hasta 80 MB: el que se olvida y vuelve a salir
    /// está dos veces en la cinta.
    outlines: HashMap<(usize, u32), Option<Arc<Path>>>,
    segments: usize,
    /// Bytes de los que se han sacado desde la última vez que se contaron.
    drawn: usize,
    /// Los de las letras aplanadas ([`MOST_FLATS`]).
    pub(super) flats: usize,
    /// Trabajo de los sellos: el de cada franja de la página, el de todas y lo que ya se ha cobrado.
    rows: HashMap<i32, u64>,
    pub(super) work: u64,
    paid: u64,
    /// Lo que llevan gastado los que se han adelantado.
    pub(super) ahead: Arc<AtomicU64>,
}

impl Stamps {
    /// El contorno de una letra de la fuente `owner` de `fonts`. La primera vez que sale en la página se cobra lo que
    /// cuesta sacarlo, aunque `Font` ya lo tenga: el tope no puede depender del orden de las páginas.
    pub(super) fn outline(
        &mut self,
        face: &Font,
        owner: usize,
        gid: u32,
        budget: &Budget,
    ) -> Result<Option<Arc<Path>>> {
        if let Some(path) = self.outlines.get(&(owner, gid)) {
            return Ok(path.clone());
        }
        let drawn = face.drawn(gid);
        budget.work(drawn.glyph)?;
        if drawn.font > 0 {
            self.fonts.decide(owner, drawn.font, budget)?;
        }
        let n = drawn.path.as_ref().map_or(0, |p| p.len());
        if self.outlines.len() >= 1 << 16 || self.segments + n > 1 << 21 {
            self.outlines.clear();
            self.segments = 0;
        }
        self.segments += n;
        // Se lo quedan la fuente y las órdenes o los sellos que lo usan, que no cuentan lo que ocupa. Contarlo según sale
        // movería el corte de las épocas, y con él los bordes que comparten dos órdenes: se cuenta de golpe, cuando ya es
        // mucho, y cierra una sola época. Hacen falta trece millones de segmentos, y sin repetir letra.
        let bytes = SEGMENT as usize * n;
        self.fonts.size += bytes;
        self.drawn += bytes;
        if self.drawn > MOST_DRAWN {
            budget.take(std::mem::take(&mut self.drawn) as u64)?;
        }
        self.outlines.insert((owner, gid), drawn.path.clone());
        Ok(drawn.path)
    }

    /// Cobra un sello de la fila `y`, que da `work`: como `Budget::spread`, lo de la franja más cargada o la cuarta parte de
    /// todas.
    fn pay(&mut self, y: i32, work: u64, budget: &Budget) -> Result<()> {
        let row = self.rows.entry(y >> 6).or_default();
        *row += work;
        self.work += work;
        let due = (*row).max(self.work / 4).max(self.paid);
        budget.work(due - std::mem::replace(&mut self.paid, due))
    }

    /// Olvida los sellos si se ha hecho alguno desde que `work` era `before`: iban en una cinta que quizá no se pinte, y quien
    /// los vuelva a usar los tiene que pagar.
    pub(super) fn forget(&mut self, before: u64) {
        if self.work != before {
            (self.face, self.last, self.pixels) = (None, None, 0);
            self.cache.clear();
        }
    }

    pub(super) fn select(&mut self, owner: usize, m: Matrix) {
        let linear = [m.a, m.b, m.c, m.d];
        if self.linear != linear || self.face != Some(owner) {
            self.cache.clear();
            self.widths.clear();
            self.letters.clear();
            self.last = None;
            self.tiny = m.a.abs() + m.c.abs() <= 1.;
            self.pixels = 0;
            self.face = Some(owner);
            self.linear = linear;
        }
    }
}

/// En escritura horizontal sin giro, cambiar de renglón por un número entero
/// de píxeles conserva exactamente las fases, incluso al acumular los avances.
#[derive(PartialEq)]
pub(super) struct Line {
    bytes: Bytes,
    tm: Matrix,
    ctm: Matrix,
    spacing: [f64; 5],
}

impl Line {
    pub(super) fn key(items: &[Obj], tm: Matrix, gs: &crate::GState, y: f64) -> Option<Self> {
        let [Obj::Str(bytes)] = items else { return None };
        if bytes.len() < 64 || tm.b != 0. || gs.ctm.b != 0. || gs.ctm.c != 0. || y.abs() >= 1e8 {
            return None;
        }
        let t = &gs.text;
        Some(Self {
            bytes: bytes.clone(),
            tm: Matrix { f: y - y.floor(), ..tm },
            ctm: gs.ctm,
            spacing: [t.size, t.scale, t.rise, t.char_space, t.word_space],
        })
    }
}

#[derive(Clone)]
pub(super) struct Strip {
    area: IRect,
    ink: Arc<Ink>,
    baseline: i32,
    /// Sellos que estrena, y entre cuántos píxeles, los que se ven, se reparte lo que cuestan.
    fresh: Vec<Arc<Stamp>>,
    seen: u64,
    /// Su [`price`].
    price: u64,
}

/// Las letras de una cadena y, al pintarla, su cobertura en `area`.
struct Ink {
    placements: Vec<(i32, i32, f64, Arc<Stamp>)>,
    area: IRect,
    values: Lazy,
}

struct Mask {
    strip: Strip,
    ink: Arc<dyn Paint>,
}

impl Paint for Mask {
    /// Reparte entre los píxeles que se ven lo que cuestan los sellos que estrena.
    fn cost(&self) -> u64 {
        let spent = |s: &Arc<Stamp>| {
            s.values();
            s.spent.load(Relaxed)
        };
        8 + self.strip.fresh.iter().map(spent).sum::<u64>().div_ceil(self.strip.seen.max(1))
    }

    fn row(&self, x: i32, y: i32, out: &mut [Rgba]) {
        self.ink.row(x, y, out);
        self.cut(x, y, out);
    }

    fn shape(&self, x: i32, y: i32, out: &mut [Rgba]) -> bool {
        let own = self.ink.shape(x, y, out);
        if own {
            self.cut(x, y, out);
        }
        own
    }
}

impl Mask {
    /// Deja lo que cae en las letras.
    fn cut(&self, x: i32, y: i32, out: &mut [Rgba]) {
        let a = self.strip.area;
        let values = self.strip.ink.values();
        for (i, px) in out.iter_mut().enumerate() {
            let x = x + i as i32;
            if x < a.x0 || y < a.y0 || x >= a.x1 || y >= a.y1 {
                *px = [0.; 4];
            } else {
                let v = values.get((y - a.y0) as usize * a.width() + (x - a.x0) as usize).copied().unwrap_or(0.);
                for channel in px {
                    *channel *= v;
                }
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Run {
    placements: Vec<(i32, i32, f64, Arc<Stamp>)>,
    area: Option<IRect>,
    samples: usize,
    fresh: Vec<Arc<Stamp>>,
    price: u64,
}

impl Run {
    /// Devuelve false para continuar por la ruta vectorial ordinaria.
    pub(super) fn add(
        &mut self,
        stamps: &mut Stamps,
        (face, owner): (&Font, usize),
        gid: u32,
        mut m: Matrix,
        budget: &Budget,
    ) -> Result<bool> {
        if !(m.e.abs() < 1e8 && m.f.abs() < 1e8) || self.placements.len() >= 65536 || self.samples >= 1 << 22 {
            return Ok(false);
        }
        let (x, y) = (m.e.floor() as i32, m.f.floor() as i32);
        m.e -= x as f64;
        m.f -= y as f64;
        // Mover dentro de la columna no altera el área de ninguna fila.
        // Guardar la posición real para comprobar después el solape.
        let mut offset = 0.;
        if stamps.tiny {
            if stamps.widths.len() >= 4096 {
                stamps.widths.clear();
            }
            let (lo, hi) = if let Some(&v) = stamps.widths.get(&gid) {
                v
            } else {
                let v = stamps.outline(face, owner, gid, budget)?.map_or((0., 0.), |p| {
                    let b = p.bounds().transform(&Matrix { e: 0., f: 0., ..m });
                    (b.x0, b.x1)
                });
                stamps.widths.insert(gid, v);
                v
            };
            if lo + m.e >= 0. && hi + m.e <= 1. {
                let center = (1. - hi - lo) / 2.;
                offset = m.e - center;
                m.e = center;
            }
        }
        let key = (gid, m.e.to_bits(), m.f.to_bits());
        let stamp = if let Some(s) = stamps.cache.get(&key) {
            s.clone()
        } else {
            let Some(path) = stamps.outline(face, owner, gid, budget)? else { return Ok(true) };
            if path.is_empty() {
                return Ok(true);
            }
            let letter = match stamps.letters.get(&gid) {
                Some(letter) => letter.clone(),
                None => {
                    let price = price(&path, &fine(&path.bounds().transform(&m), &m).1, 1.);
                    // Aplanada se queda en la cinta, una por cuerpo. Las que ya no caben se rellenan como cualquier figura.
                    stamps.flats += (price as usize / EDGE as usize * Flat::EDGE).min(Flat::MOST);
                    let flat = if stamps.flats > MOST_FLATS { (None, 0).into() } else { OnceLock::new() };
                    let letter = Arc::new(Letter { path, price, flat });
                    stamps.letters.insert(gid, letter.clone());
                    letter
                }
            };
            let price = letter.price;
            let Some(s) = Stamp::new(key, letter, m) else { return Ok(false) };
            stamps.pay(y, price, budget)?;
            if stamps.cache.len() >= 4096 || stamps.pixels >= 1 << 20 {
                stamps.cache.clear();
                stamps.pixels = 0;
            }
            stamps.pixels += s.area.width() * s.area.height();
            let s = Arc::new(s);
            stamps.cache.insert(key, s.clone());
            self.fresh.push(s.clone());
            self.price += price;
            s
        };
        let a = stamp.area;
        if a.is_empty() {
            return Ok(true);
        }
        let mut r = IRect::new(a.x0 + x, a.y0 + y, a.x1 + x, a.y1 + y);
        if let Some(b) = self.area {
            r = IRect::new(r.x0.min(b.x0), r.y0.min(b.y0), r.x1.max(b.x1), r.y1.max(b.y1));
        }
        if r.width() * r.height() > 1 << 20 {
            return Ok(false);
        }
        self.area = Some(r);
        self.samples += a.width() * a.height();
        self.placements.push((x, y, offset, stamp));
        Ok(true)
    }

    /// `visible`: lo que deja ver la página. De una cadena que no se ve no se paga nada, así que sus sellos no se quedan.
    pub(super) fn finish(
        self,
        stamps: &mut Stamps,
        visible: IRect,
        budget: &Budget,
        baseline: i32,
    ) -> Result<Option<Strip>> {
        let Some(area) = self.area else { return Ok(None) };
        let n = area.width() * area.height();
        budget.work((n + self.samples) as u64)?;
        budget.take((4 * n + size_of_val(&self.placements[..])) as u64)?;
        let ink = Ink { placements: self.placements, area, values: Lazy::default() };
        let mut strip = Strip { area, ink: Arc::new(ink), baseline, fresh: self.fresh, seen: 0, price: self.price };
        strip.look(visible);
        if strip.seen == 0 {
            for s in strip.fresh.iter().filter_map(|s| stamps.cache.remove(&s.key)) {
                stamps.pixels -= s.area.width() * s.area.height();
            }
        }
        Ok(Some(strip))
    }
}

impl Ink {
    fn values(&self) -> &[f32] {
        self.values.get(|| self.draw())
    }

    fn draw(&self) -> Result<Vec<f32>> {
        let area = self.area;
        let mut values = try_vec(area.width() * area.height(), 0f32)?;
        let mut right = f64::NEG_INFINITY;
        for (x, y, offset, s) in &self.placements {
            let (a, drawn) = (s.area, s.values());
            // Si las cajas son disjuntas la tinta se suma incluso si comparten
            // píxel. Con solape se conserva el pintado independiente de §9.4.
            let separate = *x as f64 + offset + s.bounds.x0 >= right;
            right = right.max(*x as f64 + offset + s.bounds.x1);
            for (row, drawn) in drawn.chunks_exact(a.width()).enumerate() {
                let pos = ((y + a.y0 - area.y0) as usize + row) * area.width() + (x + a.x0 - area.x0) as usize;
                let dst = &mut values[pos..pos + a.width()];
                for (v, &c) in dst.iter_mut().zip(drawn) {
                    *v = if separate { (*v + c).min(1.) } else { *v + (1. - *v) * c };
                }
            }
        }
        Ok(values)
    }
}

impl Strip {
    /// Que otro hilo vaya calculando su tinta mientras se interpreta lo que sigue. Solo dibuja los sellos que estrena: los
    /// demás son del encargo de otra cadena, y a la vez los harían dos.
    pub(super) fn start(&self, stamps: &Stamps, beside: &gr_base::pool::Queue<crate::interp::Errand>) {
        if self.price > ERRAND || self.seen == 0 {
            return;
        }
        let (ink, fresh, ahead) = (self.ink.clone(), self.fresh.clone(), stamps.ahead.clone());
        beside.push(Box::new(move |_| {
            for s in fresh.iter().take_while(|_| ahead.load(Relaxed) < MOST_AHEAD) {
                s.values();
                ahead.fetch_add(s.spent.load(Relaxed), Relaxed);
            }
            if ink.placements.iter().all(|p| p.3.values.0.get().is_some()) {
                ink.values();
            }
        }));
    }

    fn look(&mut self, visible: IRect) {
        let r = self.area.intersect(visible);
        self.seen = (r.width() * r.height()) as u64;
    }

    /// Puede repetirse en otros renglones: los sellos los paga la primera que se ve.
    pub(super) fn emit(
        &mut self,
        orders: &mut Vec<Order>,
        gs: &crate::GState,
        budget: &Budget,
        baseline: i32,
        visible: IRect,
    ) -> Result<()> {
        budget.take(size_of::<Order>() as u64)?;
        let area = &mut self.area;
        area.y0 += baseline - self.baseline;
        area.y1 += baseline - self.baseline;
        self.baseline = baseline;
        self.look(visible);
        let strip = self.clone();
        if self.seen > 0 {
            self.fresh.clear();
        }
        let area = strip.area;
        let mut path = Path::new();
        path.rect(area.x0.into(), area.y0.into(), area.width() as f64, area.height() as f64);
        orders.push(Order {
            tints: None,
            path: Arc::new(path),
            shape: Shape::Fill(FillRule::NonZero),
            ctm: Matrix::IDENTITY,
            paint: Arc::new(Mask { strip, ink: gs.fill.paint.clone() }),
            blend: Blend {
                mode: gs.blend,
                alpha: gs.alpha_fill,
                shape_alpha: gs.alpha_is_shape,
                smask: gs.smask.clone(),
            },
            clip: gs.clip,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lo que cuesta una letra depende de cuántas aristas salen de sus curvas y de cuánto se cruzan, no de sus operadores.
    #[test]
    fn price_follows_edges_and_crossings() {
        // Curvas que van de un lado a otro de una caja de 27 píxeles, con los puntos de control a `wild`.
        let draw = |n: usize, wild: f64| {
            let mut p = Path::new();
            p.move_to(Point::default());
            for i in 0..n {
                let (x, y) = ((i % 30) as f64 * 30., (i % 2) as f64 * wild);
                p.curve_to(Point { x, y: y + wild }, Point { x: x + 30., y: -wild }, Point { x: x + 30., y });
            }
            price(&p, &Matrix::new(0.03, 0., 0., 0.03, 5., 5.), 1.)
        };
        assert!(draw(30, 0.1) < 30 * 300);
        assert!(draw(30, 500.) > 20 * draw(30, 0.1));
        assert!(draw(1000, 0.1) > 2 * 30 * draw(30, 0.1));
        assert!(draw(1000, 500.) > 1000 * 45 * HEAVY as u64);
    }

    /// Los sellos de una línea los saca un solo hilo; los de toda la página se reparten.
    #[test]
    fn stamps_pay_for_the_busiest_rows() {
        let paid = |y: fn(i32) -> i32| {
            let (mut s, budget) = (Stamps::default(), Budget::new(0, 1 << 20));
            (0..100).for_each(|i| s.pay(y(i), 100, &budget).unwrap());
            budget.used().1
        };
        assert_eq!((paid(|_| 70), paid(|i| 64 * i)), (10_000, 2500));
    }

    #[test]
    fn exact_subpixel_ink_and_translation() {
        let mut p = Path::new();
        p.rect(0., 0., 1., 1.);
        let letter = Arc::new(Letter { path: Arc::new(p), price: 0, flat: OnceLock::new() });
        let stamp = Stamp::new((0, 0, 0), letter, Matrix::new(0.5, 0., 0., 0.25, 0.875, 0.5)).unwrap();
        assert_eq!(stamp.values(), [0.03125, 0.09375]);
        let mut orders = vec![];
        stamp.spent.store(100, Relaxed); // como si costara
        let stamp = Arc::new(stamp);
        let run = Run {
            placements: vec![(10, 20, 0., stamp.clone())],
            area: Some(IRect::new(10, 20, 12, 21)),
            samples: 2,
            fresh: vec![stamp],
            price: 0,
        };
        let budget = Budget::new(1 << 20, 10000);
        // Solo se ve la segunda columna.
        let (visible, gs) = (IRect::new(11, 0, 99, 99), crate::GState::new(Matrix::IDENTITY));
        let mut strip = run.finish(&mut Stamps::default(), visible, &budget, 0).unwrap().unwrap();
        strip.emit(&mut orders, &gs, &budget, 0, visible).unwrap();
        let mut out = [[0.; 4]; 2];
        orders[0].paint.row(10, 20, &mut out);
        assert_eq!([out[0][3], out[1][3]], [0.03125, 0.09375]);
        assert_eq!(orders[0].paint.cost(), 8 + 100);
    }
}
