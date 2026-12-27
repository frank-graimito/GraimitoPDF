//! Inflado en paralelo sin barreras, para flujos que no caben en memoria.
//!
//! La entrada se reparte en trozos. Cada uno pasa por cuatro pasos, y cada hilo libre coge el primero que se pueda
//! dar, así que los núcleos lentos no frenan a los rápidos:
//!
//! 1. **Inflar** desde el primer bloque que se encuentre, con marcas en lugar de los 32 KiB que no se conocen.
//! 2. **Encadenar**, en orden: el trozo vale si empieza justo donde acabó el anterior. Desde aquí se sabe su ventana
//!    y su posición en la salida. Si no vale, se infla otra vez desde el sitio bueno.
//! 3. **`work`**, en cualquier orden: sustituir las marcas y lo que quiera hacer quien llama con esos bytes.
//! 4. **`join`**, en orden y de uno en uno.
//!
//! Un trozo que no cabe en su memoria se para a medias, pasa por todos los pasos y sigue: así un bloque de
//! cualquier tamaño, o un flujo sin un solo inicio reconocible, acaba igual aunque vaya en serie.
use super::fast::Fast;
use super::parallel::find;
use super::*;
use gr_base::{Error, Result, pool, try_vec};
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

/// Lo que se espera sacar de cada trozo, y lo que cabe.
const TARGET: usize = 3 << 19;
const LIMIT: usize = 2 * TARGET;
/// Sitio de más tras el límite: un bloque sin comprimir y lo que escribe por delante el bucle rápido.
const SPARE: usize = 65535 + 1024;
/// Salida entre comprobaciones.
const STEP: usize = 32768;
/// Entrada que se lee por detrás de donde debería acabar el trozo.
const MARGIN: usize = 64 << 10;
/// Con esta entrada por delante, `STEP` bytes de salida (o un bloque sin comprimir) no fallan por falta de datos.
const ENOUGH: usize = 6 * STEP + (128 << 10);
/// Bytes comprimidos por trozo.
const PIECE: std::ops::RangeInclusive<usize> = (4 << 10)..=(2 << 20);
/// Al acercarse el final los trozos encogen, para no quedarse esperando a que un núcleo lento acabe uno entero: cada uno
/// lleva como mucho esta parte de lo que queda, o estos bits.
const TAIL: usize = 16;
const LEAST: usize = 1 << 19;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Alarga `v` hasta `n`. El sitio se pide de una vez, porque lo que no se estrena no ocupa.
fn room<T: Copy + Default>(v: &mut Vec<T>, n: usize) -> Result<()> {
    if v.len() < n {
        let most = n.max(WINDOW + LIMIT + STEP + SPARE);
        v.try_reserve_exact(most - v.len()).map_err(|_| Error::Limit("memoria"))?;
        v.resize(n, T::default());
    }
    Ok(())
}

/// Memoria de un trozo. Se reutiliza.
#[derive(Default)]
struct Buffers {
    /// Entrada, desde el byte `at` del flujo.
    input: Vec<u8>,
    at: usize,
    decoder: Decoder,
    /// Salida con marcas: un byte, o 256 más la posición en la ventana anterior. Empieza con la ventana. Ocupa el doble
    /// que la salida: una vez sustituidas pasa a otro trozo, aunque este siga esperando su turno.
    marked: Vec<u16>,
    /// `marked` hay que devolverlo.
    lent: bool,
    marks: usize,
    /// Salida: la ventana y `size` bytes, de los que los `marks` primeros están en `marked`.
    bytes: Vec<u8>,
    size: usize,
    /// Byte de cada marca.
    table: Vec<u8>,
    /// De cada bloque empezado, dónde, contando la ventana, y lo que ha costado.
    blocks: Vec<(usize, u64)>,
}

/// Cómo acabó de inflarse un trozo.
#[derive(Clone, Copy, Default)]
struct Piece {
    start: usize,
    end: usize,
    last: bool,
    /// Se paró por falta de sitio.
    more: bool,
    /// Los datos están mal desde `end`.
    bad: bool,
}

