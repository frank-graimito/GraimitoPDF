//! Texto PDF (§9). `Tf` guarda el objeto, no su nombre: se puede heredar en un formulario
//! con otros recursos. La fuente sólo se abre al mostrar la primera cadena.
use super::{Blend, Interp, Order, SEGMENT, Shape, StrokeStyle, matrix, nums};
use crate::color::reading;
use crate::specks::{Kind, SPECK, Specks};
use crate::tape::FLAT;
use gr_base::{Budget, FillRule, IRect, Matrix, Path, Point, Result, pool, try_vec};
use gr_doc::{Dict, Doc, Obj, Stream};
use gr_font::{Font, FontDescriptor, FontSpec};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError, Weak};

#[path = "text/group.rs"]
mod group;
#[path = "text/run.rs"]
mod run;
#[path = "text/tiny.rs"]
mod tiny;
#[path = "text/type3.rs"]
mod type3;
pub(crate) use tiny::Tiny;
pub(super) use type3::CharProc;

/// El trazo de una letra ilegible se cruza consigo mismo por todas partes: 0,1 ms de hilo cada una. Pasadas estas, las que
/// además se rellenan de la misma tinta van por lotes, con la tinta estimada.
const MANY: usize = 1 << 14;
/// Una fuente de `Fonts`, su espaciado (ver `Tiny`) y lo medido de ella, si sirve.
type Measured = (usize, [f64; 4], Option<Arc<Tiny>>);
/// Cómo se pone un texto ilegible: su fuente, su color y el ancho de su trazo.
type Unreadable = (Arc<Tiny>, gr_base::Rgba, Option<f64>);

/// Letras con trazo que se recuerdan a la vez, de `FLAT` operadores como mucho: al pasarse se olvidan todas.
const MAX_TURNED: usize = 1 << 10;
type Turned = HashMap<(usize, [u64; 4]), (Arc<Path>, Arc<Path>)>;

/// Tm y Tlm no forman parte del estado gráfico: `Q` no rebobina la cadena.
#[derive(Default)]
pub(super) struct Text {
    tm: Matrix,
    line: Matrix,
    /// Las letras que recortan, hasta `ET`; la memoria que sigue ocupada de antes de la época en curso, y cuál es esa.
    clip: Option<(Path, u64, u32)>,
    stamps: run::Stamps,
    /// La última fuente que se usó de tamaño ilegible, si se puede.
    tiny: Option<Measured>,
    /// Glifos con trazo que ha dado la página de uno en uno.
    strokes: usize,
    /// Letras con trazo, giradas y a escala, por letra y matriz. La letra se retiene para que su dirección sea suya.
    turned: Turned,
    /// La del último lote de cadenas y su nombre: la que se supone al analizar lo que sigue.
    pub(super) named: Option<(Box<[u8]>, Arc<Tiny>)>,
    /// Trabajo de las fuentes que la página ha abierto por adelantado.
    ahead: u64,
    /// Lo que lleva pintado este objeto de texto, si son solo letras.
    object: group::Object,
}

/// Fuentes de un recurso que se miran, y contenido en el que se buscan, para abrirlas por adelantado.
const MANY_FONTS: usize = 64;
const MAX_AHEAD: usize = 4 << 20;
/// Las que luego no se usen no se cobran: por eso el trabajo de abrirlas (`price`) tiene tope en la página. Son unos
/// 80 MB de fuentes medianas, menos que `MAX_OPEN` para no echar unas al abrir otras.
const MOST_AHEAD: u64 = 1 << 27;

/// Los nombres que hay delante de cada `Tf`, a ojo: con algo raro por medio se escapa alguno, y no importa.
fn selected(content: &[u8]) -> impl Iterator<Item = &[u8]> {
    content.windows(2).enumerate().filter(|w| w.1 == b"Tf").filter_map(|(at, _)| {
        let before = content[at.saturating_sub(200)..at].trim_ascii_end();
        let size = before.iter().rev().take_while(|b| b"+-.0123456789".contains(b)).count();
        let name = before[..before.len() - size].trim_ascii_end();
        let name = &name[name.iter().rposition(|&b| b == b'/')? + 1..];
        (!name.iter().any(u8::is_ascii_whitespace)).then_some(name)
    })
}

#[test]
fn selected_fonts() {
    let found: Vec<_> = selected(b"BT/F1 12 Tf(Tf) Tj /TT0 -.5Tf\n/C2_0\n1 Tf 3 Tf Tf ET").collect();
    assert_eq!(found, [&b"F1"[..], b"TT0", b"C2_0"]);
}

fn translate(x: f64, y: f64) -> Matrix {
    Matrix::new(1., 0., 0., 1., x, y)
}

