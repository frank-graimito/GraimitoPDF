//! Intérprete de flujos de contenido: lee operadores, mantiene el estado gráfico y escribe la cinta.
use crate::specks::{self, Kind, SPECK};
use crate::state::{Cap, GState, Join, MAX_DASH, blend_mode};
use crate::tape::{Blend, Clip, Order, Shape, Tape};
use gr_base::{Budget, Error, FillRule, Matrix, Path, Point, Rect, Result, pool};
use gr_doc::{Dict, Doc, Lexer, Obj, Stream, Token};
use gr_raster::StrokeStyle;
use std::collections::HashSet;
use std::sync::Arc;

#[path = "annot.rs"]
mod annot;
#[path = "epochs.rs"]
mod epochs;
#[path = "layers.rs"]
mod layers;
#[path = "marks.rs"]
mod marks;
#[path = "pieces.rs"]
mod pieces;
#[path = "text.rs"]
mod text;
pub(crate) use epochs::epochs_limit;
pub(crate) use marks::price;
pub(crate) use text::Tiny;

/// Pila que gasta la interpretación en el hilo de quien llama, y en cada uno de los tramos que añade.
const STACK: (usize, usize) = (512 << 10, 64 << 20);
/// Lo que se deja libre al final de cada tramo: cabe el operador más hambriento.
const STACK_SPARE: usize = 4 << 20;
/// Operandos esperando operador. Ningún operador pide más de 33; una pila mayor es basura y se tira.
const MAX_OPERANDS: usize = 4096;
/// Bytes de un operando escrito desde los que se considera grande.
const BULKY: usize = 512;

/// Leer las cadenas de `ops`, que van carácter a carácter: `marks::price` no sabe qué bytes son de una.
fn idle_text(ops: &[Obj]) -> u64 {
    let len = |o: &Obj| if let Obj::Str(s) = o { s.len() as u64 } else { 0 };
    let all = ops.iter().map(|o| if let Obj::Array(a) = o { a.iter().map(len).sum() } else { len(o) });
    all.sum::<u64>() * 3 / 2
}

/// Trabajo de ejecutar un formulario, aparte de su contenido (`crate::MAX_WORK`).
/// Copiar el estado gráfico y devolverlo.
const SAVE: u64 = 4;
const CALL: u64 = 400;
/// Lo que ocupa además un trazo de `n` tramos al dibujarlo: su contorno. A partir de unos miles ya no crece la cuenta:
/// una sola orden no se puede repartir entre épocas, y los trazos finísimos ni siquiera tienen contorno.
pub(crate) fn outline_size(n: usize) -> u64 {
    512 * n.min(4096) as u64
}

/// Memoria de un operador de trazado: su orden y, de media, dos puntos.
const SEGMENT: u64 = 40;
/// Con millones de puntos (un `re` son cuatro), lo que ocupa además cada uno mientras el trazado crece y se dibuja: el vector
/// se copia al doblarse, y luego vienen su copia colocada y sus aristas. No se queda en la cinta.
const GIANT: (u64, u64) = (1 << 20, 40);

/// Memoria de un trazado a medias de tantos operadores y puntos.
fn weight((ops, points): (u64, u64)) -> u64 {
    SEGMENT * ops + GIANT.1 * points.saturating_sub(GIANT.0)
}

/// Un encargo para otro hilo (ver [`pool::beside`]).
pub(crate) type Errand = Box<dyn FnOnce(&Doc) + Send>;

pub(crate) struct Interp<'a> {
    pub doc: &'a Doc,
    pub budget: &'a Budget,
    pub tape: Tape,
    pub gs: GState,
    /// CTM de la página, para pintar anotaciones en el espacio de usuario original.
    pub(crate) base: Matrix,
    pub(crate) layers: layers::State,
    text: text::Text,
    type3: text::CharProc<'a>,
    /// Lotes hechos con un estado gráfico que no era el suyo.
    missed: usize,
    stack: Vec<GState>,
    /// Parte de lo cobrado a `budget` que no se libera al soltar la cinta.
    pub(crate) kept: u64,
    /// La página a medio dibujar, desde que la cinta se vacía por primera vez.
    canvas: Option<crate::tape::Canvas>,
    /// Tamaño de la página y escala pedida: sin ellos (una cinta suelta) no hay épocas.
    pub(crate) target: Option<(usize, usize, Option<usize>)>,
    /// `Q` no baja de aquí: un formulario no puede deshacer los `q` de quien lo invoca.
    floor: usize,
    /// Trazado en construcción, en espacio de usuario, y los operadores que lo han hecho crecer.
    path: Path,
    grown: (u64, u64),
    /// Los puntos de la figura diminuta que se está mirando: se reutiliza.
    dots: Vec<Point>,
    start: Point,
    cur: Option<Point>,
    /// `W` o `W*` pendiente: se aplica al pintar (o descartar) el trazado.
    clip: Option<FillRule>,
    /// Objetos cuyo contenido se está ejecutando: quien se invoca a sí mismo se omite.
    pub(crate) running: HashSet<u32>,
    /// Dónde empieza la pila en uso y cuánto se puede gastar de ella.
    stack_at: (usize, usize),
    /// Espacios de color ya construidos (color.rs).
    pub(crate) colors: crate::color::Colors,
    /// Patrones de sombreado y página visible (shading.rs).
    pub(crate) shadings: crate::shading::Shadings,
    /// Imágenes descomprimidas (image.rs).
    pub(crate) images: crate::image::Images,
    /// Lo que otros hilos pueden ir haciendo mientras tanto.
    pub(crate) beside: Option<&'a pool::Queue<Errand>>,
    /// Órdenes de la cinta ya miradas para aplanar su contorno, los últimos trazados y lo que falta por mandar.
    flat: (usize, [usize; 256], Vec<crate::repeat::Todo>),
    /// Transparencia y patrones (group.rs).
    pub(crate) fx: crate::group::Fx,
    /// Mientras se mira si un formulario se puede guardar (repeat.rs) y nada lo impide: si los recursos son suyos.
    pub(crate) pure: Option<bool>,
    /// Lo más que se ha llegado a tener cobrado desde que se mira.
    pub(crate) peak: u64,
}