/// Un trozo a medio inflar.
struct Flow {
    piece: Piece,
    target: usize,
    /// Por dónde va: la entrada, y la salida contando la ventana.
    bit: usize,
    pos: usize,
    /// Dónde toca mirar si ya está.
    goal: usize,
    /// Aún puede haber marcas.
    marked: bool,
    over: bool,
    /// Donde se empezó no había un bloque.
    lost: bool,
}

struct Input<'a> {
    len: usize,
    read: &'a (dyn Fn(usize, &mut [u8]) + Sync),
}

impl Buffers {
    fn new() -> Result<Self> {
        let mut table = try_vec(1 << 16, 0)?;
        table.iter_mut().zip(0..=255).for_each(|(t, v)| *t = v);
        let mut b = Buffers { table, ..Self::default() };
        room(&mut b.bytes, WINDOW)?;
        Ok(b)
    }

    /// Entrada desde el byte `from` hasta `to`, aprovechando la que ya esté.
    fn load(&mut self, input: &Input, from: usize, to: usize) -> Result<()> {
        let to = to.min(input.len);
        let held = self.at..self.at + self.input.len();
        if held.contains(&from) {
            self.input.drain(..from - self.at);
        } else {
            self.input.clear();
        }
        self.at = from;
        let n = self.input.len();
        if let Some(more) = (to.saturating_sub(from)).checked_sub(n) {
            self.input.try_reserve(more).map_err(|_| Error::Limit("memoria"))?;
            self.input.resize(n + more, 0);
            (input.read)(from + n, &mut self.input[n..]);
        }
        Ok(())
    }

    /// Unos `STEP` bytes más de salida, sin pasar mucho de `cap`; si se queda sin entrada, lee más y lo repite.
    fn step<const MARKED: bool>(
        &mut self,
        input: &Input,
        bit: &mut usize,
        pos: &mut usize,
        cap: usize,
    ) -> Result<bool> {
        let stop = (*pos + STEP).min(cap);
        if MARKED {
            room(&mut self.marked, stop + SPARE)?
        } else {
            room(&mut self.bytes, stop + SPARE)?
        }
        loop {
            let (from, at, active) = (*bit, *pos, self.decoder.active);
            self.decoder.cost = 0;
            let mut b = Bits { data: &self.input, pos: from - self.at * 8 };
            let done = if MARKED {
                self.decoder.block(&mut b, &mut self.marked, pos, stop)
            } else {
                self.decoder.block(&mut b, &mut self.bytes, pos, stop)
            };
            *bit = b.pos + self.at * 8;
            let ahead = self.at + self.input.len() - from / 8;
            if done.is_some() || self.at + self.input.len() == input.len || ahead >= ENOUGH {
                if self.decoder.cost > 0 {
                    self.blocks.try_reserve(1).map_err(|_| Error::Limit("memoria"))?;
                    self.blocks.push((at, self.decoder.cost));
                }
                return Ok(done.is_some());
            }
            (*bit, *pos, self.decoder.active) = (from, at, active);
            self.load(input, from / 8, from / 8 + ENOUGH)?;
        }
    }

    /// Empieza por el primer bloque a partir de `from`, para acabar en el primero que termine en `target` o después.
    fn begin(&mut self, input: &Input, from: usize, target: usize) -> Result<Option<Flow>> {
        self.load(input, from / 8, target / 8 + MARGIN)?;
        let Some(start) = find(Bits { data: &self.input, pos: from - self.at * 8 }) else { return Ok(None) };
        self.decoder.active = false;
        self.blocks.clear();
        if self.marked.is_empty() {
            room(&mut self.marked, WINDOW)?;
        }
        self.marked[..WINDOW].iter_mut().zip(256..).for_each(|(v, i)| *v = i);
        let start = start + self.at * 8;
        let piece = Piece { start, ..Piece::default() };
        Ok(Some(Flow { piece, target, bit: start, pos: WINDOW, goal: WINDOW, marked: true, over: false, lost: false }))
    }

