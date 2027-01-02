//! Mosaicos (PatternType 1, §8.7.3). `scn` solo apunta el patrón; la celda se interpreta cuando una figura
//! la enseña, y de una de tres maneras:
//!
//! - **Casilla a casilla**, sobre la cinta de quien pinta y recortada a la figura: el contenido se ejecuta
//!   en cada casilla que se ve, y lo que no se ve se descarta por su caja. Es lo exacto cuando hay pocas, y
//!   lo único posible cuando la casilla es mayor que cualquier textura.
//! - **Casillas pegadas** (`joined`), si además parten el plano y sus bordes caen a medio píxel: lo mismo en una
//!   superficie aparte, para que por la costura no asome el fondo.
//! - **Textura** de un periodo (texture.rs), que es una `Paint` más. Se interpreta en su propia rejilla, así
//!   que no depende del giro ni del sitio: una por (patrón, tamaño, color) para todos los usos. Dentro de
//!   ella, los mosaicos de la celda son a su vez texturas: 42 pisos con dos hijos son 84 texturas pequeñas.
//!   Con modos de fusión, una por figura (`layered`), porque tienen que ver la página.
//!
//! Y si la celda se llena con otros mosaicos y todo es liso y opaco, ninguna de las tres: a puntos (dots.rs).
use crate::group::{PeriodKey, covers, numbers};
use crate::interp::Interp;
use crate::state::GState;
use crate::tape::{Blend, Clip, Mark, Order, Shape, Tape};
use crate::texture::{Placed, STRIPS, Strips, Texture, side};
use gr_base::{Budget, Error, FillRule, Matrix, Paint, Path, Point, Rect, Result, Rgba, Solid};
use gr_doc::{Dict, Obj, Stream};
use std::sync::{Arc, OnceLock};

#[path = "dots.rs"]
pub(crate) mod dots;

/// Órdenes y recortes, como mucho, para rellenar una figura casilla a casilla habiendo textura posible.
const REPEAT: usize = 16384;
/// Casillas con las que ni se prueba.
const MAX_TILES: f64 = 4096.0;
/// Casillas dibujadas dentro de otras casillas antes de pasarse a las texturas: con dos hijos por piso y
/// todos a la vista, cada piso dobla las del anterior.
const MAX_NESTED: usize = 256;
/// Texturas en que se parte, como mucho, una celda con modos de fusión.
const MAX_LAYERS: usize = 32;
/// Trabajo de una página en las que pasan de una por figura, y lo que cuenta cada una aparte de sus píxeles. Agotado, ya no
/// se parte ninguna celda.
const MAX_EXTRA: u64 = 4_000_000_000;
const EXTRA: u64 = MAX_EXTRA >> 16;
/// Lado mayor de la textura de un periodo.
const MAX_SIDE: f64 = 2048.0;
/// Muestras por píxel y eje. Dentro de otra textura, que ya va fina, bastan menos.
const DENSITY: (usize, usize) = (16, 2);
/// Con menos muestras por píxel que estas, mejor casilla a casilla.
const COARSE: (f64, f64) = (8.0, 1.0);
/// Píxeles desde los que unas casillas pegadas se dibujan por franjas.
const STRIPED: usize = 1 << 16;
/// Memoria de todas las texturas de una página.
const MAX_TEXTURES: u64 = 256 << 20;
/// Y, aparte, la de sus formas: no pueden quitarle el sitio a una pintura.
const MAX_FORMS: u64 = MAX_TEXTURES / 2;
/// Trabajo para dibujar una textura (celdas solapadas incluidas).
pub(crate) const MAX_TEXTURE_WORK: u64 = 1 << 32;

/// Lo que comparten las texturas de una página: el tope de memoria, lo que pesan las que se dibujan por franjas
/// ([`Prepared::weight`](crate::tape::Prepared::weight)) y las filas de las bandas de la página, cuando se sepan.
pub(crate) struct Shared {
    pub(crate) mem: Budget,
    pub(crate) forms: Budget,
    pub(crate) weight: std::sync::atomic::AtomicUsize,
    pub(crate) rows: std::sync::atomic::AtomicI32,
    pub(crate) failed: OnceLock<Error>,
}

impl Default for Shared {
    fn default() -> Self {
        Shared {
            mem: Budget::new(MAX_TEXTURES, u64::MAX),
            forms: Budget::new(MAX_FORMS, u64::MAX),
            weight: Default::default(),
            rows: Default::default(),
            failed: OnceLock::new(),
        }
    }
}

/// Presupuesto de trabajo de una textura.
pub(crate) fn texture_work() -> Budget {
    Budget::new(u64::MAX, MAX_TEXTURE_WORK)
}

pub(crate) struct Tiling {
    stream: Arc<Stream>,
    /// Los recursos de quien lo usa, si el patrón no trae los suyos.
    res: Arc<Dict>,
    /// Sin color propio (PaintType 2), el que acompaña al nombre.
    color: Option<[f32; 3]>,
    /// Espacio del patrón → píxeles, y al revés.
    m: Matrix,
    inv: Matrix,
    bbox: Rect,
    /// /XStep y /YStep, positivos: la retícula es la misma con cualquier signo.
    step: [f64; 2],
    /// La pintura, cuando hace falta como tal: `Interp::ready`.
    paint: OnceLock<Placed>,
    /// Y su forma, si no es la alfa de `paint` y cabe: la pide un grupo knockout.
    form: OnceLock<Option<Placed>>,
}