/// Últimos `N` operandos como números finitos.
pub(crate) fn nums<const N: usize>(ops: &[Obj]) -> Option<[f64; N]> {
    let mut out = [0.0; N];
    for (o, v) in out.iter_mut().zip(ops.get(ops.len().checked_sub(N)?..)?) {
        *o = v.as_f64().filter(|v| v.is_finite())?;
    }
    Some(out)
}

/// Dirección aproximada de la cima de la pila.
#[inline(never)]
fn here() -> usize {
    let mark = 0u8;
    std::hint::black_box(&raw const mark) as usize
}

fn matrix(v: [f64; 6]) -> Matrix {
    Matrix::new(v[0], v[1], v[2], v[3], v[4], v[5])
}

fn pt(x: f64, y: f64) -> Point {
    Point { x, y }
}

/// ¿Es exactamente su caja, vista en la página?
pub(crate) fn upright(path: &Path, m: &Matrix) -> bool {
    let (flat, turned) = (m.a.abs() + m.d.abs(), m.b.abs() + m.c.abs());
    // Se mira en cada figura: de un trazado largo, ni la caja. El coseno de 90° no siempre es cero.
    path.len() <= 6 && flat.min(turned) <= 1e-9 * flat.max(turned) && crate::group::rectangle(path, &path.bounds())
}

/// ¿Está alguno de los lados de `a` a menos de un píxel del mismo de `b`?
fn near(a: &Rect, b: &Rect) -> bool {
    [a.x0 - b.x0, a.y0 - b.y0, a.x1 - b.x1, a.y1 - b.y1].iter().any(|d| d.abs() < 1.0)
}

fn both(a: &Rect, b: &Rect) -> Rect {
    Rect { x0: a.x0.max(b.x0), y0: a.y0.max(b.y0), x1: a.x1.min(b.x1), y1: a.y1.min(b.y1) }
}

impl Clip {
    /// Un rectángulo que no llega al píxel de ancho o de alto: de lo que hay dentro, casi todo es borde.
    fn slim(&self) -> bool {
        self.bounds.x1 - self.bounds.x0 < 1.0 || self.bounds.y1 - self.bounds.y0 < 1.0
    }

    /// Los píxeles que toca un rectángulo.
    fn pixels(&self) -> Rect {
        let b = self.bounds;
        let (x0, y0) = ((b.x0 + 1e-3).floor(), (b.y0 + 1e-3).floor());
        Rect { x0, y0, x1: (b.x1 - 1e-3).ceil(), y1: (b.y1 - 1e-3).ceil() }
    }
}

impl<'a> Interp<'a> {
    pub fn new(doc: &'a Doc, budget: &'a Budget, base: Matrix) -> Self {
        Interp {
            doc,
            budget,
            tape: Tape::default(),
            gs: GState::new(base),
            base,
            layers: layers::State::default(),
            text: text::Text::default(),
            type3: text::CharProc::default(),
            missed: 0,
            stack: Vec::new(),
            kept: 0,
            canvas: None,
            target: None,
            floor: 0,
            path: Path::new(),
            grown: (0, 0),
            dots: Vec::new(),
            start: Point::default(),
            cur: None,
            clip: None,
            running: HashSet::new(),
            stack_at: (here(), STACK.0),
            colors: Default::default(),
            shadings: Default::default(),
            images: Default::default(),
            beside: None,
            flat: (0, [0; 256], Vec::new()),
            fx: Default::default(),
            pure: None,
            peak: 0,
        }
    }

    /// Ejecuta /Contents: un flujo o una lista, que vale por la concatenación de todos con un blanco en medio.
    pub fn page(&mut self, contents: &Obj, res: &'a Dict) -> Result<()> {
        self.type3.page = Some(res);
        let list = match self.doc.resolve(contents)? {
            Obj::Array(a) => a.to_vec(),
            o => vec![o],
        };
        let mut rd = epochs::Reader::default();
        for group in list.chunks(epochs::TOGETHER) {
            let mut streams = Vec::new();
            for item in group {
                if let Obj::Stream(s) = self.doc.resolve(item)? {
                    streams.push(s);
                }
            }
            // Si son varios, los pequeños se inflan a la vez, y así se sabe antes de empezar qué fuentes van a pedir entre todos.
            let doc = self.doc;
            let ready =
                pool::map(streams.len(), |i| if streams.len() > 1 { epochs::small(doc, &streams[i]) } else { None });
            self.open_fonts(&ready.iter().flatten().map(|d| &*d.data).collect::<Vec<_>>(), res);
            for (s, data) in streams.iter().zip(ready) {
                self.stream(s, data, res, &mut rd)?;
            }
        }
        self.finish_reading(&mut rd, res)
    }