    /// Sigue con `f` hasta el siguiente sitio donde mirar si ya está, o un solo símbolo.
    fn advance(&mut self, input: &Input, f: &mut Flow, one: bool) -> Result<()> {
        let cap = if one { f.pos + 1 } else { usize::MAX };
        let ok = if f.marked {
            self.step::<true>(input, &mut f.bit, &mut f.pos, cap)
        } else {
            self.step::<false>(input, &mut f.bit, &mut f.pos, cap.min(WINDOW + LIMIT))
        }?;
        if !ok {
            // Lo que se empezó a ciegas quizá no era un bloque; una vez se sabe todo, son los datos.
            (f.over, f.lost, f.piece.bad) = (true, f.marked, true);
        }
        if one && ok && self.decoder.active && f.pos < f.goal { Ok(()) } else { self.look(f) }
    }

    /// Lo que hay que mirar cada `STEP` y al acabar un bloque.
    fn look(&mut self, f: &mut Flow) -> Result<()> {
        let p = &mut f.piece;
        self.size = f.pos - WINDOW;
        p.end = f.bit;
        p.last = !p.bad && self.decoder.last && !self.decoder.active;
        p.more = !p.last && self.size >= LIMIT;
        f.over |= p.last || p.more || (!self.decoder.active && f.bit >= f.target);
        f.goal = f.pos + STEP;
        if f.marked {
            self.marks = self.size;
            room(&mut self.bytes, f.pos)?;
            // Una ventana sin marcas ya no depende de lo anterior.
            let tail = &self.marked[f.pos - WINDOW..f.pos];
            if !f.over && self.marks >= WINDOW && tail.iter().all(|&v| v < 256) {
                self.bytes[f.pos - WINDOW..f.pos].iter_mut().zip(tail).for_each(|(b, &v)| *b = v as u8);
                f.marked = false;
            }
        }
        if f.over {
            return Ok(());
        }
        if f.marked { room(&mut self.marked, f.goal + SPARE) } else { room(&mut self.bytes, f.goal + SPARE) }
    }

    /// Sigue con los dos hasta que acabe alguno.
    fn both(two: [&mut Buffers; 2], input: &Input, flows: [&mut Flow; 2]) -> Result<()> {
        let ([a, b], [f, g]) = (two, flows);
        while !f.over && !g.over {
            let mut stuck = [true; 2];
            if a.decoder.active && b.decoder.active {
                let fast = [&a.decoder, &b.decoder].map(|d| &d.codes[d.dynamic as usize].0);
                let mut bits = [(&a.input, a.at, f.bit), (&b.input, b.at, g.bit)]
                    .map(|(data, at, bit)| Bits { data, pos: bit - at * 8 });
                let (pos, goal) = ([&mut f.pos, &mut g.pos], [f.goal, g.goal]);
                stuck = match (f.marked, g.marked) {
                    (true, true) => Fast::both(fast, &mut bits, &mut a.marked, &mut b.marked, pos, goal),
                    (true, false) => Fast::both(fast, &mut bits, &mut a.marked, &mut b.bytes, pos, goal),
                    (false, true) => Fast::both(fast, &mut bits, &mut a.bytes, &mut b.marked, pos, goal),
                    (false, false) => Fast::both(fast, &mut bits, &mut a.bytes, &mut b.bytes, pos, goal),
                };
                (f.bit, g.bit) = (bits[0].pos + a.at * 8, bits[1].pos + b.at * 8);
            }
            for (b, f, stuck) in [(&mut *a, &mut *f, stuck[0]), (&mut *b, &mut *g, stuck[1])] {
                if f.pos >= f.goal {
                    b.look(f)?;
                } else if stuck {
                    b.advance(input, f, true)?;
                }
            }
        }
        Ok(())
    }

