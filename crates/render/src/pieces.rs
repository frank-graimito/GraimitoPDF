//! Análisis de un trozo de contenido sin el estado gráfico, para poder hacerlo en paralelo con los demás.
//!
//! Un hilo no sabe si su trozo empieza a mitad de una cadena o de un número: supone que se puede arrancar tras el
//! primer operador que vea, y quien junta los trozos (epochs.rs) comprueba que el anterior acaba justo ahí. De lo
//! que sigue, lo que se repite mucho sale ya masticado: trazados largos, figuras seguidas de un solo contorno y
//! cadenas seguidas de un solo renglón. Todo lo demás, y cualquier cosa rara, son rangos de bytes para el
//! intérprete de siempre, que también repite un lote entero si el estado gráfico no permite usarlo.
use super::marks::{Marks, View};
use super::text::Tiny;
use crate::specks::{Dabs, Kind, SPECK, Specks, curve, fits};
use gr_base::{FillRule, IRect, Matrix, Path, Point, Rgba};
use gr_doc::{Lexer, Token};
use gr_paint::ColorSpace;
use std::cell::RefCell;
use std::ops::Range;
use std::sync::Arc;

/// Unidades por lote, como mucho y para que compense.
const MOST: usize = 4096;
const FEW: usize = 16;
/// Puntos de una figura de lote (ver `specks::outline`) y operadores de un trazado que se entrega hecho.
const POINTS: usize = 64;
const LONG: usize = 8;
/// Bytes en los que se busca por dónde arrancar.
const SEEK: usize = 1 << 12;

/// Los espacios de `g`, `rg` y `k` en los recursos del flujo.
pub(crate) type Device = [ColorSpace; 3];

/// El estado gráfico que se supone, el último que se conozca. Con él los lotes se reducen a píxeles nada más
/// analizarlos, sin guardar sus puntos; quien los recibe comprueba que era el suyo.
#[derive(Clone)]
pub(crate) struct Guess {
    pub ctm: Matrix,
    pub page: IRect,
    /// Los trazos, si son continuos.
    pub line: Option<Kind>,
    /// La fuente de texto ilegible y su nombre.
    pub font: Option<(Box<[u8]>, Arc<Tiny>)>,
}

pub(crate) struct Piece {
    /// `marks::price` detrás de un blanco.
    pub cost: u64,
    /// Primer byte analizado; lo de antes toca comprobarlo.
    pub start: usize,
    /// Los elementos cubren `start..end` seguidos. Lo que quede detrás no se ha podido analizar.
    pub items: Vec<Item>,
    pub end: usize,
}

pub(crate) enum Item {
    Raw(Range<usize>),
    /// Tramo de un trazado que empieza por `m` o `re`; al acabar, dónde empezó su último contorno y dónde está.
    Path {
        path: Path,
        /// Los operadores que lo forman (`re` es uno) y sus puntos.
        ops: u64,
        points: u64,
        start: Point,
        cur: Point,
    },
    Figs(Figs),
    Texts(Texts),
}

/// Figuras de un solo contorno, pintadas todas con el mismo operador.
pub(crate) struct Figs {
    pub range: Range<usize>,
    /// Regla del relleno; `None` son trazos de un segmento.
    pub rule: Option<FillRule>,
    pub pts: Vec<Point>,
    pub ends: Vec<u32>,
    /// Color desde cada figura. Las de antes del primero llevan el que hubiera.
    pub inks: Vec<(u32, Rgba)>,
    /// Lados máximos de sus cajas.
    pub size: (f64, f64),
    /// Últimos operadores de espacio y de color, de relleno y de trazo: hay que dejarlos puestos.
    pub color: [Range<usize>; 4],
    /// Cuántas son. Si ya están hechas píxeles, con qué clase y matriz, y entonces no hay puntos.
    pub count: usize,
    /// Memoria que se cobra: la misma que figura a figura, aunque ya sean píxeles (epochs.rs).
    pub cost: u64,
    pub done: Option<(Kind, Matrix, Arc<Dabs>)>,
    /// Colores puestos desde la última figura.
    next: [Option<Rgba>; 2],
}