    /// Interpreta `content` hasta donde se pueda y devuelve cuántos bytes ha consumido. Si no es lo `last`
    /// que hay, se para tras el último operador que esté entero: lo que sigue puede estar cortado.
    fn run(&mut self, content: &[u8], res: &Dict, ops: &mut Vec<Obj>, last: bool) -> Result<usize> {
        let mut lx = Lexer::new(content, 0);
        let (mut safe, mut kept) = (0, ops.len());
        loop {
            let from = lx.pos;
            let token = lx.token();
            // Un token pegado al final puede seguir en el trozo que viene; los blancos, no.
            if !last && lx.pos == content.len() {
                // Blancos y comentarios no son nada. Solo espera el comentario al que le falta el fin de línea.
                if matches!(token, Token::Eof) {
                    let line = content.iter().rposition(|c| b"\r\n".contains(c)).map_or(0, |i| i + 1).max(from);
                    return Ok(content[line..].iter().position(|&c| c == b'%').map_or(content.len(), |i| line + i));
                }
                ops.truncate(kept);
                return Ok(safe);
            }
            match token {
                Token::Eof => {
                    // Un formulario que acaba sin operador se puede leer muchas veces.
                    if last {
                        self.budget.work(idle_text(ops))?;
                    }
                    return Ok(content.len());
                }
                Token::Keyword(b"true") => ops.push(Obj::Bool(true)),
                Token::Keyword(b"false") => ops.push(Obj::Bool(false)),
                Token::Keyword(b"null") => ops.push(Obj::Null),
                Token::Keyword(op) => {
                    if op == b"BI" {
                        self.pure = None;
                        if !self.inline_image(&mut lx, res, last)? {
                            ops.truncate(kept);
                            return Ok(safe);
                        }
                    } else {
                        // Lo que se escribe ya se paga letra a letra, salvo que un tipo 3 anidado no llegue a dibujarse.
                        if self.type3.active || !matches!(op, b"Tj" | b"TJ" | b"'" | b"\"") {
                            self.budget.work(idle_text(ops))?;
                        }
                        self.op(op, ops, res)?;
                    }
                    ops.clear();
                    (safe, kept) = (lx.pos, 0);
                    if self.epoch_full() {
                        self.cut()?;
                    }
                    self.flatten_ahead();
                }
                first => {
                    match lx.object_from(first, false) {
                        Ok(o) => {
                            // Ningún operador pide dos operandos compuestos: con uno grande, los de antes sobran, y cada
                            // uno puede ocupar cientos de megas.
                            let bulky = |o: &Obj| match o {
                                Obj::Str(_) | Obj::Array(_) | Obj::Dict(_) => true,
                                Obj::Name(n) => n.len() > BULKY,
                                _ => false,
                            };
                            if lx.pos - from > BULKY && bulky(&o) {
                                self.budget.work(if let Obj::Str(_) = o { 0 } else { 8 * (lx.pos - from) as u64 })?;
                                ops.iter_mut().filter(|o| bulky(o)).for_each(|o| *o = Obj::Null);
                            }
                            ops.push(o)
                        }
                        Err(Error::Syntax(_)) => {} // cierre suelto: se ignora
                        Err(e) => return Err(e),
                    }
                    if !last && lx.pos == content.len() {
                        ops.truncate(kept);
                        return Ok(safe);
                    }
                    if ops.len() > MAX_OPERANDS {
                        self.budget.work(idle_text(ops))?;
                        ops.clear();
                        (safe, kept) = (lx.pos, 0);
                    }
                }
            }
        }
    }

    /// Manda aplanar, de tanda en tanda, las figuras nuevas de la página mientras se interpreta lo que sigue. Es un
    /// adelanto de `Tape::flats` a escala 1: lo que no salga, o si la escala es otra, se hace allí.
    fn flatten_ahead(&mut self) {
        let Some(beside) = self.beside.filter(|_| self.tape.direct) else { return };
        let (from, recent, list) = &mut self.flat;
        *from = (*from).min(self.tape.orders.len()); // la cinta se vacía al cambiar de época
        if self.tape.orders.len() - *from < 64 {
            return;
        }
        let done = &self.tape.ahead;
        // En encargos cortos: si la página acaba en un error, se espera al que esté en marcha.
        let send = |list: Vec<_>| {
            let done = done.clone();
            beside.push(Box::new(move |_| crate::repeat::ahead(list, &done)));
        };
        for o in &self.tape.orders[*from..] {
            let at = Arc::as_ptr(&o.path) as usize;
            // Una letra sale muchas veces.
            let seen = std::mem::replace(&mut recent[(at >> 4 ^ at >> 12) % 256], at) == at;
            let m = o.ctm.then(&Matrix::IDENTITY); // como allí, hasta en el signo de los ceros
            if let Some(key) = o.flat_key(&m).filter(|_| !seen) {
                list.push((key, o.path.clone(), o.shape.clone(), m));
                if list.len() == 256 {
                    send(std::mem::take(list));
                }
            }
        }
        *from = self.tape.orders.len();
        // De una o dos letras nuevas cuesta más el aviso: esperan a las siguientes, y las últimas a `Tape::flats`.
        if list.iter().map(|w| w.1.len()).sum::<usize>() >= 1024 {
            send(std::mem::take(list));
        }
    }

