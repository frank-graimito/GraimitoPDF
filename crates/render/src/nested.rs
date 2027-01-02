//! Formularios que se repiten dentro de otros que se repiten: 11 pisos con cinco `Do` cada uno son 48
//! millones de hojas, y se escriben con 55 `Do`.
//!
//! Al llegar a un `Do` se cuenta, sin dibujar nada, a cuántas invocaciones llevaría (`Plan`). Si expandirlo
//! cuesta mucho más que lo que está escrito, cada formulario que se usa más de una vez se dibuja aparte, una
//! vez por tamaño (en potencias de dos) y estado heredado, y cada uso es una orden más de la cinta con esa
//! textura como pintura. Lo que se necesita de dentro se dibuja antes, así que no se expande nunca.
//!
//! Solo se hace si da lo mismo que ejecutarlo:
//! - Un grupo cuyo resultado no depende del fondo (aislado, o sin más modos que Normal) y sin knockout es una
//!   capa, que se funde como dice el estado del `Do`.
//! - Un formulario sin /Group no es un grupo: cada orden suya se funde por su cuenta con lo de debajo. Con
//!   modo Normal y sin máscara eso es asociativo y vuelve a ser una capa; si no, es una capa por orden.
//!
//! En cualquier otro caso, y si haría falta ampliar la textura, se ejecuta orden a orden.
//!
//! Con modos que no son lineales, fundir promedios no es promediar lo fundido. Si hay cientos de copias, la de más
//! afuera se funde punto a punto (`points`): las texturas de dentro guardan puntos, se leen sin filtrar, y solo se
//! promedia al final, los `POINTS`² de cada píxel.
use crate::color::reading;
use crate::interp::{Interp, price};
use crate::state::{GState, MAX_DASH};
use crate::tape::{Blend, Mark, Order, Shape, Tape};
use crate::texture::{Placed, Texture, exact_side, side};
use gr_base::{Budget, Error, FillRule, Matrix, Path, Point, Rect, Result};
use gr_comp::Mode;
use gr_doc::{Dict, Lexer, Obj, Stream, Token};
use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::mem::take;
use std::sync::Arc;

/// Trabajo de mirar un recurso o un `Do` al hacer el plan.
const STEP: u64 = 24;
/// Contenido de un formulario que se lee solo para contar sus `Do`. Uno mayor se da por hoja.
const MAX_SCAN: usize = 1 << 20;
/// Expandir tiene que costar estas veces lo escrito, y pasar de tantas invocaciones; con modos de fusión que
/// no son lineales basta con menos, porque ahí la resolución a la que se funde cambia el color.
const TIMES: u64 = 8;
const MANY: (u64, u64) = (50_000, 256);
/// Muestras por píxel y eje a las que se funde un grupo: dentro de otra textura, un píxel ya es una muestra.
/// Los modos no lineales no convergen al afinar, así que hay que elegir una; es la de ARCHITECTURE.md.
const DENSITY: usize = 4;
const MAX_SIDE: f64 = 4096.0;
/// El de una textura de puntos si ejecutar en su sitio ese piso, que cuesta casi el doble, no cabe: leerla añade ruido. Y lo
/// que pueden ocupar las de una página.
const MAX_DOTS: (f64, u64) = (8192.0, 448 << 20);
/// Muestras por eje con las que se integra cada una de la textura de un formulario que no invoca a otros: su
/// sombreado puede oscilar varias veces dentro de una. Con 8 no cambia nada. Y cuántas en total: 32 MB.
const FINE: usize = 4;
const MAX_FINE: usize = 1 << 22;
/// Puntos por píxel y eje, los de un primer dibujo que dice lo que cuestan, y trabajo de todos los de una página.
const POINTS: usize = 32;
const TRIAL: usize = 8;
const MAX_POINTS: u64 = 24_000_000_000;
/// Píxeles del dibujo, y puntos por lado, que son también hasta donde se mira en una textura (`FAR` en group.rs).
const MAX_AREA: usize = 1 << 22;
const MAX_ROW: usize = 1 << 16;
/// Veces que se encarece un punto al haber más, con texturas de hasta [`MAX_SIDE`] y de [`MAX_DOTS`]: quedan más niveles sin
/// textura.
const DEEPER: [u64; 2] = [3, 2];
/// Lado mínimo de una textura de puntos, según cuántos formularios repetidos haya como mucho: con menos, todas sus copias
/// repetirían los mismos, y los bordes, que ahí van a medias, ocuparían demasiada parte.
const LEAST: [(usize, f64); 2] = [(12, 1024.0), (24, 512.0)];
/// Copias que no caben en una textura de puntos y se ejecutan en su sitio, y lo que puede ocupar la cinta con ellas.
const MAX_LOOSE: usize = 256;
const MAX_TAPE: u64 = 64 << 20;
/// Qué parte de la página ocupa al menos un grupo que va a puntos. De los pequeños puede haber miles, cada uno pagaría
/// todas sus texturas, y ahí no se nota.
pub(crate) const PART: usize = 16;
/// Capas de un formulario sin /Group, y estados heredados distintos que se recuerdan de cada uno.
const MAX_LAYERS: usize = 8;
const MAX_STATES: usize = 16;