    /// Infla desde `start`, con lo anterior conocido; `resume` si es a mitad de un bloque.
    fn known(&mut self, input: &Input, window: &[u8], start: usize, target: usize, resume: bool) -> Result<Piece> {
        self.load(input, start / 8, (target / 8).max(start / 8) + MARGIN)?;
        self.decoder.active &= resume;
        self.blocks.clear();
        self.bytes[WINDOW - window.len()..WINDOW].copy_from_slice(window);
        (self.marks, self.size) = (0, 0);
        let missing = WINDOW - window.len();
        let mut p = Piece { start, end: start, ..Piece::default() };
        if missing == 0 {
            return self.plain(input, p, WINDOW, target);
        }
        // Al principio del flujo la salida se pega al borde, para que una distancia que se salga sea un error.
        self.bytes.copy_within(missing..WINDOW, 0);
        let (mut bit, mut pos) = (start, window.len());
        while pos < WINDOW + window.len() && !p.last && !p.bad && (bit < target || self.decoder.active) {
            p.bad = !self.step::<false>(input, &mut bit, &mut pos, usize::MAX)?;
            p.last = !p.bad && self.decoder.last && !self.decoder.active;
        }
        self.size = pos - window.len();
        room(&mut self.bytes, pos + missing)?;
        self.bytes.copy_within(0..pos, missing);
        self.blocks.iter_mut().for_each(|b| b.0 += missing);
        p.end = bit;
        if p.last || p.bad || (bit >= target && !self.decoder.active) {
            return Ok(p);
        }
        self.plain(input, p, pos + missing, target)
    }

    /// Sigue sin marcas desde `pos`, con una ventana entera detrás.
    fn plain(&mut self, input: &Input, mut p: Piece, mut pos: usize, target: usize) -> Result<Piece> {
        let mut bit = p.end;
        while !(p.last || p.more || p.bad || !self.decoder.active && bit >= target) {
            p.bad = !self.step::<false>(input, &mut bit, &mut pos, WINDOW + LIMIT)?;
            p.last = !p.bad && self.decoder.last && !self.decoder.active;
            p.more = !p.last && pos >= WINDOW + LIMIT;
        }
        self.size = pos - WINDOW;
        p.end = bit;
        Ok(p)
    }

    /// Sustituye en `window` la ventana de antes del trozo por la de después. `false` si el trozo mira más atrás
    /// de donde empieza el flujo.
    fn chain(&mut self, window: &mut Vec<u8>) -> bool {
        if self.marks > 0 {
            let missing = (WINDOW - window.len()) as u16;
            let marked = &self.marked[WINDOW..WINDOW + self.marks];
            if missing > 0 && marked.iter().any(|v| (256..256 + missing).contains(v)) {
                return false;
            }
            self.table[256 + missing as usize..256 + WINDOW].copy_from_slice(window);
        }
        let new = self.size.min(WINDOW);
        window.drain(..(window.len() + new).saturating_sub(WINDOW));
        let from = self.size - new;
        // Los últimos bytes: con marcas hasta `marks`, y sin ellas desde ahí.
        for i in from..self.marks.max(from) {
            window.push(self.table[self.marked[WINDOW + i] as usize]);
        }
        window.extend_from_slice(&self.bytes[WINDOW + self.marks.max(from)..WINDOW + self.size]);
        true
    }

    fn resolve(&mut self) -> &mut [u8] {
        if let Some(table) = self.table.first_chunk::<65536>() {
            let marked = &self.marked[WINDOW.min(self.marked.len())..];
            let (bytes, tail) = self.bytes[WINDOW..WINDOW + self.marks].as_chunks_mut::<8>();
            let (words, rest) = marked[..self.marks].as_chunks::<8>();
            // De ocho en ocho se escribe una vez y no ocho.
            for (b, w) in bytes.iter_mut().zip(words) {
                *b = (0..8).fold(0, |all, k| all | (table[w[k] as usize] as u64) << (8 * k)).to_le_bytes();
            }
            tail.iter_mut().zip(rest).for_each(|(b, &v)| *b = table[v as usize]);
        }
        &mut self.bytes[WINDOW..WINDOW + self.size]
    }
}

enum Stage<T> {
    /// Alguien trabaja en él.
    Busy,
    /// Inflado a ciegas, si se pudo.
    Guessed(Option<Piece>),
    /// Hay que inflarlo desde donde acaba lo anterior; `true`, a mitad de bloque.
    Pending(bool),
    Known(Piece),
    /// Encadenado: falta `work`.
    Chained,
    Worked(T),
}

struct Chunk<T> {
    id: usize,
    /// Hasta dónde llega, en bits.
    target: usize,
    stage: Stage<T>,
    buffers: Option<Buffers>,
    /// Posición en la salida, y bytes que se quieren. Valen desde que se encadena.
    offset: u64,
    take: usize,
    /// Se paró por falta de sitio: tras `join` hay que seguir.
    more: bool,
}