    fn op(&mut self, op: &[u8], ops: &[Obj], res: &Dict) -> Result<()> {
        if self.fx.uncolored && crate::tile::sets_color(op) {
            return Ok(()); // celda de un mosaico sin color propio
        }
        if self.type3.active && self.char_op(op, ops) {
            return Ok(());
        }
        if let Some(own) = self.pure
            && !crate::repeat::pure(op, ops, res, own)
        {
            self.pure = None;
        }
        match op {
            // Construcción del trazado.
            b"m" => {
                if let Some([x, y]) = nums(ops) {
                    self.grow(1, 1)?;
                    self.path.move_to(pt(x, y));
                    (self.start, self.cur) = (pt(x, y), Some(pt(x, y)));
                }
            }
            b"l" => {
                if let (Some([x, y]), Some(_)) = (nums(ops), self.cur) {
                    self.grow(1, 1)?;
                    self.path.line_to(pt(x, y));
                    self.cur = Some(pt(x, y));
                }
            }
            b"c" | b"v" | b"y" => {
                let Some(p0) = self.cur else { return Ok(()) };
                let c = match op {
                    b"c" => nums(ops),
                    b"v" => nums(ops).map(|[b, c, d, e]: [f64; 4]| [p0.x, p0.y, b, c, d, e]),
                    _ => nums(ops).map(|[a, b, d, e]: [f64; 4]| [a, b, d, e, d, e]),
                };
                if let Some([a, b, c, d, e, f]) = c {
                    self.grow(1, 3)?;
                    self.path.curve_to(pt(a, b), pt(c, d), pt(e, f));
                    self.cur = Some(pt(e, f));
                }
            }
            b"h" => {
                if self.cur.is_some() {
                    self.grow(1, 0)?;
                    self.path.close();
                    self.cur = Some(self.start);
                }
            }
            b"re" => {
                if let Some([x, y, w, h]) = nums(ops) {
                    self.grow(1, 4)?;
                    self.path.rect(x, y, w, h);
                    (self.start, self.cur) = (pt(x, y), Some(pt(x, y)));
                }
            }
            // Pintado.
            b"S" => self.paint(None, true, false)?,
            b"s" => self.paint(None, true, true)?,
            b"f" | b"F" => self.paint(Some(FillRule::NonZero), false, false)?,
            b"f*" => self.paint(Some(FillRule::EvenOdd), false, false)?,
            b"B" => self.paint(Some(FillRule::NonZero), true, false)?,
            b"B*" => self.paint(Some(FillRule::EvenOdd), true, false)?,
            b"b" => self.paint(Some(FillRule::NonZero), true, true)?,
            b"b*" => self.paint(Some(FillRule::EvenOdd), true, true)?,
            b"n" => self.paint(None, false, false)?,
            b"W" => self.clip = Some(FillRule::NonZero),
            b"W*" => self.clip = Some(FillRule::EvenOdd),
            // Estado.
            b"q" => {
                self.budget.work(SAVE)?;
                self.keep(size_of::<GState>() as u64)?;
                self.stack.push(self.gs.clone());
            }
            b"Q" => {
                if self.stack.len() > self.floor
                    && let Some(gs) = self.stack.pop()
                {
                    self.gs = gs;
                    self.unkeep(size_of::<GState>() as u64);
                }
            }
            b"cm" => {
                if let Some(m) = nums(ops) {
                    let ctm = matrix(m).then(&self.gs.ctm);
                    // Una matriz que desborda deja la anterior: nada de infinitos en la CTM.
                    if [ctm.a, ctm.b, ctm.c, ctm.d, ctm.e, ctm.f].iter().all(|v| v.is_finite()) {
                        self.gs.ctm = ctm;
                    }
                }
            }
            b"w" => self.gs.line_width = nums(ops).map_or(self.gs.line_width, |[w]| w.max(0.0)),
            b"J" => self.gs.cap = nums(ops).map_or(self.gs.cap, |[v]| cap(v)),
            b"j" => self.gs.join = nums(ops).map_or(self.gs.join, |[v]| join(v)),
            b"M" => self.gs.miter = nums(ops).map_or(self.gs.miter, |[v]| v),
            b"d" => {
                if let [.., Obj::Array(a), phase] = ops {
                    self.dash(a, phase)?;
                }
            }
            b"i" => self.gs.flatness = nums(ops).map_or(self.gs.flatness, |[v]| v),
            b"ri" => {
                if let Some(Obj::Name(n)) = ops.last() {
                    self.gs.intent = n.clone();
                }
            }
            b"gs" => {
                if let Some(Obj::Dict(d)) = self.resource(res, b"ExtGState", ops)? {
                    self.ext_gstate(&d)?;
                    self.pure = self.pure.filter(|_| self.gs.smask.is_none());
                }
            }
            // Color.
            b"g" | b"rg" | b"k" | b"G" | b"RG" | b"K" | b"cs" | b"CS" => self.color_op(op, ops, res)?,
            b"sc" | b"scn" | b"SC" | b"SCN" => {
                // Un nombre al final (`/P1 scn`) elige un patrón de /Pattern: mosaico (tile.rs) o sombreado.
                if !self.pattern(op, ops, res)? && !self.shading_pattern(op, ops, res)? {
                    self.color_op(op, ops, res)?;
                }
            }
            // Objetos externos.
            b"Do" => {
                if let Some(Obj::Stream(s)) = self.resource(res, b"XObject", ops)? {
                    let visible = self.xobject_visible(&s.dict)?;
                    match self.doc.at(&s.dict, b"Subtype")?.as_name() {
                        Some(b"Form") if visible => {
                            // En mitad de un texto: el grupo de las letras de antes no es cosa del formulario, que se guarda.
                            self.knock_out()?;
                            let saved = self.layers_marked_save();
                            let r =
                                if self.type3.active || !self.nested(&s, res)? { self.form(&s, res) } else { Ok(()) };
                            self.layers_marked_restore(saved);
                            r?;
                        }
                        Some(b"Image") if visible => self.image_op(&s, res)?,
                        _ => {}
                    }
                }
            }
            b"BMC" => self.marked_begin(ops, res, false)?,
            b"BDC" => self.marked_begin(ops, res, true)?,
            b"EMC" => self.marked_end(),
            b"BT" | b"ET" | b"Td" | b"TD" | b"Tm" | b"T*" | b"Tj" | b"TJ" | b"'" | b"\"" => {
                let mode = self.gs.text.mode;
                if self.layers_hidden() {
                    self.gs.text.mode = if mode >= 4 { 7 } else { 3 };
                }
                if matches!(op, b"Tj" | b"TJ" | b"'" | b"\"") && self.gs.text.mode != 3 {
                    self.no_dots()?;
                    self.ready()?;
                }
                let r = self.text_op(op, ops, res);
                self.gs.text.mode = mode;
                r?
            }
            b"Tc" => self.gs.text.char_space = nums(ops).map_or(self.gs.text.char_space, |[v]| v),
            b"Tw" => self.gs.text.word_space = nums(ops).map_or(self.gs.text.word_space, |[v]| v),
            b"Tz" => self.gs.text.scale = nums(ops).map_or(self.gs.text.scale, |[v]| v / 100.0),
            b"TL" => self.gs.text.leading = nums(ops).map_or(self.gs.text.leading, |[v]| v),
            b"Tr" => self.gs.text.mode = nums(ops).map_or(self.gs.text.mode, |[v]| v.clamp(0.0, 7.0) as u8),
            b"Ts" => self.gs.text.rise = nums(ops).map_or(self.gs.text.rise, |[v]| v),
            b"Tf" => {
                if let ([.., name @ Obj::Name(_), _], Some([size])) = (ops, nums(ops)) {
                    self.gs.text.font =
                        self.resource(res, b"Font", std::slice::from_ref(name)).ok().flatten().unwrap_or_default();
                    self.gs.text.size = size;
                }
            }
            b"sh" => self.shade_op(ops, res)?,
            // Lo demás (contenido marcado, BX/EX, operadores desconocidos) no dibuja nada.
            _ => {}
        }
        Ok(())
    }