#[derive(Default)]
pub(crate) struct Plan {
    /// Cuántas veces se acaba usando cada formulario, por número de objeto, si pasan de una. Vacío: se ejecuta.
    uses: HashMap<u32, u64>,
    /// Hay modos de fusión que no son lineales.
    blends: bool,
}

/// Formulario, recursos de quien lo invoca (si no trae) lados, si se funde en una sola capa y si es de puntos.
type Key = (u32, usize, usize, usize, bool, bool);

#[derive(Default)]
pub(crate) struct Cache {
    calls: HashMap<u32, Arc<Calls>>,
    plans: HashMap<u32, Arc<Plan>>,
    /// Por estado heredado; `None` si hay que ejecutarlo.
    drawn: HashMap<Key, Vec<State>>,
    /// Trabajo que lleva la página en puntos, y los formularios con los que no sirve.
    points: u64,
    skip: HashSet<u32>,
    /// Del dibujo a puntos que se está haciendo: copias ejecutadas en su sitio, memoria y trabajo de la página al empezar, y
    /// si se funde algo con un modo que no es lineal.
    loose: usize,
    from: (u64, u64),
    /// Y el lado de la mayor textura.
    most: f64,
    mixed: bool,
    /// Lo que se está interpretando lleva trazos de grosor 0, que miden un píxel a cualquier escala.
    hair: bool,
}

type State = (GState, Option<Arc<Drawn>>);

/// Lo que invoca un formulario.
struct Calls {
    forms: Vec<(Arc<Stream>, u64)>,
    /// Tiene a mano algún modo de fusión distinto de Normal.
    blends: bool,
}

/// Trabajo de colocar un formulario ya dibujado, y otro tanto por cada una de sus capas.
const PLACE: u64 = 400;

/// Un formulario dibujado: sus capas, de abajo arriba. Las de un formulario sin grupo traen su fusión.
struct Drawn {
    layers: Vec<(Arc<Texture>, Option<Blend>)>,
    /// Espacio del formulario → muestras de la textura.
    grid: Matrix,
    /// Lado en puntos con el que se dibujó, si lleva trazos de grosor 0: a otra escala no vale.
    hair: Option<f64>,
}

/// Lo que un formulario hereda y puede cambiar su dibujo. Las tintas, solo si son lisas.
fn same(a: &GState, b: &GState) -> bool {
    same_look(a, b) && a.text == b.text && a.smask.as_ref().map(Arc::as_ptr) == b.smask.as_ref().map(Arc::as_ptr)
}