/// Cadenas, cada una en su `BT … ET` y con una sola colocación.
pub(crate) struct Texts {
    pub range: Range<usize>,
    /// Nombre en `Tf`: el mismo en todas.
    pub font: Range<usize>,
    pub at: Vec<Point>,
    /// Parte lineal de Tm y cuerpo desde cada cadena.
    pub forms: Vec<(u32, [f64; 5])>,
    /// Dónde acaba cada cadena en `bytes`.
    pub ends: Vec<u32>,
    pub bytes: Vec<u8>,
    /// Cuántas letras son.
    pub count: usize,
    /// Memoria que se cobra, como en [`Figs`].
    pub cost: u64,
    /// Qué letras llevan.
    pub used: Box<[bool; 256]>,
    /// Ya hechas píxeles: entonces no hay nada en lo anterior.
    pub early: Option<Specks>,
}

const fn classes() -> [u8; 256] {
    let mut t = [0; 256];
    let (s, d) = (b"\0\t\n\x0c\r ", b"()<>[]{}/%");
    let mut i = 0;
    while i < s.len() {
        t[s[i] as usize] = 1;
        i += 1;
    }
    i = 0;
    while i < d.len() {
        t[d[i] as usize] = 2;
        i += 1;
    }
    t
}

/// 0, carácter regular; 1, blanco; 2, delimitador.
static CLASS: [u8; 256] = classes();

const TEN: [f64; 19] =
    [1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16, 1e17, 1e18];

/// Número con signo y punto opcionales en `d[i..]`, y dónde acaba. `None` si es de otra forma o tiene tantas cifras
/// que convertirlo así no redondearía bien: mantisa y potencia de diez son exactas, y la división redondea una vez.
fn digits(d: &[u8], mut i: usize) -> Option<(f64, usize)> {
    let neg = d[i] == b'-';
    i += (neg || d[i] == b'+') as usize;
    let from = i;
    let mut m = 0u64;
    let mut run = |i: &mut usize| {
        let from = *i;
        while let Some(c) = d.get(*i).map(|c| c.wrapping_sub(b'0')).filter(|&c| c < 10) {
            m = m.wrapping_mul(10).wrapping_add(c as u64);
            *i += 1;
        }
        *i - from
    };
    let mut n = run(&mut i);
    let mut frac = 0;
    if d.get(i) == Some(&b'.') {
        i += 1;
        frac = run(&mut i);
        n += frac;
    }
    if n == 0 || i - from > 18 || m >= 1 << 53 || d.get(i).is_some_and(|&c| CLASS[c as usize] == 0) {
        return None;
    }
    let v = m as f64 / TEN[frac];
    Some((if neg { -v } else { v }, i))
}

#[derive(Default)]
struct Args {
    n: usize,
    v: [f64; 6],
    name: Range<usize>,
    text: Range<usize>,
}

impl Args {
    /// Los últimos `N` operandos, si no hay más que números.
    fn last<const N: usize>(&self) -> Option<[f64; N]> {
        self.v[..self.n].last_chunk().copied().filter(|_| self.name.is_empty() && self.text.is_empty())
    }
}

/// Una cadena: fuente, parte lineal de Tm y cuerpo, origen y texto.
type Line = (Range<usize>, [f64; 5], Point, Range<usize>);

enum Step {
    /// Operador de hasta tres letras, con operandos de los que se conocen aquí.
    Op(u32),
    /// Un operador entero, con algo que aquí no se mira.
    Odd,
    /// El operador no está entero, o hay que leerlo de otra manera.
    Stop,
}

/// El código de un operador para `match`.
const fn op(s: &[u8]) -> u32 {
    let (mut v, mut i) = (0, 0);
    while i < s.len() {
        v = v << 8 | s[i] as u32;
        i += 1;
    }
    v
}

