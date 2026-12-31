//! Lo que se repite de una página a otra: las órdenes que deja un formulario (el membrete, la cenefa, el fondo) y las
//! letras y figuras ya aplanadas.
//!
//! Un formulario se guarda si lo que pinta solo depende de su contenido y del estado que hereda: trazados de tinta
//! lisa, sin texto, imágenes, patrones ni otros formularios ([`pure`] mira cada operador). Se vuelve a usar si ese
//! estado es el mismo bit a bit (matriz, tintas, trazo, fusión, recorte y tamaño de página), y cobra a la página lo
//! mismo que ejecutarlo: ni el dibujo ni los límites dependen de qué página se dibuje antes.
use crate::color::Space;
use crate::epochs_limit;
use crate::group::Head;
use crate::interp::Interp;
use crate::nested::same_look;
use crate::state::{GState, MAX_DASH};
use crate::tape::{Clip, Mark, Order, Shape};
use gr_base::{Path, Rect, Result, pool};
use gr_doc::{Dict, Obj, Stream};
use gr_raster::Flat;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};

/// Lo que se guarda de un formulario y de todos, en bytes de cinta; al pasarse, se olvidan todos.
const MAX_FORM: u64 = 4 << 20;
const MAX_TOTAL: u64 = 32 << 20;
const MAX_FORMS: usize = 256;
/// Estados heredados distintos que se recuerdan de cada uno: se olvida el más antiguo.
const MAX_STATES: usize = 4;
/// Recortes en los que puede estar metido, y operadores de cada uno: se comparan enteros.
const MAX_CLIPS: usize = 8;
const MAX_CLIP: usize = 64;
/// Desde esta altura una figura cae en varias bandas (`tape::band_rows`), y entre todas la rellenan antes.
const TALL: f64 = 64.0;
/// Bytes y número de figuras aplanadas; al pasarse, se olvidan todas.
const MAX_FLATS: (usize, usize) = (16 << 20, 1 << 14);

/// Todo lo que un formulario puro toma de fuera.
pub(crate) struct Seed {
    state: GState,
    /// La cadena de recortes de quien lo invoca, de dentro afuera; el `parent` no cuenta.
    clips: Vec<Clip>,
    page: Option<Rect>,
    target: Option<(usize, usize, Option<usize>)>,
    direct: bool,
    /// Su contenido estaba ya decodificado: el trabajo se cobra de otra manera.
    decoded: bool,
}

impl Seed {
    fn same(&self, o: &Seed) -> bool {
        (self.page, self.target, self.direct, self.decoded) == (o.page, o.target, o.direct, o.decoded)
            && self.state.ctm == o.state.ctm
            && self.clips.len() == o.clips.len()
            && same_look(&self.state, &o.state)
            && self.clips.iter().zip(&o.clips).all(|(a, b)| a.rule == b.rule && a.ctm == b.ctm && a.path == b.path)
    }
}

/// Dónde estaba la cinta y el presupuesto al empezar a ejecutarlo.
pub(crate) struct Start {
    seed: Seed,
    orders: usize,
    clips: usize,
    marks: usize,
    epoch: u32,
    /// Figuras del lote que había al final: si crece, parte de lo que pinta está fuera de lo suyo.
    batch: usize,
    kept: u64,
    used: (u64, u64),
}

/// Lo que dejó en la cinta. Los recortes van contados desde el primero suyo; `None` es el de quien lo invoca.
struct Saved {
    seed: Seed,
    orders: Vec<Order>,
    clips: Vec<Clip>,
    marks: Vec<(u32, Mark)>,
    work: u64,
    mem: u64,
    peak: u64,
}

#[derive(Default)]
struct Forms {
    /// Por la dirección del flujo: el Weak impide que se recicle, y no retiene el documento.
    known: HashMap<usize, (Weak<Stream>, Vec<Arc<Saved>>)>,
    size: u64,
}

