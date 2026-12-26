//! Intérprete del juego de instrucciones TrueType.
//! Fuentes: Apple TrueType Reference Manual (Instruction Set, Graphics State, Font Engine)
//! y OpenType de Microsoft (tt_instructions, tt_instructing_glyphs, glyf, maxp, fpgm, prep, cvt).
//!
//! Solo se usa en las fuentes que guardan sus letras desmontadas y las montan con el programa de los
//! compuestos (ver `Engine::detect`). Se ejecuta a ppem = unidades por em: una unidad es un píxel.
use crate::sfnt::{FPGM, Face, MAXP, PREP, Shape, word};
use gr_base::{Point, try_vec};

const MAX_STACK: usize = 8192;
const MAX_CALL: usize = 32;
/// Trabajo de fpgm y prep juntos, y de un glifo con todas sus piezas: instrucciones, puntos leídos o
/// recorridos y bytes saltados. En 6.462 fuentes y 3,4 millones de glifos no pasan de 41.352 y 12.242.
const MAX_FONT: u32 = 200_000;
const MAX_GLYPH: u32 = 50_000;
const MAX_POINTS: usize = 16_384;
const MAX_STORAGE: usize = 4096;
const MAX_CVT: usize = 4096;
const MAX_FUNCS: usize = 1024;
const MAX_TWILIGHT: usize = 1024;
const F2: i32 = 0x4000;

/// Función o instrucción de la fuente: programa en que está (0 fpgm, 1 prep), principio y final.
type Def = Option<(usize, usize, usize)>;

/// Motor ya preparado: fpgm y prep ejecutados.
pub(crate) struct Engine {
    upem: i32,
    funcs: Vec<Def>,
    idef: Box<[Def; 256]>,
    gs: Graphics,
    /// Lo que deja el prep, de donde parte cada glifo, y lo que lleva escrito el glifo en curso.
    base: Memory,
    now: Memory,
    /// Trabajo que le queda a lo que se está ejecutando.
    left: u32,
    /// El glifo en curso es simple: sus coordenadas originales son unidades enteras.
    simple: bool,
}

#[derive(Clone)]
struct Memory {
    cvt: Vec<i32>,
    store: Vec<i32>,
    twilight: Zone,
}

#[derive(Clone)]
struct Zone {
    x: Vec<i32>,
    y: Vec<i32>,
    ox: Vec<i32>,
    oy: Vec<i32>,
    touch: Vec<u8>,
    on: Vec<bool>,
    ends: Vec<usize>,
}

#[derive(Clone, Copy)]
struct Graphics {
    zp0: u8,
    zp1: u8,
    zp2: u8,
    rp0: u16,
    rp1: u16,
    rp2: u16,
    loop_: usize,
    auto_flip: bool,
    cvt_cut_in: i32,
    single_width_cut_in: i32,
    single_width: i32,
    delta_base: i32,
    delta_shift: i32,
    min_distance: i32,
    freedom: (i32, i32),
    projection: (i32, i32),
    dual: (i32, i32),
    round: Round,
    instruct_control: i32,
}

#[derive(Clone, Copy)]
struct Round {
    period: i32,
    phase: i32,
    threshold: i32,
    off: bool,
}

impl Default for Graphics {
    fn default() -> Self {
        Self {
            zp0: 1,
            zp1: 1,
            zp2: 1,
            rp0: 0,
            rp1: 0,
            rp2: 0,
            loop_: 1,
            auto_flip: true,
            cvt_cut_in: 68,
            single_width_cut_in: 0,
            single_width: 0,
            delta_base: 9,
            delta_shift: 3,
            min_distance: 64,
            freedom: (F2, 0),
            projection: (F2, 0),
            dual: (F2, 0),
            round: Round { period: 64, phase: 0, threshold: 32, off: false },
            instruct_control: 0,
        }
    }
}

impl Zone {
    fn zeros(n: usize) -> Option<Self> {
        Some(Self {
            x: try_vec(n, 0).ok()?,
            y: try_vec(n, 0).ok()?,
            ox: try_vec(n, 0).ok()?,
            oy: try_vec(n, 0).ok()?,
            touch: try_vec(n, 0).ok()?,
            on: try_vec(n, true).ok()?,
            ends: vec![],
        })
    }
    fn len(&self) -> usize {
        self.x.len()
    }
    /// Desplaza un punto; si no existe, no hace nada.
    fn nudge(&mut self, i: usize, (dx, dy): (i32, i32), touch: u8) {
        if let (Some(x), Some(y), Some(t)) = (self.x.get_mut(i), self.y.get_mut(i), self.touch.get_mut(i)) {
            *x = x.wrapping_add(dx);
            *y = y.wrapping_add(dy);
            *t |= touch;
        }
    }
}

/// De 28.28 a 14 bits menos, al más cercano.
fn drop14(v: i64) -> i32 {
    ((v + 0x2000 + (v >> 63)) >> 14) as i32
}
fn dot(a: (i32, i32), b: (i32, i32)) -> i32 {
    drop14(i64::from(a.0) * i64::from(b.0) + i64::from(a.1) * i64::from(b.1))
}
fn along(v: i32, (fx, fy): (i32, i32)) -> (i32, i32) {
    (drop14(i64::from(v) * i64::from(fx)), drop14(i64::from(v) * i64::from(fy)))
}
fn sub(a: (i32, i32), b: (i32, i32)) -> (i32, i32) {
    (a.0.wrapping_sub(b.0), a.1.wrapping_sub(b.1))
}
/// `n / d`, con `d > 0`, al más cercano.
fn ratio(n: i64, d: i64) -> i32 {
    ((n + if n < 0 { -(d / 2) } else { d / 2 }) / d) as i32
}
/// De unidades de diseño a 26.6.
fn units(v: i32) -> i32 {
    v.wrapping_mul(64)
}
fn normalize((x, y): (i32, i32)) -> Option<(i32, i32)> {
    let len = f64::from(x).hypot(f64::from(y));
    let part = |v: i32| (f64::from(v) * f64::from(F2) / len).round() as i32;
    (len > 0.).then(|| (part(x), part(y)))
}

fn payload_len(code: &[u8], pc: usize) -> Option<usize> {
    let op = *code.get(pc)?;
    Some(match op {
        0x40 => 2 + usize::from(*code.get(pc + 1)?),
        0x41 => 2 + 2 * usize::from(*code.get(pc + 1)?),
        0xB0..=0xB7 => 2 + usize::from(op - 0xB0),
        0xB8..=0xBF => 3 + 2 * usize::from(op - 0xB8),
        _ => 1,
    })
}

impl Engine {
    /// El motor, si la fuente recoloca piezas: la mayoría de sus primeros compuestos con programa se mueve entre
    /// 0,05 y 1 em. En las corrientes no pasa de unas pocas unidades, y lo que se va más lejos es un programa que
    /// no se pensó para este tamaño. Las que recolocan guardan piezas sin programa: si alguna lleva el suyo, es una
    /// letra ya montada, y su acento puede moverse más. Devuelve también el trabajo que ha costado decidirlo.
    pub(crate) fn detect(face: &Face<'_>) -> (Option<Self>, u32) {
        let mut work = 0;
        let gids = face.composite_programs(6, &mut work);
        if gids.is_empty() {
            return (None, work);
        }
        let (engine, spent) = Self::new(face);
        work += spent;
        let Some(mut engine) = engine else { return (None, work) };
        let (mut seen, mut moved) = (0, 0);
        for gid in gids {
            let (hinted, spent) = engine.hint(face, gid);
            let mut left = MAX_GLYPH;
            let raw = face.shape(gid, &mut left);
            work += spent + MAX_GLYPH - left;
            let Some(raw) = raw else { continue };
            seen += 1;
            let mut left = MAX_GLYPH;
            let own = |gid| face.shape(gid, &mut left).is_none_or(|s| !s.instructions.is_empty());
            let whole = raw.parts.iter().map(|p| p.gid).any(own);
            work += MAX_GLYPH - left;
            if whole {
                continue;
            }
            let Some(hinted) = hinted else { continue };
            let far = raw
                .points
                .iter()
                .zip(&hinted.points)
                .fold(0f64, |far, (a, b)| far.max((a.p.x - b.p.x).abs()).max((a.p.y - b.p.y).abs()));
            moved += i32::from((0.05..=1.).contains(&(far / f64::from(engine.upem))));
        }
        ((2 * moved > seen).then_some(engine), work)
    }

    /// Ejecuta fpgm y prep. `None` si fallan o si el prep apaga las instrucciones; y el trabajo gastado.
    fn new(face: &Face<'_>) -> (Option<Self>, u32) {
        let mut left = MAX_FONT;
        let engine = Self::start(face, &mut left);
        (engine, MAX_FONT - left)
    }

    fn start(face: &Face<'_>, left: &mut u32) -> Option<Self> {
        let maxp = face.hot(MAXP);
        let count = |at, max| usize::from(word(maxp, at).unwrap_or(0)).min(max);
        let raw = face.table(b"cvt ");
        if raw.len() / 2 > MAX_CVT {
            return None;
        }
        let now = Memory {
            cvt: raw.as_chunks().0.iter().map(|&v| units(i16::from_be_bytes(v).into())).collect(),
            store: try_vec(count(18, MAX_STORAGE), 0).ok()?,
            twilight: Zone::zeros(count(16, MAX_TWILIGHT))?,
        };
        let mut engine = Self {
            upem: i32::from(face.units().max(16)),
            // Hay fuentes que definen más funciones de las que anuncian.
            funcs: try_vec(count(20, MAX_FUNCS).max(64), None).ok()?,
            idef: Box::new([None; 256]),
            gs: Graphics::default(),
            base: now.clone(),
            now,
            left: *left,
            simple: false,
        };
        let mut none = Zone::zeros(0)?;
        let done = engine.run(face, 0, &[], &mut none).and_then(|_| {
            engine.now = engine.base.clone();
            engine.run(face, 1, &[], &mut none)
        });
        *left = engine.left;
        let set = done?;
        if set.instruct_control & 1 != 0 {
            return None;
        }
        // Vectores, zonas, referencias y bucle vuelven al origen en cada glifo. Lo demás lo fija el prep, si no
        // pide que se olvide.
        let fresh = Graphics::default();
        if set.instruct_control & 2 == 0 {
            engine.gs = Graphics {
                zp0: fresh.zp0,
                zp1: fresh.zp1,
                zp2: fresh.zp2,
                rp0: fresh.rp0,
                rp1: fresh.rp1,
                rp2: fresh.rp2,
                loop_: fresh.loop_,
                freedom: fresh.freedom,
                projection: fresh.projection,
                dual: fresh.dual,
                round: fresh.round,
                ..set
            };
        }
        engine.base = engine.now.clone();
        Some(engine)
    }