macro_rules! ops {
    ($($name:ident = $text:literal),*) => { $(const $name: u32 = op($text);)* };
}
ops!(
    M = b"m",
    L = b"l",
    C = b"c",
    V = b"v",
    Y = b"y",
    H = b"h",
    RE = b"re",
    F = b"f",
    F_ = b"f*",
    F2 = b"F",
    S = b"S",
    G = b"g",
    RG = b"rg",
    K = b"k",
    CS = b"cs",
    SC = b"sc",
    SCN = b"scn",
    GS = b"G",
    RGS = b"RG",
    KS = b"K",
    CSS = b"CS",
    SCS = b"SC",
    SCNS = b"SCN",
    BT = b"BT",
    ET = b"ET",
    TF = b"Tf",
    TD = b"Td",
    TM = b"Tm",
    TJ = b"Tj",
    TJA = b"TJ"
);

/// Lo que se está juntando.
enum Run {
    None,
    Figs(Figs),
    Texts(Texts),
}

struct Scan<'a> {
    d: &'a [u8],
    marks: View<'a>,
    i: usize,
    device: &'a Device,
    /// El color con el que empieza cada uno de esos espacios: puede haber un `cs` por figura.
    first: [[f32; 3]; 3],
    items: Vec<Item>,
    run: Run,
    /// Dónde acaba la última unidad completa del lote y dónde empieza.
    done: usize,
    last: usize,
    /// Espacio de dispositivo vigente, de relleno y de trazo, si se sabe.
    space: [Option<usize>; 2],
    /// Lo que se supone, mientras no aparezca un operador que lo pueda cambiar.
    guess: Option<&'a Guess>,
    /// Memoria de un lote ya entregado.
    spare: Option<(Vec<Point>, Vec<u32>)>,
}

/// Analiza `d`. `None` si no se ve por dónde empezar.
pub(crate) fn analyze(d: &[u8], device: &Device, guess: Option<&Guess>) -> Option<Piece> {
    thread_local!(static MARKS: RefCell<Marks> = RefCell::default());
    let start = seek(d)?;
    MARKS.with_borrow_mut(|marks| {
        let (marks, cost) = marks.view(d);
        let (items, run, space) = (Vec::new(), Run::None, [None; 2]);
        let (done, last, spare) = (start, start, None);
        let first = device.each_ref().map(|c| c.to_rgb(&c.initial()));
        let mut s = Scan { d, marks, i: start, device, first, items, run, done, last, space, guess, spare };
        while s.unit() {}
        s.close();
        Some(Piece { cost, start, items: s.items, end: s.i })
    })
}

/// Los números que llevan los operadores que más se repiten, con el espacio de color vigente; de los demás no se sabe,
/// o llevan otras cosas.
#[inline(always)]
fn count(code: u32, space: [Option<usize>; 2]) -> Option<usize> {
    match code {
        M | L => Some(2),
        C => Some(6),
        V | Y | RE => Some(4),
        H | F | F2 | F_ | S | BT | ET => Some(0),
        RG | RGS => Some(3),
        SC | SCN => space[0].map(|s| [1, 3, 4][s]),
        SCS | SCNS => space[1].map(|s| [1, 3, 4][s]),
        TM => Some(6),
        TD => Some(2),
        _ => None,
    }
}