    pub(crate) fn type3_active(&self) -> bool {
        self.type3.active
    }

    /// Memoria que no es de la cinta: sigue ocupada al empezar otra época.
    pub(crate) fn keep(&mut self, bytes: u64) -> Result<()> {
        self.budget.take(bytes)?;
        self.kept += bytes;
        self.peak = self.peak.max(self.budget.used().0);
        Ok(())
    }

    fn unkeep(&mut self, bytes: u64) {
        self.peak = self.peak.max(self.budget.used().0);
        self.budget.give(bytes);
        self.kept -= bytes;
    }

    /// Cobra la memoria de tantos operadores y puntos más de trazado.
    fn grow(&mut self, ops: u64, points: u64) -> Result<()> {
        let before = weight(self.grown);
        self.grown = (self.grown.0 + ops, self.grown.1 + points);
        self.keep(weight(self.grown) - before)
    }

    /// Formularios antiguos con recursos parciales: solo si falta toda
    /// la categoría se consulta el diccionario de la página.
    pub(crate) fn resource_category<'r>(&'r self, res: &'r Dict, category: &[u8]) -> &'r Dict {
        if res.get(category).is_none() { self.type3.page.unwrap_or(res) } else { res }
    }

    /// Entrada de `res[category]` nombrada por el último operando, resuelta.
    pub(crate) fn resource(&self, res: &Dict, category: &[u8], ops: &[Obj]) -> Result<Option<Obj>> {
        let Some(Obj::Name(name)) = ops.last() else { return Ok(None) };
        let Obj::Dict(c) = self.doc.at(self.resource_category(res, category), category)? else { return Ok(None) };
        Ok(Some(self.doc.at(&c, name)?).filter(|o| !o.is_null()))
    }

    fn dash(&mut self, array: &[Obj], phase: &Obj) -> Result<()> {
        self.budget.work(4 * array.len() as u64)?;
        let mut v = gr_base::try_vec(array.len(), 0.0)?;
        for (d, o) in v.iter_mut().zip(array) {
            *d = o.as_f64().unwrap_or(f64::NAN);
        }
        // Un patrón con negativos, no finitos o todo ceros no es un patrón: línea continua.
        let ok = v.iter().all(|d| d.is_finite() && *d >= 0.0) && v.iter().any(|d| *d > 0.0);
        // Buscar un periodo corto en el prefijo cuesta como mucho MAX_DASH² comparaciones.
        // Solo se prueba un candidato en la lista entera, y par para conservar tinta y hueco.
        if ok && v.len() >= MAX_DASH * MAX_DASH && v.len().is_multiple_of(2) {
            self.budget.work(2 * v.len() as u64)?;
            let repeats = |n: &usize| v.len().is_multiple_of(*n) && v[..MAX_DASH] == v[*n..*n + MAX_DASH];
            if let Some(n) = (2..=MAX_DASH).step_by(2).find(repeats)
                && v[n..] == v[..v.len() - n]
            {
                v.truncate(n);
            }
        }
        self.gs.dash = if ok { v.into() } else { Arc::new([]) };
        self.gs.dash_phase = phase.as_f64().filter(|p| p.is_finite()).unwrap_or(0.0);
        // La comparten todos los trazos que la usen; una corta cabe de sobra en lo que ya cobra cada uno.
        let long = if array.len() > MAX_DASH { size_of_val(&self.gs.dash[..]) } else { 0 };
        // Vive en el estado y en la pila de `q`, no en la cinta: cortar la época no la suelta.
        self.keep(long as u64)
    }