static FORMS: LazyLock<Mutex<Forms>> = LazyLock::new(Mutex::default);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// ¿Depende lo que hace `op` solo del contenido y del estado gráfico? `own`: `res` es del formulario y no de quien lo
/// invoca. Los colores de dispositivo cuentan como puros porque [`Interp::seed`] ya ha visto que nadie los sustituye.
pub(crate) fn pure(op: &[u8], ops: &[Obj], res: &Dict, own: bool) -> bool {
    let name = || ops.last().and_then(Obj::as_name);
    match op {
        b"m" | b"l" | b"c" | b"v" | b"y" | b"h" | b"re" | b"W" | b"W*" => true,
        b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" | b"n" => true,
        b"q" | b"Q" | b"cm" | b"w" | b"J" | b"j" | b"M" | b"d" | b"i" | b"ri" => true,
        b"g" | b"G" | b"rg" | b"RG" | b"k" | b"K" | b"BMC" | b"EMC" => true,
        b"sc" | b"SC" | b"scn" | b"SCN" => name().is_none(),
        b"cs" | b"CS" => matches!(name(), Some(b"DeviceGray" | b"DeviceRGB" | b"DeviceCMYK")),
        b"BDC" => ops.first().and_then(Obj::as_name) != Some(b"OC"),
        b"gs" => own && res.get(b"ExtGState").is_some(),
        _ => false,
    }
}