impl Tiling {
    /// Deja puesta la pintura, o su forma.
    fn place(&self, p: Option<Placed>, form: bool) {
        if form {
            _ = self.form.set(p);
        } else if let Some(p) = p {
            _ = self.paint.set(p);
        }
    }

    /// Las casillas parten el plano: cada una llega justo hasta la siguiente.
    fn tight(&self) -> bool {
        let same = |a: f64, b: f64| (a - b).abs() <= 1e-6 * b;
        same(self.bbox.x1 - self.bbox.x0, self.step[0]) && same(self.bbox.y1 - self.bbox.y0, self.step[1])
    }

    /// Los bordes de las casillas caen entre píxeles.
    fn aligned(&self) -> bool {
        let whole = |v: f64| (v - v.round()).abs() < 1e-3;
        let o = self.m.apply(pt(self.bbox.x0, self.bbox.y0));
        let (u, v) = (self.m.apply_vec(pt(self.step[0], 0.0)), self.m.apply_vec(pt(0.0, self.step[1])));
        [o.x, o.y, u.x, u.y, v.x, v.y].into_iter().all(whole) && (u.x == 0.0 || u.y == 0.0)
    }
}

fn pt(x: f64, y: f64) -> Point {
    Point { x, y }
}

fn shift(v: Point) -> Matrix {
    Matrix::new(1.0, 0.0, 0.0, 1.0, v.x, v.y)
}

/// Casillas `i` cuya caja `[b0, b1] + i·step` toca el intervalo abierto `(lo, hi)`.
fn cells(lo: f64, hi: f64, b0: f64, b1: f64, step: f64) -> (f64, f64) {
    (((lo - b1) / step).floor() + 1.0, ((hi - b0) / step).ceil() - 1.0)
}

impl Paint for Tiling {
    fn row(&self, x: i32, y: i32, out: &mut [Rgba]) {
        match self.paint.get() {
            Some(p) => p.row(x, y, out),
            None => out.fill([0.0; 4]),
        }
    }

    fn solid(&self) -> Option<Rgba> {
        self.paint.get()?.solid()
    }

    fn opaque(&self) -> bool {
        self.paint.get().is_some_and(|p| p.opaque())
    }

    fn cost(&self) -> u64 {
        self.paint.get().map_or(0, |p| p.cost())
    }

    fn shape(&self, x: i32, y: i32, out: &mut [Rgba]) -> bool {
        let Some(Some(form)) = self.form.get() else { return false };
        form.row(x, y, out);
        true
    }
}

/// ¿Es `paint` este mosaico? Lo deja de ser en cuanto otro operador de color cambia la tinta.
pub(crate) fn same(paint: &Arc<dyn Paint>, tiling: &Arc<Tiling>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(paint), Arc::as_ptr(tiling))
}

/// Operadores de color: dentro de la celda de un mosaico sin color propio (PaintType 2) no hacen nada.
pub(crate) fn sets_color(op: &[u8]) -> bool {
    matches!(op, b"g" | b"G" | b"rg" | b"RG" | b"k" | b"K" | b"cs" | b"CS" | b"sc" | b"SC" | b"scn" | b"SCN" | b"sh")
}

/// Figura que se rellena con un mosaico.
pub(crate) struct Figure<'a> {
    pub(crate) path: &'a Arc<Path>,
    pub(crate) rule: FillRule,
    pub(crate) ctm: Matrix,
    pub(crate) alpha: f32,
}

