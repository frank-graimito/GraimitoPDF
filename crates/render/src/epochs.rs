//! Contenidos gigantes. El flujo se infla por trozos y se interpreta trozo a trozo; la cinta se vacía sobre
//! una página que persiste (`tape::Canvas`) cada vez que pasa de un tamaño. Ni el contenido inflado ni la
//! lista de órdenes están nunca enteros en memoria.
use super::Interp;
use super::marks::price;
use super::pieces::{Device, Figs, Guess, Item, Piece, Texts, analyze};
use crate::color::{Space, reading};
use crate::specks::{self, Kind, Specks};
use crate::tape::{Canvas, Tape};
use gr_base::{Error, IRect, Result, Solid, pool};
use gr_doc::{Dict, Doc, Obj, Stream, StreamData, is_space};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

/// Lo que decodifica un filtro que no se puede leer por trozos (LZW, ASCII85...).
const MAX_WHOLE: usize = 512 << 20;
/// Lo que puede ocupar un solo elemento del contenido (una cadena, una imagen en línea) cortado entre trozos.
const MAX_CARRY: usize = 256 << 20;
/// Bytes de cinta por época y, como mucho, de contenido por trozo. `GRAIMITO_EPOCH` lo cambia en las pruebas:
/// los bordes entre épocas o con un grupo abierto pueden quedarse a escala 1 sin repaso.
static EPOCH: LazyLock<u64> = LazyLock::new(|| {
    std::env::var("GRAIMITO_EPOCH").ok().and_then(|v| v.parse().ok()).filter(|&n| n > 0).unwrap_or(96 << 20)
});

/// Bytes de cinta con los que se cierra una época.
pub(crate) fn epochs_limit() -> u64 {
    *EPOCH
}

/// Lectura a medias: lo que quedó sin consumir del trozo anterior.
#[derive(Default)]
pub(super) struct Reader {
    carry: Vec<u8>,
    /// Con menos bytes que estos no se vuelve a intentar: un token enorme se relee un número logarítmico
    /// de veces, no una por trozo.
    need: usize,
    ops: Vec<Obj>,
    /// Último byte cobrado, y los octavos de unidad que aún no hacen una.
    paid: (u8, u64),
}

/// Contenido que se analiza de una vez: menos no compensa repartirlo.
const PIECE: usize = 1 << 20;
/// Veces que se puede suponer mal el estado gráfico de un trozo antes de dejar de hacerlo.
const MISSES: usize = 8;
/// Bytes de máscaras suaves que pasan de una época a otra sin mirar si las tiene puestas alguien.
const MASKS: u64 = 128 << 20;

/// Blancos con los que empieza `d`, a saltos de 64: los hay de gigabytes.
fn blanks(d: &[u8]) -> usize {
    // `is_space` sin cortocircuitos, para que se vectorice.
    let one = |b: u8| (b == 0) | (b == 9) | (b == 10) | (b == 12) | (b == 13) | (b == 32);
    let blank = |c: &&[u8; 64]| c.iter().fold(true, |all, &b| all & one(b));
    64 * d.as_chunks::<64>().0.iter().take_while(blank).count()
}

/// Flujos de una página que se inflan a la vez, y lo más que puede ocupar cada uno, en el fichero e inflado.
pub(super) const TOGETHER: usize = 32;
const SMALL: (usize, usize) = (256 << 10, 1 << 20);

/// El contenido de un flujo pequeño, ya inflado. `None`: es grande o tiene algo raro, y se lee como siempre.
pub(super) fn small<'a>(doc: &'a Doc, s: &Stream) -> Option<StreamData<'a>> {
    let data = (doc.stream_raw(s).len() <= SMALL.0).then(|| doc.stream(s, SMALL.1).ok()).flatten()?;
    (data.complete && data.codec.is_none()).then_some(data)
}