impl Interp<'_> {
    /// Lo que hereda el formulario que se va a ejecutar, con el estado ya puesto, si se puede guardar.
    pub(crate) fn seed(&mut self, head: &Head, res: &Dict) -> Result<Option<Seed>> {
        // Se mira siempre, para que se cobre igual se use lo guardado o no.
        let plain = self.plain_colors(res)?;
        let (gs, fx) = (&self.gs, &self.fx);
        // Un espacio que no es de dispositivo es de la página: desde otra no acertaría nunca, y puede ocupar mucho.
        let lisa = |ink: &crate::Ink| {
            let device = match &ink.space {
                Space::Color(c) => c.is_device(),
                Space::Pattern(c) => c.is_none(),
                Space::Unknown => true,
            };
            device && ink.paint.solid().is_some()
        };
        if !plain
            || fx.knockout
            || fx.uncolored
            || fx.tiled
            || fx.inside
            || self.type3_active()
            || self.layers_hidden()
            || gs.smask.is_some()
            || gs.dash.len() > MAX_DASH
            || gs.fill_tiling.is_some()
            || gs.stroke_tiling.is_some()
            || !(lisa(&gs.fill) && lisa(&gs.stroke))
        {
            return Ok(None);
        }
        let (mut clips, mut at) = (Vec::new(), gs.clip);
        while let Some(c) = at.and_then(|i| self.tape.clips.get(i as usize)) {
            if clips.len() == MAX_CLIPS || c.path.len() > MAX_CLIP {
                return Ok(None);
            }
            at = c.parent;
            clips.push(Clip { parent: None, ..c.clone() });
        }
        let mut state = gs.clone();
        // Lo que ni se compara ni se usa no se retiene: puede ser una fuente entera.
        state.text.font = Obj::Null;
        (state.transfer, state.halftone) = (Obj::Null, Obj::Null);
        (state.black_generation, state.undercolor_removal) = (Obj::Null, Obj::Null);
        Ok(Some(Seed {
            state,
            clips,
            page: fx.page,
            target: self.target,
            direct: self.tape.direct,
            decoded: head.content.is_some(),
        }))
    }

    /// Pone en la cinta lo que dejó el formulario otra vez que heredó lo mismo. `false`: hay que ejecutarlo.
    pub(crate) fn recall(&mut self, s: &Arc<Stream>, seed: &Seed) -> Result<bool> {
        let id = Arc::as_ptr(s) as usize;
        let found = lock(&FORMS).known.get(&id).and_then(|f| f.1.iter().find(|f| f.seed.same(seed)).cloned());
        let Some(saved) = found else { return Ok(false) };
        // Si con él se llena la época, el corte va donde iría sin haberlo guardado.
        if self.tape.direct && self.on_tape() + saved.mem > epochs_limit() {
            return Ok(false);
        }
        let (Ok(order), Ok(clip)) = (u32::try_from(self.tape.orders.len()), u32::try_from(self.tape.clips.len()))
        else {
            return Ok(false);
        };
        self.budget.work(saved.work)?;
        self.budget.take(saved.peak)?;
        self.budget.give(saved.peak - saved.mem);
        let outer = self.gs.clip;
        let moved = |c: Option<u32>| c.map_or(outer, |c| Some(c + clip));
        self.tape.clips.extend(saved.clips.iter().map(|c| Clip { parent: moved(c.parent), ..c.clone() }));
        self.tape.single.extend(saved.orders.iter().map(|o| Arc::as_ptr(&o.path) as usize));
        self.tape.orders.extend(saved.orders.iter().map(|o| Order { clip: moved(o.clip), ..o.clone() }));
        self.tape.marks.extend(saved.marks.iter().map(|(at, m)| (at + order, m.clone())));
        Ok(true)
    }

    fn batch_len(&self, at: Option<usize>) -> usize {
        match at.and_then(|i| self.tape.orders.get(i)).map(|o| &o.shape) {
            Some(Shape::Specks(s)) => s.ends.len(),
            _ => 0,
        }
    }

    /// Empieza a fijarse en lo que hace el formulario.
    pub(crate) fn watch(&mut self, seed: Seed, own: bool) -> Start {
        let orders = self.tape.orders.len();
        let used = self.budget.used();
        (self.pure, self.peak) = (Some(own), used.0);
        Start {
            seed,
            orders,
            clips: self.tape.clips.len(),
            marks: self.tape.marks.len(),
            epoch: self.tape.epoch,
            batch: self.batch_len(orders.checked_sub(1)),
            kept: self.kept,
            used,
        }
    }

    /// Acabado sin errores, guarda lo que ha dejado si nada más podía cambiarlo.
    pub(crate) fn store(&mut self, s: &Arc<Stream>, start: Start) {
        let pure = self.pure.take().is_some();
        let used = self.budget.used();
        if !pure || self.tape.epoch != start.epoch || self.kept != start.kept || used.0 < start.used.0 {
            return;
        }
        let mem = used.0 - start.used.0;
        let orders = &self.tape.orders[start.orders..];
        let joints = self.tape.joints.last().is_some_and(|r| r.end > start.orders);
        let plain = |o: &Order| {
            let short = match &o.shape {
                Shape::Fill(_) => true,
                Shape::Stroke(s) => s.dash.len() <= MAX_DASH,
                Shape::Specks(_) => false,
            };
            short && o.blend.smask.is_none() && o.paint.solid().is_some()
        };
        if joints
            || mem > MAX_FORM
            || self.batch_len(start.orders.checked_sub(1)) != start.batch
            || !orders.iter().all(plain)
        {
            return;
        }
        let own = |c: Option<u32>| c.and_then(|c| (c as usize).checked_sub(start.clips)).map(|c| c as u32);
        let saved = Saved {
            orders: orders.iter().map(|o| Order { clip: own(o.clip), ..o.clone() }).collect(),
            clips: self.tape.clips[start.clips..].iter().map(|c| Clip { parent: own(c.parent), ..c.clone() }).collect(),
            marks: self.tape.marks[start.marks..].iter().map(|(i, m)| (i - start.orders as u32, m.clone())).collect(),
            work: used.1 - start.used.1,
            mem,
            peak: self.peak.max(used.0) - start.used.0,
            seed: start.seed,
        };
        let mut forms = lock(&FORMS);
        if forms.size + mem > MAX_TOTAL || forms.known.len() >= MAX_FORMS {
            *forms = Forms::default();
        }
        forms.size += mem;
        let known =
            &mut forms.known.entry(Arc::as_ptr(s) as usize).or_insert_with(|| (Arc::downgrade(s), Vec::new())).1;
        let old = if known.len() == MAX_STATES { known.remove(0).mem } else { 0 };
        known.push(Arc::new(saved));
        forms.size -= old;
    }
}

/// Trazado, parte lineal de la matriz y con qué se pinta (`tape::Tape::flats`).
pub(crate) type FlatKey = (usize, [u64; 4], [u64; 3]);
type Made = Option<Arc<Flat>>;

#[derive(Default)]
pub(crate) struct Flats {
    /// Con lo que costó hacerla.
    known: HashMap<FlatKey, (Weak<Path>, (Made, u64))>,
    size: usize,
}