impl Interp<'_> {
    /// `scn`/`SCN` con un nombre: si es un mosaico de /Pattern, queda como tinta y devuelve `true`.
    pub(crate) fn pattern(&mut self, op: &[u8], ops: &[Obj], res: &Dict) -> Result<bool> {
        if !matches!(ops.last(), Some(Obj::Name(_))) {
            return Ok(false);
        }
        let Some(Obj::Stream(s)) = self.resource(res, b"Pattern", ops)? else { return Ok(false) };
        if self.doc.at(&s.dict, b"PatternType")?.as_int() != Some(1) {
            return Ok(false);
        }
        // Sin color propio: los números de delante, en el espacio que acompaña a /Pattern en `cs`.
        let color = (self.doc.at(&s.dict, b"PaintType")?.as_int() == Some(2)).then(|| {
            let c: Vec<f64> = ops.iter().filter_map(Obj::as_f64).collect();
            let ink = if op[0] == b'S' { &self.gs.stroke } else { &self.gs.fill };
            ink.space.rgb(&c).unwrap_or_default()
        });
        let h = self.gs.home;
        let key = (s.id.num, [h.a, h.b, h.c, h.d, h.e, h.f].map(f64::to_bits), color.map(|c| c.map(f32::to_bits)));
        let tiling = match self.fx.tilings.get(&key) {
            Some(t) => t.clone(),
            None => {
                let t = Arc::new(self.tiling(s, res, color)?);
                self.fx.tilings.insert(key, t.clone());
                t
            }
        };
        let gs = &mut self.gs;
        if op[0] == b'S' {
            gs.stroke.shading = None;
            gs.stroke.tints = None;
            (gs.stroke.paint, gs.stroke_tiling) = (tiling.clone(), Some(tiling));
        } else {
            gs.fill.shading = None;
            gs.fill.tints = None;
            (gs.fill.paint, gs.fill_tiling) = (tiling.clone(), Some(tiling));
        }
        Ok(true)
    }

    fn tiling(&mut self, stream: Arc<Stream>, res: &Dict, color: Option<[f32; 3]>) -> Result<Tiling> {
        self.budget.take(size_of::<Tiling>() as u64 + 128)?;
        let d = &stream.dict;
        let list = |key: &[u8]| numbers(self.doc, d, key);
        let step = |key: &[u8]| Ok::<_, Error>(self.doc.at(d, key)?.as_f64().map_or(f64::NAN, f64::abs));
        let matrix = <[f64; 6]>::try_from(list(b"Matrix")?).ok().filter(|m| m.iter().all(|v| v.is_finite()));
        let m = matrix.map_or(Matrix::IDENTITY, |[a, b, c, d, e, f]| Matrix::new(a, b, c, d, e, f)).then(&self.gs.home);
        let bbox = <[f64; 4]>::try_from(list(b"BBox")?).ok().filter(|b| b.iter().all(|v| v.is_finite()));
        let step = [step(b"XStep")?, step(b"YStep")?];
        let own = self.doc.at(d, b"Resources")?.as_dict().is_some();
        let res = Arc::new(if own { Dict::default() } else { res.clone() });
        // Sin caja, sin pasos o con una matriz que lo aplasta todo, el mosaico no pinta nada.
        let (bbox, m, inv, step) = match (bbox, m.invert()) {
            (Some([x0, y0, x1, y1]), Some(inv)) if step.iter().all(|s| s.is_finite() && *s > 0.0) => {
                (Rect { x0: x0.min(x1), y0: y0.min(y1), x1: x0.max(x1), y1: y0.max(y1) }, m, inv, step)
            }
            _ => (Rect::EMPTY, Matrix::IDENTITY, Matrix::IDENTITY, [1.0; 2]),
        };
        Ok(Tiling { stream, res, color, m, inv, bbox, step, paint: OnceLock::new(), form: OnceLock::new() })
    }

    /// Tamaño del periodo en píxeles y muestras por píxel que pide esta superficie.
    fn period(&self, t: &Tiling) -> (f64, f64) {
        let long = |v: Point| v.x.hypot(v.y);
        (long(t.m.apply_vec(pt(t.step[0], 0.0))), long(t.m.apply_vec(pt(0.0, t.step[1]))))
    }

    /// Deja listas como `Paint` las tintas vigentes que sean mosaicos, para quien no sabe repetir casillas.
    pub(crate) fn ready(&mut self) -> Result<()> {
        let gs = &self.gs;
        let inks = [(&gs.fill.paint, &gs.fill_tiling), (&gs.stroke.paint, &gs.stroke_tiling)];
        let used = inks.map(|(paint, t)| t.clone().filter(|t| same(paint, t)));
        used.into_iter().flatten().try_for_each(|t| self.resolve(&t))
    }

    /// Deja de interpretar una celda para mirarla a puntos en cuanto lleva algo que no vale. Las texturas y las máscaras que
    /// guardaría para otros usos tendrían los mosaicos sin resolver, y las imágenes y los sombreados se leerían dos veces.
    pub(crate) fn no_dots(&self) -> Result<()> {
        if self.fx.dots.open.is_some() { Err(Error::Limit("mosaico a puntos")) } else { Ok(()) }
    }

    /// La textura de `t`, compartida con los demás usos del mismo patrón a un tamaño parecido.
    fn resolve(&mut self, t: &Tiling) -> Result<()> {
        self.no_dots()?;
        if t.paint.get().is_none() && !t.bbox.is_empty() {
            self.texture(t, false)?;
        }
        if self.shaped() && t.form.get().is_none() && !t.bbox.is_empty() {
            self.texture(t, true)?;
        }
        Ok(())
    }

    /// Solo para periodos que no caben: unión de las casillas que puede tocar cada relleno.
    /// Se sigue dibujando la cinta entera por casilla, en su orden original, con sus recortes.
    fn occupied(&self, tape: &Tape, (w, h): (usize, usize), [i0, i1, j0, j1]: [f64; 4]) -> Result<Vec<Matrix>> {
        const LIMIT: Error = Error::Limit("celdas solapadas");
        let (w, h) = (w as f64, h as f64);
        let mut offsets = Vec::new();
        for order in &tape.orders {
            if !matches!(order.shape, Shape::Fill(_)) {
                return Err(LIMIT);
            }
            self.budget.work(8 * order.path.len() as u64 + 64)?;
            let r = order.path.bounds().transform(&order.ctm);
            if r.is_empty() {
                continue;
            }
            let (a, b) = cells(0., w, r.x0, r.x1, w);
            let (c, d) = cells(0., h, r.y0, r.y1, h);
            // Índices enteros que f64 todavía distingue de sus vecinos.
            if [a, b, c, d].iter().any(|v| !v.is_finite() || v.abs() >= (1u64 << 52) as f64) {
                return Err(LIMIT);
            }
            let (x, y) = (a.max(i0), c.max(j0));
            let (nx, ny) = ((b.min(i1) - x + 1.) as usize, (d.min(j1) - y + 1.) as usize);
            if nx == 0 || ny == 0 {
                continue;
            }
            let count = nx.saturating_mul(ny);
            if count > REPEAT - offsets.len() {
                return Err(LIMIT);
            }
            self.budget.work(64 * count as u64)?;
            offsets.try_reserve(count).map_err(|_| LIMIT)?;
            for j in 0..ny {
                for i in 0..nx {
                    offsets.push((y as i64 + j as i64, x as i64 + i as i64));
                }
            }
        }
        offsets.sort_unstable();
        offsets.dedup();
        // La cinta completa (también sus recortes) se prepara por desplazamiento.
        let each = tape.orders.len() + tape.clips.len() + tape.marks.len();
        if each.saturating_mul(offsets.len()) > 1 << 20 {
            return Err(LIMIT);
        }
        Ok(offsets.into_iter().map(|(j, i)| shift(pt(i as f64 * w, j as f64 * h))).collect())
    }

    /// Muestras por píxel de la textura de un periodo, del espacio del patrón a ellas, y con qué se recuerda.
    fn sheet(&self, t: &Tiling, form: bool) -> (usize, Matrix, PeriodKey) {
        let density = if self.fx.inside { DENSITY.1 } else { DENSITY.0 };
        let (px, py) = self.period(t);
        let (w, h) = (side(px * density as f64, MAX_SIDE), side(py * density as f64, MAX_SIDE));
        // La rejilla empieza en la esquina de /BBox: con el paso igual a la caja, que es lo corriente, los
        // bordes de las celdas caen entre muestras y no dejan costura.
        let (kx, ky) = (w as f64 / t.step[0], h as f64 / t.step[1]);
        let grid = Matrix::new(kx, 0.0, 0.0, ky, -t.bbox.x0 * kx, -t.bbox.y0 * ky);
        (density, grid, (t.stream.id.num, w, h, t.color.map(|c| c.map(f32::to_bits)), form))
    }

    /// Una celda con modos de fusión tiene que ver la página. Si las casillas no se pisan, pintarlas una a una es pintar
    /// cada figura en todas a la vez: una textura por figura, sin costuras y sin que importe cuántas casillas sean.
    /// `false`: no es de esas, y si no funde nada su textura ya queda hecha.
    fn layered(&mut self, t: &Tiling, figure: &Figure) -> Result<bool> {
        let within = |a: f64, b: f64| a <= b * (1.0 + 1e-6);
        if self.shaped()
            || self.fx.knockout
            || !within(t.bbox.x1 - t.bbox.x0, t.step[0])
            || !within(t.bbox.y1 - t.bbox.y0, t.step[1])
        {
            return Ok(false);
        }
        let (density, grid, key) = self.sheet(t, false);
        let layers = match self.fx.layers.get(&key) {
            Some(x) => x.clone(),
            None => {
                let x = match self.layers(t, &grid, key) {
                    Err(Error::Limit(_)) => None,
                    x => x?.map(Arc::new),
                };
                self.fx.layers.insert(key, x.clone());
                x
            }
        };
        let Some(layers) = layers else { return Ok(false) };
        let paints: Vec<_> = layers
            .iter()
            .map(|(texture, blend)| (Placed::new(texture.clone(), &t.inv.then(&grid), true, density, true), blend))
            .collect();
        let seen = figure.path.bounds().transform(&figure.ctm).pixels(self.visible());
        let area = (seen.width() * seen.height()) as u64;
        let extra = paints.iter().skip(1).map(|(p, _)| area.saturating_mul(p.cost()).saturating_add(EXTRA));
        let extra = extra.fold(self.fx.extra, u64::saturating_add);
        if extra > MAX_EXTRA {
            return Ok(false);
        }
        self.fx.extra = extra;
        let gs = &self.gs;
        let blend =
            Blend { mode: gs.blend, alpha: figure.alpha, shape_alpha: gs.alpha_is_shape, smask: gs.smask.clone() };
        let group = if blend.plain() { None } else { Some(self.begin_group(false, false, blend)?) };
        for (paint, blend) in paints {
            self.budget.take(size_of::<Order>() as u64 + 256)?;
            self.tape.orders.push(Order {
                tints: None,
                path: figure.path.clone(),
                shape: Shape::Fill(figure.rule),
                ctm: figure.ctm,
                paint: Arc::new(paint),
                blend: blend.clone(),
                clip: self.gs.clip,
            });
        }
        self.end_group(group);
        Ok(true)
    }

    /// Las figuras de la celda, cada una en su textura y con su modo. Las seguidas sin modo van juntas.
    fn layers(&mut self, t: &Tiling, grid: &Matrix, key: PeriodKey) -> Result<Option<crate::group::Layers>> {
        let size = (key.1, key.2);
        let tape = self.cell(t, grid)?;
        if tape.blends().all(|b| b.mode == gr_comp::Mode::Normal) {
            if !self.fx.periods.contains_key(&key) {
                let texture = self.drawn(tape, size, &[Matrix::IDENTITY], false)?;
                self.fx.periods.insert(key, texture);
            }
            return Ok(None);
        }
        let normal = |o: &Order| o.blend.mode == gr_comp::Mode::Normal;
        // Una máscara estaría en coordenadas de la textura.
        if tape.marks.iter().any(|m| !matches!(m.1, Mark::Skip))
            || tape.orders.iter().any(|o| o.blend.smask.is_some())
            || tape.orders.chunk_by(|a, b| normal(a) && normal(b)).count() > MAX_LAYERS
        {
            return Ok(None);
        }
        let mut layers = Vec::new();
        for run in tape.orders.chunk_by(|a, b| normal(a) && normal(b)) {
            let mut orders = run.to_vec();
            let blend =
                if normal(&run[0]) { Blend::NORMAL } else { std::mem::replace(&mut orders[0].blend, Blend::NORMAL) };
            let one =
                Tape { orders, clips: tape.clips.clone(), pixel: tape.pixel, points: tape.points, ..Tape::default() };
            let Some(texture) = self.drawn(one, size, &[Matrix::IDENTITY], false)? else { return Ok(None) };
            layers.push((texture, blend));
        }
        Ok(Some(layers))
    }

    /// Deja lista la pintura de `t`, o su forma.
    fn texture(&mut self, t: &Tiling, form: bool) -> Result<()> {
        let (px, py) = self.period(t);
        let coarse = if self.fx.inside { COARSE.1 } else { COARSE.0 };
        if px.max(py) * coarse > MAX_SIDE && self.page_pattern(t, form)? {
            return Ok(());
        }
        let (density, grid, key) = self.sheet(t, form);
        let (w, h) = (key.1, key.2);
        let [sx, sy] = t.step;
        let texture = match self.fx.periods.get(&key) {
            Some(x) => x.clone(),
            None => {
                let (i0, i1) = cells(0.0, sx, 0.0, t.bbox.x1 - t.bbox.x0, sx);
                let (j0, j1) = cells(0.0, sy, 0.0, t.bbox.y1 - t.bbox.y0, sy);
                let tiles = (i1 - i0 + 1.0) * (j1 - j0 + 1.0);
                if !tiles.is_finite() || tiles < 1. {
                    return Err(Error::Limit("celdas solapadas"));
                }
                let tape = self.cell(t, &grid)?;
                // Con más de FEW copias Texture::draw hace una sola banda y Tape::draw
                // cobra por lo menos PIXEL por muestra y copia, aunque no se vea nada.
                let cost = tiles * (w * h) as f64 * crate::tape::PIXEL as f64;
                let left = crate::MAX_WORK.saturating_sub(self.budget.used().1);
                let shifts = if tiles >= 1e6 || (tiles > crate::texture::FEW as f64 && cost > left as f64) {
                    self.occupied(&tape, (w, h), [i0, i1, j0, j1])?
                } else {
                    let nx = (i1 - i0 + 1.0) as usize;
                    (0..tiles as usize)
                        .map(|n| (n % nx, n / nx))
                        .map(|(i, j)| shift(pt((i0 + i as f64) * w as f64, (j0 + j as f64) * h as f64)))
                        .collect()
                };
                let x = self.drawn(tape, (w, h), &shifts, form)?;
                self.fx.periods.insert(key, x.clone());
                x
            }
        };
        t.place(texture.map(|x| Placed::new(x, &t.inv.then(&grid), true, density, true)), form);
        Ok(())
    }

    /// La textura de `tape`, o la de su forma: `None` si es la alfa de la pintura, o si no cabe y se toma por ella.
    fn drawn(&self, tape: Tape, size: (usize, usize), shifts: &[Matrix], form: bool) -> Result<Option<Arc<Texture>>> {
        let shared = &self.fx.shared;
        if !form {
            return Ok(Some(Arc::new(Texture::draw(&tape, size, shifts, 1, None, &shared.mem, self.budget)?)));
        }
        let Some(tape) = tape.bare() else { return Ok(None) };
        match Texture::draw(&tape, size, shifts, 1, None, &shared.forms, self.budget) {
            Ok(x) => Ok(Some(Arc::new(x))),
            Err(Error::Limit(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Un periodo enorme no cabe a resolución útil. La pintura se comparte entre recortes,
    /// así que se dibujan las casillas de toda la superficie de destino.
    fn page_pattern(&mut self, t: &Tiling, form: bool) -> Result<bool> {
        let Some(page) = self.fx.page else { return Ok(false) };
        let (x, y) = (page.x0.floor(), page.y0.floor());
        let (w, h) = ((page.x1.ceil() - x) as usize, (page.y1.ceil() - y) as usize);
        if w == 0 || h == 0 || w.saturating_mul(h) > (MAX_TEXTURES / 8) as usize {
            return Ok(false);
        }
        let r = page.transform(&t.inv);
        let (i0, i1) = cells(r.x0, r.x1, t.bbox.x0, t.bbox.x1, t.step[0]);
        let (j0, j1) = cells(r.y0, r.y1, t.bbox.y0, t.bbox.y1, t.step[1]);
        let (nx, ny) = ((i1 - i0 + 1.) as usize, (j1 - j0 + 1.) as usize);
        if nx == 0 || ny == 0 || nx.saturating_mul(ny) > REPEAT {
            return Ok(false);
        }
        let area = Rect { x0: 0., y0: 0., x1: w as f64, y1: h as f64 };
        let tape = self.aside(Matrix::IDENTITY, Some(area), |it| {
            for j in 0..ny {
                for i in 0..nx {
                    let v = t.m.apply_vec(pt((i0 + i as f64) * t.step[0], (j0 + j as f64) * t.step[1]));
                    it.tile_run(t, pt(v.x - x, v.y - y), None)?;
                }
            }
            Ok(())
        })?;
        let tex = match self.drawn(tape, (w, h), &[Matrix::IDENTITY], form) {
            Ok(tex) => tex,
            Err(Error::Limit(_)) => return Ok(false),
            Err(e) => return Err(e),
        };
        t.place(tex.map(|tex| Placed::new(tex, &shift(pt(-x, -y)), false, 1, false)), form);
        Ok(true)
    }

    /// La celda interpretada aparte, con `place` del espacio del patrón a muestras de una textura.
    fn cell(&mut self, t: &Tiling, place: &Matrix) -> Result<Tape> {
        // Sus copias caen en cualquier parte: se ve todo lo que deja ver /BBox.
        self.aside(*place, Some(t.bbox.transform(place)), |it| {
            let zoom = (place.det() / t.m.det()).abs().sqrt();
            it.tape.pixel = Some(it.tape.pixel.unwrap_or(1.) * zoom);
            it.color_cell(t);
            it.form_on(&t.stream, &t.res, Some(*place))
        })
    }

    /// Sin color propio, la celda pinta todo con el que acompaña al nombre.
    fn color_cell(&mut self, t: &Tiling) {
        if let Some([r, g, b]) = t.color {
            let paint: Arc<dyn Paint> = Arc::new(Solid([r, g, b, 1.0]));
            (self.gs.fill.tints, self.gs.stroke.tints) = (None, None);
            (self.gs.fill.paint, self.gs.stroke.paint) = (paint.clone(), paint);
        }
        self.fx.uncolored = t.color.is_some();
    }

    /// Relleno con mosaico casilla a casilla: `true` si ya está pintado. Si no, la tinta queda lista como `Paint`.
    pub(crate) fn tile_fill(&mut self, path: &Arc<Path>, rule: FillRule) -> Result<bool> {
        let gs = &self.gs;
        let Some(t) = gs.fill_tiling.clone().filter(|t| same(&gs.fill.paint, t)) else { return Ok(false) };
        if let Some(open) = &mut self.fx.dots.open {
            open.push(t);
            return Ok(false);
        }
        let figure = Figure { path, rule, ctm: gs.ctm, alpha: gs.alpha_fill };
        self.tile(&t, figure)
    }

    /// Como `tile_fill`, con la tinta y el contorno de un trazo continuo.
    pub(crate) fn tile_stroke(&mut self, path: &Path, style: &gr_raster::StrokeStyle) -> Result<bool> {
        let gs = &self.gs;
        let Some(t) = gs.stroke_tiling.clone().filter(|t| same(&gs.stroke.paint, t)) else { return Ok(false) };
        if let Some(open) = &mut self.fx.dots.open {
            open.push(t);
            return Ok(false);
        }
        if !style.dash.is_empty() || style.width <= 0.0 {
            return self.resolve(&t).map(|()| false);
        }
        gr_raster::spent(); // lo de otros no es de esta
        let outline = Arc::new(gr_raster::stroke_outline(path, style, &gs.ctm, self.visible())?);
        self.budget.work(gr_raster::spent())?;
        let alpha = gs.alpha_stroke;
        self.tile(&t, Figure { path: &outline, rule: FillRule::NonZero, ctm: Matrix::IDENTITY, alpha })
    }

    /// Sin fin de época a medias: `tile_cells` guarda posiciones de la cinta para deshacer la primera casilla, y
    /// un vaciado las dejaría sin sentido. Lo que se repite tiene su propio tope.
    fn tile(&mut self, t: &Arc<Tiling>, figure: Figure) -> Result<bool> {
        let direct = std::mem::take(&mut self.tape.direct);
        let r = self.tile_cells(t, figure);
        self.tape.direct = direct;
        r
    }

    fn tile_cells(&mut self, t: &Arc<Tiling>, figure: Figure) -> Result<bool> {
        // Casillas que toca la figura (lo que se ve de ella), en la retícula del patrón.
        let visible = self.visible();
        let seen = figure.path.bounds().transform(&figure.ctm).pixels(visible);
        if seen.is_empty() || t.bbox.is_empty() {
            return Ok(true);
        }
        if let Some(paint) = self.dots(t, seen)? {
            self.fill_figure(&figure, paint)?;
            return Ok(true);
        }
        let seen = Rect { x0: seen.x0 as f64, y0: seen.y0 as f64, x1: seen.x1 as f64, y1: seen.y1 as f64 };
        let r = seen.transform(&t.inv);
        // `seen` va por píxeles enteros. Con giro, la figura que llena justo una casilla parecería tocar ocho más: se
        // mira la figura en el espacio del patrón, y lo que no asoma ni 1/64 de píxel no cuenta.
        let own = figure.path.transform(&figure.ctm.then(&t.inv)).bounds();
        let (px, py) = self.period(t);
        let ex = (t.step[0] / px / 64.0).min((own.x1 - own.x0) / 4.0);
        let ey = (t.step[1] / py / 64.0).min((own.y1 - own.y0) / 4.0);
        let (i0, i1) = cells(r.x0.max(own.x0 + ex), r.x1.min(own.x1 - ex), t.bbox.x0, t.bbox.x1, t.step[0]);
        let (j0, j1) = cells(r.y0.max(own.y0 + ey), r.y1.min(own.y1 - ey), t.bbox.y0, t.bbox.y1, t.step[1]);
        let tiles = (i1 - i0 + 1.0).max(0.0) * (j1 - j0 + 1.0).max(0.0);
        let coarse = if self.fx.inside { COARSE.1 } else { COARSE.0 };
        let textured = px.max(py) * coarse <= MAX_SIDE * (1.0 + 1e-6);
        // Con giro, los bordes que comparten dos casillas caen a medio píxel y dejarían costura.
        let turned = (t.m.a != 0.0 || t.m.d != 0.0) && (t.m.b != 0.0 || t.m.c != 0.0);
        let few = tiles <= if turned { 4.0 } else { MAX_TILES } && self.fx.nested < MAX_NESTED;
        // Dentro de una textura, repetirlas daría a la de fuera demasiadas figuras que separar.
        let whole = few && (t.aligned() && !self.fx.inside || !self.cell_blends(&t.stream)?);
        if textured && tiles > 1.0 && !whole && self.layered(t, &figure)? {
            return Ok(true);
        }
        // Una comparación que también descarta lo que no sea un número.
        if tiles.partial_cmp(&(REPEAT as f64)).is_none_or(|o| o.is_gt())
            || (textured && !few && (self.fx.nested >= REPEAT || !self.cell_blends(&t.stream)?))
        {
            return self.resolve(t).map(|()| false);
        }
        if self.fx.nested > REPEAT {
            return Err(Error::Limit("mosaicos anidados")); // ni caben en una textura ni se acaban
        }
        if tiles > 1.0 && t.tight() && !t.aligned() && self.joined(t, &figure, [i0, i1, j0, j1], textured)? {
            return Ok(true);
        }
        let gs = &self.gs;
        // La celda es un grupo no aislado (§11.6.7): con opacidad, modo o máscara en la figura, se
        // devuelve entero con ellos; si no, sus órdenes se pintan tal cual.
        let blend =
            Blend { mode: gs.blend, alpha: figure.alpha, shape_alpha: gs.alpha_is_shape, smask: gs.smask.clone() };
        let parent = gs.clip;
        let tape = &self.tape;
        let before = (tape.orders.len(), tape.clips.len(), tape.marks.len(), self.on_tape(), self.fx.knockout);
        let stamped = self.stamped();
        let shaped = self.fx.shaped;
        let group =
            if blend.plain() && !self.fx.knockout { None } else { Some(self.begin_group(false, false, blend)?) };
        if !covers(figure.path, &figure.ctm, visible) {
            let ctm = std::mem::replace(&mut self.gs.ctm, figure.ctm);
            self.push_clip(figure.path.clone(), figure.rule)?;
            self.gs.ctm = ctm;
        }
        let clip = std::mem::replace(&mut self.gs.clip, parent);
        // Se cuentan: a 1e30, sumar uno no mueve la casilla.
        for j in 0..(j1 - j0 + 1.0) as usize {
            for i in 0..(i1 - i0 + 1.0) as usize {
                let v = pt((i0 + i as f64) * t.step[0], (j0 + j as f64) * t.step[1]);
                self.tile_run(t, t.m.apply_vec(v), clip)?;
                // La primera dice lo que cuestan: si son muchas y hay otra manera, se deshace.
                let tape = &self.tape;
                let each = tape.orders.len() - before.0 + tape.clips.len() - before.1 + tape.marks.len() - before.2;
                if (i, j) == (0, 0) && textured && each as f64 * tiles > REPEAT as f64 {
                    let tape = &mut self.tape;
                    tape.orders.truncate(before.0);
                    tape.clips.truncate(before.1);
                    tape.marks.truncate(before.2);
                    self.unwritten(stamped);
                    // Lo que no es de la cinta (cabeceras y contenido de los formularios de la celda) sigue ocupado.
                    self.budget.give(self.on_tape().saturating_sub(before.3));
                    self.fx.knockout = before.4;
                    self.fx.shaped = shaped;
                    return Ok(self.layered(t, &figure)? || self.resolve(t).map(|()| false)?);
                }
            }
        }
        if tiles > 1.0 && t.tight() && !t.aligned() {
            let joints = &mut self.tape.joints;
            while joints.last().is_some_and(|r| r.start >= before.0) {
                joints.pop(); // los de los mosaicos de la celda
            }
            joints.push(before.0..self.tape.orders.len());
        }
        self.end_group(group);
        Ok(true)
    }

    /// Casillas pegadas cuyos bordes caen a medio píxel: pintadas una tras otra, en ese píxel asomaría el fondo,
    /// porque ninguna de las dos lo tapa entero. Se dibujan aparte, a la resolución de la página, y se deshace lo
    /// que pierde ahí una casilla lisa. `false`: no caben, o son tantas órdenes que va mejor la textura del periodo.
    fn joined(&mut self, t: &Arc<Tiling>, figure: &Figure, [i0, i1, j0, j1]: [f64; 4], textured: bool) -> Result<bool> {
        let seen = figure.path.bounds().transform(&figure.ctm).pixels(self.visible());
        let (w, h) = (seen.width(), seen.height());
        let area = Rect { x0: 0.0, y0: 0.0, x1: w as f64, y1: h as f64 };
        let (inside, tiled) = (self.fx.inside, self.fx.tiled);
        let places: Vec<Point> = (0..=(j1 - j0) as usize)
            .flat_map(|j| (0..=(i1 - i0) as usize).map(move |i| (i0 + i as f64, j0 + j as f64)))
            .map(|(i, j)| t.m.apply_vec(pt(i * t.step[0], j * t.step[1])))
            .map(|v| pt(v.x - seen.x0 as f64, v.y - seen.y0 as f64))
            .collect();
        let mut fits = true;
        let tape = self.aside(Matrix::IDENTITY, Some(area), |it| {
            (it.fx.inside, it.fx.tiled) = (inside, tiled);
            for v in &places {
                it.tile_run(t, *v, None)?;
                let each = it.tape.orders.len() + it.tape.clips.len() + it.tape.marks.len();
                fits = !textured || each <= REPEAT;
                if !fits {
                    break;
                }
            }
            Ok(())
        })?;
        // Una celda con modos de fusión necesita ver el fondo que hay en la página, y la forma de una translúcida, si hace
        // falta, no sale de aquí.
        let shaped = self.shaped();
        let clear = |b: &Blend| shaped && !b.shape_alpha && (b.alpha != 1.0 || b.smask.is_some());
        if !fits || tape.blends().any(|b| b.mode != gr_comp::Mode::Normal || clear(b)) {
            return Ok(false);
        }
        // Lo mismo con casillas lisas: como cualquier relleno que llegue al borde, tapado por él y por /BBox.
        let mut path = Path::new();
        path.rect(t.bbox.x0, t.bbox.y0, t.bbox.x1 - t.bbox.x0, t.bbox.y1 - t.bbox.y0);
        let path = Arc::new(path);
        let mut plain = Tape::default();
        for (n, v) in places.iter().enumerate() {
            let ctm = t.m.then(&shift(*v));
            let bounds = t.bbox.transform(&ctm);
            plain.clips.push(Clip { path: path.clone(), rule: FillRule::NonZero, ctm, bounds, parent: None });
            plain.orders.push(Order {
                tints: None,
                path: path.clone(),
                shape: Shape::Fill(FillRule::NonZero),
                ctm,
                paint: Arc::new(Solid([1.0; 4])),
                blend: Blend::NORMAL,
                clip: Some(n as u32),
            });
        }
        let back = shift(pt(-seen.x0 as f64, -seen.y0 as f64));
        // Una grande no se guarda: se dibuja por franjas cuando la página la pinta.
        let page = self.fx.page.filter(|_| !inside && w * h >= STRIPED && self.fx.strips < STRIPS);
        let paint: Arc<dyn Paint> = if let Some(page) = page {
            self.fx.strips += 1;
            let (at, size) = ((seen.x0, seen.y0), (w as i32, h as i32));
            Arc::new(Strips::new((tape, plain), at, size, page.x1 as usize, self.fx.shared.clone(), self.budget)?)
        } else {
            let mem = &self.fx.shared.mem;
            let texture = match Texture::draw(&tape, (w, h), &[Matrix::IDENTITY], 1, Some(&plain), mem, self.budget) {
                Ok(t) => t,
                Err(Error::Limit(_)) => return Ok(false),
                Err(e) => return Err(e),
            };
            let mut paint = Placed::new(Arc::new(texture), &back, false, 1, false);
            paint.within = true; // `seen` es la caja de la figura
            Arc::new(paint)
        };
        self.fill_figure(figure, paint)?;
        Ok(true)
    }

    fn fill_figure(&mut self, figure: &Figure, paint: Arc<dyn Paint>) -> Result<()> {
        self.budget.take(size_of::<Order>() as u64 + 256)?;
        let gs = &self.gs;
        self.tape.orders.push(Order {
            tints: None,
            path: figure.path.clone(),
            shape: Shape::Fill(figure.rule),
            ctm: figure.ctm,
            paint,
            blend: Blend {
                mode: gs.blend,
                alpha: figure.alpha,
                shape_alpha: gs.alpha_is_shape,
                smask: gs.smask.clone(),
            },
            clip: gs.clip,
        });
        Ok(())
    }

    /// Ejecuta la celda en la casilla desplazada `v` píxeles, recortada a la figura `clip`.
    fn tile_run(&mut self, t: &Tiling, v: Point, clip: Option<u32>) -> Result<()> {
        let place = t.m.then(&shift(v));
        let mut gs = GState::new(place);
        gs.clip = clip;
        let outer = std::mem::replace(&mut self.gs, gs);
        let flags = (self.fx.uncolored, self.fx.tiled, self.fx.plan.take());
        self.fx.nested += flags.1 as usize;
        self.fx.tiled = true;
        self.color_cell(t);
        let r = self.form_on(&t.stream, &t.res, Some(place));
        (self.fx.uncolored, self.fx.tiled, self.fx.plan) = flags;
        self.gs = outer;
        r
    }
}