impl Interp<'_> {
    /// Ejecuta un flujo de contenido, que puede venir ya leído y con sus fuentes abiertas (`ready`). Lo que quede cortado
    /// al final espera en `rd` al flujo siguiente o a [`Interp::finish_reading`].
    pub(super) fn stream(
        &mut self,
        s: &Stream,
        ready: Option<StreamData<'_>>,
        res: &Dict,
        rd: &mut Reader,
    ) -> Result<()> {
        let fresh = ready.is_none();
        let (data, deflated) = match ready {
            Some(data) => (data, false),
            None => self.doc.stream_deflated(s, MAX_WHOLE)?,
        };
        // `price` solo ve lo que sale: esto es lo que se lee y lo que inflan los filtros de en medio.
        self.budget.work(reading(self.doc, s, data.inflated))?;
        if data.codec.is_some() {
            return Ok(()); // un flujo de imagen no es contenido
        }
        let whole = data.data.len() as u64;
        rd.paid.0 = 0;
        // Los colores de un lote se calculan con los espacios de este flujo.
        let device = match (self.device_space(1, res)?, self.device_space(3, res)?, self.device_space(4, res)?) {
            // En una celda sin color propio o en un glifo hay operadores que no cuentan: van uno a uno.
            _ if self.fx.uncolored || self.type3.active => None,
            (Space::Color(g), Space::Color(rgb), Space::Color(cmyk)) => Some([g, rgb, cmyk]),
            _ => None,
        };
        let device = device.as_ref();
        let mut done = Ok(());
        // Un flujo cortado o corrupto se ejecuta hasta donde llegue.
        let mut blocks = 0;
        let complete = if deflated {
            let guess = Mutex::new(self.guess());
            let now = || guess.lock().unwrap_or_else(PoisonError::into_inner);
            let map = |bytes: &[u8]| {
                let piece = device.filter(|_| bytes.len() <= *EPOCH as usize).and_then(|device| {
                    let guess = now().clone();
                    analyze(bytes, device, guess.as_ref())
                });
                (piece.as_ref().map_or_else(|| price(b' ', bytes), |p| p.cost), piece)
            };
            // Sin nada que deshacer antes, los datos son los del fichero: `pread` cuesta menos que un fallo por página.
            let whole = std::ptr::eq(&*data.data, self.doc.stream_raw(s));
            let doc = self.doc;
            let read = |at: usize, out: &mut [u8]| match whole {
                true => doc.stream_copy(s, at, out),
                false => out.copy_from_slice(&data.data[at..at + out.len()]),
            };
            let mut first = true;
            let consume = |bytes: &[u8], piece: Option<(u64, Option<_>)>| {
                // Solo en el primer trozo: buscarlas en todos, en serie, cuesta más de lo que ahorra.
                if std::mem::take(&mut first) {
                    self.open_fonts(&[bytes], res);
                }
                let (cost, piece) = piece.unwrap_or_else(|| (price(b' ', bytes), None));
                done = self.pay(rd, bytes, cost).and_then(|()| match piece {
                    Some(piece) => self.piece(rd, bytes, piece, res),
                    None => self.read(rd, bytes, device, res),
                });
                *now() = self.guess();
                done.is_ok()
            };
            let (complete, cost) = gr_filters::inflate_parallel_map(&data.data, read, usize::MAX, map, consume);
            blocks = cost;
            complete
        } else {
            if whole >= MAX_WHOLE as u64 {
                return Err(Error::Limit("contenido demasiado grande"));
            }
            self.keep(whole)?;
            if fresh {
                self.open_fonts(&[&data.data], res);
            }
            done = self.pay(rd, &data.data, price(b' ', &data.data));
            done = done.and_then(|()| self.read(rd, &data.data, device, res));
            self.unkeep(whole);
            data.complete
        };
        done?;
        self.budget.work(crate::color::price(blocks))?;
        if complete { self.serial(rd, b"\n", res) } else { self.finish_reading(rd, res) }
    }

    /// Cobra `bytes`, que cuestan `cost` detrás de un blanco (`marks::price`). La palabra que venga cortada del trozo
    /// anterior ya se cobró allí: dónde se corta depende de los hilos, y lo que se cobra no puede.
    fn pay(&mut self, rd: &mut Reader, bytes: &[u8], cost: u64) -> Result<()> {
        let Some((&last, first)) = bytes.last().zip(bytes.get(..1)) else { return Ok(()) };
        let twice = if rd.paid.0 == 0 { 0 } else { price(b' ', first) - price(rd.paid.0, first) };
        let cost = rd.paid.1 + cost - twice;
        rd.paid = (last, cost % 8);
        self.budget.work(cost / 8).inspect_err(|_| self.budget.close())
    }

    /// Da por terminado lo que quedara a medias. Los operandos sin operador siguen esperándolo.
    pub(super) fn finish_reading(&mut self, rd: &mut Reader, res: &Dict) -> Result<()> {
        let carry = std::mem::take(&mut rd.carry);
        rd.need = 0;
        self.run(&carry, res, &mut rd.ops, true).map(|_| ())
    }

    /// Lee `data` operador a operador.
    fn serial(&mut self, rd: &mut Reader, mut data: &[u8], res: &Dict) -> Result<()> {
        // Junta el resto anterior con lo justo de este trozo para que se pueda leer.
        while !rd.carry.is_empty() {
            let line_end = |d: &[u8]| d.iter().position(|c| b"\r\n".contains(c));
            if rd.carry[0] == b'%' && line_end(&rd.carry).is_none() {
                // Un comentario a medias: de lo que diga solo importa dónde acaba.
                rd.carry.truncate(1);
                let Some(end) = line_end(data) else { return Ok(()) };
                data = &data[end..];
                rd.carry.clear();
                break;
            }
            let want = rd.need.max(rd.carry.len() + 64) - rd.carry.len();
            let n = want.min(data.len());
            if rd.carry.len() + n > MAX_CARRY {
                return Err(Error::Limit("elemento de contenido"));
            }
            rd.carry.try_reserve(n).map_err(|_| Error::Limit("memoria"))?;
            rd.carry.extend_from_slice(&data[..n]);
            if n < want {
                return Ok(());
            }
            let old = rd.carry.len() - n;
            let buf = std::mem::take(&mut rd.carry);
            let used = self.run(&buf, res, &mut rd.ops, false)?;
            rd.carry = buf;
            if used >= old {
                data = &data[used - old..];
                rd.carry.clear();
            } else {
                data = &data[n..];
                rd.carry.drain(..used);
                rd.need = 2 * rd.carry.len();
            }
        }
        let data = &data[blanks(data)..];
        let used = self.run(data, res, &mut rd.ops, false)?;
        rd.carry.extend_from_slice(&data[used..]);
        rd.need = 0;
        Ok(())
    }

    /// Lo que se supone del estado gráfico al analizar lo que venga, si los lotes van a servir.
    fn guess(&self) -> Option<Guess> {
        let (w, h, _) =
            self.target.filter(|t| self.tape.direct && self.missed < MISSES && t.2.is_none_or(|k| k == 1))?;
        let gs = &self.gs;
        let page = IRect::new(0, 0, w as i32, h as i32);
        let line = gs.dash.is_empty().then_some(Kind::Line { width: gs.line_width, cap: gs.cap });
        Some(Guess { ctm: gs.ctm, page, line, font: self.text.named.clone() })
    }

    /// Lo que sigue del contenido. Si es bastante, se analiza por trozos en paralelo.
    fn read(&mut self, rd: &mut Reader, data: &[u8], device: Option<&Device>, res: &Dict) -> Result<()> {
        let size = PIECE.min(*EPOCH as usize);
        let Some(device) = device.filter(|_| data.len() > size) else {
            return data.chunks(size).try_for_each(|d| self.serial(rd, d, res));
        };
        for group in data.chunks(size.saturating_mul(2 * pool::threads())) {
            let parts: Vec<_> = group.chunks(size).collect();
            for (d, piece) in parts.iter().zip(pool::map(parts.len(), |i| analyze(parts[i], device, None))) {
                match piece {
                    Some(piece) => self.piece(rd, d, piece, res)?,
                    None => self.serial(rd, d, res)?,
                }
            }
        }
        Ok(())
    }

    /// Ejecuta un trozo ya analizado, si lo anterior acaba justo donde se supuso; si no, se lee en serie.
    fn piece(&mut self, rd: &mut Reader, data: &[u8], piece: Piece, res: &Dict) -> Result<()> {
        if rd.need > rd.carry.len() + piece.start {
            return self.serial(rd, data, res);
        }
        rd.carry.extend_from_slice(&data[..piece.start]);
        let buf = std::mem::take(&mut rd.carry);
        let used = self.run(&buf, res, &mut rd.ops, false)?;
        if !rd.ops.is_empty() || !buf[used..].iter().all(|&c| is_space(c)) {
            rd.carry.extend_from_slice(&buf[used..]);
            rd.need = 2 * rd.carry.len();
            return self.serial(rd, &data[piece.start..], res);
        }
        rd.need = 0;
        for item in piece.items {
            match item {
                Item::Raw(r) => self.raw(&data[r], res)?,
                Item::Path { path, ops, points, start, cur } => {
                    self.grow(ops, points)?;
                    if self.path.is_empty() {
                        self.path = path
                    } else {
                        self.path.append(&path)
                    }
                    (self.start, self.cur) = (start, Some(cur));
                }
                // Si la época se puede llenar dentro de un lote, figura a figura se corta en la que toca: dónde se corta
                // cambia los bordes que comparten dos órdenes, y no puede depender de cómo se reparta el contenido.
                Item::Figs(Figs { range, cost, .. }) | Item::Texts(Texts { range, cost, .. }) if self.fills(cost) => {
                    self.raw(&data[range], res)?
                }
                Item::Figs(f) => self.figs(f, data, res)?,
                Item::Texts(t) => self.texts(t, data, res)?,
            }
            if self.epoch_full() {
                self.cut()?;
            }
        }
        self.serial(rd, &data[piece.end..], res)
    }

    /// Operadores enteros.
    pub(crate) fn raw(&mut self, data: &[u8], res: &Dict) -> Result<()> {
        self.run(data, res, &mut Vec::new(), true).map(|_| ())
    }

    /// Un lote de figuras: si todas son diminutas y el estado gráfico lo permite, entra tal cual en la cinta.
    fn figs(&mut self, f: Figs, data: &[u8], res: &Dict) -> Result<()> {
        let gs = &self.gs;
        let (kind, ink, alpha) = match f.rule {
            Some(rule) => (Kind::Fill(rule), &gs.fill, gs.alpha_fill),
            None => (Kind::Line { width: gs.line_width, cap: gs.cap }, &gs.stroke, gs.alpha_stroke),
        };
        let clean = self.path.is_empty()
            && self.clip.is_none()
            && !(f.rule.is_some() && self.slim_clip())
            && !self.layers_hidden()
            && (f.rule.is_some() || gs.dash.is_empty());
        let first = f.inks.first().is_some_and(|i| i.0 == 0);
        // Un color de dispositivo es opaco; el que ya hubiera, hay que mirarlo.
        let ink = if first { f.inks.first().map(|i| i.1) } else { ink.paint.solid() };
        let solid = crate::Ink {
            space: Space::Unknown,
            paint: Arc::new(Solid(ink.unwrap_or_default())),
            shading: None,
            tints: None,
        };
        let ink = self.speck_ink(&solid, alpha).filter(|_| clean && ink.is_some());
        let fits = match &f.done {
            Some((k, ctm, _)) => first && *k == kind && *ctm == gs.ctm,
            None => specks::fits(kind, &gs.ctm, f.size.0, f.size.1),
        };
        let Some(ink) = ink.filter(|_| fits) else {
            self.missed += f.done.is_some() as usize;
            return self.raw(&data[f.range], res);
        };
        self.budget.take(f.cost)?;
        let mut inks = f.inks;
        if !first {
            if inks.first().is_some_and(|i| i.1 == ink) {
                inks[0].0 = 0;
            } else {
                inks.insert(0, (0, ink));
            }
        }
        let done = f.done.map(|d| d.2);
        let specks = Specks { pts: f.pts, ends: f.ends, inks, done, ..Specks::new(kind, gs.ctm) };
        self.tape.batch(specks, gs.clip, self.budget)?;
        f.color.into_iter().filter(|r| !r.is_empty()).try_for_each(|r| self.raw(&data[r], res))
    }

    /// ¿Ocupa ya la cinta lo que una época? Solo la de la página se puede vaciar a medias.
    pub(super) fn epoch_full(&self) -> bool {
        self.tape.direct && self.on_tape() > *EPOCH
    }

    /// Lo que se ha cobrado por la cinta.
    pub(crate) fn on_tape(&self) -> u64 {
        self.budget.used().0.saturating_sub(self.kept)
    }

    /// ¿Puede llenarla un lote que cuesta `cost`?
    fn fills(&self, cost: u64) -> bool {
        self.tape.direct && self.on_tape() + cost + Tape::BATCH > *EPOCH
    }

    /// Fin de época: dibuja la cinta sobre la página que persiste y la vacía. Los recortes que siguen en uso
    /// (los del estado vigente y los de la pila, con sus antepasados) pasan a la siguiente.
    pub(super) fn cut(&mut self) -> Result<()> {
        let Some((w, h, k)) = self.target else { return Ok(()) };
        // Lo que se está adelantando es de esta época, y retiene lo suyo.
        if let Some(beside) = self.beside {
            beside.finish();
        }
        self.settle()?;
        if self.canvas.is_none() {
            let k = k.unwrap_or_else(|| crate::pick_k(&self.tape, w, h));
            self.canvas = Some(Canvas::new(w, h, k)?);
        }
        if let Some(canvas) = &mut self.canvas {
            canvas.replay(&self.tape, self.budget)?;
        }
        let moved = self.tape.restart(self.stack.iter_mut().chain([&mut self.gs]).map(|gs| &mut gs.clip));
        if let Some(canvas) = &mut self.canvas {
            canvas.renumber(&moved);
        }
        // Las máscaras no se van con la cinta. Si ya ocupan mucho, se sueltan las que no tiene puestas nadie (cada una puede
        // tener las suyas).
        let masks = &mut self.fx.masks;
        let mut before = if self.fx.masked > MASKS { usize::MAX } else { 0 };
        while masks.len() < std::mem::replace(&mut before, masks.len()) {
            masks.retain(|_, m| Arc::strong_count(&m.0) > 1);
        }
        let held = masks.values().map(|m| m.1).sum();
        let old = std::mem::replace(&mut self.fx.held, held);
        self.fx.masked = held;
        self.budget.give(self.on_tape() + old);
        self.kept -= old;
        self.keep(held)
    }

    /// Lo que falta por dibujar y, si hubo más de una época, la página con lo anterior.
    pub(crate) fn finish(mut self) -> (Tape, Option<Canvas>) {
        self.tape.shared = Some(self.fx.shared.clone());
        (self.tape, self.canvas)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gr_base::{Budget, Matrix};

    /// Cada operando enorme echa a los de antes: retenidos, unos cientos ocupan gigas.
    #[test]
    fn huge_operands_replace_each_other() {
        let doc = gr_doc::Doc::from_bytes(b"%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj 2 0 obj<</Type/Pages/Kids[]/Count 0>>endobj trailer<</Root 1 0 R>>".to_vec()).unwrap();
        let budget = Budget::new(1 << 30, 1 << 30);
        let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
        let mut ops = Vec::new();
        it.run(format!("7 [{}] ", "0 ".repeat(1000)).repeat(9).as_bytes(), &Dict::default(), &mut ops, true).unwrap();
        assert_eq!(ops.len(), 18);
        assert_eq!(ops.iter().filter(|o| matches!(o, Obj::Array(_))).count(), 1);
        assert_eq!(ops.iter().filter(|o| matches!(o, Obj::Null)).count(), 8);
    }

    /// Cerrar una época no devuelve lo que ocupan las máscaras guardadas, y las que no tiene puestas nadie solo se quedan
    /// mientras ocupen poco.
    #[test]
    fn kept_masks_stay_paid() {
        let pdf = b"%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj 2 0 obj<</Type/Pages/Kids[]/Count 0>>endobj \
            3 0 obj<</Type/XObject/Subtype/Form/BBox[0 0 50 50]/Group<</S/Transparency>>/Length 50>>stream\n\
            1 1 9 9 re f 3 3 9 9 re f 5 5 9 9 re f 1 g 0 0 5 5\nendstream endobj trailer<</Root 1 0 R>>";
        let doc = gr_doc::Doc::from_bytes(pdf.to_vec()).unwrap();
        let budget = Budget::new(1 << 30, 1 << 30);
        let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
        (it.target, it.tape.direct) = (Some((50, 50, Some(1))), true);
        let res = b"<</ExtGState<</M<</SMask<</S/Alpha/G 3 0 R>>>>/N<</SMask/None>>>>>>";
        let Ok(Obj::Dict(res)) = gr_doc::Lexer::new(res, 0).object(true) else { panic!() };
        it.raw(&b"1 0 0 1 1 0 cm /M gs ".repeat(20), &res).unwrap();
        it.raw(b"/N gs 1 1 9 9 re f", &res).unwrap();
        it.cut().unwrap();
        let each = it.fx.masked / 20;
        assert!(each > 100 && it.fx.masks.len() == 20 && budget.used().0 >= 20 * each, "{each}");
        it.fx.masked += MASKS;
        it.cut().unwrap();
        assert_eq!((it.fx.masks.len(), it.fx.masked), (0, 0));
        assert!(budget.used().0 < each);
    }

    /// Un trazado de millones de operadores ocupa, mientras se hace y se dibuja, mucho más que lo que queda de él en la cinta.
    #[test]
    fn giant_paths_pay_for_their_copies() {
        let pdf = b"%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj 2 0 obj<</Type/Pages/Kids[]/Count 0>>endobj trailer<</Root 1 0 R>>";
        let doc = gr_doc::Doc::from_bytes(pdf.to_vec()).unwrap();
        let budget = Budget::new(1 << 30, 1 << 30);
        let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
        it.grow(1000, 4000).unwrap();
        assert_eq!(budget.used().0, 40_000);
        it.grow(3 << 20, 12 << 20).unwrap();
        assert!(budget.used().0 > 400 << 20);
        it.raw(b"n ", &Dict::default()).unwrap();
        assert!(budget.used().0 < 130 << 20);
        assert!(it.grow(8 << 20, 32 << 20).is_err());
        // Las líneas son un punto cada una: caben bastantes más.
        assert!(it.grow(8 << 20, 8 << 20).is_ok());
    }

    #[test]
    fn blanks_are_not_carried() {
        let pdf = b"%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj 2 0 obj<</Type/Pages/Kids[]/Count 0>>endobj trailer<</Root 1 0 R>>";
        let doc = gr_doc::Doc::from_bytes(pdf.to_vec()).unwrap();
        let budget = Budget::new(1 << 30, 1 << 30);
        let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
        let (mut rd, res) = (Reader::default(), Dict::default());
        for part in [&b"q 3 "[..], &[0; 4096], &[b' '; 4096], b"w % 7 w", b" 8 w\n5", b" w 9"] {
            it.serial(&mut rd, part, &res).unwrap();
            assert!(rd.carry.len() < 64, "{}", rd.carry.len());
        }
        // El 3 esperó a su operador entre blancos; el comentario cortado sigue siéndolo.
        assert_eq!(it.gs.line_width, 3.0);
        it.finish_reading(&mut rd, &res).unwrap();
        assert_eq!((it.gs.line_width, rd.ops.len()), (5.0, 1));
        let huge = vec![b'('; 1 << 20];
        assert!((0..300).any(|_| it.serial(&mut rd, &huge, &res).is_err()));
    }

    #[test]
    fn comments_are_not_carried() {
        let pdf = b"%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj 2 0 obj<</Type/Pages/Kids[]/Count 0>>endobj trailer<</Root 1 0 R>>";
        let doc = gr_doc::Doc::from_bytes(pdf.to_vec()).unwrap();
        let budget = Budget::new(1 << 30, 1 << 30);
        let res = Dict::default();
        let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
        let mut rd = Reader::default();
        for part in
            [&b"3 % 7 w"[..], &[b'x'; 4096], &[b'%'; 4096], b" 8 w (", b"\r", &[b'%'; 4096], &[b'('; 4096], b"\n"]
        {
            it.serial(&mut rd, part, &res).unwrap();
            assert!(rd.carry.len() <= 4096, "{}", rd.carry.len());
        }
        it.serial(&mut rd, b" w ", &res).unwrap();
        assert_eq!(it.gs.line_width, 3.0);
        // Cortado por cualquier sitio, con los comentarios pegados a los operadores.
        let all = b"1 0 0 1 1 0 cm%a\n1 0 0 1 2 0 cm%\r%(\n1 0 %4\n0 1 4 0 cm%";
        for at in 0..=all.len() {
            let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
            let mut rd = Reader::default();
            it.serial(&mut rd, &all[..at], &res).unwrap();
            it.serial(&mut rd, &all[at..], &res).unwrap();
            it.finish_reading(&mut rd, &res).unwrap();
            assert_eq!(it.gs.ctm.e, 7.0, "{at}");
        }
    }

    /// Una página en varios flujos, que se inflan a la vez, sale igual que en uno solo. Uno roto se lee hasta donde llega.
    #[test]
    fn split_contents_match_a_single_stream() {
        let draw = |parts: &[(&str, &str)]| {
            let mut pdf = String::from(
                "%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj 2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj ",
            );
            let refs: String = (0..parts.len()).map(|i| format!("{} 0 R ", i + 4)).collect();
            pdf += &format!("3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 60 60]/Contents[{refs}]>>endobj ");
            for (i, (filter, s)) in parts.iter().enumerate() {
                pdf += &format!("{} 0 obj<<{filter}/Length {}>>stream\n{s}\nendstream endobj ", i + 4, s.len());
            }
            let doc = gr_doc::Doc::from_bytes((pdf + "trailer<</Root 1 0 R>>").into_bytes()).unwrap();
            crate::render(&doc, &doc.page(0).unwrap(), 60, 60, &crate::Options::default()).unwrap()
        };
        let whole = draw(&[("", "q 1 0 0 rg 5 5 20 20 re f 0 0 1 rg 30 10 20 40 re f Q 8 40 9 9 re f")]);
        assert!(whole.iter().any(|&v| v != 255));
        let hex = "/Filter/ASCIIHexDecode";
        let (a, b) = ("q 1 0 0 rg 5 5 20 20 re f 0 0 1 rg 30 10", "20 40 re f Q");
        let coded: String = b.bytes().map(|b| format!("{b:02x}")).collect();
        assert_eq!(draw(&[("", a), (hex, &(coded + ">")), ("", "8 40 9 9 re f")]), whole);
        assert_eq!(draw(&[("", a), ("", b), ("/Filter/FlateDecode", "roto"), ("", "8 40 9 9 re f")]), whole);
    }

    /// Los píxeles que adelanta el análisis son los de siempre, y los de un estado que no era el suyo no se usan.
    #[test]
    fn wrong_guesses_are_redone() {
        let pdf = b"%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj 2 0 obj<</Type/Pages/Kids[]/Count 0>>endobj trailer<</Root 1 0 R>>";
        let doc = gr_doc::Doc::from_bytes(pdf.to_vec()).unwrap();
        let budget = Budget::new(1 << 30, 1 << 30);
        let mut text = String::from("0 g\n");
        for i in 0..400 {
            let (x, y) = (i % 37, i % 41);
            text += &format!("0 .{i:03} 1 rg {x}.3 {y}.6 m {x}.9 {y}.7 l {x}.5 {y}.9 l h f\n");
        }
        (0..400).for_each(|i| text += &format!("{}.2 {}.4 m {}.6 {}.5 l S\n", i % 39, i % 43, i % 39, i % 43));
        let device = [1, 3, 4].map(|n| gr_paint::ColorSpace::device(n).unwrap());
        // Lo que se supone, lo que hay de verdad y los lotes que se rehacen.
        let draw = |supposed: Option<&[u8]>, real: &[u8]| {
            let interp = |state: &[u8]| {
                let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
                (it.target, it.tape.direct) = (Some((50, 50, Some(1))), true);
                it.raw(state, &Dict::default()).unwrap();
                it
            };
            let mut it = interp(real);
            match supposed {
                Some(state) => {
                    let piece = analyze(text.as_bytes(), &device, interp(state).guess().as_ref()).unwrap();
                    let early = piece.items.iter().filter(|i| matches!(i, Item::Figs(f) if f.done.is_some())).count();
                    assert!(early > 0);
                    it.piece(&mut Reader::default(), text.as_bytes(), piece, &Dict::default()).unwrap();
                }
                None => it.raw(text.as_bytes(), &Dict::default()).unwrap(),
            }
            it.cut().unwrap();
            (it.missed, it.canvas.unwrap().finish().unwrap())
        };
        let (a, b) = (&b".2 w"[..], &b".3 w 1.1 0 0 .9 1 2 cm"[..]);
        let expected = draw(None, a).1;
        assert!(expected.iter().any(|&v| v != 255));
        assert!(draw(Some(a), a) == (0, expected));
        let (missed, image) = draw(Some(a), b);
        assert!(missed > 0 && image == draw(None, b).1);
    }
}