impl Interp<'_> {
    /// Para saber luego si se han hecho sellos de letras desde ahora.
    pub(crate) fn stamped(&self) -> u64 {
        self.text.stamps.work
    }

    /// Lo escrito desde que [`Interp::stamped`] daba `before` ya no está en la cinta de la página.
    pub(crate) fn unwritten(&mut self, before: u64) {
        self.text.stamps.forget(before);
    }

    pub(super) fn text_op(&mut self, op: &[u8], ops: &[Obj], res: &Dict) -> Result<()> {
        match op {
            b"BT" => {
                self.drop_clip();
                // Lo ya medido de la fuente sirve de un objeto de texto al siguiente.
                let old = std::mem::take(&mut self.text);
                self.text = Text {
                    stamps: old.stamps,
                    tiny: old.tiny,
                    named: old.named,
                    strokes: old.strokes,
                    turned: old.turned,
                    ahead: old.ahead,
                    ..Text::default()
                };
            }
            b"ET" => {
                self.knock_out()?;
                if let Some((path, held, _)) = self.text.clip.take() {
                    self.unkeep(held);
                    // Los glifos pueden tener CTM distintas: ya están en dispositivo.
                    let saved = std::mem::take(&mut self.gs.ctm);
                    let r = self.push_clip(Arc::new(path), FillRule::NonZero);
                    self.gs.ctm = saved;
                    r?;
                }
            }
            b"Tm" => {
                if let Some(m) = nums(ops) {
                    self.text.line = matrix(m);
                    self.text.tm = self.text.line;
                }
            }
            b"Td" | b"TD" => {
                if let Some([x, y]) = nums(ops) {
                    if op == b"TD" {
                        self.gs.text.leading = -y;
                    }
                    self.move_line(x, y);
                }
            }
            b"T*" | b"'" | b"\"" | b"Tj" | b"TJ" => {
                if op == b"\""
                    && let [.., word, chr, _] = ops
                    && let (Some(w), Some(c)) = (number(word), number(chr))
                {
                    self.gs.text.word_space = w;
                    self.gs.text.char_space = c;
                }
                if matches!(op, b"T*" | b"'" | b"\"") {
                    self.move_line(0., -self.gs.text.leading);
                }
                if op != b"T*"
                    && let Some(arg) = ops.last()
                {
                    self.show(arg.as_array().unwrap_or(std::slice::from_ref(arg)), res)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Interpreta otra cosa (una letra Type 3, la celda de un mosaico, una máscara) en mitad de una cadena: su `BT` no
    /// cambia las matrices ni el recorte pendiente de fuera. Lo demás de `Text` es de la página y no se suelta.
    pub(crate) fn apart<T>(&mut self, run: impl FnOnce(&mut Self) -> T) -> T {
        let t = &mut self.text;
        let object = std::mem::take(&mut t.object);
        let outer = (std::mem::take(&mut t.tm), std::mem::take(&mut t.line), t.clip.take(), object);
        let r = run(self);
        self.drop_clip();
        (self.text.tm, self.text.line, self.text.clip, self.text.object) = outer;
        r
    }

    /// Un recorte a medias, sin `ET`, no llega a recortar.
    fn drop_clip(&mut self) {
        if let Some((_, held, _)) = self.text.clip.take() {
            self.unkeep(held);
        }
    }

    fn move_line(&mut self, x: f64, y: f64) {
        self.text.line = translate(x, y).then(&self.text.line);
        self.text.tm = self.text.line;
    }

    fn advance(&mut self, vertical: bool, distance: f64) {
        let shift = if vertical { translate(0., distance) } else { translate(distance * self.gs.text.scale, 0.) };
        self.text.tm = shift.then(&self.text.tm);
    }

    fn show(&mut self, items: &[Obj], res: &Dict) -> Result<()> {
        let ts = self.gs.text.clone();
        // Sin recurso no hay fuente; si existe y su programa está roto, `font` la sustituye.
        let Obj::Dict(d) = &ts.font else { return Ok(()) };
        let (owner, face) = self.text.stamps.fonts.open(self.doc, d, self.budget)?;
        let procs = self.text.stamps.fonts.procedures(self.doc, d, owner);
        let patterned = self.gs.fill.shading.is_some() || self.gs.stroke.shading.is_some();
        let scale = Matrix::new(ts.size * ts.scale, 0., 0., ts.size, 0., ts.rise);
        let first = self.tape.orders.len();
        let mut run = run::Run::default();
        let em = scale.then(&self.text.tm).then(&self.gs.ctm);
        let size = (em.a.abs() + em.c.abs()).max(em.b.abs() + em.d.abs());
        if procs.is_none()
            && size <= if ts.mode == 0 { tiny::TINY } else { 2. * tiny::TINY }
            && em.invert().is_some()
            && let Some((font, ink, pen)) = self.tiny(owner, &face)?
        {
            for item in items {
                if let Some(n) = number(item) {
                    self.advance(false, -n / 1000. * ts.size);
                }
                let Some(mut rest) = item.as_str() else { continue };
                self.budget.work(rest.len() as u64)?;
                self.budget.take(SPECK.1 + rest.len() as u64)?;
                self.text.stamps.fonts.measure(owner, rest.iter().copied(), self.budget)?;
                loop {
                    let (bytes, more) = rest.split_at(rest.len().min(MOST_LETTERS));
                    let Matrix { a, b, c, d, e, f } = self.text.tm;
                    let form = [a, b, c, d, ts.size];
                    self.budget.work(font.work(bytes, &form, &self.gs.ctm))?;
                    let (kind, ctm, clip) = (Kind::Text { pen }, self.gs.ctm, self.gs.clip);
                    let full = |o: &Order| matches!(&o.shape, Shape::Specks(s) if s.bytes.len() >= MOST_LETTERS);
                    if self.tape.orders.last().is_some_and(full) {
                        self.tape.batch(
                            Specks { font: Some(font.clone()), ..Specks::new(kind, ctm) },
                            clip,
                            self.budget,
                        )?;
                    }
                    let specks = self.tape.specks(kind, ctm, clip, Some(&font), self.budget)?;
                    specks.string(Point { x: e, y: f }, form, bytes, ink);
                    self.text.tm = translate(font.advance(bytes, ts.size), 0.).then(&self.text.tm);
                    if more.is_empty() {
                        break;
                    }
                    rest = more;
                }
            }
            return Ok(());
        }
        let dense = procs.is_none()
            && !patterned
            && ts.mode == 0
            && self.gs.alpha_fill == 1.
            && self.gs.fill.paint.opaque()
            && self.gs.blend == gr_comp::Mode::Normal
            && self.gs.smask.is_none()
            && self.gs.clip.is_none()
            && em.invert().is_some()
            && (size <= 1.
                || (size <= 16.
                    && (items.len() >= 64 || items.iter().any(|o| o.as_str().is_some_and(|s| s.len() >= 64)))));
        let mut line = None;
        let baseline = em.f.floor() as i32;
        let visible = if dense { self.visible() } else { IRect::new(0, 0, 0, 0) };
        if dense {
            self.text.stamps.select(owner, em);
            if !face.is_vertical() {
                line = run::Line::key(items, self.text.tm, &self.gs, em.f);
                if let (Some(key), Some((prev, end, strip))) = (&line, &mut self.text.stamps.last)
                    && key == prev
                {
                    self.text.tm.e = *end;
                    strip.emit(&mut self.tape.orders, &self.gs, self.budget, baseline, visible)?;
                    return if self.gs.text_knockout { self.shown(first, false) } else { Ok(()) };
                }
            }
        }
        self.budget.work(LETTER / 4 * items.len() as u64)?;
        // La misma letra dos veces en el mismo sitio es una negrita, y su borde se oscurece. A partir de `SATED`
        // veces ya no cambia nada y solo cuesta.
        let replace = !dense
            && !patterned
            && ts.mode == 0
            && self.gs.text_knockout
            && !self.gs.alpha_is_shape
            && self.gs.fill.paint.opaque();
        let (mut previous, mut repeats) = (None, 0);
        for item in items {
            if let Some(n) = number(item) {
                self.advance(face.is_vertical(), -n / 1000. * ts.size);
            }
            let Some(bytes) = item.as_str() else { continue };
            self.budget.work((LETTER + face.search) * bytes.len() as u64)?;
            for glyph in face.decode(bytes) {
                let word = if glyph.code_len == 1 && face.is_space(glyph.code) { ts.word_space } else { 0. };
                if let Some(p) = &procs {
                    let width = self.compound_glyph(|it| it.char_proc(p, &face, glyph, scale, res))?;
                    self.advance(false, width * ts.size + ts.char_space + word);
                    continue;
                }
                let (x, y, width) = match glyph.vertical {
                    None => (0., 0., glyph.width),
                    Some(v) => (-v.v1x, -v.v1y, v.w1y),
                };
                let m = Matrix::new(0.001, 0., 0., 0.001, x / 1000., y / 1000.).then(&scale).then(&self.text.tm);
                let placed = dense
                    && run.add(&mut self.text.stamps, (&face, owner), glyph.gid, m.then(&self.gs.ctm), self.budget)?;
                if dense && !placed {
                    line = None;
                    let run = std::mem::take(&mut run);
                    if let Some(mut strip) = run.finish(&mut self.text.stamps, visible, self.budget, baseline)? {
                        strip.emit(&mut self.tape.orders, &self.gs, self.budget, baseline, visible)?;
                    }
                }
                repeats = if previous.replace((glyph.gid, m)) == Some((glyph.gid, m)) { repeats + 1 } else { 0 };
                if ts.mode != 3
                    && !placed
                    && !(replace && repeats >= SATED)
                    && m.invert().is_some()
                    && let Some(path) = self.text.stamps.outline(&face, owner, glyph.gid, self.budget)?
                    && !path.is_empty()
                {
                    if patterned {
                        self.compound_glyph(|it| it.glyph(path, m))?;
                    } else {
                        self.glyph(path, m)?;
                    }
                }
                self.advance(glyph.vertical.is_some(), width / 1000. * ts.size + ts.char_space + word);
            }
        }
        let (gs, stamps) = (&self.gs, &mut self.text.stamps);
        if let Some(mut strip) = run.finish(stamps, visible, self.budget, baseline)? {
            // Una textura se dibuja enseguida: no hay nada que adelantar.
            if let Some(beside) = self.beside.filter(|_| !self.fx.inside) {
                strip.start(stamps, beside);
            }
            strip.emit(&mut self.tape.orders, gs, self.budget, baseline, visible)?;
            if let Some(key) = line {
                stamps.last = Some((key, self.text.tm.e, strip));
            }
        }
        // El aplanado de texto no puede absorber grupos de un patrón.
        if procs.is_none() && gs.text_knockout && !patterned {
            let clear = !dense
                && (gs.alpha_fill < 1.
                    || gs.alpha_stroke < 1.
                    || gs.smask.is_some()
                    || gs.blend != gr_comp::Mode::Normal
                    || !gs.fill.paint.opaque()
                    || !gs.stroke.paint.opaque());
            self.shown(first, clear)?;
        }
        Ok(())
    }

    /// Abre a la vez las fuentes que `contents` van a pedir. Una a una, cada `Tf` esperaría a que se infle la suya.
    pub(super) fn open_fonts(&mut self, contents: &[&[u8]], res: &Dict) {
        let Ok(Obj::Dict(fonts)) = self.doc.at(self.resource_category(res, b"Font"), b"Font") else { return };
        if pool::threads() == 1 || self.text.ahead >= MOST_AHEAD || !(2..=MANY_FONTS).contains(&fonts.iter().count()) {
            return;
        }
        let mut closed: Vec<(&[u8], Arc<Dict>)> = Vec::new();
        for (name, o) in fonts.iter() {
            if let Ok(Obj::Dict(d)) = self.doc.resolve(o)
                && !self.text.stamps.fonts.seen.contains_key(&(Arc::as_ptr(&d) as usize))
                && !lock(&FONTS).contains_key(&(Arc::as_ptr(&d) as usize))
                && !closed.iter().any(|c| Arc::ptr_eq(&c.1, &d))
            {
                closed.push((name, d));
            }
        }
        if closed.len() > 1 {
            // El tope es de todos juntos, y solo se guardan nombres que se buscan: los demás los pone el fichero.
            let (mut left, mut named) = (MAX_AHEAD, HashSet::new());
            for c in contents {
                let head = &c[..c.len().min(left)];
                left -= head.len();
                named.extend(selected(head).filter(|n| closed.iter().any(|c| c.0 == *n)));
            }
            closed.retain(|c| named.contains(c.0));
        }
        if closed.len() > 1 {
            // Cuáles entran depende de los hilos, pero no lo que se dibuja ni lo que se cobra: las demás se abren al usarlas.
            let ahead = AtomicU64::new(self.text.ahead);
            pool::run(closed.len(), |i| {
                if ahead.load(Relaxed) < MOST_AHEAD {
                    let ((size, lost), _) = font_of(self.doc, &closed[i].1);
                    ahead.fetch_add(price(size + EXTRA) + lost, Relaxed);
                }
            });
            self.text.ahead = ahead.into_inner();
        }
    }

    /// Un lote de cadenas (pieces.rs): si son ilegibles, entra tal cual en la cinta.
    pub(super) fn texts(&mut self, t: super::pieces::Texts, data: &[u8], res: &Dict) -> Result<()> {
        let name = Obj::Name(data[t.font.clone()].into());
        let font = self.resource(res, b"Font", std::slice::from_ref(&name)).ok().flatten().unwrap_or_default();
        if let Obj::Dict(d) = &font
            && !self.layers_hidden()
            && let (owner, face) = self.text.stamps.fonts.open(self.doc, d, self.budget)?
            && face.glyph_name(0).is_none()
            && let Some((font, ink, pen)) = self.tiny(owner, &face)?
        {
            let (count, cost) = (t.count, t.cost);
            let specks = match t.early {
                Some(s)
                    if s.kind == Kind::Text { pen }
                        && s.ctm == self.gs.ctm
                        && s.font.as_ref().is_some_and(|f| Arc::ptr_eq(f, &font)) =>
                {
                    s
                }
                None if t.forms.iter().all(|f| font.fits(&f.1, &self.gs.ctm)) => Specks {
                    pts: t.at,
                    ends: t.ends,
                    font: Some(font.clone()),
                    bytes: t.bytes,
                    forms: t.forms,
                    ..Specks::new(Kind::Text { pen }, self.gs.ctm)
                },
                early => {
                    self.missed += early.is_some() as usize;
                    return self.run(&data[t.range], res, &mut Vec::new(), true).map(|_| ());
                }
            };
            self.text.named = Some((data[t.font].into(), font));
            let used = (0..=255u8).filter(|&b| t.used[b as usize]);
            self.text.stamps.fonts.measure(owner, used, self.budget)?;
            self.budget.work(count as u64 + specks.done.as_ref().map_or_else(|| specks.work(), |d| d.work))?;
            self.budget.take(cost)?;
            return self.tape.batch(Specks { inks: vec![(0, ink)], ..specks }, self.gs.clip, self.budget);
        }
        self.missed += t.early.is_some() as usize;
        self.run(&data[t.range], res, &mut Vec::new(), true).map(|_| ())
    }

    /// La fuente para texto ilegible, su color y el ancho de su trazo, si el estado gráfico deja ponerlo por lotes.
    fn tiny(&mut self, owner: usize, face: &Arc<Font>) -> Result<Option<Unreadable>> {
        let gs = &self.gs;
        let ts = &gs.text;
        let Some(ink) = self.speck_ink(&gs.fill, gs.alpha_fill) else { return Ok(None) };
        let pen = match ts.mode {
            0 => None,
            2 if self.text.strokes >= MANY
                && gs.dash.is_empty()
                && self.speck_ink(&gs.stroke, gs.alpha_stroke) == Some(ink) =>
            {
                Some(gs.line_width).filter(|w| tiny::pen(*w, &gs.ctm) <= tiny::TINY)
            }
            _ => return Ok(None),
        };
        if ts.mode == 2 && pen.is_none() {
            return Ok(None);
        }
        let spacing = [ts.scale, ts.rise, ts.char_space, ts.word_space];
        if !self.text.tiny.as_ref().is_some_and(|(f, s, _)| *f == owner && *s == spacing) {
            self.budget.work(SPACING)?;
            let letters = self.text.stamps.fonts.letters(owner);
            let tiny = letters.map(|l| Arc::new(Tiny::new(face, spacing, l)));
            self.text.tiny = Some((owner, spacing, tiny));
        }
        Ok(self.text.tiny.as_ref().and_then(|t| t.2.clone()).map(|font| (font, ink, pen)))
    }

    fn glyph(&mut self, path: Arc<Path>, m: Matrix) -> Result<()> {
        let mode = self.gs.text.mode;
        let ctm = m.then(&self.gs.ctm);
        if ctm.invert().is_none() {
            return Ok(());
        }
        // §9.3.6: hace falta algún contorno, aunque quede fuera de la página.
        if mode >= 4 {
            let (clip, held, epoch) = self.text.clip.get_or_insert_with(Default::default);
            // Al cerrar una época se da por libre todo lo cobrado, y esto no lo está.
            let now = self.tape.epoch;
            let freed = if *epoch == now { 0 } else { 64 * clip.len() as u64 - *held };
            self.keep(freed)?;
            self.budget.take(64 * path.len() as u64)?;
            self.budget.work(COPY * path.len() as u64)?;
            if let Some((clip, held, epoch)) = &mut self.text.clip {
                clip.append(&path.transform(&ctm));
                (*held, *epoch) = (*held + freed, now);
            }
        }
        let gs = &self.gs;
        let blend = |gs: &crate::GState, alpha| Blend {
            mode: gs.blend,
            alpha,
            shape_alpha: gs.alpha_is_shape,
            smask: gs.smask.clone(),
        };
        if matches!(mode & 3, 0 | 2) {
            self.budget.take(size_of::<Order>() as u64)?;
            self.put_ink(Order {
                tints: None,
                path: path.clone(),
                shape: Shape::Fill(FillRule::NonZero),
                ctm,
                paint: gs.fill.paint.clone(),
                blend: blend(gs, gs.alpha_fill),
                clip: gs.clip,
            })?;
        }
        let gs = &self.gs;
        if matches!(mode & 3, 1 | 2) {
            self.text.strokes += 1;
            // El ancho y el guion viven en espacio de usuario, no en el de la fuente.
            let style = StrokeStyle {
                width: gs.line_width,
                cap: gs.cap,
                join: gs.join,
                miter: gs.miter,
                dash: gs.dash.clone(),
                phase: gs.dash_phase,
            };
            let outline = crate::interp::outline_size(path.len()) + gr_raster::wide_outline(&path, &style, &gs.ctm);
            self.budget.take(size_of::<Order>() as u64 + 64 * path.len() as u64 + outline)?;
            // En el trazado solo va la parte lineal: así las letras iguales comparten contorno (`Tape::flats`).
            let key = (Arc::as_ptr(&path) as usize, [m.a, m.b, m.c, m.d].map(f64::to_bits));
            let make = || Arc::new(path.transform(&Matrix { e: 0., f: 0., ..m }));
            let turned = if path.len() > *FLAT.end() {
                make()
            } else {
                if self.text.turned.len() == MAX_TURNED {
                    self.text.turned.clear();
                }
                self.text.turned.entry(key).or_insert_with(|| (path.clone(), make())).1.clone()
            };
            self.put_ink(Order {
                tints: None,
                path: turned,
                shape: Shape::Stroke(style),
                ctm: translate(m.e, m.f).then(&gs.ctm),
                paint: gs.stroke.paint.clone(),
                blend: blend(gs, gs.alpha_stroke),
                clip: gs.clip,
            })?;
        }
        Ok(())
    }
}

/// Las fuentes que usa la página. Cada una se paga al entrar y se queda abierta mientras quepan todas; si no, se
/// vuelve a pagar. Así lo cobrado no depende de lo que tengan `FONTS` o la caché de objetos, ni de otras páginas.
#[derive(Default)]
struct Fonts {
    /// Por dirección del diccionario, que se retiene para que no pueda pasar a ser la de otro.
    seen: HashMap<usize, (Arc<Dict>, usize)>,
    /// Por contenido: un diccionario que se vuelve a leer tiene otra dirección, pero es la misma fuente.
    same: HashMap<String, usize>,
    open: Vec<Opened>,
    /// Número de la primera de `open`: no se repiten, para que nadie confunda dos fuentes al vaciar esto.
    first: usize,
    size: usize,
    /// De eso, lo de las que se han usado en texto ilegible: la cinta las retiene hasta que se dibuja.
    held: usize,
}

struct Opened {
    font: Arc<Font>,
    size: usize,
    /// Ya se ha cobrado decidir si se instruye.
    decided: bool,
    /// Lo que se mide para texto ilegible, si se ha pedido y sirve, y las letras ya cobradas.
    letters: Option<Option<Arc<tiny::Letters>>>,
    paid: [bool; 256],
    /// Lo de una Type 3, si lo es, desde que se usa.
    procs: Option<Option<Arc<type3::Procedures>>>,
}

impl Fonts {
    /// La fuente y su número para las demás funciones.
    fn open(&mut self, doc: &Doc, dict: &Arc<Dict>, budget: &Budget) -> Result<(usize, Arc<Font>)> {
        let id = Arc::as_ptr(dict) as usize;
        if let Some(&(_, i)) = self.seen.get(&id) {
            return Ok((i, self.at(i).font.clone()));
        }
        let key = format!("{dict:?}");
        let i = if let Some(&i) = self.same.get(&key) {
            i
        } else {
            let loaded = font_of(doc, dict);
            let (kept, ((size, lost), font)) = (kept(&loaded) + 4 * key.len() + EXTRA, loaded);
            budget.work(price(size + 4 * key.len() + EXTRA) + lost)?;
            if self.size + kept > MAX_USED {
                // Que las cuente la cinta: así cierra la época, y se sueltan.
                budget.take(self.held as u64)?;
                *self = Self { first: self.first + self.open.len(), ..Self::default() };
            }
            self.size += kept;
            let (font, paid) = (font?, [false; 256]);
            self.open.push(Opened { font, size: kept, decided: false, letters: None, paid, procs: None });
            let i = self.first + self.open.len() - 1;
            self.same.insert(key, i);
            i
        };
        self.seen.insert(id, (dict.clone(), i));
        Ok((i, self.at(i).font.clone()))
    }

    fn at(&mut self, i: usize) -> &mut Opened {
        &mut self.open[i - self.first]
    }

    fn decide(&mut self, i: usize, work: u64, budget: &Budget) -> Result<()> {
        if std::mem::replace(&mut self.at(i).decided, true) { Ok(()) } else { budget.work(work) }
    }

    fn letters(&mut self, i: usize) -> Option<Arc<tiny::Letters>> {
        let f = &mut self.open[i - self.first];
        if f.letters.is_none() {
            let new = tiny::Letters::new(&f.font);
            if new.is_some() {
                self.size += tiny::Letters::SIZE;
                self.held += tiny::Letters::SIZE + f.size;
            }
            f.letters = Some(new);
        }
        f.letters.clone().flatten()
    }

    fn procedures(&mut self, doc: &Doc, dict: &Dict, i: usize) -> Option<Arc<type3::Procedures>> {
        let f = self.at(i);
        f.procs.get_or_insert_with(|| type3::Procedures::new(doc, dict, &f.font).map(Arc::new)).clone()
    }

    /// Cobra las letras ilegibles que salen por primera vez.
    fn measure(&mut self, i: usize, used: impl Iterator<Item = u8>, budget: &Budget) -> Result<()> {
        let Some(letters) = self.letters(i) else { return Ok(()) };
        let f = &mut self.open[i - self.first];
        for b in used {
            if !std::mem::replace(&mut f.paid[b as usize], true) {
                let (letter, font, segments) = letters.work(&f.font, b);
                budget.work(letter)?;
                let bytes = SEGMENT as usize * segments; // `Font` se queda el contorno
                self.size += bytes;
                self.held += bytes;
                if font > 0 && !std::mem::replace(&mut f.decided, true) {
                    budget.work(font)?;
                }
            }
        }
        Ok(())
    }
}

/// Letras ilegibles de un lote, que las reparte un solo hilo.
const MOST_LETTERS: usize = 1 << 20;

/// Veces que se repite una letra en el mismo sitio antes de dejar de pintarla: su borde ya es opaco.
const SATED: usize = 64;
/// Trabajo de poner una letra, aparte de sacar su contorno y de pintarla.
const LETTER: u64 = 24;
/// Por tramo de una letra que recorta: colocarlo y copiarlo.
const COPY: u64 = 1;
/// Por texto ilegible con otro espaciado que el anterior: su `Tiny` y su lote.
const SPACING: u64 = 400;
/// Lo que ocupan, además de sus flujos, las tablas de una fuente abierta.
const EXTRA: usize = 1 << 14;

/// Trabajo de abrir una fuente que ocupa `size`, aparte del que dé ella. Interpretar un programa pequeño cuesta más por byte.
fn price(size: usize) -> u64 {
    (size + 15 * size.min(1 << 20)) as u64
}

/// Bytes de fuentes abiertas que retiene `FONTS`, y los que retiene una página: volver a abrir las que está usando se
/// cobra, y no debe pasarle a ninguna corriente.
const MAX_OPEN: usize = 96 << 20;
const MAX_USED: usize = 256 << 20;

// La identidad del Arc la da la caché de objetos de Doc, incluso para los diccionarios
// directos. El Weak impide reutilizar su dirección y no retiene el documento. OnceLock
// evita abrir dos veces la fuente si dos páginas la piden a la vez.
type Loaded = ((usize, u64), Result<Arc<Font>>);
type Entry = (Weak<Dict>, Arc<OnceLock<Loaded>>);
static FONTS: LazyLock<Mutex<HashMap<usize, Entry>>> = LazyLock::new(Mutex::default);

/// Lo que retiene en memoria.
fn kept(((size, _), font): &Loaded) -> usize {
    size + font.as_ref().map_or(0, |f| f.tables)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// La fuente, lo que ocupan sus flujos ya leídos y el trabajo de abrirla que no se ve en eso.
fn font_of(doc: &Doc, dict: &Arc<Dict>) -> Loaded {
    let cell = {
        let mut cache = lock(&FONTS);
        let id = Arc::as_ptr(dict) as usize;
        if !cache.contains_key(&id) {
            cache.retain(|_, (owner, _)| owner.strong_count() != 0);
            let retained: usize = cache.values().filter_map(|(_, cell)| cell.get().map(kept)).sum();
            if cache.len() >= 128 || retained >= MAX_OPEN {
                cache.clear();
            }
        }
        cache.entry(id).or_insert_with(|| (Arc::downgrade(dict), Arc::default())).1.clone()
    };
    cell.get_or_init(|| {
        let mut lost = 0;
        let mut spec = specification(doc, dict, &mut lost);
        let size =
            spec.program.iter().chain(&spec.cmap).chain(&spec.use_cmap).chain(&spec.to_unicode).map(|s| s.len()).sum();
        // Cada intento se paga, también los que no dan una fuente.
        let mut load = |spec: &FontSpec| Font::load(spec, &mut lost);
        let font = load(&spec)
            .or_else(|_| {
                // Si falla el programa, conservar la codificación y los avances de la página.
                spec.program = None;
                load(&spec)
            })
            .or_else(|_| {
                spec.to_unicode = None;
                load(&spec)
            })
            .or_else(|_| load(&FontSpec { subtype: spec.subtype, base_font: spec.base_font, ..FontSpec::default() }))
            .map(Arc::new);
        ((size, lost), font)
    })
    .clone()
}

fn name(o: &Obj) -> String {
    o.as_name().filter(|s| s.len() <= 4096).map(|s| String::from_utf8_lossy(s).into_owned()).unwrap_or_default()
}

fn number(o: &Obj) -> Option<f64> {
    o.as_f64().filter(|n| n.is_finite())
}

/// Unidades de `Budget` por elemento de una lista de una fuente, y por cada cita que hay que seguir para dar con él.
const ITEM: u64 = 8;
const HOP: u64 = 40;

/// `Doc::resolve`, sumando a `lost` lo que cuesta: la misma lista puede servir a miles de fuentes, y cada una la recorre.
fn look(doc: &Doc, o: &Obj, lost: &mut u64) -> Obj {
    let mut o = o.clone();
    *lost += ITEM;
    for _ in 0..64 {
        let Obj::Ref(r) = o else { return o };
        *lost += HOP;
        o = doc.get(r).unwrap_or_default();
    }
    Obj::Null
}

fn array<const N: usize>(doc: &Doc, items: &[Obj], lost: &mut u64) -> Option<[f64; N]> {
    let mut out = [0.; N];
    for (item, v) in items.get(..N)?.iter().zip(&mut out) {
        *v = number(&look(doc, item, lost))?;
    }
    Some(out)
}

/// Los datos de `s`. Suma a `lost` lo que se ha leído e inflado sin quedárselo: los filtros de en medio, y todo si falla.
fn bytes(doc: &Doc, s: &Stream, limit: usize, lost: &mut u64) -> Option<Arc<[u8]>> {
    let d = doc.stream(s, limit + 1);
    *lost += reading(doc, s, d.as_ref().map_or(limit as u64, |d| d.inflated.saturating_sub(d.data.len() as u64)));
    let d = d.ok()?;
    (d.data.len() <= limit && d.codec.is_none()).then(|| Arc::from(d.data.as_ref()))
}

/// `W` y `W2` tienen las mismas dos formas: [inicio [lista]] o [inicio fin valor].
/// Un rango nunca se expande aquí; gr-font limita y cobra el trabajo de los solapamientos.
fn ranges<const N: usize>(doc: &Doc, obj: &Obj, lost: &mut u64, mut add: impl FnMut(u16, u16, [f64; N])) {
    let mut items = obj.as_array().unwrap_or_default();
    let mut left = 1_000_000usize;
    while let [first, next, rest @ ..] = items {
        let Some(start) = look(doc, first, lost).as_int().and_then(|v| u16::try_from(v).ok()) else { break };
        let next = look(doc, next, lost);
        if let Some(list) = next.as_array() {
            for (cid, chunk) in (start..=u16::MAX).zip(list.as_chunks::<N>().0) {
                let Some(n) = left.checked_sub(1) else { return };
                left = n;
                if let Some(v) = array(doc, chunk, lost) {
                    add(cid, cid, v);
                }
            }
            items = rest;
        } else {
            let Some(end) = next.as_int().and_then(|v| u16::try_from(v).ok()) else { break };
            let Some(v) = array(doc, rest, lost) else { break };
            let Some(n) = left.checked_sub(1) else { break };
            left = n;
            add(start, end, v);
            items = &rest[N..];
        }
    }
}

fn encoding(doc: &Doc, mut enc: Obj, spec: &mut FontSpec, lost: &mut u64) {
    if let Obj::Dict(d) = enc {
        spec.encoding = name(&doc.at(&d, b"BaseEncoding").unwrap_or_default());
        let diff = doc.at(&d, b"Differences").unwrap_or_default();
        let mut names = [const { None }; 256];
        let mut code = 0usize;
        for item in diff.as_array().unwrap_or_default() {
            let v = look(doc, item, lost);
            if let Some(i) = v.as_int() {
                code = usize::try_from(i).unwrap_or(256);
            } else if let Some(slot) = names.get_mut(code) {
                *slot = Some(v);
                code += 1;
            }
        }
        spec.differences = names.into_iter().enumerate().filter_map(|(i, v)| Some((i as u8, name(&v?)))).collect();
        return;
    }
    // /UseCMap puede ser otro flujo o un nombre. El `usecmap` dentro del
    // programa lo procesa el propio intérprete de CMap de gr-font.
    let mut seen = Vec::new();
    // Más padres pequeños sin aumentar el máximo anterior de datos inflados.
    let mut left: usize = 9 * (16 << 20);
    while let Obj::Stream(s) = &enc {
        if seen.len() > gr_font::MAX_CMAP_PARENTS || seen.contains(&s.id) {
            break;
        }
        seen.push(s.id);
        let Some(data) = bytes(doc, s, left.min(16 << 20), lost) else { break };
        left -= data.len();
        if spec.cmap.is_none() {
            spec.cmap = Some(data);
        } else {
            spec.use_cmap.push(data);
        }
        enc = doc.at(&s.dict, b"UseCMap").unwrap_or_default();
    }
    spec.use_cmap.reverse();
    spec.encoding = name(&enc);
}

fn specification(doc: &Doc, root: &Dict, lost: &mut u64) -> FontSpec {
    let at = |d: &Dict, key: &[u8]| doc.at(d, key).unwrap_or_default();
    let child = at(root, b"DescendantFonts").as_array().and_then(|a| a.first()).and_then(|o| doc.resolve(o).ok());
    let d = child.as_ref().and_then(Obj::as_dict).unwrap_or(root);
    let mut spec = FontSpec {
        subtype: name(&at(root, b"Subtype")),
        base_font: name(&at(d, b"BaseFont")),
        first_char: at(d, b"FirstChar").as_int().and_then(|v| v.try_into().ok()).unwrap_or(0),
        dw: number(&at(d, b"DW")),
        dw2: at(d, b"DW2").as_array().and_then(|a| array(doc, a, lost)),
        cid_to_gid_map: at(d, b"CIDToGIDMap").as_stream().and_then(|s| bytes(doc, s, 2 << 16, lost)),
        to_unicode: at(root, b"ToUnicode").as_stream().and_then(|s| bytes(doc, s, 16 << 20, lost)),
        ..FontSpec::default()
    };
    if let Some(info) = at(d, b"CIDSystemInfo").as_dict() {
        spec.ordering = at(info, b"Ordering").as_str().map(|s| String::from_utf8_lossy(s).into()).unwrap_or_default();
    }
    if spec.base_font.is_empty() {
        spec.base_font = name(&at(root, b"BaseFont"));
    }
    encoding(doc, at(root, b"Encoding"), &mut spec, lost);
    if let Some(widths) = at(d, b"Widths").as_array() {
        spec.widths = try_vec(widths.len().min(256), 0.).unwrap_or_default();
        for (w, item) in spec.widths.iter_mut().zip(widths) {
            *w = number(&look(doc, item, lost)).unwrap_or(0.);
        }
    }
    ranges(doc, &at(d, b"W"), lost, |lo, hi, [w]| spec.w.push((lo, hi, w)));
    ranges(doc, &at(d, b"W2"), lost, |lo, hi, w| spec.w2.push((lo, hi, w)));
    if let Some(fd) = at(d, b"FontDescriptor").as_dict() {
        let num = |key: &[u8]| number(&at(fd, key)).unwrap_or(0.);
        spec.descriptor = FontDescriptor {
            flags: num(b"Flags") as u32,
            weight: num(b"FontWeight") as u16,
            italic_angle: num(b"ItalicAngle"),
            missing_width: number(&at(fd, b"MissingWidth")),
            ascent: num(b"Ascent"),
            descent: num(b"Descent"),
            bbox: at(fd, b"FontBBox").as_array().and_then(|a| array(doc, a, lost)).unwrap_or_default(),
        };
        if spec.base_font.is_empty() {
            spec.base_font = name(&at(fd, b"FontName"));
        }
        spec.program = [b"FontFile" as &[u8], b"FontFile2", b"FontFile3"]
            .into_iter()
            .find_map(|key| at(fd, key).as_stream().and_then(|s| bytes(doc, s, 64 << 20, lost)));
    }
    spec
}

#[cfg(test)]
#[path = "text/tests.rs"]
mod tests;