/// Como [`same`], si no escribe texto.
pub(crate) fn same_look(a: &GState, b: &GState) -> bool {
    a.fill.space.same(&b.fill.space)
        && a.stroke.space.same(&b.stroke.space)
        && (a.fill.tints,a.stroke.tints) == (b.fill.tints,b.stroke.tints)
        && a.fill.paint.solid() == b.fill.paint.solid()
        && a.stroke.paint.solid() == b.stroke.paint.solid()
        && (a.line_width, a.miter, a.dash_phase) == (b.line_width, b.miter, b.dash_phase)
        && (a.cap, a.join) == (b.cap, b.join)
        // Una lista larga no se compara en cada `Do`: o es la misma, o cuenta como otra.
        && (Arc::ptr_eq(&a.dash, &b.dash) || (a.dash.len() <= MAX_DASH && a.dash == b.dash))
        && (a.blend, a.alpha_fill, a.alpha_stroke, a.alpha_is_shape)
            == (b.blend, b.alpha_fill, b.alpha_stroke, b.alpha_is_shape)
        && (a.text_knockout, a.stroke_adjust) == (b.text_knockout, b.stroke_adjust)
}

impl Interp<'_> {
    /// `Do` de un formulario por la vía de las texturas: `false` si hay que ejecutarlo.
    pub(crate) fn nested(&mut self, s: &Arc<Stream>, res: &Dict) -> Result<bool> {
        let Some(plan) = self.fx.plan.clone() else {
            let plan = self.plan(s)?;
            let root = !plan.uses.is_empty();
            self.fx.plan = Some(plan);
            let r = if root && self.place(s, res)? { Ok(()) } else { self.form(s, res) };
            self.fx.plan = None;
            return r.map(|()| true);
        };
        Ok(plan.uses.contains_key(&s.id.num) && self.place(s, res)?)
    }

    pub(crate) fn cell_blends(&mut self, stream: &Stream) -> Result<bool> {
        Ok(self.calls(stream)?.blends)
    }

    /// Los `Do` de formularios que hay en el contenido de `s`, contados.
    fn calls(&mut self, s: &Stream) -> Result<Arc<Calls>> {
        if let Some(c) = self.fx.nest.calls.get(&s.id.num) {
            return Ok(c.clone());
        }
        let res = self.doc.at(&s.dict, b"Resources")?;
        let category = |key: &[u8]| res.as_dict().map_or(Ok(Obj::Null), |r| self.doc.at(r, key));
        let mut forms: Vec<(&[u8], Arc<Stream>, u64)> = Vec::new();
        let objects = category(b"XObject")?;
        for (name, o) in objects.as_dict().into_iter().flat_map(Dict::iter) {
            self.budget.work(STEP)?;
            if let Obj::Stream(f) = self.doc.resolve(o)?
                && self.doc.at(&f.dict, b"Subtype")?.as_name() == Some(b"Form")
            {
                forms.push((name, f, 0));
            }
        }
        // Lo corriente es que no invoque a nadie: entonces no hay nada que leer.
        if !forms.is_empty() {
            let data = self.doc.stream(s, MAX_SCAN)?;
            self.budget.work(price(b' ', &data.data) / 8 + reading(self.doc, s, data.inflated))?;
            let mut lx = Lexer::new(if data.codec.is_none() { &data.data } else { &[] }, 0);
            let mut last = None;
            loop {
                match lx.token() {
                    Token::Eof => break,
                    Token::Value(Obj::Name(n)) => last = Some(n),
                    Token::Keyword(b"Do") => {
                        // Los nombres de un diccionario van en orden.
                        let at = last.take().and_then(|n| forms.binary_search_by(|f| f.0.cmp(&n)).ok());
                        if let Some(i) = at {
                            forms[i].2 += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut blends = false;
        for (_, o) in category(b"ExtGState")?.as_dict().into_iter().flat_map(Dict::iter) {
            self.budget.work(STEP)?;
            let mode = self.doc.resolve(o)?.as_dict().map_or(Ok(Obj::Null), |g| self.doc.at(g, b"BM"))?;
            blends |= !mode.is_null() && !matches!(mode.as_name(), Some(b"Normal" | b"Compatible"));
        }
        let forms: Vec<_> = forms.into_iter().filter(|f| f.2 > 0).map(|(_, f, n)| (f, n)).collect();
        self.budget.take(256 + 64 * forms.len() as u64)?;
        let calls = Arc::new(Calls { forms, blends });
        self.fx.nest.calls.insert(s.id.num, calls.clone());
        Ok(calls)
    }

    /// El plan del formulario `s`. Se recorre el grafo entero sin recursión. Quien se invoca a sí mismo no
    /// cuenta, igual que no se dibuja; en un ciclo más largo lo que se dibuja depende de por dónde se entre y
    /// no hay cuenta que valga: si además se ramifica (más `Do` que formularios) se da por enorme, y cada
    /// formulario se dibuja una sola vez.
    fn plan(&mut self, s: &Arc<Stream>) -> Result<Arc<Plan>> {
        if let Some(p) = self.fx.nest.plans.get(&s.id.num) {
            return Ok(p.clone());
        }
        let root = self.calls(s)?;
        // Por formulario, a cuántas invocaciones lleva una suya. 0: aún abierto.
        let mut total: HashMap<u32, u64> = HashMap::from([(s.id.num, 0)]);
        let mut cycle = false;
        let mut done: Vec<(u32, Arc<Calls>)> = Vec::new();
        let mut open = vec![(s.id.num, root, 0)];
        while let Some((num, calls, next)) = open.last_mut() {
            self.budget.work(STEP)?;
            if let Some((child, _)) = calls.forms.get(*next).cloned() {
                *next += 1;
                match total.entry(child.id.num) {
                    Entry::Vacant(e) => {
                        e.insert(0);
                        let c = self.calls(&child)?;
                        open.push((child.id.num, c, 0));
                    }
                    Entry::Occupied(e) => cycle |= *e.get() == 0 && child.id.num != *num,
                }
                continue;
            }
            let below = calls.forms.iter().map(|(f, n)| total[&f.id.num].saturating_mul(*n));
            let sum = below.fold(1u64, u64::saturating_add);
            total.insert(*num, sum);
            done.push((*num, calls.clone()));
            open.pop();
        }
        let written: u64 = done.iter().flat_map(|(_, c)| &c.forms).fold(0, |n, f| n.saturating_add(f.1));
        let own =
            |(num, c): &(u32, Arc<Calls>)| c.forms.iter().filter(|f| f.0.id.num == *num).map(|f| f.1).sum::<u64>();
        cycle &= written - done.iter().map(own).sum::<u64>() > done.len() as u64;
        let blends = done.iter().any(|(_, c)| c.blends);
        let many = if blends { MANY.1 } else { MANY.0 };
        let mut uses: HashMap<u32, u64> = HashMap::new();
        if cycle || total[&s.id.num] >= many.max(written.saturating_mul(TIMES)) {
            // Cada uno va después de todos a los que invoca: al revés, sus usos ya están completos.
            uses.insert(s.id.num, 1);
            for (num, calls) in done.iter().rev() {
                let n = uses.get(num).copied().unwrap_or(0);
                for (f, k) in &calls.forms {
                    let u = uses.entry(f.id.num).or_insert(0);
                    *u = u.saturating_add(n.saturating_mul(*k));
                }
            }
            uses.retain(|_, n| *n > 1 || cycle);
        }
        let plan = Arc::new(Plan { uses, blends });
        self.fx.nest.plans.insert(s.id.num, plan.clone());
        Ok(plan)
    }

    /// Pone el formulario como textura, dibujándola si es la primera vez. `false`: no se puede.
    fn place(&mut self, s: &Arc<Stream>, res: &Dict) -> Result<bool> {
        if self.fx.knockout || self.fx.shaped || self.fx.uncolored || self.layers_hidden() {
            return Ok(false);
        }
        if self.running.contains(&s.id.num) {
            return Ok(true); // se contiene a sí mismo: se omite
        }
        self.no_dots()?;
        self.budget.work(PLACE)?;
        let head = self.head(s)?;
        let Some(bbox) = head.bbox.as_ref().map(|p| p.bounds()).filter(|b| !b.is_empty()) else { return Ok(false) };
        let ctm = head.matrix.map_or(self.gs.ctm, |m| m.then(&self.gs.ctm));
        if bbox.transform(&ctm).pixels(self.visible()).is_empty() {
            return Ok(true);
        }
        let plan = self.fx.plan.clone().unwrap_or_default();
        if plan.blends && !self.fx.inside && self.points(s, res, &ctm, bbox)? {
            return Ok(true);
        }
        let (bw, bh) = (bbox.x1 - bbox.x0, bbox.y1 - bbox.y0);
        let long = |x: f64, y: f64| {
            let v = ctm.apply_vec(Point { x, y });
            v.x.hypot(v.y)
        };
        let (pw, ph) = (long(bw, 0.0), long(0.0, bh));
        let work = self.fx.points.clone();
        let points = work.is_some();
        let most = if points { self.fx.nest.most } else { MAX_SIDE };
        if points {
            self.fx.nest.loose += usize::from(pw.max(ph) > most);
            // Interpretar se paga con lo de la página, que tiene que llegar para dibujarla si esto no sale.
            let (nest, spent) = (&self.fx.nest, self.budget.used().1);
            if nest.loose > MAX_LOOSE
                || self.on_tape().saturating_sub(nest.from.0) > MAX_TAPE
                || spent - nest.from.1 > (crate::MAX_WORK - nest.from.1) / 8
            {
                return Err(Error::Limit("copias a puntos"));
            }
        }
        // Una textura no se amplía: si no llega ni a una muestra por píxel, se dibuja desde el vector.
        if pw.max(ph).partial_cmp(&most).is_none_or(|o| o.is_gt()) || ctm.invert().is_none() {
            return Ok(false);
        }
        let density = if self.fx.inside { 1 } else { DENSITY };
        // Potencia de dos para que la compartan muchos usos. Con uno solo y sin giro, las muestras justas: cada
        // una cae en su sitio y colocarla no la emborrona.
        let uses = plan.uses.get(&s.id.num).copied().unwrap_or(1);
        // Si hay pocos usos, conservamos el detalle del vector antes que rebajar la densidad.
        if pw.max(ph) * density as f64 > most && uses <= MANY.0 {
            return Ok(false);
        }
        let lone = uses == 1 && ctm.b == 0.0 && ctm.c == 0.0;
        let pick = if lone { exact_side } else { side };
        let least = LEAST.iter().find(|l| points && plan.uses.len() <= l.0).map_or(0.0, |l| l.1);
        let [w, h] = [pw, ph].map(|v| pick((v * density as f64).max(least), most));
        let group = self.group_attributes(&s.dict)?;
        // Solo un grupo empieza con la fusión inicial. Sin grupo, cada orden hereda
        // la máscara de fuera hasta que un gs la cambia (también con /None).
        let mut state = self.gs.clone();
        let outer = Blend {
            mode: state.blend,
            alpha: state.alpha_fill,
            shape_alpha: state.alpha_is_shape,
            smask: state.smask.clone(),
        };
        if group.is_some() {
            state.smask = None;
            (state.blend, state.alpha_fill, state.alpha_stroke) = (Mode::Normal, 1.0, 1.0);
        }
        if state.fill.paint.solid().is_none() || state.stroke.paint.solid().is_none() {
            return Ok(false);
        }
        let own = head.res.as_dict().is_some();
        let single = group.is_some() || (outer.mode == Mode::Normal && outer.smask.is_none());
        let key = (s.id.num, if own { 0 } else { std::ptr::from_ref(res) as usize }, w, h, single, points);
        let known = self.fx.nest.drawn.get(&key).map_or(&[][..], |v| v);
        // Con el lado mínimo comparten textura escalas muy distintas.
        let fits = |d: &Option<Arc<Drawn>>| {
            let hair = d.as_ref().and_then(|d| d.hair).filter(|_| points);
            hair.is_none_or(|side| (0.5..=2.0).contains(&(pw.max(ph) / side)))
        };
        let drawn = match known.iter().find(|(g, d)| fits(d) && same(g, &state)) {
            Some((_, d)) => d.clone(),
            None if known.len() >= MAX_STATES && points => return Err(Error::Limit("estados a puntos")),
            None if known.len() >= MAX_STATES => return Ok(false),
            None => {
                let (kx, ky) = (w as f64 / bw, h as f64 / bh);
                let grid = Matrix::new(kx, 0.0, 0.0, ky, -bbox.x0 * kx, -bbox.y0 * ky);
                let mut d = match group {
                    Some((true, ..)) => None, // knockout
                    _ => self.compile(s, res, &state, group, single, &grid, (w, h), work.map(|b| (1, b)))?,
                };
                if let Some(Drawn { hair: Some(side), .. }) = &mut d {
                    *side = pw.max(ph);
                }
                let d = d.map(Arc::new);
                // Una de las más grandes puede no caber, y son pocas copias: se ejecutan en su sitio.
                if points && d.is_none() && pw.max(ph) <= MAX_SIDE {
                    return Err(Error::Limit("textura de puntos")); // sin ella, las copias se ejecutarían una a una
                }
                self.budget.take(size_of::<GState>() as u64 + 256)?;
                self.fx.nest.drawn.entry(key).or_default().push((state, d.clone()));
                d
            }
        };
        let Some(drawn) = drawn else {
            self.fx.nest.loose += usize::from(points);
            return Ok(false);
        };
        self.fx.nest.hair |= drawn.hair.is_some();
        let Some(inv) = ctm.invert().map(|m| m.then(&drawn.grid)) else { return Ok(false) };
        for (texture, blend) in &drawn.layers {
            self.budget.work(PLACE)?;
            let b = texture.bounds;
            if b.is_empty() {
                continue;
            }
            let texture = texture.clone();
            let paint =
                if points { Placed::point(texture, &inv) } else { Placed::new(texture, &inv, false, density, false) };
            // Una muestra de margen para la reducción y el filtro bilineal.
            let (tx, ty) = paint.texel();
            let mut path = Path::new();
            path.rect(
                (b.x0 as f64 - tx - drawn.grid.e) / drawn.grid.a,
                (b.y0 as f64 - ty - drawn.grid.f) / drawn.grid.d,
                (b.width() as f64 + 2.0 * tx) / drawn.grid.a,
                (b.height() as f64 + 2.0 * ty) / drawn.grid.d,
            );
            let blend = match blend {
                Some(b) => b.clone(),
                None if group.is_some() => outer.clone(),
                None => Blend::NORMAL,
            };
            self.budget.take(size_of::<Order>() as u64 + 256)?;
            self.tape.orders.push(Order {
                tints: None,
                path: Arc::new(path),
                shape: Shape::Fill(FillRule::NonZero),
                ctm,
                paint: Arc::new(paint),
                blend,
                clip: self.gs.clip,
            });
        }
        Ok(true)
    }

    /// El grupo de más afuera, fundido punto a punto y promediado en los píxeles que ocupa. `false`: no se puede, no cabe o
    /// no hace falta, y va como cualquier otro. Lo que se intente no se nota después: ni ocupa ni gasta de la página más
    /// que lo que cuesta interpretarlo.
    fn points(&mut self, s: &Arc<Stream>, res: &Dict, ctm: &Matrix, bbox: Rect) -> Result<bool> {
        let group = self.group_attributes(&s.dict)?.filter(|g| !g.0 && g.1); // aislado y sin knockout
        let mut state = self.gs.clone();
        if group.is_none() || state.fill.paint.solid().is_none() || state.stroke.paint.solid().is_none() {
            return Ok(false);
        }
        let Some((w, h, _)) = self.target else { return Ok(false) };
        let seen = bbox.transform(ctm).pixels(self.visible());
        let size = (seen.width(), seen.height());
        let (area, long) = (size.0 * size.1, size.0.max(size.1));
        if area > MAX_AREA
            || area.saturating_mul(PART) < w * h
            || long * TRIAL > MAX_ROW
            || self.fx.nest.skip.contains(&s.id.num)
        {
            return Ok(false);
        }
        let blend = Blend {
            mode: state.blend,
            alpha: state.alpha_fill,
            shape_alpha: state.alpha_is_shape,
            smask: state.smask.take(),
        };
        (state.blend, state.alpha_fill, state.alpha_stroke) = (Mode::Normal, 1.0, 1.0);
        let back = Matrix::new(1.0, 0.0, 0.0, 1.0, -seen.x0 as f64, -seen.y0 as f64);
        let mut best: Option<Arc<Texture>> = None;
        let mut fine = TRIAL;
        self.fx.nest.most = MAX_SIDE;
        while best.is_none() {
            let left = MAX_POINTS - self.fx.nest.points;
            let most = if fine == TRIAL { left / 8 } else { left };
            let work = Arc::new(Budget::new(MAX_DOTS.1, most));
            let grid = ctm.then(&back);
            let drawn =
                self.attempt(|it| it.compile(s, res, &state, group, true, &grid, size, Some((fine, work.clone()))))?;
            let one = work.used().1.min(most);
            self.fx.nest.points += one;
            if fine > TRIAL {
                // Si no ha cabido, quizá con menos.
                (best, fine) = (drawn, fine / 2);
            } else {
                // El primer dibujo solo dice lo que cuesta un punto y si sirve de algo: con tan pocos se ve peor.
                let costs = |deeper: u64, n: usize| deeper * one * (n * n) as u64 / (TRIAL * TRIAL) as u64;
                fine = if drawn.is_some() && self.fx.nest.mixed { POINTS } else { TRIAL };
                let [mut deeper, big] = DEEPER;
                if costs(deeper, fine) > left - one {
                    (deeper, self.fx.nest.most) = (big, MAX_DOTS.0);
                }
                while fine > TRIAL && (costs(deeper, fine) > left - one || long * fine > MAX_ROW) {
                    fine -= 4;
                }
            }
            if fine <= TRIAL && best.is_none() {
                self.fx.nest.skip.insert(s.id.num);
                return Ok(false);
            }
        }
        let Some(texture) = best else { return Ok(false) };
        let b = texture.bounds;
        let mut path = Path::new();
        path.rect(b.x0 as f64, b.y0 as f64, b.width() as f64, b.height() as f64);
        self.budget.take(size_of::<Order>() as u64 + 256)?;
        self.tape.orders.push(Order {
            tints: None,
            path: Arc::new(path),
            shape: Shape::Fill(FillRule::NonZero),
            ctm: Matrix::new(1.0, 0.0, 0.0, 1.0, seen.x0 as f64, seen.y0 as f64),
            paint: Arc::new(Placed::new(texture, &back, false, 1, false)),
            blend,
            clip: self.gs.clip,
        });
        Ok(true)
    }

    /// Dibuja a puntos sin dejar rastro: las texturas y las máscaras que se hacen por el camino ocupan mucho y no valen
    /// para nada más. `None`: no cabe.
    fn attempt(&mut self, run: impl FnOnce(&mut Self) -> Result<Option<Drawn>>) -> Result<Option<Arc<Texture>>> {
        let shared = self.fx.shared.clone();
        let (mem, from) = (shared.mem.used().0, (self.on_tape(), self.budget.used().1));
        let fx = &mut self.fx;
        let periods = (take(&mut fx.periods), take(&mut fx.layers));
        let kept = (take(&mut fx.nest.drawn), take(&mut fx.tilings), take(&mut fx.masks), fx.masked);
        (fx.nest.loose, fx.nest.from, fx.nest.mixed) = (0, from, false);
        let drawn = match run(self) {
            Ok(d) => d.and_then(|d| d.layers.into_iter().next()).map(|l| l.0),
            Err(Error::Limit(_)) => None,
            Err(e) => return Err(e),
        };
        let fx = &mut self.fx;
        (fx.periods, fx.layers) = periods;
        (fx.nest.drawn, fx.tilings, fx.masks, fx.masked) = kept;
        shared.mem.give(shared.mem.used().0 - mem);
        self.budget.give(self.on_tape().saturating_sub(from.0));
        Ok(drawn.filter(|t| shared.mem.take(t.bytes).is_ok()))
    }

    /// Interpreta el formulario en la rejilla de su textura y lo dibuja. `None`: su resultado depende de lo
    /// que tenga debajo, o no cabe.
    #[allow(clippy::too_many_arguments)]
    fn compile(
        &mut self,
        s: &Arc<Stream>,
        res: &Dict,
        state: &GState,
        group: Option<(bool, bool)>,
        single: bool,
        grid: &Matrix,
        size: (usize, usize),
        points: Option<(usize, Arc<Budget>)>,
    ) -> Result<Option<Drawn>> {
        let plan = self.fx.plan.clone();
        // Sin modos no lineales dentro, lo que vale una muestra es una integral: afinar acerca al valor exacto.
        let calls = self.calls(s)?;
        let mut fine = if calls.forms.is_empty() && !(single && calls.blends) { FINE } else { 1 };
        while fine > 1 && size.0 * size.1 * fine * fine > MAX_FINE {
            fine /= 2;
        }
        let work = points.as_ref().map(|p| p.1.clone());
        let fine = points.map_or(fine, |p| p.0);
        let (own, k) = (*grid, fine as f64);
        let grid = &own.then(&Matrix::new(k, 0.0, 0.0, k, 0.0, 0.0));
        let area = Rect { x0: 0.0, y0: 0.0, x1: (size.0 * fine) as f64, y1: (size.1 * fine) as f64 };
        // La textura se comparte entre escalas próximas: vale la del primer uso.
        let zoom = (grid.det() / state.ctm.det()).abs().sqrt();
        let outer = std::mem::take(&mut self.fx.nest.hair);
        let mut tape = self.aside(*grid, Some(area), |it| {
            it.tape.pixel = Some(it.tape.pixel.unwrap_or(1.) * zoom);
            it.fx.plan = plan;
            it.tape.points = work.is_some();
            it.fx.points = work.clone();
            it.gs = GState { ctm: *grid, home: *grid, clip: None, ..state.clone() };
            it.form_on(s, res, Some(*grid))
        })?;
        // La textura ya es la capa del grupo: sus propias marcas, la primera y la última, sobran, salvo que funda tintas.
        if matches!(tape.marks.first(), Some((_, Mark::Begin(g))) if group.is_some() && !g.cmyk) {
            tape.marks[0].1 = Mark::Skip;
            tape.marks.pop();
        }
        let blends = || tape.blends().any(|b| b.mode != Mode::Normal);
        let nest = &mut self.fx.nest;
        nest.mixed |= blends();
        let hair = nest.hair || tape.orders.iter().any(|o| matches!(&o.shape, Shape::Stroke(s) if s.width <= 0.0));
        nest.hair = outer || hair;
        let isolated = group.is_some_and(|g| g.1);
        let mut layers = Vec::new();
        let mut draw = |tape: &Tape, blend| match Texture::draw(
            tape,
            size,
            &[Matrix::IDENTITY],
            fine,
            None,
            work.as_deref().unwrap_or(&self.fx.shared.mem),
            work.as_deref().unwrap_or(self.budget),
        ) {
            Ok(t) => {
                layers.push((Arc::new(t), blend));
                Ok(true)
            }
            Err(Error::Limit(_)) => Ok(false),
            Err(e) => Err(e),
        };
        if single {
            if !isolated && blends() {
                return Ok(None);
            }
            if !draw(&tape, None)? {
                return Ok(None);
            }
        } else {
            let grouped = tape.marks.iter().any(|m| !matches!(m.1, Mark::Skip));
            // Una máscara propia está en coordenadas de la textura, no de la página.
            let local = |o: &Order| {
                o.blend.smask.as_ref().is_some_and(|m| state.smask.as_ref().is_none_or(|s| !Arc::ptr_eq(s, m)))
            };
            if grouped || tape.orders.len() > MAX_LAYERS || tape.orders.iter().any(local) {
                return Ok(None);
            }
            for o in &tape.orders {
                let order = Order { blend: Blend::NORMAL, ..o.clone() };
                let (clips, pixel, points) = (tape.clips.clone(), tape.pixel, tape.points);
                let one = Tape { orders: vec![order], clips, pixel, points, ..Tape::default() };
                if !draw(&one, Some(o.blend.clone()))? {
                    return Ok(None);
                }
            }
        }
        Ok(Some(Drawn { layers, grid: own, hair: hair.then_some(0.0) }))
    }
}