struct State<T> {
    chunks: VecDeque<Chunk<T>>,
    /// Trozos creados, para numerarlos.
    created: usize,
    /// De los que están en `chunks`, cuántos se han encadenado.
    chained: usize,
    free: Vec<Buffers>,
    /// Sitios para marcas que no usa nadie; los vacíos, aún por estrenar. Sin uno no se empieza otro trozo a ciegas.
    marks: Vec<Vec<u16>>,
    /// Memorias que aún se pueden crear.
    spare: usize,
    /// Dónde empieza el próximo trozo, y cuántos bits lleva.
    next: usize,
    step: usize,
    /// Fin de lo encadenado: bit, salida y ventana.
    bit: usize,
    offset: u64,
    window: Vec<u8>,
    /// Lo que han costado los bloques de lo encadenado, que empiecen antes de `max_out`.
    cost: u64,
    /// Tras lo encadenado no hay nada más que inflar.
    ended: bool,
    complete: bool,
    joining: bool,
    /// Solo hay un hilo.
    alone: bool,
    failed: Option<Error>,
    stop: bool,
}

/// Qué tareas coge un hilo: todas, todas menos `join`, o solo `join`.
#[derive(Clone, Copy, PartialEq)]
enum Role {
    Any,
    Worker,
    Consumer,
}

enum Task<T> {
    Guess(usize, usize),
    Known(Vec<u8>, usize, usize, bool),
    Work(u64, usize),
    Join(u64, usize, T),
}

impl<T> State<T> {
    /// Encadena lo que se pueda.
    fn chain(&mut self, max_out: u64) {
        while !self.ended
            && let Some(c) = self.chunks.get_mut(self.chained)
        {
            let (piece, sure) = match c.stage {
                Stage::Guessed(p) => (p.filter(|p| p.start == self.bit), false),
                Stage::Known(p) => (Some(p), true),
                _ => return,
            };
            let ok = piece.filter(|_| c.buffers.as_mut().is_some_and(|b| b.chain(&mut self.window)) || sure);
            let Some(p) = ok else {
                if self.bit >= c.target {
                    // El anterior se lo comió entero.
                    if let Some(b) = &mut c.buffers {
                        (b.marks, b.size) = (0, 0);
                    }
                    (c.offset, c.take, c.more, c.stage) = (self.offset, 0, false, Stage::Chained);
                    self.chained += 1;
                    continue;
                }
                c.stage = Stage::Pending(false);
                return;
            };
            let size = c.buffers.as_ref().map_or(0, |b| b.size);
            c.offset = self.offset;
            c.take = (max_out - self.offset).min(size as u64) as usize;
            c.stage = Stage::Chained;
            let blocks = c.buffers.as_ref().map_or(&[][..], |b| &b.blocks);
            // Los que empiecen donde ya no hace falta nada dependen del reparto: esos no cuentan.
            let whole = self.offset + (size as u64) < max_out;
            self.cost += blocks.iter().take_while(|b| whole || b.0 < WINDOW + c.take).map(|b| b.1).sum::<u64>();
            if self.cost > MAX_COST {
                (self.cost, self.stop) = (UNPAYABLE, true);
                return;
            }
            self.offset += size as u64;
            self.bit = p.end;
            self.chained += 1;
            self.ended = p.last || p.bad || self.offset >= max_out;
            self.complete = p.last && self.offset <= max_out;
            c.more = p.more && !self.ended;
            if c.more && !self.split() {
                // Lo que sigue es suyo.
                self.chained -= 1;
                return;
            }
        }
    }

    /// Lo que falta del último trozo encadenado, que se llenó, pasa a otro nuevo: así no espera a que se acabe con lo
    /// que ya tiene. `false` si no queda memoria.
    fn split(&mut self) -> bool {
        let Some(mut new) = self.buffers() else { return false };
        let Some(c) = self.chunks.get_mut(self.chained - 1) else { return false };
        c.more = false;
        let target = c.target;
        if let Some(old) = &mut c.buffers {
            std::mem::swap(&mut old.decoder, &mut new.decoder);
            std::mem::swap(&mut old.input, &mut new.input);
            std::mem::swap(&mut old.at, &mut new.at);
        }
        let chunk = Chunk { stage: Stage::Pending(true), buffers: Some(new), ..self.chunk(target) };
        self.chunks.insert(self.chained, chunk);
        true
    }