    /// Pinta el trazado (relleno, trazo o ambos), aplica el recorte pendiente y lo vacía.
    fn paint(&mut self, fill: Option<FillRule>, stroke: bool, close: bool) -> Result<()> {
        if close && self.cur.is_some() {
            self.path.close();
        }
        let grown = std::mem::take(&mut self.grown);
        let ops = grown.0;
        self.unkeep(weight(grown) - SEGMENT * ops);
        self.kept -= SEGMENT * ops; // el trazado pasa a ser de la cinta
        if fill.is_none() && !stroke && self.clip.is_none() {
            // Sin recorte no queda en ninguna parte: se cobra igual, pero ni se copia ni se suelta su memoria.
            self.path.clear();
            (self.cur, self.start) = (None, Point::default());
            return Ok(());
        }
        let path = Arc::new(std::mem::take(&mut self.path));
        (self.cur, self.start) = (None, Point::default());
        let clip = self.clip.take();
        if path.is_empty() {
            return Ok(());
        }
        if self.layers_hidden() {
            if let Some(rule) = clip {
                self.push_clip(path, rule)?;
            }
            return Ok(());
        }
        if fill.is_some() != stroke && clip.is_none() && self.speck(&path, ops, fill)? {
            return Ok(());
        }
        let group = self.stroke_group(fill.is_some() && stroke)?;
        let fill = match fill {
            Some(rule) if self.tile_fill(&path, rule)? => None, // mosaico de pocas casillas: ya pintado
            fill => fill,
        };
        let mut cut = self.gs.clip;
        if fill.is_some() && cut.is_some() {
            let area = path.bounds().transform(&self.gs.ctm);
            cut = self.cutting(area, false).1;
            self.open_clips(area, cut);
        }
        let gs = &self.gs;
        let blend = |gs: &crate::GState, alpha| Blend {
            mode: gs.blend,
            alpha,
            shape_alpha: gs.alpha_is_shape,
            smask: gs.smask.clone(),
        };
        if let Some(rule) = fill {
            self.budget.take(size_of::<Order>() as u64)?;
            self.put_ink(Order {
                tints: None,
                path: path.clone(),
                shape: Shape::Fill(rule),
                ctm: gs.ctm,
                paint: gs.fill.paint.clone(),
                blend: blend(gs, gs.alpha_fill),
                clip: cut,
            })?;
        }
        let gs = &self.gs;
        if stroke {
            let style = StrokeStyle {
                width: gs.line_width,
                cap: gs.cap,
                join: gs.join,
                miter: gs.miter,
                dash: gs.dash.clone(),
                phase: gs.dash_phase,
            };
            let outline = if gs.dash.is_empty() { outline_size(path.len()) } else { 512 * path.len() as u64 };
            let wide = gr_raster::wide_outline(&path, &style, &gs.ctm);
            self.budget.take(size_of::<Order>() as u64 + outline + wide)?;
            let order = Order {
                tints: None,
                path: path.clone(),
                ctm: gs.ctm,
                paint: gs.stroke.paint.clone(),
                blend: blend(gs, gs.alpha_stroke),
                clip: gs.clip,
                shape: Shape::Stroke(style.clone()),
            };
            if !self.tile_stroke(&path, &style)? {
                self.put_ink(order)?;
            }
        }
        self.end_group(group);
        if let Some(rule) = clip {
            self.push_clip(path, rule)?;
        }
        Ok(())
    }

    /// El color de `ink` si con él las figuras diminutas pueden ir por lotes: opaco y Normal, y a escala 1, que es
    /// en la que se mide su tamaño.
    fn speck_ink(&self, ink: &crate::Ink, alpha: f32) -> Option<gr_base::Rgba> {
        let ok = self.tape.direct
            && self.target.is_some_and(|t| t.2.is_none_or(|k| k == 1))
            && !self.fx.knockout
            && alpha >= 1.0
            && self.gs.blend == gr_comp::Mode::Normal
            && self.gs.smask.is_none();
        ink.paint.solid().filter(|c| ok && c[3] >= 1.0)
    }

    pub(crate) fn slim_clip(&self) -> bool {
        self.gs.clip.and_then(|i| self.tape.clips.get(i as usize)).is_some_and(Clip::slim)
    }

    /// Si es una figura opaca que no llega al píxel, la añade al lote que esté abierto (specks.rs).
    fn speck(&mut self, path: &Path, ops: u64, fill: Option<FillRule>) -> Result<bool> {
        let gs = &self.gs;
        let (kind, ink, alpha) = match fill {
            Some(rule) => (Kind::Fill(rule), &gs.fill, gs.alpha_fill),
            None => (Kind::Line { width: gs.line_width, cap: gs.cap }, &gs.stroke, gs.alpha_stroke),
        };
        let b = path.bounds();
        if !specks::fits(kind, &gs.ctm, b.x1 - b.x0, b.y1 - b.y0) || (fill.is_none() && !gs.dash.is_empty()) {
            return Ok(false);
        }
        let Some(ink) = self.speck_ink(ink, alpha) else { return Ok(false) };
        // Antes de pedir el lote: uno nuevo que se quede vacío se cobraría, y si hace falta uno nuevo depende del reparto.
        self.dots.clear();
        let ok = match fill {
            Some(_) => specks::outline(path, &mut self.dots),
            None => specks::segment(path).map(|pts| self.dots.extend(pts)).is_some(),
        };
        if ok {
            // Con un recorte que no sea mínimo no se mira: los lotes no lo hacen, y tiene que dar igual cómo se lean.
            let clip =
                if fill.is_some() && self.slim_clip() { self.cutting(b.transform(&gs.ctm), false).1 } else { gs.clip };
            let specks = self.tape.specks(kind, gs.ctm, clip, None, self.budget)?;
            specks.pts.extend_from_slice(&self.dots);
            specks.finish(ink);
            self.budget.take(self.dots.len() as u64 * SPECK.0 + SPECK.1)?;
            self.budget.give(SEGMENT * ops); // el trazado no llega a la cinta
        }
        Ok(ok)
    }

    /// El recorte que le hace falta a una figura que no se sale de `area`, en la página. Un rectángulo que la contiene no
    /// le quita nada, y aplicarlo contaría dos veces lo que cubren los bordes que compartan: de un cuadrado de un quinto
    /// de píxel recortado a sí mismo quedaría 1/625. El que heredó el formulario se queda: véase `repeat.rs`.
    ///
    /// Si la figura es justo su caja (`upright`), tampoco hace falta el que la corta a menos de un píxel de uno de sus lados:
    /// basta con lo que queda de ella, que se devuelve. El recorte cuenta entonces por los píxeles que toca, como la imagen
    /// (`image::whole`). De una página hecha de tiras de imagen, cada una recortada a su sitio, se vería el fondo por las juntas.
    pub(crate) fn cutting(&self, mut area: Rect, upright: bool) -> (Rect, Option<u32>) {
        const NEAR: f64 = 1e-6;
        const DEEP: usize = 64;
        let outer = self.floor.checked_sub(1).and_then(|i| self.stack.get(i)?.clip);
        let mut at = self.gs.clip;
        // `tile::joined` deshace en los bordes lo que quitan los dos. Y dos recortes que no se pisan, abiertos al mismo píxel,
        // dejarían ver ahí una raya de lo que no se ve.
        if self.fx.tiled || upright && self.disjoint(DEEP) {
            return (area, at);
        }
        // Con tope: cada figura de una página con miles de recortes anidados los recorrería todos.
        for _ in 0..DEEP {
            let Some(c) = at.filter(|_| at != outer).and_then(|i| self.tape.clips.get(i as usize)) else { break };
            let b = if upright { c.pixels() } else { c.bounds };
            let inside =
                b.x0 <= area.x0 + NEAR && b.y0 <= area.y0 + NEAR && b.x1 >= area.x1 - NEAR && b.y1 >= area.y1 - NEAR;
            let left = both(&b, &area);
            let trims = upright && near(&b, &area) && (left.x0 < left.x1 && left.y0 < left.y1);
            if !(inside || trims) || !self::upright(&c.path, &c.ctm) {
                break;
            }
            if !inside {
                area = left;
            }
            at = c.parent;
        }
        (area, at)
    }