    /// El glifo instruido, si su programa acaba bien, y el trabajo gastado. No depende de los glifos anteriores.
    pub(crate) fn hint<'a>(&mut self, face: &Face<'a>, gid: u16) -> (Option<Shape<'a>>, u32) {
        self.now = self.base.clone();
        // Partir de lo que dejó el prep también cuesta: hasta 57 KB por letra.
        let copied = self.base.cvt.len() + self.base.store.len() + 6 * self.base.twilight.len();
        self.left = MAX_GLYPH - copied as u32 / 32;
        let shape = self.glyph(face, gid, 0);
        (shape, MAX_GLYPH - self.left)
    }

    fn glyph<'a>(&mut self, face: &Face<'a>, gid: u16, depth: usize) -> Option<Shape<'a>> {
        if depth >= 24 {
            return None;
        }
        let raw = face.shape(gid, &mut self.left)?;
        if raw.parts.is_empty() {
            self.simple = true;
            return self.apply(face, gid, raw);
        }
        // Primero el programa de cada componente; su almacén y su CVT quedan visibles para los siguientes y para
        // el compuesto.
        let mut out = Shape { instructions: raw.instructions, sides: raw.sides, ..Shape::default() };
        for part in &raw.parts {
            let child = self.glyph(face, part.gid, depth + 1).or_else(|| face.shape(part.gid, &mut self.left))?;
            let mut m = part.m;
            if let Some((a, b)) = part.anchor {
                // Enganche por puntos: con los dos glifos ya instruidos.
                let (to, from) = (out.points.get(a)?.p, m.apply_vec(child.points.get(b)?.p));
                (m.e, m.f) = (to.x - from.x, to.y - from.y);
            }
            if part.metrics {
                out.sides = child.sides;
            }
            let start = out.points.len();
            out.points.try_reserve(child.points.len()).ok()?;
            out.points.extend(child.points.iter().map(|k| crate::sfnt::Knot { p: m.apply(k.p), ..*k }));
            out.ends.extend(child.ends.iter().map(|end| start + end));
        }
        self.simple = false;
        self.apply(face, gid, out)
    }

    fn apply<'a>(&mut self, face: &Face<'a>, gid: u16, mut shape: Shape<'a>) -> Option<Shape<'a>> {
        let n = shape.points.len();
        if n > MAX_POINTS {
            return None;
        }
        if shape.instructions.is_empty() {
            return Some(shape);
        }
        let mut zone = Zone::zeros(n + 4)?;
        for (i, k) in shape.points.iter().enumerate() {
            zone.x[i] = (k.p.x * 64.).round() as i32;
            zone.y[i] = (k.p.y * 64.).round() as i32;
            zone.on[i] = k.on();
        }
        for (x, side) in zone.x[n..].iter_mut().zip(shape.sides) {
            *x = (side * 64.).round() as i32;
        }
        let (ah, tsb) = face.vmetric(gid);
        let y_max = shape.points.iter().map(|k| k.p.y).reduce(f64::max).unwrap_or(0.).round() as i32;
        let top = y_max.wrapping_add(tsb);
        zone.y[n + 2] = units(top);
        zone.y[n + 3] = units(top.wrapping_sub(ah));
        zone.ox.clone_from(&zone.x);
        zone.oy.clone_from(&zone.y);
        zone.ends = std::mem::take(&mut shape.ends);
        self.run(face, 2, shape.instructions, &mut zone)?;
        for (i, k) in shape.points.iter_mut().enumerate() {
            k.p = Point { x: f64::from(zone.x[i]) / 64., y: f64::from(zone.y[i]) / 64. };
            k.flags = k.flags & !1 | u8::from(zone.on[i]);
        }
        shape.sides = [zone.x[n], zone.x[n + 1]].map(|x| f64::from(x) / 64.);
        shape.ends = zone.ends;
        Some(shape)
    }

    /// Ejecuta fpgm (0), prep (1) o el programa de un glifo (2) y devuelve el estado gráfico en que acaba.
    fn run(&mut self, face: &Face<'_>, bank: usize, code: &[u8], glyph: &mut Zone) -> Option<Graphics> {
        let banks = [face.hot(FPGM), face.hot(PREP), code];
        let mut m = Machine {
            banks,
            bank,
            pc: 0,
            stack: Vec::new(),
            now: &mut self.now,
            glyph,
            gs: self.gs,
            ppem: self.upem,
            left: &mut self.left,
            simple: self.simple,
            depth: 0,
            funcs: &mut self.funcs,
            idef: &mut self.idef,
        };
        m.exec(banks[bank].len())?;
        Some(m.gs)
    }
}

struct Machine<'a> {
    banks: [&'a [u8]; 3],
    /// Programa en curso; `depth` es 0 fuera de toda función.
    bank: usize,
    pc: usize,
    stack: Vec<i32>,
    now: &'a mut Memory,
    glyph: &'a mut Zone,
    gs: Graphics,
    ppem: i32,
    left: &'a mut u32,
    simple: bool,
    depth: usize,
    funcs: &'a mut [Def],
    idef: &'a mut [Def; 256],
}

