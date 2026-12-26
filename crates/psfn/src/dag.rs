//! Ejecución simbólica del tipo 4: del programa de pila a un grafo SSA canónico con tipo y rango por valor.
use crate::ps::{self, MAX_STACK, Op, Prim, Value};

/// Lo que se sabe de un valor. Si los dos extremos son finitos, no es NaN ni infinito.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Info {
    pub kind: Kind,
    pub lo: f64,
    pub hi: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd)]
pub enum Kind {
    /// Entrada de un trozo suelto que aún no se ha usado.
    Any,
    Bool,
    /// Real, o entero sin demostrar.
    Num,
    Int,
}

const INT: Info = Info { kind: Kind::Int, lo: i32::MIN as f64, hi: i32::MAX as f64 };
const NUM: Info = Info { kind: Kind::Num, lo: f64::NEG_INFINITY, hi: f64::INFINITY };
const BOOL: Info = Info { kind: Kind::Bool, lo: 0.0, hi: 1.0 };

impl Info {
    pub const ANY: Info = Info { kind: Kind::Any, ..NUM };

    pub fn num(lo: f64, hi: f64) -> Info {
        // Con un extremo infinito puede haber salido un NaN por el camino.
        if lo.is_finite() && hi.is_finite() { Info { kind: Kind::Num, lo, hi } } else { NUM }
    }

    /// Entero exacto o, si se puede salir de 32 bits, número. El mínimo se deja fuera: su opuesto ya no es entero.
    fn int(lo: f64, hi: f64) -> Info {
        Info { kind: if lo > INT.lo && hi <= INT.hi { Kind::Int } else { Kind::Num }, lo, hi }
    }

    fn of(v: Value) -> Info {
        match v {
            Value::Int(v) => Info { kind: Kind::Int, lo: v as f64, hi: v as f64 },
            Value::Real(v) => Info::num(v, v),
            Value::Bool(_) => BOOL,
        }
    }

    /// `None` si no hay un tipo que valga para los dos.
    pub fn join(self, o: Info) -> Option<Info> {
        let kind = match (self.kind, o.kind) {
            (a, b) if a == b => a,
            (Kind::Num, Kind::Int) | (Kind::Int, Kind::Num) => Kind::Num,
            _ => return None,
        };
        Some(Info { kind, lo: self.lo.min(o.lo), hi: self.hi.max(o.hi) })
    }
}