    /// ¿Los recortes vigentes no tienen nada en común? Se miran los `deep` últimos.
    fn disjoint(&self, deep: usize) -> bool {
        let mut at = self.gs.clip;
        let mut left: Option<Rect> = None;
        for _ in 0..deep {
            let Some(c) = at.and_then(|i| self.tape.clips.get(i as usize)) else { break };
            left = Some(left.map_or(c.bounds, |l| both(&l, &c.bounds)));
            at = c.parent;
        }
        left.is_some_and(|l| l.x0 >= l.x1 || l.y0 >= l.y1)
    }

    /// Los recortes que [`Self::cutting`] ha quitado a una figura que llega a su borde, hasta `end`, cuentan también para las
    /// demás por los píxeles que tocan, como en los otros lectores. Si no, lo que se pinte encima la taparía solo en parte en el
    /// píxel del borde, y quedaría una raya de la de abajo alrededor.
    pub(crate) fn open_clips(&mut self, area: Rect, end: Option<u32>) {
        let mut at = self.gs.clip;
        while self.tape.direct
            && at != end
            && let Some(c) = at.and_then(|i| self.tape.clips.get_mut(i as usize))
        {
            let b = c.pixels();
            if near(&b, &area) && (c.ctm != Matrix::IDENTITY || c.path.bounds() != b) {
                let mut path = Path::new();
                path.rect(b.x0, b.y0, b.x1 - b.x0, b.y1 - b.y0);
                (c.path, c.ctm) = (Arc::new(path), Matrix::IDENTITY);
            }
            at = c.parent;
        }
    }

    pub(crate) fn push_clip(&mut self, path: Arc<Path>, rule: FillRule) -> Result<()> {
        self.budget.take(size_of::<Clip>() as u64)?;
        let id = u32::try_from(self.tape.clips.len()).map_err(|_| Error::Limit("recortes"))?;
        let ctm = self.gs.ctm;
        self.tape.clips.push(Clip { bounds: path.bounds().transform(&ctm), path, rule, ctm, parent: self.gs.clip });
        self.gs.clip = Some(id);
        Ok(())
    }

    /// Parámetros de un diccionario /ExtGState (tabla 58).
    fn ext_gstate(&mut self, d: &Dict) -> Result<()> {
        self.budget.work(marks::WORD * d.len() as u64)?;
        for (key, value) in d.iter() {
            let v = self.doc.resolve(value)?;
            let (num, flag) = (v.as_f64().filter(|n| n.is_finite()), v.as_bool());
            let gs = &mut self.gs;
            match key {
                b"LW" => gs.line_width = num.map_or(gs.line_width, |w| w.max(0.0)),
                b"LC" => gs.cap = num.map_or(gs.cap, cap),
                b"LJ" => gs.join = num.map_or(gs.join, join),
                b"ML" => gs.miter = num.unwrap_or(gs.miter),
                b"D" => {
                    if let Some([Obj::Array(a), phase]) = v.as_array() {
                        self.dash(a, phase)?;
                    }
                }
                b"RI" => gs.intent = v.as_name().map_or(gs.intent.clone(), Into::into),
                b"OP" => {
                    gs.overprint_stroke = flag.unwrap_or(gs.overprint_stroke);
                    // Sin `op`, `OP` vale para los dos.
                    if d.get(b"op").is_none() {
                        gs.overprint_fill = gs.overprint_stroke;
                    }
                }
                b"op" => gs.overprint_fill = flag.unwrap_or(gs.overprint_fill),
                b"OPM" => gs.overprint_mode = num.map_or(gs.overprint_mode, |n| n.clamp(0.0, 1.0) as u8),
                b"Font" => {
                    if let Some([font, size]) = v.as_array() {
                        gs.text.font = self.doc.resolve(font).unwrap_or_default();
                        self.gs.text.size = size.as_f64().unwrap_or(0.0);
                    }
                }
                // Las variantes «2» mandan sobre las viejas (y `d.iter()` las entrega después).
                b"BG" | b"BG2" => gs.black_generation = v,
                b"UCR" | b"UCR2" => gs.undercolor_removal = v,
                b"TR" | b"TR2" => gs.transfer = v,
                b"HT" => gs.halftone = v,
                b"FL" => gs.flatness = num.unwrap_or(gs.flatness),
                b"SM" => gs.smoothness = num.unwrap_or(gs.smoothness),
                b"SA" => gs.stroke_adjust = flag.unwrap_or(gs.stroke_adjust),
                b"BM" => self.gs.blend = self.blend_modes(&v)?,
                b"SMask" => self.gs.smask = self.soft_mask(&v)?,
                b"CA" => gs.alpha_stroke = num.map_or(gs.alpha_stroke, |a| a.clamp(0.0, 1.0) as f32),
                b"ca" => gs.alpha_fill = num.map_or(gs.alpha_fill, |a| a.clamp(0.0, 1.0) as f32),
                b"AIS" => gs.alpha_is_shape = flag.unwrap_or(gs.alpha_is_shape),
                b"TK" => gs.text_knockout = flag.unwrap_or(gs.text_knockout),
                _ => {}
            }
        }
        Ok(())
    }