/// Las que ha ido aplanando otro hilo mientras se interpretaba la página ([`ahead`]), hasta que ocupan `MAX_FLATS`. Con el
/// `Weak`, la dirección de la clave no puede acabar siendo la de otro trazado.
pub(crate) type Ahead = Mutex<Flats>;

impl Flats {
    fn keep(&mut self, key: FlatKey, path: &Arc<Path>, flat: (Made, u64)) {
        self.size += flat.0.as_ref().map_or(0, |f| f.size()) + 128;
        self.known.insert(key, (Arc::downgrade(path), flat));
    }
}

static FLATS: LazyLock<Mutex<Flats>> = LazyLock::new(Mutex::default);

/// Una figura que aplanar: su clave, su trazado, relleno o trazo, con la matriz, y cuántas órdenes de la cinta la usan.
pub(crate) type Wanted<'a> = (FlatKey, &'a Order, gr_base::Matrix, usize);

/// La figura, y lo que cuesta hacerla. `None` si no compensa o no hay memoria para guardarla: se rellena como cualquier otra.
fn flatten(path: &Path, shape: &Shape, m: &gr_base::Matrix) -> (Made, u64) {
    gr_raster::spent(); // lo de otros no es de esta
    let flat = match shape {
        Shape::Fill(rule) => Flat::new(path, m, *rule),
        Shape::Stroke(style) => Flat::stroke(path, style, m),
        Shape::Specks(_) => Ok(None),
    };
    (flat.ok().flatten().map(Arc::new), gr_raster::spent())
}

fn tall(path: &Path, m: &gr_base::Matrix) -> bool {
    let b = path.bounds().transform(m);
    b.y1 - b.y0 > TALL
}

/// Una figura que aplanar, con su matriz.
pub(crate) type Todo = (FlatKey, Arc<Path>, Shape, gr_base::Matrix);

/// Aplana por adelantado las figuras de `list` que harán falta seguro y no estén hechas.
pub(crate) fn ahead(mut list: Vec<Todo>, done: &Ahead) {
    let full = |f: &Flats| f.size > MAX_FLATS.0 || f.known.len() >= MAX_FLATS.1;
    if full(&lock(done)) {
        return;
    }
    list.retain(|(_, path, _, m)| !tall(path, m));
    for all in [done, &*FLATS] {
        let all = lock(all);
        list.retain(|w| !all.known.contains_key(&w.0));
    }
    // Unas cuestan mil veces más que otras: que ayude quien esté libre.
    let made = pool::map(list.len(), |i| flatten(&list[i].1, &list[i].2, &list[i].3));
    let mut done = lock(done);
    for ((key, path, ..), flat) in list.iter().zip(made) {
        if full(&done) {
            return;
        }
        done.keep(*key, path, flat);
    }
}