// Como el resto de lectores, un punto, una cota o una casilla que no existen se pasan por alto, y de la pila
// vacía salen ceros. `None` es un programa que no se puede seguir o que ha agotado su trabajo.
impl Machine<'_> {
    fn spend(&mut self, n: usize) -> Option<()> {
        let left = usize::try_from(*self.left).ok()?.checked_sub(n);
        *self.left = left.unwrap_or(0) as u32;
        left.map(|_| ())
    }
    /// Cuántas veces se repite la instrucción en curso: SLOOP, sin pasar de lo apilado.
    fn repeat(&mut self) -> Option<usize> {
        let n = std::mem::replace(&mut self.gs.loop_, 1).min(self.stack.len());
        self.spend(n)?;
        Some(n)
    }
    fn pop(&mut self) -> i32 {
        self.stack.pop().unwrap_or(0)
    }
    fn pop_point(&mut self) -> u16 {
        self.pop() as u16
    }
    fn push(&mut self, v: i32) -> Option<()> {
        if self.stack.len() >= MAX_STACK {
            return None;
        }
        self.stack.push(v);
        Some(())
    }
    fn code(&self) -> &[u8] {
        self.banks[self.bank]
    }
    fn byte(&mut self) -> Option<u8> {
        let b = *self.code().get(self.pc)?;
        self.pc += 1;
        Some(b)
    }
    fn zone(&self, zp: u8) -> &Zone {
        if zp == 0 { &self.now.twilight } else { self.glyph }
    }
    fn zone_mut(&mut self, zp: u8) -> &mut Zone {
        if zp == 0 { &mut self.now.twilight } else { self.glyph }
    }
    fn has(&self, zp: u8, i: u16) -> bool {
        usize::from(i) < self.zone(zp).len()
    }
    fn at(&self, zp: u8, i: u16) -> (i32, i32) {
        let (z, i) = (self.zone(zp), usize::from(i));
        z.x.get(i).copied().zip(z.y.get(i).copied()).unwrap_or_default()
    }
    fn was(&self, zp: u8, i: u16) -> (i32, i32) {
        let (z, i) = (self.zone(zp), usize::from(i));
        z.ox.get(i).copied().zip(z.oy.get(i).copied()).unwrap_or_default()
    }
    fn project(&self, p: (i32, i32)) -> i32 {
        dot(p, self.gs.projection)
    }
    fn touched(&self) -> u8 {
        u8::from(self.gs.freedom.0 != 0) | u8::from(self.gs.freedom.1 != 0) << 1
    }
    /// Lo que hay que desplazar un punto por la libertad para que su proyección avance `dist`.
    fn shift(&self, dist: i32) -> (i32, i32) {
        let d = dot(self.gs.freedom, self.gs.projection);
        // Casi perpendiculares no tiene solución: se toma como si coincidieran.
        let d = if d.abs() < 0x400 { F2 } else { d };
        let part = |f: i32| (i64::from(dist) * i64::from(f) / i64::from(d)) as i32;
        (part(self.gs.freedom.0), part(self.gs.freedom.1))
    }
    fn move_to(&mut self, zp: u8, i: u16, target: i32) {
        let by = self.shift(target.wrapping_sub(self.project(self.at(zp, i))));
        let touch = self.touched();
        self.zone_mut(zp).nudge(i.into(), by, touch);
    }
    /// Crea un punto crepuscular a `by` de `from`.
    fn spawn(&mut self, i: u16, from: (i32, i32), by: (i32, i32)) {
        let i = usize::from(i);
        let z = &mut self.now.twilight;
        if i < z.len() {
            (z.x[i], z.y[i]) = (from.0.wrapping_add(by.0), from.1.wrapping_add(by.1));
            (z.ox[i], z.oy[i]) = (z.x[i], z.y[i]);
        }
    }
    fn round(&self, n: i32) -> i32 {
        let Round { period, phase, threshold, off } = self.gs.round;
        if off || period <= 0 {
            return n;
        }
        let v = n.wrapping_abs().wrapping_sub(phase).wrapping_add(threshold);
        let v = v.div_euclid(period).wrapping_mul(period).wrapping_add(phase);
        let v = if v < 0 { phase } else { v };
        if n < 0 { v.wrapping_neg() } else { v }
    }
    fn cut_in(&self, cvt: i32, outline: i32) -> i32 {
        if cvt.wrapping_sub(outline).wrapping_abs() > self.gs.cvt_cut_in { outline } else { cvt }
    }
    fn single_width(&self, dist: i32) -> i32 {
        let width = self.gs.single_width;
        if dist.wrapping_sub(width).wrapping_abs() >= self.gs.single_width_cut_in {
            dist
        } else if dist < 0 {
            width.wrapping_neg()
        } else {
            width
        }
    }
    /// Distancia mínima, con el signo de la que tenía el contorno.
    fn min_dist(&self, dist: i32, outline: i32) -> i32 {
        let min = self.gs.min_distance;
        if outline >= 0 { dist.max(min) } else { dist.min(min.wrapping_neg()) }
    }

    /// Ejecuta hasta `end` o hasta el ENDF de la función en curso.
    fn exec(&mut self, end: usize) -> Option<()> {
        while self.pc < end {
            self.spend(1)?;
            let at = self.pc;
            let op = self.byte()?;
            if op == 0x2D {
                break;
            }
            self.step(op, at)?;
        }
        Some(())
    }

    fn step(&mut self, op: u8, at: usize) -> Option<()> {
        let odd = op & 1 != 0;
        let axis = if odd { (F2, 0) } else { (0, F2) };
        let grid = |period, phase, threshold| Round { period, phase, threshold, off: false };
        match op {
            0x00 | 0x01 => (self.gs.freedom, self.gs.projection, self.gs.dual) = (axis, axis, axis),
            0x02 | 0x03 => (self.gs.projection, self.gs.dual) = (axis, axis),
            0x04 | 0x05 => self.gs.freedom = axis,
            0x06 | 0x07 => {
                if let Some((v, _)) = self.line(odd) {
                    (self.gs.projection, self.gs.dual) = (v, v);
                }
            }
            0x08 | 0x09 => {
                if let Some((v, _)) = self.line(odd) {
                    self.gs.freedom = v;
                }
            }
            0x0A | 0x0B => {
                let y = self.pop();
                let x = self.pop();
                if let Some(v) = normalize((x, y)) {
                    if odd {
                        self.gs.freedom = v;
                    } else {
                        (self.gs.projection, self.gs.dual) = (v, v);
                    }
                }
            }
            0x0C | 0x0D => {
                let v = if odd { self.gs.freedom } else { self.gs.projection };
                self.push(v.0)?;
                self.push(v.1)?;
            }
            0x0E => self.gs.freedom = self.gs.projection,
            0x0F => {
                // La única con divisiones de 128 bits: cuesta como dos.
                self.spend(1)?;
                self.isect()
            }
            0x10 => self.gs.rp0 = self.pop_point(),
            0x11 => self.gs.rp1 = self.pop_point(),
            0x12 => self.gs.rp2 = self.pop_point(),
            0x13 => self.gs.zp0 = self.pop_zone()?,
            0x14 => self.gs.zp1 = self.pop_zone()?,
            0x15 => self.gs.zp2 = self.pop_zone()?,
            0x16 => {
                let z = self.pop_zone()?;
                (self.gs.zp0, self.gs.zp1, self.gs.zp2) = (z, z, z);
            }
            0x17 => self.gs.loop_ = usize::try_from(self.pop()).ok()?,
            0x18 => self.gs.round = grid(64, 0, 32),
            0x19 => self.gs.round = grid(64, 32, 32),
            0x1A => self.gs.min_distance = self.pop(),
            0x1B => self.skip_branch(true)?,
            0x1C => {
                let off = self.pop();
                self.jump(at, off)?;
            }
            0x1D => self.gs.cvt_cut_in = self.pop(),
            0x1E => self.gs.single_width_cut_in = self.pop(),
            0x1F => self.gs.single_width = units(self.pop()),
            0x20 => self.push(self.stack.last().copied().unwrap_or(0))?,
            0x22 => self.stack.clear(),
            0x23 => {
                let (a, b) = (self.pop(), self.pop());
                self.push(a)?;
                self.push(b)?;
            }
            0x24 => self.push(self.stack.len() as i32)?,
            0x25 => {
                let k = usize::try_from(self.pop()).ok()?;
                let i = self.stack.len().checked_sub(k)?;
                self.push(*self.stack.get(i)?)?;
            }
            0x26 => {
                let k = usize::try_from(self.pop()).ok()?;
                let i = self.stack.len().checked_sub(k)?;
                self.spend(k / 16)?;
                self.stack.get_mut(i..).filter(|s| !s.is_empty())?.rotate_left(1);
            }
            0x27 => {
                let (a, b) = (self.pop_point(), self.pop_point());
                let (za, zb) = (self.gs.zp1, self.gs.zp0);
                if self.has(za, a) && self.has(zb, b) {
                    let mid = self.project(self.at(za, a)).wrapping_add(self.project(self.at(zb, b))) / 2;
                    self.move_to(za, a, mid);
                    self.move_to(zb, b, mid);
                }
            }
            0x29 => {
                let p = usize::from(self.pop_point());
                let keep = !self.touched();
                if let Some(t) = self.zone_mut(self.gs.zp0).touch.get_mut(p) {
                    *t &= keep;
                }
            }
            0x2A => {
                let def = self.pop_def()?;
                for _ in 0..self.pop() {
                    self.call(def)?;
                }
            }
            0x2B => {
                let def = self.pop_def()?;
                self.call(def)?;
            }
            0x2C => {
                let id = usize::try_from(self.pop()).ok()?;
                let def = self.define()?;
                *self.funcs.get_mut(id)? = def;
            }
            0x2E | 0x2F => {
                let p = self.pop_point();
                if self.has(self.gs.zp0, p) {
                    let cur = self.project(self.at(self.gs.zp0, p));
                    self.move_to(self.gs.zp0, p, if odd { self.round(cur) } else { cur });
                    (self.gs.rp0, self.gs.rp1) = (p, p);
                }
            }
            0x30 | 0x31 => self.iup(odd)?,
            0x32 | 0x33 => {
                let (by, touch) = (self.reference(odd), self.touched());
                for _ in 0..self.repeat()? {
                    let p = self.pop_point();
                    if let Some((by, _)) = by {
                        self.zone_mut(self.gs.zp2).nudge(p.into(), by, touch);
                    }
                }
            }
            0x34 | 0x35 => {
                let c = usize::from(self.pop_point());
                let z = self.zone(self.gs.zp2);
                // La zona crepuscular es un solo contorno.
                let end = if self.gs.zp2 == 0 && c == 0 { Some(z.len()) } else { z.ends.get(c).copied() };
                let start = c.checked_sub(1).and_then(|c| z.ends.get(c)).copied().unwrap_or(0);
                self.shift_range(odd, start..end.unwrap_or(start), self.touched())?;
            }
            0x36 | 0x37 => {
                self.pop_zone()?;
                // Se mueve la zona zp2, no la del argumento, sin los puntos fantasma y sin marcarla como tocada.
                let z = self.zone(self.gs.zp2);
                let end = if self.gs.zp2 == 0 { z.len() } else { z.ends.last().copied().unwrap_or(0) };
                self.shift_range(odd, 0..end, 0)?;
            }
            0x38 => {
                let by = along(self.pop(), self.gs.freedom);
                let touch = self.touched();
                for _ in 0..self.repeat()? {
                    let p = self.pop_point();
                    self.zone_mut(self.gs.zp2).nudge(p.into(), by, touch);
                }
            }
            0x39 => self.ip()?,
            0x3A | 0x3B => {
                let d = self.pop();
                let p = self.pop_point();
                let (zp, rp) = (self.gs.zp0, self.gs.rp0);
                if self.has(self.gs.zp1, p) && self.has(zp, rp) {
                    if self.gs.zp1 == 0 {
                        self.spawn(p, self.was(zp, rp), self.shift(d));
                    }
                    self.move_to(self.gs.zp1, p, self.project(self.at(zp, rp)).wrapping_add(d));
                    self.gs.rp1 = rp;
                    self.gs.rp2 = p;
                    if odd {
                        self.gs.rp0 = p;
                    }
                }
            }
            0x3C => {
                let to = self.has(self.gs.zp0, self.gs.rp0).then(|| self.project(self.at(self.gs.zp0, self.gs.rp0)));
                for _ in 0..self.repeat()? {
                    let p = self.pop_point();
                    if let Some(to) = to {
                        self.move_to(self.gs.zp1, p, to);
                    }
                }
            }
            0x3D => self.gs.round = grid(32, 0, 16),
            0x3E | 0x3F => {
                let cvt = self.pop_cvt();
                let p = self.pop_point();
                if let Some(mut dist) = cvt.filter(|_| self.has(self.gs.zp0, p)) {
                    if self.gs.zp0 == 0 {
                        self.spawn(p, (0, 0), along(dist, self.gs.freedom));
                    }
                    if odd {
                        dist = self.round(self.cut_in(dist, self.project(self.at(self.gs.zp0, p))));
                    }
                    self.move_to(self.gs.zp0, p, dist);
                }
                (self.gs.rp0, self.gs.rp1) = (p, p);
            }
            0x40 | 0x41 => {
                let n = self.byte()?;
                self.push_code(n.into(), odd)?;
            }
            0x42 => {
                let v = self.pop();
                let i = self.pop() as usize;
                if let Some(slot) = self.now.store.get_mut(i) {
                    *slot = v;
                }
            }
            0x43 => {
                let i = self.pop() as usize;
                self.push(self.now.store.get(i).copied().unwrap_or(0))?;
            }
            0x44 | 0x70 => {
                let v = self.pop();
                let i = self.pop() as usize;
                if let Some(slot) = self.now.cvt.get_mut(i) {
                    *slot = if op == 0x70 { units(v) } else { v };
                }
            }
            0x45 => {
                let v = self.pop_cvt();
                self.push(v.unwrap_or(0))?;
            }
            0x46 | 0x47 => {
                let (zp, p) = (self.gs.zp2, self.pop_point());
                self.push(if odd { dot(self.was(zp, p), self.gs.dual) } else { self.project(self.at(zp, p)) })?;
            }
            0x48 => {
                let v = self.pop();
                let p = self.pop_point();
                self.move_to(self.gs.zp2, p, v);
                // En la zona crepuscular SCFS crea el punto: el original queda en la posición fijada.
                if self.gs.zp2 == 0 && self.has(0, p) {
                    let i = usize::from(p);
                    let z = &mut self.now.twilight;
                    (z.ox[i], z.oy[i]) = (z.x[i], z.y[i]);
                }
            }
            0x49 | 0x4A => {
                // Distancia de `a` a `b`: 0x4A la mide en el contorno original.
                let (a, b) = (self.pop_point(), self.pop_point());
                let (za, zb) = (self.gs.zp1, self.gs.zp0);
                self.push(if !self.has(za, a) || !self.has(zb, b) {
                    0
                } else if odd {
                    self.project(sub(self.at(zb, b), self.at(za, a)))
                } else {
                    dot(sub(self.was(zb, b), self.was(za, a)), self.gs.dual)
                })?;
            }
            0x4B => self.push(self.ppem)?,
            0x4C => self.push(units(self.ppem))?,
            0x4D => self.gs.auto_flip = true,
            0x4E => self.gs.auto_flip = false,
            0x50 => self.binary(|a, b| (a < b).into())?,
            0x51 => self.binary(|a, b| (a <= b).into())?,
            0x52 => self.binary(|a, b| (a > b).into())?,
            0x53 => self.binary(|a, b| (a >= b).into())?,
            0x54 => self.binary(|a, b| (a == b).into())?,
            0x55 => self.binary(|a, b| (a != b).into())?,
            0x56 | 0x57 => {
                let v = self.pop();
                self.push(((self.round(v) >> 6) & 1) ^ i32::from(odd))?;
            }
            0x58 => {
                if self.pop() == 0 {
                    self.skip_branch(false)?;
                }
            }
            0x5A => self.binary(|a, b| (a != 0 && b != 0).into())?,
            0x5B => self.binary(|a, b| (a != 0 || b != 0).into())?,
            0x5C => {
                let v = self.pop();
                self.push((v == 0).into())?;
            }
            0x5D => self.delta(0, false)?,
            0x5E => self.gs.delta_base = self.pop(),
            0x5F => self.gs.delta_shift = Some(self.pop()).filter(|n| (0..=6).contains(n))?,
            0x60 => self.binary(i32::wrapping_add)?,
            0x61 => self.binary(i32::wrapping_sub)?,
            0x62 => {
                let b = i64::from(self.pop());
                let a = i64::from(self.pop());
                self.push((a * 64).checked_div(b)? as i32)?;
            }
            0x63 => self.binary(|a, b| ratio(i64::from(a) * i64::from(b), 64))?,
            0x64 => self.unary(i32::wrapping_abs)?,
            0x65 => self.unary(i32::wrapping_neg)?,
            0x66 => self.unary(|a| a & !63)?,
            0x67 => self.unary(|a| a.wrapping_add(63) & !63)?,
            0x68..=0x6B => {
                let v = self.pop();
                self.push(self.round(v))?;
            }
            0x71 | 0x72 => self.delta(i32::from(op) - 0x70, false)?,
            0x73..=0x75 => self.delta(i32::from(op) - 0x73, true)?,
            0x76 | 0x77 => self.sround(odd),
            0x78 | 0x79 => {
                let on = self.pop() != 0;
                let off = self.pop();
                if on != odd {
                    self.jump(at, off)?;
                }
            }
            0x7A => self.gs.round.off = true,
            0x7C => self.gs.round = grid(64, 0, 63),
            0x7D => self.gs.round = grid(64, 0, 0),
            0x80 => {
                for _ in 0..self.repeat()? {
                    let p = self.pop() as usize;
                    if let Some(on) = self.glyph.on.get_mut(p) {
                        *on = !*on;
                    }
                }
            }
            0x81 | 0x82 => {
                let hi = self.pop() as usize;
                let lo = self.pop() as usize;
                if hi < self.glyph.len() && lo <= hi {
                    self.spend(hi - lo)?;
                    self.glyph.on[lo..=hi].fill(odd);
                }
            }
            0x86 | 0x87 => {
                if let Some((now, was)) = self.line(odd) {
                    (self.gs.projection, self.gs.dual) = (now, was);
                }
            }
            0x88 => {
                let ask = self.pop();
                // Versión 40, con puntos fantasma verticales (bit 11) y tonos de gris (bit 12).
                self.push(((ask & 1) * 40) | ((ask & 48) << 7))?;
            }
            0x89 => {
                let id = usize::try_from(self.pop()).ok()?;
                let def = self.define()?;
                *self.idef.get_mut(id)? = def;
            }
            0x8A => {
                let (a, b, c) = (self.pop(), self.pop(), self.pop());
                self.push(b)?;
                self.push(a)?;
                self.push(c)?;
            }
            0x8B => self.binary(i32::max)?,
            0x8C => self.binary(i32::min)?,
            0x8E => {
                let ask = self.pop();
                let v = self.pop();
                if self.bank != 2 && matches!(ask, 1 | 2) && (v == 0 || v == ask) {
                    self.gs.instruct_control = self.gs.instruct_control & !ask | v;
                }
            }
            0xB0..=0xBF => self.push_code(usize::from(op & 7) + 1, op >= 0xB8)?,
            0xC0..=0xDF => {
                let p = self.pop_point();
                let (zp, rp) = (self.gs.zp0, self.gs.rp0);
                if self.has(self.gs.zp1, p) && self.has(zp, rp) {
                    let outline = dot(sub(self.was(self.gs.zp1, p), self.was(zp, rp)), self.gs.dual);
                    self.place(op, p, self.single_width(outline), outline);
                }
                self.follow(op, p);
            }
            0xE0..=0xFF => {
                let n = self.pop();
                let p = self.pop_point();
                let (zp, rp) = (self.gs.zp0, self.gs.rp0);
                let cvt = if n == -1 { Some(0) } else { self.now.cvt.get(n as usize).copied() };
                if let Some(dist) = cvt.filter(|_| self.has(self.gs.zp1, p) && self.has(zp, rp)) {
                    let mut dist = self.single_width(dist);
                    if self.gs.zp1 == 0 {
                        self.spawn(p, self.was(zp, rp), along(dist, self.gs.freedom));
                    }
                    let outline = dot(sub(self.was(self.gs.zp1, p), self.was(zp, rp)), self.gs.dual);
                    if self.gs.auto_flip && (dist ^ outline) < 0 {
                        dist = dist.wrapping_neg();
                    }
                    if op & 4 != 0 && zp == self.gs.zp1 {
                        dist = self.cut_in(dist, outline);
                    }
                    self.place(op, p, dist, outline);
                }
                self.follow(op, p);
            }
            // Sin efecto: NROUND, EIF fuera de un IF saltado y códigos de reserva.
            0x59 | 0x6C..=0x6F | 0x7B => {}
            // Solo sacan su operando: POP, DEBUG, SANGW, AA, SCANCTRL y SCANTYPE.
            0x21 | 0x4F | 0x7E | 0x7F | 0x85 | 0x8D => _ = self.pop(),
            _ => self.call(self.idef[usize::from(op)]?)?,
        }
        Some(())
    }

    /// Final común de MDRP y MIRP: redondeo, distancia mínima y colocación desde rp0.
    fn place(&mut self, op: u8, p: u16, mut dist: i32, outline: i32) {
        if op & 4 != 0 {
            dist = self.round(dist);
        }
        if op & 8 != 0 {
            dist = self.min_dist(dist, outline);
        }
        self.move_to(self.gs.zp1, p, self.project(self.at(self.gs.zp0, self.gs.rp0)).wrapping_add(dist));
    }
    fn follow(&mut self, op: u8, p: u16) {
        self.gs.rp1 = self.gs.rp0;
        self.gs.rp2 = p;
        if op & 16 != 0 {
            self.gs.rp0 = p;
        }
    }
    fn pop_zone(&mut self) -> Option<u8> {
        u8::try_from(self.pop()).ok().filter(|&z| z < 2)
    }
    fn pop_cvt(&mut self) -> Option<i32> {
        let i = self.pop() as usize;
        self.now.cvt.get(i).copied()
    }
    fn pop_def(&mut self) -> Option<(usize, usize, usize)> {
        let i = self.pop() as usize;
        *self.funcs.get(i)?
    }
    fn unary(&mut self, f: impl Fn(i32) -> i32) -> Option<()> {
        let v = self.pop();
        self.push(f(v))
    }
    fn binary(&mut self, f: impl Fn(i32, i32) -> i32) -> Option<()> {
        let b = self.pop();
        let a = self.pop();
        self.push(f(a, b))
    }
    fn jump(&mut self, at: usize, off: i32) -> Option<()> {
        // Fuera de toda función, saltar más allá del final es acabar.
        self.pc = at.checked_add_signed(off as isize).filter(|&to| self.depth == 0 || to <= self.code().len())?;
        Some(())
    }
    /// Salta hasta el EIF de este IF o, si viene de su condición, hasta su ELSE.
    fn skip_branch(&mut self, from_else: bool) -> Option<()> {
        let mut depth = 1;
        loop {
            self.spend(1)?;
            let op = *self.code().get(self.pc)?;
            self.pc += payload_len(self.code(), self.pc)?;
            match op {
                0x58 => depth += 1,
                0x59 => depth -= 1,
                0x1B if depth == 1 && !from_else => return Some(()),
                _ => {}
            }
            if depth == 0 {
                return Some(());
            }
        }
    }
    /// Apila `n` bytes o palabras del programa.
    fn push_code(&mut self, n: usize, words: bool) -> Option<()> {
        self.spend(n / 8)?;
        for _ in 0..n {
            let b = self.byte()?;
            let v = if words { i16::from_be_bytes([b, self.byte()?]).into() } else { b.into() };
            self.push(v)?;
        }
        Some(())
    }
    /// Dirección de la recta entre dos puntos, o su perpendicular, ahora y en el contorno original.
    fn line(&mut self, perp: bool) -> Option<((i32, i32), (i32, i32))> {
        let (a, b) = (self.pop_point(), self.pop_point());
        let (za, zb) = (self.gs.zp2, self.gs.zp1);
        if !self.has(za, a) || !self.has(zb, b) {
            return None;
        }
        let way = |(x, y): (i32, i32)| normalize(if perp { (y.wrapping_neg(), x) } else { (x, y) }).unwrap_or((F2, 0));
        Some((way(sub(self.at(zb, b), self.at(za, a))), way(sub(self.was(zb, b), self.was(za, a)))))
    }
    /// Lo que se ha movido el punto de referencia de SHP, SHC y SHZ (rp1 o rp2), con su zona y su número.
    fn reference(&self, rp1: bool) -> Option<((i32, i32), (u8, u16))> {
        let (zp, rp) = if rp1 { (self.gs.zp0, self.gs.rp1) } else { (self.gs.zp1, self.gs.rp2) };
        let by = self.shift(self.project(sub(self.at(zp, rp), self.was(zp, rp))));
        self.has(zp, rp).then_some((by, (zp, rp)))
    }
    fn shift_range(&mut self, rp1: bool, range: std::ops::Range<usize>, touch: u8) -> Option<()> {
        self.spend(range.len())?;
        let zp2 = self.gs.zp2;
        if let Some((by, (zp, rp))) = self.reference(rp1) {
            for i in range {
                if (zp, usize::from(rp)) != (zp2, i) {
                    self.zone_mut(zp2).nudge(i, by, touch);
                }
            }
        }
        Some(())
    }
    fn ip(&mut self) -> Option<()> {
        let n = self.repeat()?;
        let (za, a) = (self.gs.zp0, self.gs.rp1);
        let (zb, b) = (self.gs.zp1, self.gs.rp2);
        let known = self.has(za, a);
        // Las distancias originales de un glifo simple se miden en unidades enteras: con una proyección inclinada, dos
        // puntos a la misma altura quedan a 1/64 por el redondeo del vector, y dividir por eso dispara el punto.
        let whole = self.simple && za != 0 && zb != 0 && self.gs.zp2 != 0;
        let unit = |(x, y): (i32, i32)| if whole { (x >> 6, y >> 6) } else { (x, y) };
        let (from, now) = (unit(self.was(za, a)), self.project(self.at(za, a)));
        let (mut span, mut wide) = (0i64, 0);
        if self.has(zb, b) {
            span = dot(sub(unit(self.was(zb, b)), from), self.gs.dual).into();
            wide = i64::from(self.project(sub(self.at(zb, b), self.at(za, a)))) * span.signum();
        }
        for _ in 0..n {
            let p = self.pop_point();
            if !known || !self.has(self.gs.zp2, p) {
                continue;
            }
            let old = dot(sub(unit(self.was(self.gs.zp2, p)), from), self.gs.dual);
            let to = if span == 0 { old } else { ratio(i64::from(old) * wide, span.abs()) };
            self.move_to(self.gs.zp2, p, now.wrapping_add(to));
        }
        Some(())
    }
    fn iup(&mut self, x_axis: bool) -> Option<()> {
        self.spend(2 * self.glyph.len())?;
        let bit = if x_axis { 1 } else { 2 };
        let z = &mut *self.glyph;
        let (cur, orig) = if x_axis { (&mut z.x, &z.ox) } else { (&mut z.y, &z.oy) };
        let mut start = 0;
        for &end in &z.ends {
            let touched = |i: &usize| z.touch[*i] & bit != 0;
            let next = |i: usize| if i + 1 < end { i + 1 } else { start };
            if let Some(first) = (start..end).find(touched) {
                let mut a = first;
                loop {
                    let mut b = next(a);
                    while b != first && !touched(&b) {
                        b = next(b);
                    }
                    let (oa, ob, na, nb) = (orig[a], orig[b], cur[a], cur[b]);
                    let mut i = next(a);
                    while i != b {
                        let o = orig[i];
                        cur[i] = if a == b {
                            // Un solo punto tocado arrastra a los demás desde donde estén.
                            cur[i].wrapping_add(na.wrapping_sub(oa))
                        } else {
                            between(o, (oa, na), (ob, nb))
                        };
                        i = next(i);
                    }
                    if b == first {
                        break;
                    }
                    a = b;
                }
            }
            start = end;
        }
        Some(())
    }
    fn isect(&mut self) {
        let [a0, a1, b0, b1, p] = std::array::from_fn(|_| self.pop_point());
        let (za, zb, zp) = (self.gs.zp0, self.gs.zp1, self.gs.zp2);
        if ![(za, a0), (za, a1), (zb, b0), (zb, b1), (zp, p)].iter().all(|&(z, i)| self.has(z, i)) {
            return;
        }
        // En i128: los productos de tres coordenadas de 32 bits no caben en 64.
        let wide = |(x, y): (i32, i32)| (i128::from(x), i128::from(y));
        let (a0, a1) = (wide(self.at(za, a0)), wide(self.at(za, a1)));
        let (b0, b1) = (wide(self.at(zb, b0)), wide(self.at(zb, b1)));
        let (da, db) = ((a1.0 - a0.0, a1.1 - a0.1), (b1.0 - b0.0, b1.1 - b0.1));
        let det = da.0 * db.1 - da.1 * db.0;
        let (x, y) = if det == 0 {
            ((a0.0 + a1.0 + b0.0 + b1.0) / 4, (a0.1 + a1.1 + b0.1 + b1.1) / 4)
        } else {
            let t = (b0.0 - a0.0) * db.1 - (b0.1 - a0.1) * db.0;
            (a0.0 + t * da.0 / det, a0.1 + t * da.1 / det)
        };
        let i = usize::from(p);
        let z = self.zone_mut(zp);
        (z.x[i], z.y[i]) = (x as i32, y as i32);
        z.touch[i] |= 3;
    }
    fn sround(&mut self, s45: bool) {
        let n = self.pop() & 255;
        let grid = if s45 { 45 } else { 64 };
        let period = match n >> 6 {
            0 => grid / 2,
            2 => grid * 2,
            _ => grid,
        };
        let phase = period * (n >> 4 & 3) / 4;
        let threshold = if n & 15 == 0 { period - 1 } else { period * ((n & 15) - 4) / 8 };
        self.gs.round = Round { period, phase, threshold, off: false };
    }
    /// DELTAP o DELTAC del grupo `bank`. Cada pareja lleva encima el punto o la cota y debajo el ajuste.
    fn delta(&mut self, bank: i32, cvt: bool) -> Option<()> {
        let n = usize::try_from(self.pop()).ok()?.min(self.stack.len() / 2);
        for _ in 0..n {
            let i = self.pop();
            let arg = self.pop();
            if (arg >> 4 & 15).wrapping_add(self.gs.delta_base).wrapping_add(16 * bank) != self.ppem {
                continue;
            }
            let steps = (arg & 15) - 8;
            let by = ((steps + i32::from(steps >= 0)) * 64) >> self.gs.delta_shift;
            if !cvt {
                let (by, touch) = (self.shift(by), self.touched());
                self.zone_mut(self.gs.zp0).nudge(usize::from(i as u16), by, touch);
            } else if let Some(v) = self.now.cvt.get_mut(i as usize) {
                *v = v.wrapping_add(by);
            }
        }
        Some(())
    }
    /// Cuerpo de FDEF o IDEF, que se salta hasta su ENDF. Un glifo no puede definir.
    fn define(&mut self) -> Option<Def> {
        let start = self.pc;
        while self.bank != 2 {
            self.spend(1)?;
            let op = *self.code().get(self.pc)?;
            self.pc += payload_len(self.code(), self.pc)?;
            match op {
                0x2D => return Some(Some((self.bank, start, self.pc))),
                0x2C | 0x89 => return None,
                _ => {}
            }
        }
        None
    }
    fn call(&mut self, (bank, start, end): (usize, usize, usize)) -> Option<()> {
        if self.depth >= MAX_CALL {
            return None;
        }
        self.depth += 1;
        let back = std::mem::replace(&mut self.bank, bank);
        let pc = std::mem::replace(&mut self.pc, start);
        self.exec(end)?;
        (self.bank, self.pc) = (back, pc);
        self.depth -= 1;
        Some(())
    }
}