    fn chunk(&mut self, target: usize) -> Chunk<T> {
        self.created += 1;
        Chunk { id: self.created, target, stage: Stage::Busy, buffers: None, offset: 0, take: 0, more: false }
    }

    /// Una memoria libre, o una nueva.
    fn buffers(&mut self) -> Option<Buffers> {
        if self.free.is_empty() && self.spare > 0 {
            self.spare -= 1;
            match Buffers::new() {
                Ok(b) => return Some(b),
                Err(e) => {
                    // Con menos memorias también se acaba, si hay alguna.
                    self.spare = 0;
                    if self.chunks.is_empty() {
                        self.failed = Some(e);
                    }
                }
            }
        }
        self.free.pop()
    }

    /// Cuánta entrada dar al próximo trozo, según lo que ha dado de sí el último en acabar.
    fn measure(&mut self, p: &Piece, size: usize) {
        let ratio = size as f64 / (p.end - p.start).max(1) as f64;
        let step = (TARGET as f64 / ratio.max(1e-3)) as usize;
        self.step = step.clamp(PIECE.start() * 8, PIECE.end() * 8);
    }

    /// Lo primero que se pueda hacer, y a qué trozo.
    fn pick(&mut self, bits: usize, role: Role) -> Option<(usize, Task<T>, Buffers)> {
        if self.stop || self.failed.is_some() {
            return None;
        }
        for (i, c) in self.chunks.iter_mut().enumerate() {
            let task = match &c.stage {
                Stage::Worked(_) if i == 0 && !self.joining && role != Role::Worker => {
                    self.joining = true;
                    let Stage::Worked(t) = std::mem::replace(&mut c.stage, Stage::Busy) else { continue };
                    Task::Join(c.offset, c.take, t)
                }
                _ if role == Role::Consumer => return None,
                Stage::Chained => Task::Work(c.offset, c.take),
                Stage::Pending(resume) => Task::Known(self.window.clone(), self.bit, c.target, *resume),
                _ => continue,
            };
            let Some(b) = c.buffers.take() else { continue };
            c.stage = Stage::Busy;
            return Some((c.id, task, b));
        }
        if role == Role::Consumer { None } else { self.start(bits) }
    }

    /// Empieza otro trozo.
    fn start(&mut self, bits: usize) -> Option<(usize, Task<T>, Buffers)> {
        if self.ended || self.next >= bits {
            return None;
        }
        // En un hilo, adelantarse solo es trabajo doble.
        if self.alone && !self.chunks.is_empty() {
            return None;
        }
        // Sin nadie delante ya se sabe todo.
        let first = self.chunks.is_empty();
        if !first && self.marks.is_empty() {
            return None;
        }
        let mut b = self.buffers()?;
        let from = if first { self.bit } else { self.next };
        let step = self.step.min((bits.saturating_sub(from) / TAIL).max(LEAST));
        self.next = from.saturating_add(step).min(bits);
        let chunk = self.chunk(self.next);
        let id = chunk.id;
        if !first {
            b.lent = true;
            b.marked = self.marks.pop().unwrap_or_default();
        }
        self.chunks.push_back(chunk);
        let task =
            if first { Task::Known(self.window.clone(), from, self.next, false) } else { Task::Guess(from, self.next) };
        Some((id, task, b))
    }

    /// No queda nada por hacer ni por esperar.
    fn finished(&self, bits: usize) -> bool {
        self.stop || self.failed.is_some() || (self.ended && self.chained == 0) || {
            self.chunks.is_empty() && (self.ended || self.next >= bits)
        }
    }
}

/// Avisa a los demás si este hilo se va por un pánico: si no, lo esperarían para siempre.
struct Alarm<'a, T>(&'a Mutex<State<T>>, &'a Condvar);
impl<T> Drop for Alarm<'_, T> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            lock(self.0).stop = true;
            self.1.notify_all();
        }
    }
}