/// Tras el primer operador frecuente que tenga un blanco a cada lado.
fn seek(d: &[u8]) -> Option<usize> {
    let mut i = 1;
    while i < d.len().min(SEEK) {
        let from = i;
        while i < d.len() && CLASS[d[i] as usize] == 0 {
            i += 1;
        }
        if CLASS[d[from - 1] as usize] == 1
            && d.get(i).is_some_and(|&c| CLASS[c as usize] == 1)
            && matches!(
                &d[from..i],
                b"m" | b"l" | b"c" | b"v" | b"y" | b"h" | b"re" | b"f" | b"f*" | b"S" | b"n" | b"Q" | b"ET"
            )
        {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

impl Scan<'_> {
    /// Lee operandos y su operador.
    fn step(&mut self, a: &mut Args) -> Step {
        let from = self.i;
        (a.n, a.name, a.text) = (0, 0..0, 0..0);
        let d = self.d;
        let (marks, space) = (self.marks, self.space);
        if let Some(q) = marks.quick(from, &mut a.v, |code| count(code, space)) {
            (self.i, a.n) = (q.end, q.n);
            return Step::Op(q.code);
        }
        let mut i = from;
        loop {
            i = marks.skip(i);
            let Some(&c) = d.get(i) else { return Step::Stop };
            match c {
                b'0'..=b'9' | b'-' | b'.' | b'+' if a.n < a.v.len() => {
                    let Some((v, end)) = marks.number(i).or_else(|| digits(d, i)) else { return self.odd() };
                    a.v[a.n] = v;
                    a.n += 1;
                    i = end;
                }
                b'/' if a.name.is_empty() => {
                    let start = i + 1;
                    i = self.regular(start);
                    if i == start || matches!(d.get(i), Some(b'#' | b'\\')) {
                        return self.odd();
                    }
                    a.name = start..i;
                }
                b'(' | b'[' if a.text.is_empty() => {
                    // Una cadena sin escapes, sola o como único elemento de una lista.
                    let mut at = i;
                    if c == b'[' {
                        at = marks.skip(i + 1);
                        if d.get(at) != Some(&b'(') {
                            return self.odd();
                        }
                    }
                    let start = at + 1;
                    at = self.regular(start);
                    while d.get(at).is_some_and(|c| !matches!(c, b')' | b'(' | b'\\' | b'\r')) {
                        at = self.regular(at + 1);
                    }
                    if d.get(at) != Some(&b')') || at == start {
                        return self.odd();
                    }
                    a.text = start..at;
                    at += 1;
                    if c == b'[' {
                        at = marks.skip(at);
                        if d.get(at) != Some(&b']') {
                            return self.odd();
                        }
                        at += 1;
                    }
                    i = at;
                }
                b'%' => {
                    while d.get(i).is_some_and(|&c| c != b'\n' && c != b'\r') {
                        i += 1;
                    }
                }
                _ => match CLASS[c as usize] {
                    1 => {} // más blancos
                    2 => return self.odd(),
                    _ => {
                        let start = i;
                        i = self.regular(i);
                        if i == d.len() {
                            return Step::Stop;
                        }
                        let code = d[start..i].iter().take(4).fold(0, |v, &c| v << 8 | c as u32);
                        if i - start > 3
                            || matches!(d[start], b'0'..=b'9' | b'-' | b'.' | b'+')
                            || matches!(d[i], b'\\' | b'#')
                            || code == op(b"BI")
                        {
                            return self.odd();
                        }
                        self.i = i;
                        return Step::Op(code);
                    }
                },
            }
        }
    }

    /// Primer byte desde `i` que no es un carácter normal, o es `\` o `#`; si no hay, el final.
    #[inline(always)]
    fn regular(&self, mut i: usize) -> usize {
        loop {
            let n = self.marks.word(i);
            if n < 64 || i + 57 >= self.d.len() {
                return (i + n).min(self.d.len());
            }
            i += 57;
        }
    }

    /// Salta un operador con el analizador de siempre.
    fn odd(&mut self) -> Step {
        let mut lx = Lexer::new(self.d, self.i);
        loop {
            let t = lx.token();
            if lx.pos == self.d.len() {
                return Step::Stop;
            }
            match t {
                Token::Eof | Token::Keyword(b"BI") => return Step::Stop,
                Token::Keyword(b"true" | b"false" | b"null") => {}
                Token::Keyword(_) => {
                    self.i = lx.pos;
                    return Step::Odd;
                }
                first => {
                    // Sus errores los dará quien lo ejecute.
                    if matches!(lx.object_from(first, false), Err(e) if !matches!(e, gr_base::Error::Syntax(_)))
                        || lx.pos == self.d.len()
                    {
                        return Step::Stop;
                    }
                }
            }
        }
    }

    fn raw(&mut self, from: usize, to: usize) {
        if from == to {
            return;
        }
        match self.items.last_mut() {
            Some(Item::Raw(r)) if r.end == from => r.end = to,
            _ => self.items.push(Item::Raw(from..to)),
        }
    }

    /// Entrega el lote.
    fn close(&mut self) {
        let done = self.done;
        match std::mem::replace(&mut self.run, Run::None) {
            Run::None => {}
            Run::Figs(mut f) => {
                f.range.end = done;
                f.count = f.ends.len();
                f.cost = f.pts.len() as u64 * SPECK.0 + f.count as u64 * SPECK.1;
                if f.count < FEW {
                    self.raw(f.range.start, done);
                } else if let Some((kind, ctm, page)) = self.settled(&f) {
                    let mut s = Specks { pts: f.pts, ends: f.ends, inks: f.inks, ..Specks::new(kind, ctm) };
                    let dabs = Arc::new(s.dabs(&ctm, page));
                    s.pts.clear();
                    s.ends.clear();
                    self.items.push(Item::Figs(Figs {
                        pts: Vec::new(),
                        ends: Vec::new(),
                        inks: s.inks,
                        done: Some((kind, ctm, dabs)),
                        ..f
                    }));
                    self.spare = Some((s.pts, s.ends));
                } else {
                    self.items.push(Item::Figs(f));
                }
            }
            Run::Texts(mut t) => {
                // La última la ejecuta el intérprete: así queda puesto todo el estado de texto.
                let n = t.ends.len().saturating_sub(1);
                if n >= FEW {
                    t.range.end = self.last;
                    t.at.truncate(n);
                    t.ends.truncate(n);
                    t.bytes.truncate(t.ends[n - 1] as usize);
                    t.count = t.bytes.len();
                    t.cost = n as u64 * SPECK.1 + t.count as u64;
                    t.bytes.iter().for_each(|&b| t.used[b as usize] = true);
                    if let Some(g) = self.guess
                        && let Some((name, font)) = &g.font
                        && self.d[t.font.clone()] == **name
                        && t.forms.iter().all(|f| font.fits(&f.1, &g.ctm))
                    {
                        let mut s = Specks {
                            pts: std::mem::take(&mut t.at),
                            ends: std::mem::take(&mut t.ends),
                            inks: vec![(0, [0.0; 4])],
                            font: Some(font.clone()),
                            bytes: std::mem::take(&mut t.bytes),
                            forms: std::mem::take(&mut t.forms),
                            ..Specks::new(Kind::Text { pen: None }, g.ctm)
                        };
                        let done = Some(Arc::new(s.dabs(&g.ctm, g.page)));
                        s = Specks { font: s.font, inks: s.inks, done, ..Specks::new(Kind::Text { pen: None }, g.ctm) };
                        t.early = Some(s);
                    }
                    self.items.push(Item::Texts(t));
                    self.raw(self.last, done);
                } else {
                    self.raw(t.range.start, done);
                }
            }
        }
    }

    /// Si el lote se puede reducir ya a píxeles: su clase, la matriz y la página.
    fn settled(&self, f: &Figs) -> Option<(Kind, Matrix, IRect)> {
        let g = self.guess?;
        let kind = f.rule.map(Kind::Fill).or(g.line)?;
        // El color de antes de la primera figura no se conoce, y podría ser el de la siguiente.
        let ok = f.inks.first().is_some_and(|i| i.0 == 0) && fits(kind, &g.ctm, f.size.0, f.size.1);
        ok.then_some((kind, g.ctm, g.page))
    }

    /// Lee una unidad: una figura, un cambio de color, una cadena, un trazado u otro operador. `false` al acabar.
    fn unit(&mut self) -> bool {
        let from = self.i;
        let mut a = Args::default();
        let code = match self.step(&mut a) {
            Step::Stop => {
                self.i = from;
                return false;
            }
            Step::Odd => 0,
            Step::Op(c) => c,
        };
        match code {
            M | RE => {
                if self.figure(from, code, a) {
                    return true;
                }
                self.path(from)
            }
            G | RG | K | CS | SC | SCN | GS | RGS | KS | CSS | SCS | SCNS if self.color(code, &a, from) => true,
            BT if self.text(from) => true,
            _ => {
                self.close();
                self.space = [None; 2];
                // Lo que no se sabe que deje en paz la matriz, el grosor o el texto puede cambiarlos.
                if !matches!(code, L | C | V | Y | H | F | F2 | F_ | S | BT | ET | TF | TD | TM | TJ | TJA) {
                    self.guess = None;
                }
                self.raw(from, self.i);
                true
            }
        }
    }

    fn figs(&mut self, from: usize) -> Option<&mut Figs> {
        if !matches!(&self.run, Run::Figs(f) if f.ends.len() < MOST) {
            self.close();
            let (pts, ends) = self.spare.take().unwrap_or_default();
            self.run = Run::Figs(Figs {
                range: from..from,
                rule: None,
                pts,
                ends,
                inks: Vec::new(),
                size: (0.0, 0.0),
                color: [0..0, 0..0, 0..0, 0..0],
                next: [None; 2],
                count: 0,
                cost: 0,
                done: None,
            });
            self.done = from;
        }
        match &mut self.run {
            Run::Figs(f) => Some(f),
            _ => None,
        }
    }

    /// Una figura del lote en curso, o de uno nuevo, que empieza en `from` con el operador `code`, ya leído. `false` y
    /// de vuelta en `from` si no es de esas.
    fn figure(&mut self, from: usize, code: u32, a: Args) -> bool {
        // Antes de pedir sitio para los puntos: así heredan el del lote que se cierra.
        if matches!(&self.run, Run::Figs(f) if f.ends.len() == MOST) {
            self.close();
        }
        let mut pts = match &mut self.run {
            Run::Figs(f) => std::mem::take(&mut f.pts),
            _ => self.spare.as_mut().map_or(Vec::new(), |s| std::mem::take(&mut s.0)),
        };
        let base = pts.len();
        let found = self.outline(&mut pts, base, code, a);
        let (Some((rule, size)), to) = (found, self.i) else {
            self.i = from;
            pts.truncate(base);
            match (&mut self.run, &mut self.spare) {
                (Run::Figs(f), _) => f.pts = pts,
                (_, Some(s)) => s.0 = pts,
                _ => {}
            }
            return false;
        };
        // Otra forma de pintar es otro lote.
        if matches!(&self.run, Run::Figs(f) if !f.ends.is_empty() && f.rule != rule) {
            let tail = pts.split_off(base);
            if let Run::Figs(f) = &mut self.run {
                f.pts = pts;
            }
            self.close();
            pts = tail;
        }
        let Some(f) = self.figs(from) else { return false };
        (f.rule, f.pts) = (rule, pts);
        if let Some(c) = f.next[rule.is_none() as usize].take()
            && f.inks.last().is_none_or(|l| l.1 != c)
        {
            f.inks.push((f.ends.len() as u32, c));
        }
        f.ends.push(f.pts.len() as u32);
        f.size = (f.size.0.max(size.0), f.size.1.max(size.1));
        (self.last, self.done, self.i) = (from, to, to);
        true
    }

    /// Los puntos de una figura con las curvas en cuerdas, como los de `specks::outline`, su regla y su caja.
    fn outline(
        &mut self,
        pts: &mut Vec<Point>,
        base: usize,
        mut code: u32,
        mut a: Args,
    ) -> Option<(Option<FillRule>, (f64, f64))> {
        let (mut lo, mut hi) = (Point { x: f64::MAX, y: f64::MAX }, Point { x: f64::MIN, y: f64::MIN });
        let mut add = |p: Point| {
            lo = Point { x: lo.x.min(p.x), y: lo.y.min(p.y) };
            hi = Point { x: hi.x.max(p.x), y: hi.y.max(p.y) };
            p
        };
        let (mut n, mut closed) = (0, false);
        let rule = loop {
            n += 1;
            match code {
                M if n == 1 => {
                    let [x, y] = a.last()?;
                    pts.push(add(Point { x, y }));
                }
                RE if n == 1 => {
                    let [x, y, w, h] = a.last()?;
                    for (x, y) in [(x, y), (x + w, y), (x + w, y + h), (x, y + h)] {
                        pts.push(add(Point { x, y }));
                    }
                    (n, closed) = (5, true);
                }
                L if !closed => {
                    let [x, y] = a.last()?;
                    pts.push(add(Point { x, y }));
                }
                C | V | Y if !closed => {
                    let &o = pts.last()?;
                    let [p, q, r] = if code == C {
                        let [a, b, c, d, e, f] = a.last()?;
                        [Point { x: a, y: b }, Point { x: c, y: d }, Point { x: e, y: f }]
                    } else {
                        let [a, b, c, d] = a.last()?;
                        let (p, q) = (Point { x: a, y: b }, Point { x: c, y: d });
                        if code == V { [o, p, q] } else { [p, q, q] }
                    };
                    curve([o, add(p), add(q), add(r)], pts);
                }
                H if !closed => closed = true,
                F | F2 => break Some(FillRule::NonZero),
                F_ => break Some(FillRule::EvenOdd),
                S if n == 3 && !closed && pts.len() == base + 2 => break None,
                _ => return None,
            }
            if n > POINTS || pts.len() - base > POINTS {
                return None;
            }
            let Step::Op(next) = self.step(&mut a) else { return None };
            code = next;
        };
        Some((rule, (hi.x - lo.x, hi.y - lo.y)))
    }

    /// Un color de dispositivo: se apunta en el lote. `false` si es de otro espacio.
    fn color(&mut self, code: u32, a: &Args, from: usize) -> bool {
        let to = self.i;
        let class = matches!(code, GS | RGS | KS | CSS | SCS | SCNS) as usize;
        let set = matches!(code, CS | CSS);
        let space = match code {
            CS | CSS if a.n == 0 => match &self.d[a.name.clone()] {
                b"DeviceGray" => Some(0),
                b"DeviceRGB" => Some(1),
                b"DeviceCMYK" => Some(2),
                _ => None,
            },
            G | GS => Some(0),
            RG | RGS => Some(1),
            K | KS => Some(2),
            SC | SCN | SCS | SCNS => self.space[class],
            _ => None,
        };
        let Some(space) = space else { return false };
        let n = [1, 3, 4][space];
        let cs = &self.device[space];
        if !cs.marks() || cs.comps() != n || !a.text.is_empty() || (!set && (a.n != n || !a.name.is_empty())) {
            return false;
        }
        let mut rgb = [[0.0; 3]];
        if set {
            rgb[0] = self.first[space];
        } else {
            // `to_rgb`, sin reservar memoria: puede haber un color por figura.
            let v: [&[f64]; 4] = [&a.v[0..1], &a.v[1..2], &a.v[2..3], &a.v[3..4]];
            cs.convert(&v[..n], &mut rgb);
        }
        let [[r, g, b]] = rgb;
        let Some(f) = self.figs(from) else { return false };
        f.next[class] = Some([r, g, b, 1.0]);
        if set || matches!(code, G | RG | K | GS | RGS | KS) {
            f.color[2 * class] = from..to;
            f.color[2 * class + 1] = 0..0;
        } else {
            f.color[2 * class + 1] = from..to;
        }
        self.space[class] = Some(space);
        (self.last, self.done) = (from, to);
        true
    }

    /// Lo que sigue a un `BT`: fuente, colocación, una cadena y `ET`. `false` y todo como estaba si es otra cosa.
    fn text(&mut self, from: usize) -> bool {
        let after = self.i;
        let Some((font, form, at, text)) = self.line() else {
            self.i = after;
            return false;
        };
        let d = self.d;
        if !matches!(&self.run, Run::Texts(t) if t.ends.len() < MOST && d[t.font.clone()] == d[font.clone()]) {
            self.close();
            self.run = Run::Texts(Texts {
                range: from..from,
                font,
                at: Vec::new(),
                forms: Vec::new(),
                ends: Vec::new(),
                bytes: Vec::new(),
                count: 0,
                cost: 0,
                used: Box::new([false; 256]),
                early: None,
            });
        }
        if let Run::Texts(t) = &mut self.run {
            if t.forms.last().is_none_or(|l| l.1 != form) {
                t.forms.push((t.ends.len() as u32, form));
            }
            t.at.push(at);
            t.bytes.extend_from_slice(&d[text]);
            t.ends.push(t.bytes.len() as u32);
        }
        (self.last, self.done) = (from, self.i);
        true
    }

    fn line(&mut self) -> Option<Line> {
        let mut a = Args::default();
        let (mut font, mut size, mut m, mut text) = (0..0, 0.0, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], 0..0);
        for _ in 0..8 {
            let Step::Op(code) = self.step(&mut a) else { return None };
            match code {
                // Un Tf posterior a la cadena cambia el estado que hereda el siguiente BT, no la cadena ya pintada.
                TF if text.is_empty() && a.n == 1 && !a.name.is_empty() && a.text.is_empty() => {
                    (font, size) = (a.name.clone(), a.v[0])
                }
                TD if text.is_empty() => {
                    // Como `translate(x, y).then(&line)`.
                    let [x, y] = a.last()?;
                    let [a, b, c, d, e, f] = m;
                    m = [a, b, c, d, x * a + y * c + e, x * b + y * d + f];
                }
                TM if text.is_empty() => m = a.last()?,
                TJ | TJA if text.is_empty() && !a.text.is_empty() && a.n == 0 && a.name.is_empty() => {
                    text = a.text.clone();
                }
                ET if !text.is_empty() && !font.is_empty() => {
                    let [a, b, c, d, e, f] = m;
                    return Some((font, [a, b, c, d, size], Point { x: e, y: f }, text));
                }
                _ => return None,
            }
        }
        None
    }

    /// Un trazado largo, de `m` o `re` hasta el primer operador que no sea de construcción.
    fn path(&mut self, from: usize) -> bool {
        self.close();
        let mut a = Args::default();
        let (mut path, mut ops, mut points) = (Path::new(), 0, 0);
        let (mut start, mut cur) = (Point::default(), Point::default());
        self.i = from;
        loop {
            let at = self.i;
            let code = match self.step(&mut a) {
                Step::Op(code) if add(&mut path, code, &a, &mut start, &mut cur) => code,
                _ => {
                    self.i = at;
                    break;
                }
            };
            points += match code {
                C | V | Y => 3,
                H => 0,
                RE => 4,
                _ => 1,
            };
            ops += 1;
        }
        if path.is_empty() {
            // Le faltan operandos: que lo salte el intérprete.
            if !matches!(self.step(&mut a), Step::Op(_)) {
                return false;
            }
            self.raw(from, self.i);
        } else if path.len() < LONG {
            self.raw(from, self.i);
        } else {
            self.items.push(Item::Path { path, ops, points, start, cur });
        }
        self.done = self.i;
        true
    }
}

/// Añade a `path` un operador de construcción. `false` si no lo es o le faltan operandos.
fn add(path: &mut Path, code: u32, a: &Args, start: &mut Point, cur: &mut Point) -> bool {
    let p = |x, y| Point { x, y };
    match code {
        M => {
            let Some([x, y]) = a.last() else { return false };
            path.move_to(p(x, y));
            (*start, *cur) = (p(x, y), p(x, y));
        }
        L => {
            let Some([x, y]) = a.last() else { return false };
            path.line_to(p(x, y));
            *cur = p(x, y);
        }
        C => {
            let Some([a, b, c, d, e, f]) = a.last() else { return false };
            path.curve_to(p(a, b), p(c, d), p(e, f));
            *cur = p(e, f);
        }
        V | Y => {
            let Some([a, b, c, d]) = a.last() else { return false };
            if code == V {
                path.curve_to(*cur, p(a, b), p(c, d))
            } else {
                path.curve_to(p(a, b), p(c, d), p(c, d))
            }
            *cur = p(c, d);
        }
        H => {
            path.close();
            *cur = *start;
        }
        RE => {
            let Some([x, y, w, h]) = a.last() else { return false };
            path.rect(x, y, w, h);
            (*start, *cur) = (p(x, y), p(x, y));
        }
        _ => return false,
    }
    true
}

#[test]
fn device_operators_set_space_in_batches() {
    let device = [1, 3, 4].map(|n| ColorSpace::device(n).unwrap());
    let data = format!("0 0 m .4 g .5 sc 1 0 0 RG 0 1 0 SC {} Q ", "0 0 .1 .1 re f ".repeat(FEW));
    let piece = analyze(data.as_bytes(), &device, None).unwrap();
    let colors = piece.items.into_iter().find_map(|i| match i {
        Item::Figs(f) => Some(f.color.map(|r| data[r].trim())),
        _ => None,
    });
    assert_eq!(colors, Some([".4 g", ".5 sc", "1 0 0 RG", "0 1 0 SC"]));
}