/// Las figuras de `wanted`, aplanadas, y el trabajo que cuesta, estén ya hechas o no. Las que además tiene alguien fuera de
/// la cinta (la letra de una fuente, la figura de un formulario guardado) se recuerdan para las páginas que vengan; las
/// demás no volverán.
pub(crate) fn flats(wanted: &[Wanted], single: &HashSet<usize>, done: &Ahead) -> (Vec<Made>, u64) {
    // Una figura alta que sale una vez se reparte mejor si cada banda rellena lo suyo. No se mira si está guardada: la
    // cuenta de `fill` puede diferir en el último bit, y el dibujo no puede depender de las páginas anteriores.
    let stroke = |w: &Wanted| matches!(w.1.shape, Shape::Stroke(_));
    let alone = |w: &Wanted| (w.3 == 1 || single.contains(&w.0.0)) && tall(&w.1.path, &w.2);
    let shared = |w: &Wanted| Arc::strong_count(&w.1.path) > w.3 && !stroke(w);
    let mut made: Vec<Option<(Made, u64)>> = {
        let cache = lock(&FLATS);
        let known = |w: &Wanted| shared(w).then(|| cache.known.get(&w.0).map(|k| k.1.clone())).flatten();
        wanted.iter().map(|w| if alone(w) { Some((None, 0)) } else { known(w) }).collect()
    };
    let missing: Vec<usize> = (0..wanted.len()).filter(|&i| made[i].is_none()).collect();
    let done = std::mem::take(&mut *lock(done));
    let new = pool::map(missing.len(), |j| {
        let (key, o, m, _) = &wanted[missing[j]];
        done.known.get(key).map_or_else(|| flatten(&o.path, &o.shape, m), |d| d.1.clone())
    });
    let mut cache = lock(&FLATS);
    for (i, flat) in missing.into_iter().zip(new) {
        let w = &wanted[i];
        if shared(w) {
            let size = flat.0.as_ref().map_or(0, |f| f.size()) + 128;
            if cache.size + size > MAX_FLATS.0 || cache.known.len() >= MAX_FLATS.1 {
                *cache = Flats::default();
            }
            cache.keep(w.0, &w.1.path, flat.clone());
        }
        made[i] = Some(flat);
    }
    let work = made.iter().flatten().map(|m| m.1).sum::<u64>() / 4; // entre los hilos
    (made.into_iter().map(|m| m.and_then(|m| m.0)).collect(), work)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Options, interpret, render};
    use gr_base::Budget;
    use gr_doc::Doc;

    /// Páginas que usan los mismos formularios heredando cosas distintas. El 3 es puro y sin recursos; el 4 trae los
    /// suyos, con /Group y transparencia; el 5 hereda la fuente y las figuras diminutas; el 6 llama al 3.
    fn doc(pages: &[&str]) -> Doc {
        let stream = |n: usize, dict: &str, s: &str| {
            format!("{n} 0 obj<<{dict}/Length {}>>stream\n{s}\nendstream endobj\n", s.len())
        };
        let form = "/Type/XObject/Subtype/Form/BBox[0 0 60 60]";
        let mut out = String::from("%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n");
        out += &stream(
            3,
            form,
            "5 5 20 20 re f .6 .3 .1 rg 0 0 1 RG 10 10 m 50 12 40 55 9 40 c b* q 20 20 30 30 re W n 0 g 15 15 40 9 re f Q 3 3 m 55 58 l S",
        );
        out += &stream(
            4,
            &format!("{form}/Group<</S/Transparency/I true>>/Resources<</ExtGState<</G<</BM/Multiply/ca .5>>>>>>"),
            "/G gs 1 1 0 rg 5 5 40 40 re f 0 1 1 rg 20 20 35 35 re f",
        );
        out += &stream(5, form, "BT /F 9 Tf 4 4 Td (Hola) Tj ET 30 30 .2 .2 re f 31 30 .2 .2 re f");
        out += &stream(6, form, "/A Do .5 g 0 0 5 5 re f");
        out += &stream(8, form, &format!("[{}] 0 d 3 3 m 55 58 l S", "1 ".repeat(100)));
        out += "7 0 obj<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>endobj\n";
        let mut kids = String::new();
        for (i, content) in pages.iter().enumerate() {
            let (page, body) = (10 + 2 * i, 11 + 2 * i);
            kids += &format!("{page} 0 R ");
            // Con /DefaultRGB, los colores de dispositivo no son los de siempre.
            let cs = if content.contains("%cs") {
                "/ColorSpace<</DefaultRGB[/CalRGB<</WhitePoint[.95 1 1.09]/Gamma[3 3 3]>>]>>"
            } else {
                "/ColorSpace<</Cal[/CalRGB<</WhitePoint[.95 1 1.09]>>]>>"
            };
            out += &format!(
                "{page} 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 100 100]/Contents {body} 0 R/Resources<<{cs}\
                 /Font<</F 7 0 R>>/XObject<</A 3 0 R/B 4 0 R/C 5 0 R/D 6 0 R/E 8 0 R>>/ExtGState<</M<</SMask<</S/Alpha/G 4 0 R>>>>>>>>>>endobj\n"
            );
            out += &stream(body, "", content);
        }
        out += &format!("2 0 obj<</Type/Pages/Count {}/Kids[{kids}]>>endobj\ntrailer<</Root 1 0 R>>", pages.len());
        Doc::from_bytes(out.into_bytes()).unwrap()
    }

    #[test]
    fn pages_do_not_depend_on_their_order() {
        let pages = [
            "/A Do",
            "/A Do /B Do /C Do",
            "0 1 0 rg 1 0 1 RG 4 w /A Do 1 g /A Do /B Do",
            "q 10 10 50 40 re W n /A Do Q 1 0 0 1 30 30 cm /A Do /B Do",
            "q 10 10 50 41 re W n /A Do /D Do Q",
            "%cs\n1 0 0 rg /A Do",
            "[3 2] 1 d 1 J /A Do 2 j /A Do",
            "q /M gs /A Do Q /A Do",
            "/D Do /D Do 7 0 0 7 0 0 cm /A Do",
            ".02 0 0 .02 50 50 cm /A Do /C Do",
            "30 30 .2 .2 re f /C Do /A Do 30 30 .2 .2 re f",
            "/A Do /A Do /A Do 0 0 1 rg /A Do /B Do /B Do",
        ];
        let run = |doc: &Doc, i: usize| {
            let page = doc.page(i).unwrap();
            let budget = Budget::new(1 << 30, 1 << 40);
            let tape = interpret(doc, &page, 200, 200, &budget).unwrap();
            let sizes = (tape.orders.len(), tape.clips.len(), tape.marks.len());
            (budget.used(), sizes, render(doc, &page, 200, 200, &Options::default()).unwrap())
        };
        // Cada una con el documento recién abierto, y luego todas con el mismo, en dos órdenes y repetidas.
        let cold: Vec<_> = (0..pages.len()).map(|i| run(&doc(&pages), i)).collect();
        assert!(cold.iter().all(|c| c.2.iter().any(|&v| v != 255)) && cold[0].2 != cold[2].2 && cold[0].2 != cold[5].2);
        let warm = doc(&pages);
        for i in (0..pages.len()).chain((0..pages.len()).rev()) {
            let got = run(&warm, i);
            assert_eq!((got.0, got.1), (cold[i].0, cold[i].1), "página {i}");
            assert!(got.2 == cold[i].2, "página {i}");
        }
        // Y de verdad se han guardado: los puros sí, el del texto y el que llama a otro no.
        assert_eq!([3, 4, 5, 6].map(|n| known(&warm, n) > 0), [true, true, false, false]);
    }

    /// Cuántos estados se recuerdan del formulario `n` de `doc`.
    fn known(doc: &Doc, n: u32) -> usize {
        let Obj::Stream(s) = doc.get(gr_doc::Ref { num: n, r#gen: 0 }).unwrap() else { panic!() };
        lock(&FORMS).known.get(&(Arc::as_ptr(&s) as usize)).map_or(0, |k| k.1.len())
    }

    #[test]
    fn what_belongs_to_the_page_is_not_kept() {
        let doc = doc(&["/Cal cs .5 .2 .1 sc /A Do", "BT /F 9 Tf ET /A Do"]);
        for (i, n) in [(0, 0), (1, 1)] {
            render(&doc, &doc.page(i).unwrap(), 100, 100, &Options::default()).unwrap();
            assert_eq!(known(&doc, 3), n);
        }
        let forms = lock(&FORMS);
        assert!(forms.known.values().flat_map(|k| &k.1).all(|s| s.seed.state.text.font.is_null()));
    }

    #[test]
    fn long_dashes_are_charged_and_not_kept() {
        let list = |n: usize| format!("[{}] 0 d ", "1 ".repeat(n));
        let pages = [list(64) + "/A Do", list(65) + "/A Do", "/E Do".into(), list(1000) + "9 9 m 50 50 l S"];
        let doc = doc(&pages.each_ref().map(String::as_str));
        let run = |i: usize| {
            let budget = Budget::new(1 << 30, 1 << 40);
            let tape = interpret(&doc, &doc.page(i).unwrap(), 100, 100, &budget).unwrap();
            let used = budget.used();
            tape.replay(100, 100, 1, &budget).unwrap();
            (used.0, budget.used().1 - used.1)
        };
        run(1);
        run(2);
        assert_eq!([known(&doc, 3), known(&doc, 8)], [0, 0]);
        run(0);
        assert_eq!(known(&doc, 3), 1);
        // La lista se cobra una vez y la comparten el estado y los trazos; cada banda paga recorrerla.
        let (mem, work) = run(3);
        assert!(mem > 8000 && work > 1000, "{mem} {work}");
    }
}