/// Infla `len` bytes comprimidos, que `read(at, out)` copia de donde estén, hasta `max_out` de salida.
///
/// `work(offset, bytes)` recibe cada trozo de la salida y dónde empieza, en cualquier orden y desde varios hilos;
/// puede cambiar los bytes. `join(offset, bytes, resultado)` los recibe después, en orden; con `false` no se sigue.
/// El reparto en trozos depende de los datos y de la prisa de cada hilo: lo que se calcule no puede depender de él.
///
/// De un flujo dañado sale lo que hay antes del daño, igual que con [`InflateReader`]. Devuelve `None`, sin haber
/// llamado a nadie, si la cabecera es dudosa y hay que ir por ahí. La suma Adler no se comprueba. Lo segundo es
/// [`crate::Decoded::cost`].
pub fn inflate_ahead<T: Send>(
    len: usize,
    read: impl Fn(usize, &mut [u8]) + Sync,
    max_out: u64,
    work: impl Fn(u64, &mut [u8]) -> T + Sync,
    join: impl FnMut(u64, &mut [u8], T) -> bool + Send,
) -> Result<Option<(bool, u64)>> {
    let Some(engine) = Engine::new(len, &read, max_out)? else { return Ok(None) };
    let join = Mutex::new(join);
    pool::run(pool::threads(), |_| engine.run(Role::Any, &work, |o, b, t| (*lock(&join))(o, b, t)));
    engine.finish().map(|(end, cost)| Some((end.is_some(), cost)))
}

/// Como [`inflate_ahead`], con hilos propios para inflar y `work`: `join` corre en el que llama, que mientras tanto
/// puede repartir trabajo en el `pool`. Al acabar bien da el bit donde termina el flujo, para comprobar su suma. Y lo que
/// han costado sus bloques.
pub(super) fn inflate_beside<T: Send>(
    len: usize,
    read: impl Fn(usize, &mut [u8]) + Sync,
    max_out: u64,
    work: impl Fn(u64, &mut [u8]) -> T + Sync,
    join: impl FnMut(u64, &mut [u8], T) -> bool,
) -> Result<Option<(Option<usize>, u64)>> {
    let Some(engine) = Engine::new(len, &read, max_out)? else { return Ok(None) };
    std::thread::scope(|scope| {
        let worker = || engine.run(Role::Worker, &work, |_, _, _| true);
        let started = (0..pool::threads())
            .filter(|_| std::thread::Builder::new().stack_size(8 << 20).spawn_scoped(scope, worker).is_ok())
            .count();
        engine.run(if started > 0 { Role::Consumer } else { Role::Any }, &work, join);
    });
    engine.finish().map(Some)
}

/// Lo que comparten los hilos que inflan un flujo.
struct Engine<'a, T> {
    input: Input<'a>,
    bits: usize,
    max_out: u64,
    state: Mutex<State<T>>,
    wake: Condvar,
}

impl<'a, T: Send> Engine<'a, T> {
    fn new(len: usize, read: &'a (dyn Fn(usize, &mut [u8]) + Sync), max_out: u64) -> Result<Option<Self>> {
        let mut head = try_vec(len.min(MARGIN), 0)?;
        read(0, &mut head);
        let r = InflateReader::new(&head, 1);
        if r.done || r.end != 0 || r.damaged || len > usize::MAX / 16 {
            return Ok(None);
        }
        let start = r.bits.pos;
        let state = Mutex::new(State {
            chunks: VecDeque::new(),
            created: 0,
            chained: 0,
            free: Vec::new(),
            marks: vec![Vec::new(); 2 * pool::threads() + 2],
            spare: 3 * pool::threads().min(16),
            next: start,
            step: 2 << 20, // 256 KB; luego, según lo que se infle
            bit: start,
            offset: 0,
            window: Vec::with_capacity(2 * WINDOW),
            cost: 0,
            ended: max_out == 0,
            complete: false,
            joining: false,
            alone: pool::threads() == 1,
            failed: None,
            stop: false,
        });
        Ok(Some(Engine { input: Input { len, read }, bits: len * 8, max_out, state, wake: Condvar::new() }))
    }

    /// Dónde acaba el flujo, si está entero, y lo que han costado sus bloques.
    fn finish(self) -> Result<(Option<usize>, u64)> {
        let s = self.state.into_inner().unwrap_or_else(PoisonError::into_inner);
        s.failed.map_or(Ok((s.complete.then_some(s.bit), s.cost)), Err)
    }