/// Interpola `o` entre dos puntos tocados, cada uno con su coordenada original y la nueva; fuera de ellos, lo que
/// se haya movido el más cercano.
fn between(o: i32, a: (i32, i32), b: (i32, i32)) -> i32 {
    let (lo, hi) = if a.0 <= b.0 { (a, b) } else { (b, a) };
    if o <= lo.0 {
        o.wrapping_add(lo.1.wrapping_sub(lo.0))
    } else if o >= hi.0 {
        o.wrapping_add(hi.1.wrapping_sub(hi.0))
    } else {
        let part = i64::from(o.wrapping_sub(lo.0)) * i64::from(hi.1.wrapping_sub(lo.1));
        lo.1.wrapping_add(ratio(part, i64::from(hi.0) - i64::from(lo.0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sfnt::Face;

    fn be16(v: u16) -> [u8; 2] {
        v.to_be_bytes()
    }
    fn be32(v: u32) -> [u8; 4] {
        v.to_be_bytes()
    }

    fn table_dir(tables: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let n = tables.len() as u16;
        let mut out = Vec::new();
        out.extend(be32(0x0001_0000));
        out.extend(be16(n));
        out.extend([0; 6]);
        let mut offset = 12 + 16 * tables.len();
        let mut body = Vec::new();
        for (tag, data) in tables {
            out.extend(*tag);
            out.extend(be32(0));
            out.extend(be32(offset as u32));
            out.extend(be32(data.len() as u32));
            body.extend(data);
            let pad = (4 - data.len() % 4) % 4;
            body.extend(std::iter::repeat_n(0, pad));
            offset += data.len() + pad;
        }
        out.extend(body);
        out
    }

    fn head(upem: u16) -> Vec<u8> {
        let mut h = vec![0; 54];
        h[0..4].copy_from_slice(&be32(0x0001_0000));
        h[12..16].copy_from_slice(&be32(0x5F0F_3CF5));
        h[18..20].copy_from_slice(&be16(upem));
        h[50..52].copy_from_slice(&be16(1));
        h
    }

    fn maxp(glyphs: u16, stack: u16, funcs: u16, instr: u16) -> Vec<u8> {
        let mut m = vec![0; 32];
        m[0..4].copy_from_slice(&be32(0x0001_0000));
        m[4..6].copy_from_slice(&be16(glyphs));
        m[6..8].copy_from_slice(&be16(16));
        m[8..10].copy_from_slice(&be16(1));
        m[14..16].copy_from_slice(&be16(2));
        m[16..18].copy_from_slice(&be16(4));
        m[18..20].copy_from_slice(&be16(16));
        m[24..26].copy_from_slice(&be16(stack));
        m[20..22].copy_from_slice(&be16(funcs));
        m[26..28].copy_from_slice(&be16(instr));
        m
    }

    fn hhea() -> Vec<u8> {
        let mut h = vec![0; 36];
        h[34..36].copy_from_slice(&be16(1));
        h
    }

    fn simple_glyph(points: &[(i16, i16)], instr: &[u8]) -> Vec<u8> {
        let mut g = Vec::new();
        g.extend(be16(1));
        let xs: Vec<_> = points.iter().map(|p| p.0).collect();
        let ys: Vec<_> = points.iter().map(|p| p.1).collect();
        g.extend(be16(*xs.iter().min().unwrap() as u16));
        g.extend(be16(*ys.iter().min().unwrap() as u16));
        g.extend(be16(*xs.iter().max().unwrap() as u16));
        g.extend(be16(*ys.iter().max().unwrap() as u16));
        g.extend(be16((points.len() - 1) as u16));
        g.extend(be16(instr.len() as u16));
        g.extend(instr);
        g.extend(std::iter::repeat_n(0x01, points.len()));
        let mut x = 0i16;
        for &(px, _) in points {
            g.extend(be16(px.wrapping_sub(x) as u16));
            x = px;
        }
        let mut y = 0i16;
        for &(_, py) in points {
            g.extend(be16(py.wrapping_sub(y) as u16));
            y = py;
        }
        g
    }

    fn font_with(glyph: Vec<u8>, fpgm: &[u8], prep: &[u8]) -> Vec<u8> {
        font_tables(glyph, fpgm, prep, &[])
    }

    fn font_tables(glyph: Vec<u8>, fpgm: &[u8], prep: &[u8], cvt: &[i16]) -> Vec<u8> {
        font_glyphs(&[glyph, vec![]], fpgm, prep, cvt)
    }

    fn font_glyphs(glyphs: &[Vec<u8>], fpgm: &[u8], prep: &[u8], cvt: &[i16]) -> Vec<u8> {
        let mut loca = be32(0).to_vec();
        let mut glyf = Vec::new();
        for g in glyphs {
            glyf.extend(g);
            loca.extend(be32(glyf.len() as u32));
        }
        let mut tables = vec![
            (b"head", head(1000)),
            (b"hhea", hhea()),
            (b"hmtx", {
                let mut h = Vec::new();
                h.extend(be16(1000));
                h.extend(be16(0));
                h
            }),
            (b"maxp", maxp(glyphs.len() as u16, 64, 4, 256)),
            (b"loca", loca),
            (b"glyf", glyf),
        ];
        if !fpgm.is_empty() {
            tables.push((b"fpgm", fpgm.to_vec()));
        }
        if !prep.is_empty() {
            tables.push((b"prep", prep.to_vec()));
        }
        if !cvt.is_empty() {
            let mut raw = Vec::new();
            for v in cvt {
                raw.extend(be16(*v as u16));
            }
            tables.push((b"cvt ", raw));
        }
        table_dir(&tables)
    }

    fn hinted_xy(data: &[u8], gid: u16) -> Vec<(f64, f64)> {
        let face = Face::parse(data).unwrap();
        let mut engine = Engine::new(&face).0.unwrap();
        let hinted = engine.hint(&face, gid).0.unwrap();
        hinted.points.iter().map(|k| (k.p.x, k.p.y)).collect()
    }

    const SQUARE: [(i16, i16); 4] = [(100, 0), (100, 700), (600, 700), (600, 0)];

    /// Compuesto de copias sin desplazar, con programa.
    fn composite(parts: &[u16], instr: &[u8]) -> Vec<u8> {
        let mut g = be16(0xFFFF).to_vec();
        g.extend([0; 8]);
        for (i, &gid) in parts.iter().enumerate() {
            let last = i + 1 == parts.len();
            g.extend(be16(3 | if last { 0x100 } else { 0x20 }));
            g.extend(be16(gid));
            g.extend([0; 4]);
        }
        g.extend(be16(instr.len() as u16));
        g.extend(instr);
        g
    }

    /// SVTCA[x] y SHPIX de los `n` primeros puntos, `by` unidades.
    fn move_all(n: u8, by: i16) -> Vec<u8> {
        let mut v = vec![0x01, 0x40, n];
        v.extend(0..n);
        let [hi, lo] = by.to_be_bytes();
        // Unidades por 64: PUSHW by, PUSHW 4096, MUL.
        v.extend([0xB9, hi, lo, 0x10, 0x00, 0x63, 0xB0, n, 0x17, 0x38]);
        v
    }

    fn detects(data: &[u8]) -> bool {
        Engine::detect(&Face::parse(data).unwrap()).0.is_some()
    }

    #[test]
    fn detection_follows_what_most_composites_do() {
        let font = |moves: &[i16]| {
            let mut glyphs = vec![simple_glyph(&SQUARE, &[])];
            glyphs.extend(moves.iter().map(|&by| composite(&[0], &move_all(4, by))));
            font_glyphs(&glyphs, &[], &[], &[])
        };
        assert!(detects(&font(&[60])));
        assert!(detects(&font(&[300, 40, 900])));
        // Un ajuste corriente, un programa que se va de la hoja y una minoría.
        assert!(!detects(&font(&[30, 40])));
        assert!(!detects(&font(&[17_000])));
        assert!(!detects(&font(&[300, 0])));
        // Una pieza con su programa es una letra completa: lo que se mueve es un acento.
        let accent = [simple_glyph(&SQUARE, &[0x7A]), composite(&[0], &move_all(4, 180))];
        assert!(!detects(&font_glyphs(&accent, &[], &[], &[])));
        // Los simples no cuentan: ahí el programa solo ajusta el trazo.
        assert!(!detects(&font_with(simple_glyph(&SQUARE, &move_all(4, 300)), &[], &[])));
        for data in crate::substitute::FACES {
            assert!(!detects(data));
        }
    }

    #[test]
    fn detection_is_cheap_in_ordinary_fonts() {
        for data in crate::substitute::FACES {
            let work = Engine::detect(&Face::parse(data).unwrap()).1;
            assert!(work < 30_000, "{work}");
        }
    }

    #[test]
    fn detection_reads_a_bounded_number_of_broken_glyphs() {
        // Todos los compuestos fallan en su última pieza, después de leer las demás.
        let mut glyphs = vec![simple_glyph(&[(0, 0); 5000], &[])];
        glyphs.extend(std::iter::repeat_n(composite(&[0, 0, 0, 0, 999], &[0x7B]), 3000));
        let data = font_glyphs(&glyphs, &[], &[], &[]);
        let (engine, work) = Engine::detect(&Face::parse(&data).unwrap());
        assert!(engine.is_none() && work < 1_000_000, "{work}");
        // Y las componentes sin programa se cuentan todas juntas.
        let long = |n: usize| {
            let mut g = composite(&vec![0; n], &[]);
            let last = g.len() - 10;
            g[last..last + 2].copy_from_slice(&be16(3));
            g
        };
        let mut glyphs = vec![simple_glyph(&SQUARE, &[])];
        glyphs.extend(std::iter::repeat_n(long(20_000), 100));
        let data = font_glyphs(&glyphs, &[], &[], &[]);
        let (engine, work) = Engine::detect(&Face::parse(&data).unwrap());
        assert!(engine.is_none() && work < 1_100_000, "{work}");
    }

    /// El programa no acaba, y agota su trabajo en vez de quedarse.
    fn runs_out(glyphs: &[Vec<u8>], fpgm: &[u8]) {
        let data = font_glyphs(glyphs, fpgm, &[], &[]);
        let face = Face::parse(&data).unwrap();
        let mut engine = Engine::new(&face).0.unwrap();
        let (shape, work) = engine.hint(&face, glyphs.len() as u16 - 1);
        assert!(shape.is_none() && work == MAX_GLYPH, "{work}");
        // El glifo siguiente empieza de cero.
        assert!(engine.hint(&face, 0).1 < MAX_GLYPH);
    }

    #[test]
    fn work_counts_steps_points_and_skipped_bytes() {
        // `body` y JMPR al principio.
        let forever = |body: &[u8]| {
            let mut v = body.to_vec();
            let [hi, lo] = (-(body.len() as i16) - 3).to_be_bytes();
            v.extend([0xB8, hi, lo, 0x1C]);
            v
        };
        let empty = || simple_glyph(&SQUARE, &[]);
        runs_out(&[empty(), simple_glyph(&SQUARE, &forever(&[]))], &[]);
        // Dos mil vueltas de IUP, SHC, SHZ o FLIPRGON no pasan por `exec` más que unos miles de veces.
        let big = [(0i16, 0i16); 8000];
        for op in [&[0x31u8][..], &[0xB0, 0, 0x34], &[0xB0, 1, 0x36], &[0xB9, 0, 0, 0x1F, 0, 0x81]] {
            let mut code = Vec::new();
            for _ in 0..30 {
                code.extend(op);
            }
            runs_out(&[empty(), simple_glyph(&big, &code)], &[]);
        }
        // NPUSHB y CLEAR, y ALIGNRP con SLOOP.
        let mut push = vec![0x40, 255];
        push.extend([0; 255]);
        runs_out(&[empty(), simple_glyph(&SQUARE, &forever(&[&push[..], &[0x22]].concat()))], &[]);
        runs_out(&[empty(), simple_glyph(&SQUARE, &forever(&[&push[..], &[0xB0, 255, 0x17, 0x3C]].concat()))], &[]);
        // Una función que salta un IF falso de 20.000 bytes.
        let mut fpgm = vec![0xB0, 0, 0x2C, 0xB0, 0, 0x58];
        fpgm.extend([0x7B; 20_000]);
        fpgm.extend([0x59, 0x2D]);
        runs_out(&[empty(), simple_glyph(&SQUARE, &forever(&[0xB0, 0, 0x2B]))], &fpgm);
    }

    #[test]
    fn work_is_shared_by_the_whole_glyph() {
        // Cada pieza gasta unos 3.000 pasos: caben unas pocas, no doscientas.
        let slow = [vec![0xB8, 0x0B, 0xB8, 0xB0, 0, 0x2A], vec![]].concat();
        let fpgm = [0xB0, 0, 0x2C, 0x2D];
        let glyphs = [simple_glyph(&SQUARE, &slow), composite(&[0; 200], &[0x7B])];
        runs_out(&glyphs, &fpgm);
        // fpgm y prep también comparten el suyo.
        let spin: Vec<u8> = [0xB8, 0x7F, 0xFF, 0xB0, 0, 0x2A].repeat(4);
        let half: Vec<u8> = [&fpgm[..], &spin].concat();
        let start = |fpgm: &[u8], prep: &[u8]| {
            let data = font_with(simple_glyph(&SQUARE, &[]), fpgm, prep);
            Engine::new(&Face::parse(&data).unwrap()).0.is_some()
        };
        assert!(start(&half, &[]) && start(&fpgm, &spin) && !start(&half, &spin));
    }

    #[test]
    fn font_reports_work_and_survives_a_panic() {
        let slow: Vec<u8> = [&move_all(4, 300)[..], &[0xB8, 0x27, 0x10, 0xB0, 0, 0x2A]].concat();
        let glyphs = [simple_glyph(&SQUARE, &[]), composite(&[0], &slow)];
        let data = font_glyphs(&glyphs, &[0xB0, 0, 0x2C, 0x2D], &[], &[]);
        let spec = crate::FontSpec { subtype: "CIDFontType2".into(), program: Some(data.into()), ..Default::default() };
        let font = crate::Font::load(&spec, &mut 0).unwrap();
        // Cada letra cuesta lo mismo se haya sacado ya o no: 32 pasos, un contorno y cuatro puntos.
        let plain = font.drawn(0);
        assert_eq!((plain.glyph, plain.font), (37 * crate::STEP, 0));
        let first = font.drawn(1);
        assert!(first.glyph > 8_000 * crate::STEP && first.font > first.glyph);
        assert_eq!(first.path.as_ref().unwrap().bounds().x0, 400.);
        let broken = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _held = (font.cache.lock(), font.hints.lock());
            panic!("a propósito");
        }));
        assert!(broken.is_err());
        let again = font.drawn(1);
        assert_eq!((again.glyph, again.font), (first.glyph, first.font));
        assert!(again.path.is_some() && font.drawn(0).path.is_some());
    }

    #[test]
    fn hostile_programs_end_cleanly() {
        let fails = |code: &[u8], fpgm: &[u8]| {
            let data = font_with(simple_glyph(&SQUARE, code), fpgm, &[]);
            let face = Face::parse(&data).unwrap();
            assert!(Engine::new(&face).0.unwrap().hint(&face, 0).0.is_none());
        };
        let push = [&[0x40, 255][..], &[1; 255]].concat();
        fails(&push.repeat(40), &[]); // más de MAX_STACK
        fails(&[0xB8, 0x80, 0x00, 0x1C], &[]); // JMPR antes del principio
        fails(&[0xB0, 0, 0x2B], &[0xB0, 0, 0x2C, 0xB0, 0, 0x2B, 0x2D]); // función que se llama a sí misma
        fails(&[0xB0, 0, 0x58], &[]); // IF sin EIF
        fails(&[0xB1, 1, 0, 0x62], &[]); // 1 / 0
        fails(&[0xB0, 0, 0x2C, 0x2D], &[]); // FDEF en un glifo
    }

    /// Rarezas en las que hay que coincidir con los demás lectores: lo que mueve FreeType 2.13 con cada programa.
    #[test]
    fn odd_programs_as_in_freetype() {
        let outline = [(100, 0), (100, 700), (600, 700), (600, 0), (350, 712)];
        let twice = b"\xb0\x91\x89\xb0\x01\xb8\x02\x80\x38\x2d\xb0\x91\x89\xb0\x01\xb8\x05\x00\x38\x2d";
        type Case<'a> = (&'a [u8], &'a [u8], &'a [u8], Option<(usize, (f64, f64))>);
        let cases: [Case; 6] = [
            // Un salto más allá del final acaba el programa.
            (b"\x01\xb0\x01\xb8\x02\x80\x38\xb0\x28\x1c\x7a", b"", b"", Some((1, (110., 700.)))),
            // Vale la última IDEF.
            (b"\x01\x91", twice, b"", Some((1, (120., 700.)))),
            // El redondeo que deja el prep no llega al glifo.
            (b"\x01\xb0\x01\xb0\x14\x38\xb0\x01\x2f", b"", b"\x7a", None),
            // MDAP de un punto que no existe no toca las referencias.
            (b"\x01\xb0\x01\x10\xb8\x03\x84\x2e\xb0\x02\x3c", b"", b"", Some((2, (100., 700.)))),
            // IP con la proyección inclinada mide en unidades enteras.
            (b"\xb1\x00\x02\x07\xb0\x01\x11\xb0\x03\x12\xb0\x04\x39", b"", b"", Some((4, (349.359375, 712.)))),
            // MSIRP crea el punto crepuscular donde lo deja la proyección.
            (
                b"\x01\xb9\x2d\x41\x2d\x41\x0a\xb0\x00\x14\xb0\x03\xb8\x02\x80\x3a\xb0\x01\x15\xb0\x01\x32",
                b"",
                b"",
                None,
            ),
        ];
        for (i, (code, fpgm, prep, moved)) in cases.into_iter().enumerate() {
            let data = font_tables(simple_glyph(&outline, code), fpgm, prep, &[50, 320]);
            let mut expected = outline.map(|(x, y)| (f64::from(x), f64::from(y)));
            if let Some((p, to)) = moved {
                expected[p] = to;
            }
            // Hasta 1/64: los vectores no se redondean igual.
            let near = |(a, b): (&(f64, f64), &(f64, f64))| (a.0 - b.0).abs().max((a.1 - b.1).abs()) <= 1. / 64.;
            let got = hinted_xy(&data, 0);
            assert!(got.iter().zip(&expected).all(near), "caso {i}: {got:?}, no {expected:?}");
        }
    }

    #[test]
    fn isect_with_extreme_coordinates() {
        // (0, 0)-(2^30, 5) y (-8, -40)-(214748357, -39): det = -1 y el producto es 2^63.
        let word = |v: i16| v.to_be_bytes();
        let set = |p: u8, x: i32, y: i32| {
            let mut v = Vec::new();
            for (axis, c) in [(1, x), (0, y)] {
                // c = hi * 65536 + lo: MUL por 16384 multiplica por 256.
                let (hi, lo) = ((c + 0x8000) >> 16, c as i16);
                v.extend([axis, 0xB0, p, 0xB8]);
                v.extend(word(hi as i16));
                v.extend([0xB8, 0x40, 0x00, 0x63, 0xB8, 0x40, 0x00, 0x63, 0xB8]);
                v.extend(word(lo));
                v.extend([0x60, 0x48]);
            }
            v
        };
        let mut code = [set(0, 0, 0), set(1, 1 << 30, 5), set(2, -8, -40), set(3, 214_748_357, -39)].concat();
        code.extend([0xB4, 4, 3, 2, 1, 0, 0x0F]);
        let mut points = SQUARE.to_vec();
        points.push((300, 100));
        let data = font_with(simple_glyph(&points, &code), &[], &[]);
        let face = Face::parse(&data).unwrap();
        assert!(Engine::new(&face).0.unwrap().hint(&face, 0).0.is_some());
    }

    /// Programas y glifos al azar, sobre todo de instrucciones que mueven puntos con operandos extremos: ni pánico
    /// ni desbordamiento sin comprobar. `GRAIMITO_FUZZ` da los segundos, si se quiere más.
    #[test]
    fn random_programs() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let time = std::env::var("GRAIMITO_FUZZ").ok().and_then(|s| s.parse().ok()).map(std::time::Duration::from_secs);
        let start = std::time::Instant::now();
        let (mut rounds, mut done) = (0, 0);
        while rounds < 300 || time.is_some_and(|t| start.elapsed() < t) {
            rounds += 1;
            let mut code = |n: u64| {
                let mut v = Vec::new();
                for _ in 0..n {
                    match next(10) {
                        // Un operando pequeño (punto, cota, función), uno de 16 bits o uno enorme.
                        0..=3 => v.extend([0xB0, next(8) as u8]),
                        4 => v.extend([0xB8, next(256) as u8, next(256) as u8]),
                        5 => {
                            let big = [0xB8, 0x7F, 0xFF, 0xB8, 0x7F, 0xFF, 0x63];
                            v.extend(big);
                            v.extend([0xB8, 0x40, next(256) as u8, 0x63]);
                            if next(2) == 0 {
                                v.push(0x65);
                            }
                        }
                        6 => v.push(next(0x20) as u8),
                        7 => v.push(0xC0 + next(0x40) as u8),
                        _ => v.push(0x20 + next(0x70) as u8),
                    }
                }
                v
            };
            let mut fpgm = Vec::new();
            for id in 0..4 {
                fpgm.extend([0xB0, id, 0x2C]);
                fpgm.extend(code(6).iter().filter(|b| !matches!(b, 0x2C | 0x2D | 0x89)));
                fpgm.push(0x2D);
            }
            let prep = code(8);
            let points = |k: i16| [(0, 0), (500, -k), (k, 700), (-k, k), (i16::MAX, i16::MIN)];
            let glyphs = [
                simple_glyph(&points(3), &code(40)),
                simple_glyph(&points(900), &code(80)),
                composite(&[0, 1], &code(40)),
                composite(&[2, 0], &code(10)),
            ];
            let cvt = [0, 64, -1, i16::MAX, i16::MIN, next(1000) as i16];
            let data = font_glyphs(&glyphs, &fpgm, &prep, &cvt);
            let face = Face::parse(&data).unwrap();
            let Some(mut engine) = Engine::new(&face).0.or_else(|| {
                // Con el prep roto no se llegaría a los glifos.
                Engine::new(&Face::parse(&font_glyphs(&glyphs, &fpgm, &[], &cvt)).unwrap()).0
            }) else {
                continue;
            };
            let run = |engine: &mut Engine, gid| {
                let shape = engine.hint(&face, gid).0;
                shape.map(|s| s.points.iter().map(|k| (k.p.x.to_bits(), k.p.y.to_bits(), k.flags)).collect::<Vec<_>>())
            };
            let first: Vec<_> = (0..4).map(|g| run(&mut engine, g)).collect();
            for g in (0..4).rev() {
                assert!(run(&mut engine, g) == first[usize::from(g)], "el glifo {g} depende de los anteriores");
            }
            done += first.iter().flatten().count();
            for (x, y, _) in first.iter().flatten().flatten() {
                assert!(f64::from_bits(*x).is_finite() && f64::from_bits(*y).is_finite());
            }
        }
        // Si casi ninguno acabara, no se estaría probando nada.
        assert!(done > rounds / 2, "{done} de {rounds}");
        eprintln!("{rounds} fuentes, {done} glifos acabados");
    }

    #[test]
    fn spvfs_stack_order() {
        // SPVFS pops y then x. El vector (0, 1.0) debe medir en vertical, no en horizontal.
        let square = [(0, 0), (40, 0), (40, 40), (0, 40)];
        let prog = [
            0xB9, 0x00, 0x00, 0x40, 0x00, // PUSHW x=0, y=16384
            0x0A, // SPVFS
            0x0E, // SFVTPV
            0xB0, 0x00, 0x10, // SRP0 0
            0xB0, 0x03, 0xB8, 0x02, 0x80, 0x3A, // MSIRP punto 3 a 640
        ];
        let data = font_with(simple_glyph(&square, &prog), &[], &[]);
        let pts = hinted_xy(&data, 0);
        assert!(pts[3].0.abs() < 0.05, "{pts:?}");
        assert!((pts[3].1 - 10.0).abs() < 0.05, "{pts:?}");
    }

    #[test]
    fn msirp_and_mdrp() {
        let square = [(0, 0), (40, 0), (40, 40), (0, 40)];
        let msirp = [
            0x01, // SVTCA x
            0xB0, 0x00, 0x10, // SRP0 0
            0xB9, 0x00, 0x01, 0x02, 0x80, // punto 1, 640 F26Dot6
            0x3A, // MSIRP
        ];
        let data = font_with(simple_glyph(&square, &msirp), &[], &[]);
        let pts = hinted_xy(&data, 0);
        assert!((pts[1].0 - 10.0).abs() < 0.02, "{pts:?}");

        let mdrp = [
            0x01, 0xB0, 0x00, 0x10, // SRP0 0
            0xB9, 0x00, 0x00, 0x02, 0x80, 0x38, // SHPIX punto 0 += 10 u
            0xB0, 0x01, 0xC0, // MDRP punto 1, distancia original
        ];
        let data = font_with(simple_glyph(&square, &mdrp), &[], &[]);
        let pts = hinted_xy(&data, 0);
        assert!((pts[0].0 - 10.0).abs() < 0.02, "{pts:?}");
        assert!((pts[1].0 - 50.0).abs() < 0.02, "{pts:?}");

        let md = [
            0x01, 0xB0, 0x00, 0x10, // SRP0 0
            0xB1, 0x00, 0x01, // p2=0, p1=1 encima
            0x4A, // MD original: de 1 a 0 = -40
            0xB0, 0x02, 0x23, // punto 2, SWAP
            0x3A, // MSIRP
        ];
        let data = font_with(simple_glyph(&square, &md), &[], &[]);
        let pts = hinted_xy(&data, 0);
        assert!((pts[2].0 + 40.0).abs() < 0.05, "{pts:?}");

        // Distancia original negativa: el punto queda a la izquierda de rp0.
        let back = [
            0x01, 0xB0, 0x01, 0x2E, // MDAP 1
            0xB0, 0x00, 0xC0, // MDRP punto 0
        ];
        let data = font_with(simple_glyph(&square, &back), &[], &[]);
        let pts = hinted_xy(&data, 0);
        assert!(pts[0].0.abs() < 0.05, "{pts:?}");
        assert!((pts[1].0 - 40.0).abs() < 0.05, "{pts:?}");

        let mirp = [
            0x01, 0xB0, 0x01, 0x2E, // MDAP 1
            0xB1, 0x00, 0x00, 0xE0, // MIRP punto 0, cvt 0
        ];
        let data = font_tables(simple_glyph(&square, &mirp), &[], &[], &[40]);
        let pts = hinted_xy(&data, 0);
        assert!(pts[0].0.abs() < 0.05, "{pts:?}");

        // A ppem grande el producto de distancias no cabe en i32: el volteo sigue valiendo.
        let wide = [(0, 0), (922, 0), (922, 40), (0, 40)];
        let mirp = [
            0x01, 0xB0, 0x01, 0x2E, // MDAP 1
            0xB1, 0x00, 0x00, 0xE0, // MIRP punto 0, cvt 0
        ];
        let data = font_tables(simple_glyph(&wide, &mirp), &[], &[], &[922]);
        let pts = hinted_xy(&data, 0);
        assert!(pts[0].0.abs() < 0.05, "{pts:?}");
        assert!((pts[3].0).abs() < 0.05, "{pts:?}");
    }

    #[test]
    fn iup_and_ip() {
        let square = [(0, 0), (20, 0), (40, 0), (40, 40)];
        let iup = [
            0x01, 0xB0, 0x00, 0x2E, // MDAP 0
            0xB9, 0x00, 0x00, 0x02, 0x80, 0x38, // mueve 0 +10
            0xB0, 0x02, 0x2E, // MDAP 2
            0x31, // IUP x
        ];
        let data = font_with(simple_glyph(&square, &iup), &[], &[]);
        let pts = hinted_xy(&data, 0);
        assert!((pts[1].0 - 25.0).abs() < 0.05, "{pts:?}");

        let ip = [
            0x01, 0xB0, 0x00, 0x11, // SRP1 0
            0xB0, 0x02, 0x12, // SRP2 2
            0xB9, 0x00, 0x00, 0x02, 0x80, 0x38, // mueve 0 +10
            0xB0, 0x01, 0x39, // IP 1
        ];
        let data = font_with(simple_glyph(&square, &ip), &[], &[]);
        let pts = hinted_xy(&data, 0);
        assert!((pts[1].0 - 25.0).abs() < 0.05, "{pts:?}");
    }

    #[test]
    fn scfs_creates_twilight_for_ip() {
        // SCFS en la zona 0 deja el original; IP interpola el punto medio.
        let outline = [(0, 0), (20, 0), (40, 0), (40, 40)];
        let prog = [
            0x01, // SVTCA x
            0xB0, 0x00, 0x16, // SZPS 0
            0xB1, 0x00, 0x00, 0x48, // SCFS punto 0, cota 0
            0xB9, 0x00, 0x01, 0x0A, 0x00, 0x48, // PUSHW punto 1, cota 2560; SCFS
            0xB0, 0x00, 0x11, // SRP1 0
            0xB0, 0x01, 0x12, // SRP2 1
            0xB0, 0x01, 0x15, // SZP2 1
            0xB0, 0x01, 0x39, // IP punto 1
        ];
        let data = font_with(simple_glyph(&outline, &prog), &[], &[]);
        let pts = hinted_xy(&data, 0);
        assert!((pts[1].0 - 20.0).abs() < 0.05, "{pts:?}");
    }

    #[test]
    fn isect_keeps_fraction() {
        // El corte de x=0 con y=10 no cae en un extremo: t no puede truncarse a 0.
        let outline = [(0, 0), (0, 40), (0, 10), (40, 10), (40, 40)];
        let prog = [
            0xB4, 0x04, 0x03, 0x02, 0x01, 0x00, // p=4, b=2..3, a=0..1
            0x0F,
        ];
        let data = font_with(simple_glyph(&outline, &prog), &[], &[]);
        let pts = hinted_xy(&data, 0);
        assert!(pts[4].0.abs() < 0.05, "{pts:?}");
        assert!((pts[4].1 - 10.0).abs() < 0.05, "{pts:?}");
    }

    #[test]
    fn storage_cvt_and_miap() {
        let square = [(0, 0), (40, 0), (40, 40), (0, 40)];
        let prep = [0xB0, 0x00, 0xB8, 0x02, 0x80, 0x42]; // WS 0 <- 640
        let glyph = [
            0x01, 0xB0, 0x00, 0x10, // SRP0 0
            0xB0, 0x01, 0xB0, 0x00, 0x43, // punto 1, PUSH 0, RS
            0x3A, // MSIRP
        ];
        let data = font_with(simple_glyph(&square, &glyph), &[], &prep);
        let pts = hinted_xy(&data, 0);
        assert!((pts[1].0 - 10.0).abs() < 0.02, "{pts:?}");

        let miap = [
            0x01, 0xB0, 0x00, 0xB0, 0x00, 0x3E, // MIAP punto 0, cvt 0
        ];
        let data = font_tables(simple_glyph(&square, &miap), &[], &[], &[20]);
        let pts = hinted_xy(&data, 0);
        assert!((pts[0].0 - 20.0).abs() < 0.05, "{pts:?}");

        // Crear un punto crepuscular deja su original en la cota del CVT, no en el origen.
        let prog = [
            0x00, // SVTCA y
            0xB0, 0x00, 0x13, // SZP0 twilight
            0xB1, 0x00, 0x00, 0x3E, // MIAP twilight 0 ← cvt 0 (40)
            0xB0, 0x00, 0x15, // SZP2 twilight
            0xB0, 0x00, 0x47, // GC[1]
            0xB0, 0x01, 0x15, // SZP2 glyph
            0xB0, 0x02, 0x23, 0x48, // SCFS punto 2 ← coordenada leída
        ];
        let data = font_tables(simple_glyph(&square, &prog), &[], &[], &[40]);
        let pts = hinted_xy(&data, 0);
        assert!((pts[2].1 - 40.0).abs() < 0.05, "{pts:?}");

        // MIAP[1] en crepúsculo no puede comparar el CVT con el origen.
        let cut = [
            0x00, // SVTCA y
            0xB0, 0x00, 0x13, // SZP0 twilight
            0xB1, 0x00, 0x00, 0x3F, // MIAP[1] twilight 0 ← cvt 0
            0xB0, 0x01, 0x13, // SZP0 glyph
            0xB0, 0x02, 0xC0, // MDRP punto 2 desde rp0
        ];
        let data = font_tables(simple_glyph(&square, &cut), &[], &[], &[40]);
        let pts = hinted_xy(&data, 0);
        assert!((pts[2].1 - 40.0).abs() < 0.05, "{pts:?}");
    }

    #[test]
    fn if_call_and_getinfo() {
        let square = [(0, 0), (40, 0), (40, 40), (0, 40)];
        let iff = [
            0x01, 0xB0, 0x01, 0x58, // IF 1
            0xB9, 0x00, 0x00, 0x02, 0x80, 0x38, 0x59, // SHPIX, EIF
        ];
        let data = font_with(simple_glyph(&square, &iff), &[], &[]);
        let pts = hinted_xy(&data, 0);
        assert!((pts[0].0 - 10.0).abs() < 0.02, "{pts:?}");

        let fpgm = [
            0xB0, 0x00, 0x2C, // FDEF 0
            0x01, 0xB9, 0x00, 0x00, 0x02, 0x80, 0x38, 0x2D,
        ];
        let glyph = [0xB0, 0x00, 0x2B];
        let data = font_with(simple_glyph(&square, &glyph), &fpgm, &[]);
        let pts = hinted_xy(&data, 0);
        assert!((pts[0].0 - 10.0).abs() < 0.02, "{pts:?}");

        let info = [
            0x01, 0xB0, 0x00, 0xB0, 0x01, 0x88, // punto 0, GETINFO versión
            0x38, // SHPIX
        ];
        let data = font_with(simple_glyph(&square, &info), &[], &[]);
        let pts = hinted_xy(&data, 0);
        assert!((pts[0].0 - 40.0 / 64.0).abs() < 0.02, "{pts:?}");
    }

    #[test]
    fn prep_y_axis_does_not_start_glyph_on_y() {
        // El prep deja SVTCA y; el glifo alinea en x por defecto y no debe aplastar la y.
        let square = [(0, 0), (0, 40), (40, 40), (40, 0)];
        let prep = [0x00]; // SVTCA y
        let glyph = [
            0xB1, 0x01, 0x00, // PUSH 1, 0
            0x2F, // MDAP 0
            0x3C, // ALIGNRP 1
        ];
        let data = font_with(simple_glyph(&square, &glyph), &[], &prep);
        let pts = hinted_xy(&data, 0);
        assert!((pts[1].1 - 40.0).abs() < 0.05, "{pts:?}");
        assert!(pts[1].0.abs() < 0.05, "{pts:?}");
    }

    /// Dónde cae el borde izquierdo del último glifo con los bearings dados (los mismos casos dan lo mismo en FreeType).
    #[test]
    fn the_bearing_places_the_glyph() {
        let square = |x| simple_glyph(&[(x, 0), (x + 500, 0), (x + 500, 500), (x, 500)], &[]);
        // El 1, corrido 100: su xMin es 300.
        let composite = |flags: u16| {
            let mut g = [be16(0xffff), be16(300), be16(0), be16(800), be16(500), be16(3 | flags), be16(1)].concat();
            g.extend([be16(100), be16(0)].concat());
            g
        };
        let mut header = square(200);
        header[2..4].copy_from_slice(&be16(100));
        let left = |last: Vec<u8>, hmtx: &[u16], header: bool| {
            // El 0 no tiene contornos, pero sí cabecera, con xMin 300.
            let glyphs = [[be16(0), be16(300), [0; 2], [0; 2], [0; 2]].concat(), square(200), last];
            let mut loca = be32(0).to_vec();
            let mut end = 0;
            for g in &glyphs {
                end += g.len();
                loca.extend(be32(end as u32));
            }
            let mut tables = vec![
                (b"head", head(1000)),
                (b"hmtx", hmtx.iter().flat_map(|&v| be16(v)).collect()),
                (b"maxp", maxp(3, 64, 4, 256)),
                (b"loca", loca),
                (b"glyf", glyphs.concat()),
            ];
            if header {
                tables.push((b"hhea", hhea()));
            }
            let font = table_dir(&tables);
            let (path, _) = Face::parse(&font).unwrap().outline(2);
            path.unwrap().bounds().x0
        };
        assert_eq!(left(square(200), &[1000, 0, 0, 200], true), 200.);
        assert_eq!(left(square(200), &[1000, 0, 0, 50], true), 50.);
        // Manda el xMin de la cabecera, no el de los puntos.
        assert_eq!(left(header, &[1000, 0, 0, 200], true), 300.);
        // hmtx corta: bearing cero. Sin métricas: como está dibujado.
        assert_eq!(left(square(200), &[1000, 0], true), 0.);
        assert_eq!(left(square(200), &[], true), 200.);
        assert_eq!(left(square(200), &[1000, 0, 0, 50], false), 200.);
        // Un compuesto usa su bearing o, con USE_MY_METRICS, el origen de la componente.
        assert_eq!(left(composite(0), &[1000, 0, 200, 50], true), 50.);
        assert_eq!(left(composite(0x200), &[1000, 0, 200, 50], true), 300.);
        assert_eq!(left(composite(0x200), &[1000, 0, 50, 300], true), 150.);
        // De una componente sin contornos no cuenta el xMin.
        let mut two = composite(0x20);
        two.extend([be16(3 | 0x200), be16(0), be16(0), be16(0)].concat());
        assert_eq!(left(two, &[1000, 0, 0, 0], true), 300.);
    }
}