    /// Un nombre, o una lista de la que vale el primero que se conozca.
    pub(crate) fn blend_modes(&self, v: &Obj) -> Result<gr_comp::Mode> {
        let names = v.as_array().unwrap_or(std::slice::from_ref(v));
        self.budget.work(4 * names.len() as u64)?;
        for v in names {
            if let Some(mode) = self.doc.resolve(v)?.as_name().and_then(blend_mode) {
                return Ok(mode);
            }
        }
        Ok(Default::default())
    }

    /// `Do` de un formulario: su contenido con /Matrix delante de la CTM, recortado a /BBox y con sus
    /// /Resources (o, si no trae, los de quien lo invoca). Público dentro del crate: las anotaciones y los
    /// patrones entran por aquí.
    pub(crate) fn form(&mut self, s: &Arc<Stream>, res: &Dict) -> Result<()> {
        self.form_on(s, res, None)
    }

    /// Como `form`; con `place`, esa es la CTM de su contenido, sin contar /Matrix.
    pub(crate) fn form_on(&mut self, s: &Arc<Stream>, res: &Dict, place: Option<Matrix>) -> Result<()> {
        if !self.running.insert(s.id.num) {
            return Ok(()); // se contiene a sí mismo: se omite
        }
        let r = self.deeper(|it| it.form_body(s, res, place));
        self.running.remove(&s.id.num);
        r
    }

    /// Ejecuta `f` con pila de sobra: cuando la de este hilo va llena, en otro, que se espera. Así la
    /// anidación la limita la memoria de la página y no un número.
    fn deeper(&mut self, f: impl FnOnce(&mut Self) -> Result<()> + Send) -> Result<()> {
        if self.stack_at.0.abs_diff(here()) < self.stack_at.1 {
            return f(self);
        }
        self.keep(STACK.1 as u64)?; // no es de la cinta: si dentro se corta la época, sigue ocupada
        let outer = self.stack_at;
        let r = std::thread::scope(|scope| {
            let thread = std::thread::Builder::new().stack_size(STACK.1).spawn_scoped(scope, || {
                pool::awaited();
                self.stack_at = (here(), STACK.1 - STACK_SPARE);
                f(self)
            });
            thread.map_err(|_| Error::Limit("pila"))?.join().unwrap_or_else(|e| std::panic::resume_unwind(e))
        });
        self.stack_at = outer;
        self.unkeep(STACK.1 as u64);
        r
    }

    fn form_body(&mut self, s: &Arc<Stream>, res: &Dict, place: Option<Matrix>) -> Result<()> {
        self.budget.work(CALL)?;
        let head = self.head(s)?;
        let res = head.res.as_dict().unwrap_or(res);
        // Estado y trazado de quien invoca, a salvo de lo que haga el formulario.
        // El estado va en la pila, donde `cut` encuentra los recortes que siguen en uso.
        self.keep(size_of::<GState>() as u64)?;
        self.stack.push(self.gs.clone());
        let saved = (
            std::mem::take(&mut self.path),
            std::mem::take(&mut self.grown),
            self.start,
            self.cur.take(),
            self.clip.take(),
        );
        let floor = std::mem::replace(&mut self.floor, self.stack.len());
        match (place, &head.matrix) {
            (Some(m), _) => self.gs.ctm = m,
            (None, Some(m)) => self.gs.ctm = m.then(&self.gs.ctm),
            _ => {}
        }
        self.gs.home = self.gs.ctm;
        let r = self.form_run(s, &head, res);
        self.pure = None;
        self.unkeep(((self.stack.len() + 1 - self.floor) * size_of::<GState>()) as u64);
        self.stack.truncate(self.floor);
        if let Some(gs) = self.stack.pop() {
            self.gs = gs;
        }
        self.floor = floor;
        self.unkeep(weight(self.grown));
        (self.path, self.grown, self.start, self.cur, self.clip) = saved;
        r
    }

    /// El contenido de un formulario, con el estado ya puesto: lo que dejó otra vez que heredó lo mismo o, si no se
    /// sabe, ejecutado.
    fn form_run(&mut self, s: &Arc<Stream>, head: &crate::group::Head, res: &Dict) -> Result<()> {
        let start = match self.seed(head, res)? {
            Some(seed) if self.recall(s, &seed)? => return Ok(()),
            Some(seed) => Some(self.watch(seed, head.res.as_dict().is_some())),
            None => None,
        };
        let g = self.form_group(&s.dict)?;
        let r = self.clip_to(head).and_then(|()| {
            let r = match &head.content {
                Some(c) => self
                    .budget
                    .work(marks::price(b' ', c) / 8)
                    .and_then(|()| self.run(c, res, &mut Vec::new(), true).map(|_| ())),
                None => {
                    let mut rd = epochs::Reader::default();
                    self.stream(s, None, res, &mut rd).and_then(|()| self.finish_reading(&mut rd, res))
                }
            };
            let r = r.and_then(|()| self.knock_out()); // un objeto de texto sin `ET` acaba con su contenido
            self.end_group(g);
            r
        });
        if let (Ok(()), Some(start)) = (&r, start) {
            self.store(s, start);
        }
        r
    }
}

fn cap(v: f64) -> Cap {
    match v as i64 {
        1 => Cap::Round,
        2 => Cap::Square,
        _ => Cap::Butt,
    }
}

fn join(v: f64) -> Join {
    match v as i64 {
        1 => Join::Round,
        2 => Join::Bevel,
        _ => Join::Miter,
    }
}