    /// Lo que hace un hilo hasta que no queda nada.
    fn run(&self, role: Role, work: &impl Fn(u64, &mut [u8]) -> T, mut join: impl FnMut(u64, &mut [u8], T) -> bool) {
        let _alarm = Alarm(&self.state, &self.wake);
        let mut s = lock(&self.state);
        loop {
            let Some((id, task, mut b)) = s.pick(self.bits, role) else {
                if s.finished(self.bits) {
                    self.wake.notify_all();
                    return;
                }
                s = self.wake.wait(s).unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            if let Task::Guess(..) = task {
                let other = s.start(self.bits);
                drop(s);
                self.guess([Some((id, task, b)), other]);
                s = lock(&self.state);
                continue;
            }
            drop(s);
            let mut keep = true;
            let joined = matches!(task, Task::Join(..));
            let stage = match task {
                Task::Guess(..) => Ok(Stage::Guessed(None)), // ya se ha hecho
                Task::Known(window, from, target, resume) => {
                    b.known(&self.input, &window, from, target, resume).map(Stage::Known)
                }
                Task::Work(offset, take) => Ok(Stage::Worked(work(offset, &mut b.resolve()[..take]))),
                Task::Join(offset, take, t) => {
                    keep = take == 0 || join(offset, &mut b.bytes[WINDOW..WINDOW + take], t);
                    Ok(Stage::Pending(true))
                }
            };
            s = lock(&self.state);
            let Some(i) = s.chunks.iter().position(|c| c.id == id) else { return };
            if let Ok(Stage::Known(p)) = &stage {
                s.measure(p, b.size);
            }
            if b.lent && matches!(stage, Ok(Stage::Worked(_))) {
                b.lent = false;
                s.marks.push(std::mem::take(&mut b.marked));
            }
            match stage {
                Err(e) => s.failed = Some(e),
                Ok(_) if joined && !(s.chunks[i].more && !s.ended) => {
                    s.joining = false;
                    s.stop |= !keep;
                    s.chunks.pop_front();
                    s.chained -= 1;
                    s.free.push(b);
                }
                Ok(stage) => {
                    if joined {
                        s.joining = false;
                        s.stop |= !keep;
                    }
                    s.chunks[i].stage = stage;
                    s.chunks[i].buffers = Some(b);
                }
            }
            s.chain(self.max_out);
            self.wake.notify_all();
        }
    }

    /// Infla a ciegas uno o dos trozos, a la vez (ver [`Fast::both`]).
    fn guess(&self, tasks: [Option<(usize, Task<T>, Buffers)>; 2]) {
        let settle = |id: usize, b: Buffers, done: Result<Option<Piece>>| {
            let mut s = lock(&self.state);
            if let Ok(Some(p)) = &done {
                s.measure(p, b.size);
            }
            match (done, s.chunks.iter_mut().find(|c| c.id == id)) {
                (Ok(piece), Some(c)) => (c.stage, c.buffers) = (Stage::Guessed(piece), Some(b)),
                (Err(e), _) => s.failed = Some(e),
                _ => {}
            }
            s.chain(self.max_out);
            self.wake.notify_all();
        };
        let mut flows = Vec::new();
        for (id, task, mut b) in tasks.into_iter().flatten() {
            let Task::Guess(from, target) = task else { continue };
            match b.begin(&self.input, from, target) {
                Ok(Some(f)) => flows.push((id, b, f)),
                none => settle(id, b, none.map(|_| None)),
            }
        }
        while !flows.is_empty() {
            let done = match &mut flows[..] {
                [(_, a, f), (_, b, g)] => Buffers::both([a, b], &self.input, [f, g]),
                [(_, b, f), ..] => b.advance(&self.input, f, false),
                [] => Ok(()),
            };
            // El primero que acaba no espera al otro.
            while let Some(i) = flows.iter().position(|(_, _, f)| f.over || done.is_err()) {
                let (id, b, f) = flows.swap_remove(i);
                settle(id, b, done.clone().map(|()| (!f.lost).then_some(f.piece)));
            }
        }
    }
}