/// Tipo y rango del resultado; `None` si el tipo está mal o no se puede demostrar que esté bien.
fn abs_prim(p: Prim, a: Info, b: Info) -> Option<Info> {
    use Prim::*;
    let both = |k| a.kind == k && b.kind == k;
    let hull = |v: [f64; 4]| (v.iter().copied().fold(NUM.hi, f64::min), v.iter().copied().fold(NUM.lo, f64::max));
    let finite = [a.lo, a.hi, b.lo, b.hi].iter().all(|v| v.is_finite());
    let pack = |(lo, hi)| match finite {
        true if both(Kind::Int) => Info::int(lo, hi),
        true => Info::num(lo, hi),
        false => NUM,
    };
    let shl = || if b.lo == b.hi { b.lo.exp2() } else { f64::INFINITY };
    Some(match p {
        Not | And | Or | Xor if both(Kind::Bool) => BOOL,
        Not | Idiv | Mod | And | Or | Xor | Shift if !both(Kind::Int) => return None,
        Eq if both(Kind::Bool) => BOOL,
        _ if a.kind < Kind::Num || b.kind < Kind::Num => return None,
        Eq | Lt => BOOL,
        Add => pack((a.lo + b.lo, a.hi + b.hi)),
        Sub => pack((a.lo - b.hi, a.hi - b.lo)),
        Mul => pack(hull([a.lo * b.lo, a.lo * b.hi, a.hi * b.lo, a.hi * b.hi])),
        Neg => pack((-a.hi, -a.lo)),
        Abs => pack((a.lo.max(-a.hi).max(0.0), a.hi.max(-a.lo))),
        Cvr => Info { kind: Kind::Num, ..a },
        Cvi if a.lo.is_finite() && a.hi.is_finite() => {
            Info { kind: Kind::Int, lo: a.lo.trunc().clamp(INT.lo, INT.hi), hi: a.hi.trunc().clamp(INT.lo, INT.hi) }
        }
        Ceil | Floor | Round | Trunc => Info::num(ps::math1(p, a.lo), ps::math1(p, a.hi)),
        Sqrt if a.lo >= 0.0 => Info::num(a.lo.sqrt(), a.hi.sqrt()),
        Mod => {
            let m = a.lo.abs().max(a.hi.abs()).min((b.lo.abs().max(b.hi.abs()) - 1.0).max(0.0));
            Info { kind: Kind::Int, lo: if a.lo >= 0.0 { 0.0 } else { -m }, hi: if a.hi <= 0.0 { 0.0 } else { m } }
        }
        And if a.lo >= 0.0 || b.lo >= 0.0 => {
            let top = |x: Info| if x.lo >= 0.0 { x.hi } else { INT.hi };
            Info { kind: Kind::Int, lo: 0.0, hi: top(a).min(top(b)) }
        }
        Or | Xor if a.lo >= 0.0 && b.lo >= 0.0 => {
            let top = (a.hi.max(b.hi) as u64 + 1).next_power_of_two() - 1;
            Info { kind: Kind::Int, lo: 0.0, hi: top as f64 }
        }
        Not => Info { kind: Kind::Int, lo: -a.hi - 1.0, hi: -a.lo - 1.0 },
        Idiv => {
            let m = a.lo.abs().max(a.hi.abs()).min(INT.hi);
            Info { kind: Kind::Int, lo: if a.lo >= 0.0 && b.lo >= 0.0 { 0.0 } else { -m }, hi: m }
        }
        Shift if a.lo >= 0.0 && a.hi * shl() <= INT.hi => Info { kind: Kind::Int, lo: 0.0, hi: (a.hi * shl()).floor() },
        Cvi | And | Or | Xor | Shift => INT,
        _ => NUM,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeOp {
    /// Valor de la pila al entrar; `a` es su posición contando desde el fondo.
    Slot,
    /// Bits en `(a, b)` y tipo en `c`.
    Const,
    /// `a ? b : c`.
    Select,
    /// En los de un operando, `b == a`. `Ne`, `Le`, `Gt` y `Ge` no aparecen: se escriben con los demás.
    Prim(Prim),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Node {
    pub op: NodeOp,
    pub a: u32,
    pub b: u32,
    pub c: u32,
}

/// Distancia máxima a la que se reutiliza un valor ya calculado: acota cuántos hay vivos a la vez.
const WINDOW: usize = 512;
const CACHE: usize = 1 << 12;

pub struct Dag {
    pub nodes: Vec<Node>,
    pub abs: Vec<Info>,
    /// Huella de la estructura: ordena los operandos conmutativos igual se escriban como se escriban.
    hash: Vec<u64>,
    cache: Vec<u32>,
}

pub fn mix(h: u64, v: u64) -> u64 {
    let x = (h ^ v).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^ x >> 29
}

impl Dag {
    fn push(&mut self, n: Node, abs: Info) -> u32 {
        let h = |i: u32| self.hash[i as usize];
        let tag = |t: u64| mix(0x1234_5678, t);
        let hash = match n.op {
            NodeOp::Slot => mix(tag(1), n.a as u64),
            NodeOp::Const => mix(mix(tag(2), (n.a as u64) << 32 | n.b as u64), n.c as u64),
            NodeOp::Select => mix(mix(mix(tag(3), h(n.a)), h(n.b)), h(n.c)),
            NodeOp::Prim(p) => mix(mix(tag(4 + p as u64), h(n.a)), h(n.b)),
        };
        let at = (hash >> 40) as usize % CACHE;
        let old = self.cache[at] as usize;
        if self.nodes.get(old) == Some(&n) && self.nodes.len() - old <= WINDOW {
            return old as u32;
        }
        let id = self.nodes.len() as u32;
        self.cache[at] = id;
        self.nodes.push(n);
        self.abs.push(abs);
        self.hash.push(hash);
        id
    }

    pub fn constant(&self, i: u32) -> Option<Value> {
        let n = self.nodes[i as usize];
        let bits = (n.a as u64) << 32 | n.b as u64;
        (n.op == NodeOp::Const).then_some(match n.c {
            0 => Value::Int(bits as i32),
            1 => Value::Real(f64::from_bits(bits)),
            _ => Value::Bool(bits != 0),
        })
    }

    fn value(&mut self, v: Value) -> u32 {
        let (bits, c) = match v {
            Value::Int(v) => (v as u32 as u64, 0),
            Value::Real(v) => (v.to_bits(), 1),
            Value::Bool(v) => (v as u64, 2),
        };
        self.push(Node { op: NodeOp::Const, a: (bits >> 32) as u32, b: bits as u32, c }, Info::of(v))
    }

    fn is(&self, i: u32, p: Prim) -> Option<Node> {
        Some(self.nodes[i as usize]).filter(|n| n.op == NodeOp::Prim(p))
    }

    /// Nodo de `p` en forma canónica.
    fn prim(&mut self, p: Prim, mut a: u32, mut b: u32) -> Option<u32> {
        use Prim::*;
        let boolean = |d: &Dag, i: u32| d.abs[i as usize].kind == Kind::Bool;
        match p {
            Ne | Ge | Le | Gt => {
                let v = match p {
                    Ne => self.prim(Eq, a, b),
                    Ge => self.prim(Lt, a, b),
                    _ => self.prim(Lt, b, a),
                }?;
                return if p == Gt { Some(v) } else { self.prim(Not, v, v) };
            }
            Eq if boolean(self, a) != boolean(self, b) => {
                // De tipos distintos, salvo que uno sea una entrada sin tipo.
                let any = [a, b].iter().any(|&i| self.abs[i as usize].kind == Kind::Any);
                return if any { None } else { Some(self.value(Value::Bool(false))) };
            }
            Not | And | Or | Xor | Eq => {}
            // Aritmética: una entrada sin tipo pasa a ser un número.
            _ => [a, b].iter().for_each(|&i| {
                if self.abs[i as usize].kind == Kind::Any {
                    self.abs[i as usize] = NUM;
                }
            }),
        }
        if let (Some(x), Some(y)) = (self.constant(a), self.constant(b)) {
            let v = if p.unary() { ps::unary(p, x) } else { ps::binary(p, x, y) }.ok()?;
            return Some(self.value(v));
        }
        let abs = abs_prim(p, self.abs[a as usize], self.abs[b as usize])?;
        match p {
            Ceil | Floor | Round | Trunc | Cvi if self.abs[a as usize].kind == Kind::Int => return Some(a),
            Not if self.is(a, p).is_some() => return Some(self.nodes[a as usize].a),
            Abs if self.is(a, p).is_some() => return Some(a),
            Neg => {
                if let Some(n) = self.is(a, Sub) {
                    return self.prim(Sub, n.b, n.a);
                }
            }
            Sub => {
                let c = match self.constant(b) {
                    Some(Value::Int(c)) => c.checked_neg().map(Value::Int),
                    Some(Value::Real(c)) => Some(Value::Real(-c)),
                    _ => None,
                };
                if let Some(c) = c {
                    let c = self.value(c);
                    return self.prim(Add, a, c);
                }
            }
            Add | Mul | And | Or | Xor | Eq if self.hash[a as usize] > self.hash[b as usize] => {
                std::mem::swap(&mut a, &mut b)
            }
            _ => {}
        }
        Some(self.push(Node { op: NodeOp::Prim(p), a, b, c: 0 }, abs))
    }

    fn select(&mut self, c: u32, a: u32, b: u32) -> Option<u32> {
        if a == b {
            return Some(a);
        }
        if let Some(v) = self.constant(c) {
            return Some(if v == Value::Bool(true) { a } else { b });
        }
        if let Some(n) = self.is(c, Prim::Not) {
            return self.select(n.a, b, a);
        }
        // Una entrada sin tipo toma el de la otra rama.
        for (x, y) in [(a, b), (b, a)] {
            if self.abs[x as usize].kind == Kind::Any {
                self.abs[x as usize] = match self.abs[y as usize].kind {
                    Kind::Any => return None,
                    Kind::Bool => BOOL,
                    _ => NUM,
                };
            }
        }
        let abs = self.abs[a as usize].join(self.abs[b as usize])?;
        Some(self.push(Node { op: NodeOp::Select, a: c, b: a, c: b }, abs))
    }

    /// Repite el cálculo de tipos y rangos con otras entradas; deja en `self.abs` la unión con lo que había.
    /// Las entradas que el trozo dio por números o booleanos tienen que serlo.
    pub fn widen(&mut self, entry: &[Info], now: &mut Vec<Info>, first: bool) -> Option<()> {
        now.clear();
        for (i, n) in self.nodes.iter().enumerate() {
            let at = |j: u32| now[j as usize];
            let v = match n.op {
                NodeOp::Slot => {
                    let v = entry[n.a as usize];
                    let ok = match self.abs[i].kind {
                        Kind::Any => true,
                        Kind::Bool => v.kind == Kind::Bool,
                        _ => v.kind >= Kind::Num,
                    };
                    ok.then_some(v)?
                }
                NodeOp::Const => self.abs[i],
                NodeOp::Select => at(n.b).join(at(n.c))?,
                NodeOp::Prim(p) => abs_prim(p, at(n.a), at(n.b))?,
            };
            now.push(v);
            self.abs[i] = if first { v } else { self.abs[i].join(v)? };
        }
        Some(())
    }
}

/// Trozo de programa como función de la pila de entrada a la de salida.
pub struct Block {
    pub dag: Dag,
    /// Pila al salir, desde el fondo.
    pub stack: Vec<u32>,
    /// Lo más hondo que se ha tocado y lo más alto que ha llegado la pila.
    pub low: usize,
    pub peak: usize,
}

/// `if` abierto: condición, dónde acaba la rama en curso, pila al entrar y pila al acabar la primera rama.
struct Frame {
    cond: u32,
    end: usize,
    before: Vec<u32>,
    then: Option<Vec<u32>>,
}

impl Block {
    /// Ejecuta `code` con las dos ramas de cada `if`: todo operador es total y sin efectos, así que calcular de
    /// más no se nota. `None` si no se puede demostrar que tipos y alturas de pila cuadran por todos los caminos.
    pub fn run(code: &[Op], entry: &[Info]) -> Option<Block> {
        let dag = Dag { nodes: Vec::new(), abs: Vec::new(), hash: Vec::new(), cache: vec![u32::MAX; CACHE] };
        let mut b = Block { dag, stack: Vec::with_capacity(MAX_STACK), low: entry.len(), peak: entry.len() };
        for (i, &abs) in entry.iter().enumerate() {
            // Sin pasar por la caché: dos posiciones son siempre dos nodos.
            let id = b.dag.push(Node { op: NodeOp::Slot, a: i as u32, b: 0, c: 0 }, abs);
            b.stack.push(id);
        }
        let mut frames: Vec<Frame> = Vec::new();
        let mut copied = 0;
        for (pc, &op) in code.iter().enumerate() {
            b.close(&mut frames, pc)?;
            match op {
                Op::Int(v) => b.constant(Value::Int(v)),
                Op::Real(v) => b.constant(Value::Real(f64::from_bits(v))),
                Op::Bool(v) => b.constant(Value::Bool(v)),
                Op::Prim(p) => {
                    let y = b.pop()?;
                    let x = if p.unary() { y } else { b.pop()? };
                    let v = b.dag.prim(p, x, y)?;
                    b.stack.push(v);
                }
                Op::Pop => drop(b.pop()?),
                Op::Exch => b.top(2)?.swap(0, 1),
                Op::Dup => {
                    let v = b.top(1)?[0];
                    b.stack.push(v);
                }
                Op::Copy => {
                    let n = b.count()?;
                    b.top(n)?;
                    b.stack.extend_from_within(b.stack.len() - n..);
                }
                Op::Index => {
                    let n = b.count()?;
                    let v = b.top(n.checked_add(1)?)?[0];
                    b.stack.push(v);
                }
                Op::Roll => {
                    let j = b.pop()?;
                    let Value::Int(j) = b.dag.constant(j)? else { return None };
                    let n = b.count()?;
                    if n > 0 {
                        b.top(n)?.rotate_right(j.rem_euclid(n as i32) as usize);
                    }
                }
                Op::Jz(k) => {
                    let cond = b.pop()?;
                    if b.dag.abs[cond as usize].kind != Kind::Bool {
                        return None;
                    }
                    copied += b.stack.len();
                    if copied > 16 * code.len() + (1 << 16) {
                        return None; // pilas hondas en miles de `if`: no merece la memoria
                    }
                    frames.push(Frame { cond, end: pc + 1 + k as usize, before: b.stack.clone(), then: None });
                }
                Op::Jmp(k) => {
                    let f = frames.last_mut()?;
                    f.then = Some(std::mem::replace(&mut b.stack, f.before.clone()));
                    f.end = pc + 1 + k as usize;
                }
            }
            b.peak = b.peak.max(b.stack.len());
            if b.peak > MAX_STACK {
                return None;
            }
        }
        b.close(&mut frames, code.len())?;
        Some(b)
    }

    /// Junta las ramas de los `if` que acaban en `pc`. La rama de un `ifelse` acaba dentro de su salto.
    fn close(&mut self, frames: &mut Vec<Frame>, pc: usize) -> Option<()> {
        while let Some(f) = frames.pop_if(|f| f.end == pc) {
            let (yes, no) = match f.then {
                Some(t) => (t, std::mem::take(&mut self.stack)),
                None => (std::mem::take(&mut self.stack), f.before),
            };
            if yes.len() != no.len() {
                return None;
            }
            self.stack = no;
            for (i, y) in yes.into_iter().enumerate() {
                self.stack[i] = self.dag.select(f.cond, y, self.stack[i])?;
            }
        }
        Some(())
    }

    fn constant(&mut self, v: Value) {
        let v = self.dag.value(v);
        self.stack.push(v);
    }

    fn top(&mut self, n: usize) -> Option<&mut [u32]> {
        let from = self.stack.len().checked_sub(n)?;
        self.low = self.low.min(from);
        Some(&mut self.stack[from..])
    }

    fn pop(&mut self) -> Option<u32> {
        let v = self.top(1)?[0];
        self.stack.pop();
        Some(v)
    }

    fn count(&mut self) -> Option<usize> {
        let v = self.pop()?;
        match self.dag.constant(v)? {
            Value::Int(n) => usize::try_from(n).ok(),
            _ => None,
        }
    }

    /// Escritura del trozo que no depende del orden en que se calculó: dos trozos con la misma hacen lo mismo.
    /// `None` si la pila no queda a la misma altura.
    pub fn key(&self, entry: usize) -> Option<Vec<u64>> {
        if self.stack.len() != entry {
            return None;
        }
        let d = &self.dag;
        let mut key: Vec<u64> = d.abs[..entry].iter().map(|a| a.kind as u64).collect();
        let mut seen = vec![0u64; d.nodes.len()];
        let mut todo = Vec::new();
        for &root in &self.stack {
            todo.push(root);
            while let Some(i) = todo.pop() {
                if seen[i as usize] > 0 {
                    key.push(seen[i as usize]);
                    continue;
                }
                seen[i as usize] = key.len() as u64 + 1;
                let n = d.nodes[i as usize];
                match n.op {
                    NodeOp::Slot => key.extend([1 << 40, n.a as u64]),
                    NodeOp::Const => key.extend([2 << 40, (n.a as u64) << 32 | n.b as u64, n.c as u64]),
                    NodeOp::Select => {
                        key.push(3 << 40);
                        todo.extend([n.c, n.b, n.a]);
                    }
                    NodeOp::Prim(p) => {
                        key.push(4 << 40 | p as u64);
                        todo.extend(if p.unary() { vec![n.a] } else { vec![n.b, n.a] });
                    }
                }
            }
        }
        Some(key)
    }
}
