//! Del grafo SSA a código vectorial, y su ejecución por lotes.
//!
//! El programa se parte en tramos rectos y bucles (trozos idénticos que se repiten). Cada valor vive en el
//! registro más estrecho que se puede demostrar exacto:
//! - **f64**, el caso general. Los booleanos son máscaras de 64 bits.
//! - **u16**, si solo importa el valor módulo 2^k con k ≤ 16: sumar, restar, multiplicar y las operaciones de bits
//!   no propagan hacia abajo, así que las máscaras intermedias sobran.
//! - **u32 módulo p**, si solo importa el resto: ver `modp`.
use crate::dag::{Block, Dag, Info, Kind, NodeOp, mix};
use crate::modp::{Form, Zp};
use crate::ps::{self, BIG_ANGLE, Op, Prim, Program, Value};
use crate::{Interval, clip};
use gr_base::{Result, try_vec};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Carriles por pasada: el lote se reparte en pilas de `LOT`; los tramos rectos van de `TILE` en `TILE` y los bucles
/// llevan `ACTIVE` a la vez. Salen de medir: caben en la L1 y diluyen el coste de leer cada instrucción.
const LOT: usize = 8192;
const TILE: usize = 2048;
const ACTIVE: usize = 256;
/// Iteraciones de un bucle entre dos comprobaciones de qué carriles han acabado.
const STEP: u32 = 8;
/// Repeticiones a partir de las que un trozo se trata como bucle.
const MIN_LOOP: usize = 32;
/// Período máximo de un bucle, en `if` de primer nivel.
const MAX_PERIOD: usize = 8;
/// Entradas supuestas al estudiar un trozo suelto; si toca más hondo no se trata como bucle.
const VIEW: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum K {
    Load,
    Store,
    Fill,
    Copy,
    F(Prim),
    /// Lógica de máscaras.
    B(Prim),
    Select,
    /// Varias operaciones seguidas en una pasada; el número dice cuáles (véase `tree`).
    Tree(u8),
    ToH,
    FillH,
    H(Prim),
    /// `x ∘ (y·c + k)`, con `c = y` si `square` y ∘ suma u o exclusivo.
    Mac {
        square: bool,
        xor: bool,
    },
    /// Cuatro `Mac` que van y vuelven entre dos registros; el número son sus ocho opciones.
    Mac4(u8),
    /// Con máscara.
    FromH,
    ToZ,
    /// `c0·v0 + c1·v1 + k mod p`, en [0, 2p).
    Lin,
    /// `q² + c·v + k mod p`, en [0, 2p).
    Quad,
    /// Cuatro `Quad` que van y vuelven entre dos registros.
    Quad4,
    /// Resto exacto.
    FromZ,
    FillZ,
}

#[derive(Debug, Clone, Copy)]
pub struct Ins {
    pub op: K,
    pub d: u32,
    pub s: [u32; 6],
    pub k: [u32; 10],
}

/// Fichero de registros (f64, u16, u32) del resultado y de los operandos.
fn files(op: K) -> (usize, usize) {
    match op {
        K::ToH => (1, 0),
        K::FillH | K::H(_) | K::Mac { .. } | K::Mac4(_) => (1, 1),
        K::FromH => (0, 1),
        K::ToZ => (2, 0),
        K::Lin | K::Quad | K::Quad4 | K::FillZ => (2, 2),
        K::FromZ => (0, 2),
        _ => (0, 0),
    }
}

fn reads(op: K) -> usize {
    match op {
        K::Load | K::Fill | K::FillH | K::FillZ => 0,
        K::Store | K::Copy | K::ToH | K::FromH | K::ToZ | K::FromZ => 1,
        K::F(p) | K::B(p) | K::H(p) if p.unary() => 1,
        K::Select => 3,
        K::Tree(_) => 6, // los que sobran repiten un operando
        _ => 2,
    }
}

/// Salida de instrucciones con registros virtuales, cada uno escrito una sola vez.
#[derive(Default)]
pub struct Emit {
    pub out: Vec<Ins>,
    regs: u32,
}

impl Emit {
    /// `s` y `k` pueden traer solo los primeros.
    pub fn put(&mut self, op: K, s: &[u32], k: &[u32]) -> u32 {
        let (mut all, mut regs) = ([0; 10], [0; 6]);
        all[..k.len()].copy_from_slice(k);
        regs[..s.len()].copy_from_slice(s);
        self.regs += 1;
        self.out.push(Ins { op, d: self.regs - 1, s: regs, k: all });
        self.regs - 1
    }
}

struct Code {
    ins: Vec<Ins>,
    /// Registros de cada fichero.
    regs: [usize; 3],
    /// Lo que cuesta por punto: uno por instrucción (0,18 ns), y diez las funciones trascendentes.
    weight: u64,
}

const NONE: u32 = u32::MAX;
/// Qué se necesita de un valor: nada, el valor exacto o, si es `m` ≥ 2, solo su resto módulo `m`.
const DEAD: u32 = 0;
const FULL: u32 = 1;

fn join(a: u32, b: u32) -> u32 {
    match (a, b) {
        (DEAD, x) | (x, DEAD) => x,
        _ if a == b => a,
        _ if a > 1 && b > 1 && a.is_power_of_two() && b.is_power_of_two() => a.max(b),
        _ => FULL,
    }
}

struct Lower<'a> {
    g: &'a mut Dag,
    /// En los bucles, las constantes se cargan una vez fuera y las entradas ya están en registros.
    pre: Option<Emit>,
    need: Vec<u32>,
    uses: Vec<u32>,
    /// Nodo que da el mismo resto y sustituye a este.
    alias: Vec<u32>,
    /// Registro f64 y u16 de cada nodo.
    f: Vec<u32>,
    h: Vec<u32>,
    /// Forma lineal módulo p: índice en `forms`.
    z: Vec<u32>,
    forms: Vec<(u32, Form)>,
    /// Operaciones que se han dejado para fundirlas con quien las usa, contando las que cuelgan de ellas.
    late: Vec<u8>,
    e: Emit,
    zp: HashMap<u32, Zp, Fast>,
}

impl<'a> Lower<'a> {
    fn new(g: &'a mut Dag, roots: &[u32], looping: bool) -> Self {
        let n = g.nodes.len();
        let mut l = Lower {
            pre: looping.then(Emit::default),
            need: vec![DEAD; n],
            uses: vec![0; n],
            alias: (0..n as u32).collect(),
            f: vec![NONE; n],
            h: vec![NONE; n],
            z: vec![NONE; n],
            forms: Vec::new(),
            late: vec![0; n],
            e: Emit::default(),
            zp: HashMap::default(),
            g,
        };
        for &r in roots {
            l.ask(r, FULL);
        }
        for i in (0..n as u32).rev() {
            let need = l.need[i as usize];
            let node = l.g.nodes[i as usize];
            let NodeOp::Prim(p) = node.op else {
                if need != DEAD && node.op == NodeOp::Select {
                    [node.a, node.b, node.c].iter().for_each(|&s| l.ask(s, FULL));
                }
                continue;
            };
            if need == DEAD {
                continue;
            }
            if let Some((m, x)) = l.modulus(i).filter(|_| !looping) {
                let same = need == m || (m.is_power_of_two() && need.is_power_of_two() && need > 1 && need < m);
                l.ask(x, if same { need } else { m });
                if same {
                    l.alias[i as usize] = x;
                }
            } else {
                let need = if l.ring(i) { need } else { FULL };
                l.ask(node.a, need);
                if !p.unary() {
                    l.ask(node.b, need);
                }
            }
        }
        // Los alias apuntan hacia atrás: en orden, el destino ya está resuelto.
        for i in 0..n {
            l.alias[i] = l.alias[l.alias[i] as usize];
        }
        l
    }

    fn ask(&mut self, i: u32, need: u32) {
        self.need[i as usize] = join(self.need[i as usize], need);
        self.uses[i as usize] += 1;
    }

    fn int_constant(&self, i: u32) -> Option<i32> {
        match self.g.constant(i) {
            Some(Value::Int(v)) => Some(v),
            _ => None,
        }
    }

    /// Si el nodo es «x módulo m» y el resto de x basta: `m` y `x`.
    fn modulus(&self, i: u32) -> Option<(u32, u32)> {
        let n = self.g.nodes[i as usize];
        let abs = |i: u32| self.g.abs[i as usize];
        match n.op {
            NodeOp::Prim(Prim::Mod) if abs(n.a).lo >= 0.0 => {
                let m = u32::try_from(self.int_constant(n.b)?).ok()?;
                let small = if m.is_power_of_two() { m <= 1 << 16 } else { m <= crate::modp::MAX };
                (m > 1 && small).then_some((m, n.a))
            }
            NodeOp::Prim(Prim::And) if abs(n.a).kind == Kind::Int => {
                let mask = |c: u32| {
                    let m = self.int_constant(c)?.checked_add(1).filter(|&m| (2..=1 << 16).contains(&m))?;
                    (m as u32).is_power_of_two().then_some(m as u32)
                };
                mask(n.b).map(|m| (m, n.a)).or_else(|| mask(n.a).map(|m| (m, n.b)))
            }
            _ => None,
        }
    }

    /// ¿Basta el resto de los operandos para calcular el del resultado?
    fn ring(&self, i: u32) -> bool {
        use Prim::*;
        let (n, m) = (self.g.nodes[i as usize], self.need[i as usize]);
        let constant = |i| self.int_constant(i).is_some();
        match n.op {
            _ if m <= FULL => false,
            NodeOp::Prim(Mul) => m.is_power_of_two() || m % 2 == 1 || n.a == n.b || constant(n.a) || constant(n.b),
            NodeOp::Prim(Add | Sub | Neg) => true,
            NodeOp::Prim(And | Or | Xor | Not) => m.is_power_of_two(),
            _ => false,
        }
    }

    /// Da código a todos los nodos vivos. Los `last` que nadie más usa, al final, para que puedan escribir encima
    /// de la entrada que sustituyen.
    fn nodes(&mut self, last: &[u32]) {
        let n = self.g.nodes.len() as u32;
        let mut tail = vec![];
        for i in 0..n {
            if self.need[i as usize] == DEAD || self.alias[i as usize] != i {
                continue;
            }
            if self.pre.is_some() && self.uses[i as usize] == 1 && last.contains(&i) {
                tail.push(i);
            } else {
                self.node(i);
            }
        }
        tail.into_iter().for_each(|i| self.node(i));
    }

    fn node(&mut self, i: u32) {
        let at = i as usize;
        let NodeOp::Prim(p) = self.g.nodes[at].op else {
            if self.g.nodes[at].op != NodeOp::Const {
                self.get_f(i);
            }
            return;
        };
        let (n, need) = (self.g.nodes[at], self.need[at]);
        if self.modulus(i).is_some() && self.pre.is_none() {
            self.get_f(i);
        } else if self.ring(i) && !need.is_power_of_two() {
            self.get_z(i, need);
        } else {
            let narrow = self.ring(i);
            let constant = self.int_constant(n.a).is_some() || self.int_constant(n.b).is_some();
            // Un producto se puede repetir para dos: cuesta menos que escribirlo y volver a leerlo.
            let can = match p {
                Prim::Mul => self.uses[at] <= if narrow { 1 } else { 2 },
                Prim::Add => (!narrow || constant) && self.uses[at] == 1,
                Prim::Sub | Prim::Abs => !narrow && self.uses[at] == 1,
                _ => false,
            };
            let late = |i: u32| self.late[self.alias[i as usize] as usize];
            let depth = 1 + late(n.a).max(late(n.b));
            if can && depth <= 4 {
                self.late[at] = depth;
            } else if narrow {
                self.get_h(i);
            } else {
                self.get_f(i);
            }
        }
    }

    /// Registro f64 con el valor exacto. La recursión solo baja por las operaciones aplazadas (cuatro niveles).
    fn get_f(&mut self, i: u32) -> u32 {
        let at = i as usize;
        if self.f[at] != NONE {
            return self.f[at];
        }
        let n = self.g.nodes[at];
        let r = match n.op {
            NodeOp::Slot => self.e.put(K::Load, &[], &[n.a]),
            NodeOp::Const => {
                let v = match self.g.constant(i) {
                    Some(Value::Int(v)) => v as f64,
                    Some(Value::Real(v)) => v,
                    v => mask(v == Some(Value::Bool(true))),
                };
                let k = &[v.to_bits() as u32, (v.to_bits() >> 32) as u32];
                match &mut self.pre {
                    // Numeración aparte: `finish` las junta.
                    Some(pre) => pre.put(K::Fill, &[], k) | PRE,
                    None => self.e.put(K::Fill, &[], k),
                }
            }
            NodeOp::Select => match self.tree(i) {
                Some(r) => r,
                None => {
                    let s = [self.get_f(n.a), self.get_f(n.b), self.get_f(n.c)];
                    self.e.put(K::Select, &s, &[])
                }
            },
            NodeOp::Prim(p) => self.prim_f(i, p, n.a, n.b),
        };
        self.f[at] = r;
        r
    }

    fn prim_f(&mut self, i: u32, p: Prim, a: u32, b: u32) -> u32 {
        if let Some((m, x)) = self.modulus(i).filter(|_| self.pre.is_none()) {
            let x = self.alias[x as usize];
            if m.is_power_of_two() {
                let r = self.get_h(x);
                return self.e.put(K::FromH, &[r], &[m - 1]);
            }
            let f = self.get_z(x, m);
            let zp = self.zp.entry(m).or_insert_with(|| Zp::new(m));
            return zp.exact(f, &mut self.e);
        }
        if self.g.abs[a as usize].kind == Kind::Bool {
            let (x, y) = (self.get_f(a), self.get_f(b));
            return self.e.put(K::B(p), &[x, y], &[]);
        }
        if let Some(r) = self.tree(i) {
            return r;
        }
        let x = self.get_f(a);
        let y = if p.unary() { x } else { self.get_f(b) };
        self.e.put(K::F(p), &[x, y], &[])
    }

    /// Funde el nodo con las operaciones aplazadas de las que cuelga, si hay alguna. Véase la función `tree`.
    fn tree(&mut self, i: u32) -> Option<u32> {
        let node = |l: &Self, i: u32| l.g.nodes[i as usize];
        let waiting = |l: &Self, i: u32| l.late[i as usize] > 0 && l.f[i as usize] == NONE;
        let real = |l: &Self, i: u32| match l.g.constant(i) {
            Some(Value::Int(v)) => Some(v as f64),
            Some(Value::Real(v)) => Some(v),
            _ => None,
        };
        let is = |l: &Self, i: u32, p: Prim| node(l, i).op == NodeOp::Prim(p);
        // De arriba abajo: selección, suma o comparación, y el par de productos. `x` es lo que falta por fundir.
        let (mut code, mut x) = (0, i);
        let (mut e, mut m, mut o, mut limit) = (None, None, None, 0.0);
        if node(self, i).op == NodeOp::Select {
            let n = node(self, i);
            if !waiting(self, n.b) {
                return None;
            }
            (code, x, m, o) = (128, n.b, Some(n.a), Some(n.c));
        }
        let n = node(self, x);
        // ¿Es `t` un par de productos aplazado?
        let pair = |l: &Self, t: u32| {
            let n = node(l, t);
            let ready = |i: u32| waiting(l, i) && is(l, i, Prim::Mul);
            waiting(l, t)
                && match n.op {
                    NodeOp::Prim(Prim::Add | Prim::Sub) => ready(n.a) || ready(n.b),
                    NodeOp::Prim(Prim::Mul) => real(l, n.a).is_some() || real(l, n.b).is_some(),
                    _ => false,
                }
        };
        match n.op {
            NodeOp::Prim(Prim::Add) if pair(self, n.a) => (code, x, e) = (code | 32, n.a, Some(n.b)),
            NodeOp::Prim(Prim::Add) if pair(self, n.b) => (code, x, e) = (code | 32, n.b, Some(n.a)),
            NodeOp::Prim(Prim::Lt) => match (real(self, n.a), real(self, n.b)) {
                (_, Some(k)) if waiting(self, n.a) => (code, x, limit) = (code | 64, n.a, k),
                (Some(k), _) if waiting(self, n.b) => (code, x, limit) = (code | 96, n.b, k),
                _ => return None,
            },
            _ => {}
        }
        let n = node(self, x);
        let product = |l: &Self, i: u32| waiting(l, i) && is(l, i, Prim::Mul);
        let (mut factor, mut c) = (1.0, None);
        let p = match n.op {
            NodeOp::Prim(op @ (Prim::Add | Prim::Sub)) if product(self, n.a) || product(self, n.b) => {
                let (p, q, back) = if product(self, n.a) { (n.a, n.b, false) } else { (n.b, n.a, true) };
                code |= if op == Prim::Add { 0 } else { 8 + 8 * back as u8 };
                let square = product(self, q) && node(self, q).a == node(self, q).b;
                code |= 4 * square as u8;
                c = Some(if square { node(self, q).a } else { q });
                p
            }
            NodeOp::Prim(Prim::Mul) if real(self, n.a).is_some() && waiting(self, n.b) => {
                (code, factor) = (code | 24, real(self, n.a)?);
                n.b
            }
            NodeOp::Prim(Prim::Mul) if real(self, n.b).is_some() && waiting(self, n.a) => {
                (code, factor) = (code | 24, real(self, n.b)?);
                n.a
            }
            _ => {
                code |= 24; // solo la primera operación, por 1
                x
            }
        };
        // Una sola operación no gana nada con esto.
        if p == i {
            return None;
        }
        let n = node(self, p);
        let abs = |l: &Self, i: u32| waiting(l, i) && is(l, i, Prim::Abs);
        let (kind, a, b) = match n.op {
            NodeOp::Prim(Prim::Mul) if n.a == n.b => (0, n.a, n.a),
            NodeOp::Prim(Prim::Mul) if abs(self, n.b) => (2, n.a, node(self, n.b).a),
            NodeOp::Prim(Prim::Mul) if abs(self, n.a) => (2, n.b, node(self, n.a).a),
            NodeOp::Prim(Prim::Mul) => (1, n.a, n.b),
            NodeOp::Prim(Prim::Add) => (3, n.a, n.b),
            _ => return None,
        };
        let a = self.get_f(a);
        let s = [Some(b), c, e, m, o].map(|r| r.map_or(a, |r| self.get_f(r)));
        let bits = |v: f64| [v.to_bits() as u32, (v.to_bits() >> 32) as u32];
        let (k, l) = (bits(factor), bits(limit));
        Some(self.e.put(K::Tree(code | kind), &[a, s[0], s[1], s[2], s[3], s[4]], &[k[0], k[1], l[0], l[1]]))
    }

    /// Registro u16 con el valor módulo 2^16.
    fn get_h(&mut self, i: u32) -> u32 {
        let at = i as usize;
        if self.h[at] != NONE {
            return self.h[at];
        }
        let r = if let Some(v) = self.int_constant(i) {
            self.e.put(K::FillH, &[], &[v as u16 as u32])
        } else if self.ring(i) && self.need[at].is_power_of_two() {
            let n = self.g.nodes[at];
            let NodeOp::Prim(p) = n.op else { unreachable!("un anillo es una operación") };
            let (a, b) = (self.alias[n.a as usize], self.alias[n.b as usize]);
            let mac = match p {
                Prim::Add | Prim::Xor => self.product(b).map(|m| (a, m)).or_else(|| self.product(a).map(|m| (b, m))),
                _ => None,
            };
            if let Some((x, (y, c, k))) = mac {
                let (x, y) = (self.get_h(x), self.get_h(y));
                let op = K::Mac { square: c.is_none(), xor: p == Prim::Xor };
                self.e.put(op, &[x, y], &[c.unwrap_or(0), k])
            } else {
                let x = self.get_h(a);
                let y = if p.unary() { x } else { self.get_h(b) };
                self.e.put(K::H(p), &[x, y], &[])
            }
        } else {
            let r = self.get_f(i);
            self.e.put(K::ToH, &[r], &[])
        };
        self.h[at] = r;
        r
    }

    /// Nodo u16 aplazado de la forma `y·c + k` (`c` nulo si es `y²`).
    fn product(&self, i: u32) -> Option<(u32, Option<u32>, u32)> {
        let waiting = |i: u32| self.late[i as usize] > 0 && self.h[i as usize] == NONE;
        let split = |i: u32| {
            let n = self.g.nodes[i as usize];
            match (self.int_constant(n.a), self.int_constant(n.b)) {
                (Some(c), _) => (n.b, Some(c as u16 as u32)),
                (_, Some(c)) => (n.a, Some(c as u16 as u32)),
                _ => (n.a, None),
            }
        };
        if !waiting(i) {
            return None;
        }
        let (mul, k) = match self.g.nodes[i as usize].op {
            NodeOp::Prim(Prim::Add) => {
                let (m, k) = split(i);
                (self.alias[m as usize], k?)
            }
            _ => (i, 0),
        };
        let n = self.g.nodes[mul as usize];
        if !waiting(mul) || n.op != NodeOp::Prim(Prim::Mul) {
            return None;
        }
        let (y, c) = split(mul);
        (c.is_some() || n.a == n.b).then_some((self.alias[y as usize], c, k))
    }

    /// Forma lineal módulo `p` del nodo.
    fn get_z(&mut self, i: u32, p: u32) -> Form {
        let at = i as usize;
        if let Some(v) = self.int_constant(i) {
            return Form::constant(v.rem_euclid(p as i32) as u32);
        }
        if self.z[at] != NONE && self.forms[self.z[at] as usize].0 == p {
            return self.forms[self.z[at] as usize].1;
        }
        let f = if self.ring(i) && self.need[at] == p {
            // Los operandos ya tienen forma: se visitan en orden y aquí nada se aplaza.
            let n = self.g.nodes[at];
            let (a, b) = (self.alias[n.a as usize], self.alias[n.b as usize]);
            let (x, y) = (self.get_z(a, p), self.get_z(b, p));
            let zp = self.zp.entry(p).or_insert_with(|| Zp::new(p));
            match n.op {
                NodeOp::Prim(Prim::Mul) => zp.mul(x, y, a == b, &mut self.e),
                NodeOp::Prim(Prim::Add) => zp.add(x, y, &mut self.e),
                NodeOp::Prim(Prim::Sub) => {
                    let y = zp.scale(y, p - 1);
                    zp.add(x, y, &mut self.e)
                }
                _ => zp.scale(x, p - 1),
            }
        } else {
            let r = self.get_f(i);
            let r = self.e.put(K::ToZ, &[r], &[p]);
            self.zp.entry(p).or_insert_with(|| Zp::new(p)).input(r)
        };
        self.z[at] = self.forms.len() as u32;
        self.forms.push((p, f));
        f
    }
}

/// Marca de los registros virtuales cargados fuera del bucle.
const PRE: u32 = 1 << 31;

/// Reparte registros. Los `pinned` primeros virtuales son fijos; `home[v]` pide que `v` acabe en ese registro fijo.
fn allocate(mut e: Emit, pinned: usize, home: &HashMap<u32, u32, Fast>) -> Code {
    let mut last = vec![0u32; e.regs as usize];
    for (i, ins) in e.out.iter().enumerate() {
        ins.s[..reads(ins.op)].iter().for_each(|&s| last[s as usize] = i as u32);
    }
    let mut map: Vec<u32> = (0..e.regs).collect();
    let (mut free, mut regs) = ([const { Vec::new() }; 3], [pinned, 0, 0]);
    let mut copies = Vec::new();
    for (i, ins) in e.out.iter_mut().enumerate() {
        let (to, from) = files(ins.op);
        let v = ins.s;
        let n = reads(ins.op);
        for k in 0..n {
            ins.s[k] = map[v[k] as usize];
            let dead = v[k] as usize >= pinned && last[v[k] as usize] == i as u32;
            // Un destino fijo no vuelve nunca a la lista de libres.
            if dead && !v[..k].contains(&v[k]) && !(from == 0 && (ins.s[k] as usize) < pinned) {
                free[from].push(ins.s[k]);
            }
        }
        if n > 0 {
            // Los núcleos leen siempre todos sus operandos.
            let first = ins.s[0];
            ins.s[n..].fill(first);
        }
        if ins.op == K::Store {
            continue;
        }
        let d = ins.d;
        let fixed = home.get(&d).copied();
        ins.d = match fixed {
            Some(h) if last[h as usize] <= i as u32 => h,
            _ => free[to].pop().unwrap_or_else(|| {
                regs[to] += 1;
                regs[to] as u32 - 1
            }),
        };
        map[d as usize] = ins.d;
        match fixed {
            Some(h) if ins.d != h => copies.push(Ins { op: K::Copy, d: h, s: [ins.d; 6], k: [0; 10] }),
            // Nadie lo lee: el registro vuelve a estar libre.
            None if last[d as usize] <= i as u32 => free[to].push(ins.d),
            _ => {}
        }
    }
    e.out.extend(copies);
    let ins = weave(e.out);
    let slow = |i: &&Ins| matches!(i.op, K::F(Prim::Sin | Prim::Cos | Prim::Atan | Prim::Ln | Prim::Log | Prim::Exp));
    let weight = ins.len() as u64 + 9 * ins.iter().filter(slow).count() as u64;
    Code { ins, regs, weight }
}

/// Funde de cuatro en cuatro las rondas que van y vuelven entre los mismos dos registros: una sola pasada por memoria.
fn weave(code: Vec<Ins>) -> Vec<Ins> {
    let mut out: Vec<Ins> = Vec::with_capacity(code.len());
    let mut rest = &code[..];
    while let Some(&a) = rest.first() {
        let four = rest.first_chunk::<4>().filter(|four| {
            let (x, y) = (a.s[0], a.s[1]);
            x != y && four.iter().zip([[x, y], [y, x], [x, y], [y, x]]).all(|(i, s)| i.d == s[0] && i.s[..2] == s)
        });
        let op = four.and_then(|four| match a.op {
            K::Mac { .. } => four
                .iter()
                .rev()
                .try_fold(0, |n, i| match i.op {
                    K::Mac { square, xor } => Some(n << 2 | (xor as u8) << 1 | square as u8),
                    _ => None,
                })
                .map(K::Mac4),
            K::Quad => four.iter().all(|i| i.op == K::Quad && i.k[2] == a.k[2]).then_some(K::Quad4),
            _ => None,
        });
        if let (Some(op), Some(four)) = (op, four) {
            let mut k = a.k;
            four.iter().enumerate().skip(1).for_each(|(n, i)| k[2 * n + 2..2 * n + 4].copy_from_slice(&i.k[..2]));
            out.push(Ins { op, k, ..a });
            rest = &rest[4..];
        } else {
            out.push(a);
            rest = &rest[1..];
        }
    }
    out
}

fn mask(b: bool) -> f64 {
    f64::from_bits(if b { u64::MAX } else { 0 })
}

/// Un bucle: `count` veces el mismo trozo, y todos los carriles que quepan.
struct Loop {
    code: Code,
    /// Constantes, que se cargan una vez.
    pre: Vec<Ins>,
    count: u32,
    /// Columna de la pila de cada registro fijo: primero el estado, luego los contadores y luego lo que no cambia.
    columns: Vec<u32>,
    state: usize,
    counters: usize,
}

enum Stage {
    Line(Code),
    Loop(Loop),
}

pub struct Compiled {
    stages: Vec<Stage>,
    /// Columnas de la pila, y dónde empiezan los resultados.
    columns: usize,
    first_out: usize,
}

impl Compiled {
    /// Trabajo por punto, en parejas de instrucciones (un tercio de nanosegundo), con los bucles enteros. El peso es
    /// fijo, independiente de la máquina.
    pub fn cost(&self) -> u64 {
        self.stages
            .iter()
            .map(|stage| match stage {
                Stage::Line(c) => c.weight,
                Stage::Loop(l) => l.pre.len() as u64 + l.count as u64 * l.code.weight,
            })
            .sum::<u64>()
            .div_ceil(2)
    }

    pub fn bytes(&self) -> u64 {
        let mut bytes = self.stages.capacity() * size_of::<Stage>();
        for stage in &self.stages {
            bytes += match stage {
                Stage::Line(c) => c.ins.capacity() * size_of::<Ins>(),
                Stage::Loop(l) => {
                    (l.code.ins.capacity() + l.pre.capacity()) * size_of::<Ins>() + l.columns.capacity() * 4
                }
            };
        }
        bytes as u64
    }
}

/// Resumen del código, para medir.
impl std::fmt::Debug for Compiled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for s in &self.stages {
            match s {
                Stage::Line(c) => {
                    let mut kinds: Vec<(String, usize)> = Vec::new();
                    for i in &c.ins {
                        let name = format!("{:?}", i.op);
                        let name = name.split('(').next().unwrap_or("").to_string();
                        match kinds.iter_mut().find(|k| k.0 == name) {
                            Some(k) => k.1 += 1,
                            None => kinds.push((name, 1)),
                        }
                    }
                    writeln!(f, "recto: {kinds:?}, registros {:?}", c.regs)?
                }
                Stage::Loop(l) => {
                    writeln!(
                        f,
                        "bucle x{}, estado {} + {}, registros {:?}",
                        l.count, l.state, l.counters, l.code.regs
                    )?;
                    l.code.ins.iter().try_for_each(|i| writeln!(f, "  {:?} {} <- {:?}", i.op, i.d, i.s))?;
                }
            }
        }
        Ok(())
    }
}

/// Tabla hash rápida; el contenido se compara siempre entero.
#[derive(Default)]
pub struct FastHasher(u64);
pub type Fast = BuildHasherDefault<FastHasher>;

impl Hasher for FastHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, b: &[u8]) {
        b.iter().for_each(|&b| self.write_u64(b as u64));
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(v as u64);
    }
    fn write_i32(&mut self, v: i32) {
        self.write_u64(v as u32 as u64);
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = mix(self.0, v);
    }
    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }
    fn write_isize(&mut self, v: isize) {
        self.write_u64(v as u64);
    }
}

pub fn compile(p: &Program, domain: &[Interval], outputs: usize) -> Option<Compiled> {
    let mut stack: Vec<Info> = domain.iter().map(|d| Info::num(d[0], d[1])).collect();
    let mut out = Compiled { stages: Vec::new(), columns: stack.len(), first_out: 0 };
    let mut from = 0; // primera instrucción sin compilar
    for Run { start, period, reps, needs, grows } in loops(p) {
        // Lo que no llega a un múltiplo de STEP se hace antes, en recto.
        let extra = reps % STEP as usize;
        let at = |unit: usize| if unit == 0 { 0 } else { p.units[unit - 1] as usize };
        let (a, b) = (at(start + extra * period), at(start + (extra + 1) * period));
        out.line(&p.code[from..a], &mut stack)?;
        if stack.len() < needs || stack.len() + grows > ps::MAX_STACK {
            return None;
        }
        out.looped(&p.code[a..b], (reps - extra) as u32, &mut stack)?;
        from = at(start + reps * period);
    }
    out.line(&p.code[from..], &mut stack)?;
    out.first_out = stack.len().checked_sub(outputs)?;
    stack[out.first_out..].iter().all(|a| a.kind >= Kind::Num).then_some(out)
}

/// Racha de trozos equivalentes: primer trozo, período, repeticiones, y lo más que cualquiera de ellos baja y sube
/// en la pila.
struct Run {
    start: usize,
    period: usize,
    reps: usize,
    needs: usize,
    grows: usize,
}

/// Los trozos acaban en cada `if` de primer nivel, y dos son equivalentes si dan el mismo grafo canónico, se
/// escriban como se escriban.
fn loops(p: &Program) -> Vec<Run> {
    let n = p.units.len();
    if n < MIN_LOOP {
        return Vec::new();
    }
    let mut texts: HashMap<&[Op], (u32, usize, usize), Fast> = HashMap::default();
    let mut classes: HashMap<Vec<u64>, u32, Fast> = HashMap::default();
    let mut from = 0;
    let mut class = Vec::with_capacity(n);
    for (i, &end) in p.units.iter().enumerate() {
        let text = &p.code[from..end as usize];
        from = end as usize;
        class.push(*texts.entry(text).or_insert_with(|| {
            let block = Block::run(text, &[Info::ANY; VIEW]);
            match block.as_ref().and_then(|b| Some((b, b.key(VIEW)?))) {
                Some((b, k)) => (*classes.entry(k).or_insert(i as u32), VIEW - b.low, b.peak - VIEW),
                None => (i as u32, 0, 0),
            }
        }));
    }
    let (mut found, mut i) = (Vec::new(), 0);
    while i < n {
        let run = |p: usize| (i + p..n).take_while(|&j| class[j].0 == class[j - p].0).count() / p + 1;
        let best = (1..=MAX_PERIOD.min(n - i)).map(|p| (p, run(p))).filter(|r| r.1 >= MIN_LOOP);
        match best.max_by_key(|&(p, r)| (p * r, usize::MAX - p)) {
            Some((period, reps)) => {
                let units = &class[i..i + period * reps];
                let needs = units.iter().map(|u| u.1).max().unwrap_or(0);
                let grows = units.iter().map(|u| u.2).max().unwrap_or(0);
                found.push(Run { start: i, period, reps, needs, grows });
                i += period * reps;
            }
            None => i += 1,
        }
    }
    found
}

impl Compiled {
    fn line(&mut self, code: &[Op], stack: &mut Vec<Info>) -> Option<()> {
        let mut b = Block::run(code, stack)?;
        self.columns = self.columns.max(b.peak);
        let moved: Vec<(usize, u32)> =
            b.stack.iter().copied().enumerate().filter(|&(i, v)| i as u32 != v || i >= stack.len()).collect();
        *stack = b.stack.iter().map(|&v| b.dag.abs[v as usize]).collect();
        if moved.is_empty() {
            return Some(());
        }
        let roots: Vec<u32> = moved.iter().map(|m| m.1).collect();
        let mut l = Lower::new(&mut b.dag, &roots, false);
        l.nodes(&[]);
        let regs: Vec<u32> = roots.iter().map(|&r| l.get_f(r)).collect();
        for (r, (to, _)) in regs.into_iter().zip(moved) {
            l.e.put(K::Store, &[r], &[to as u32]);
        }
        self.stages.push(Stage::Line(allocate(l.e, 0, &HashMap::default())));
        Some(())
    }

    fn looped(&mut self, code: &[Op], count: u32, stack: &mut [Info]) -> Option<()> {
        // Tipos: primero un trozo cualquiera con entradas sin tipo y luego, vuelta a vuelta, los de verdad.
        let mut b = Block::run(code, &vec![Info::ANY; stack.len()])?;
        self.columns = self.columns.max(b.peak);
        let mut now = Vec::new();
        for i in 0..count {
            b.dag.widen(stack, &mut now, i == 0)?;
            let mut still = true;
            for (s, &v) in stack.iter_mut().zip(&b.stack) {
                still &= *s == now[v as usize];
                *s = now[v as usize];
            }
            if still {
                break;
            }
        }
        let g = &mut b.dag;
        let changed: Vec<u32> = (0..stack.len() as u32).filter(|&i| b.stack[i as usize] != i).collect();
        let (counters, state): (Vec<u32>, Vec<u32>) = changed
            .iter()
            .partition(|&&i| is_counter(g, &b.stack, i) && g.abs[b.stack[i as usize] as usize].kind == Kind::Int);
        let roots: Vec<u32> = state.iter().chain(&counters).map(|&i| b.stack[i as usize]).collect();
        let mut l = Lower::new(g, &roots, true);
        let fixed = (0..stack.len() as u32).filter(|i| b.stack[*i as usize] == *i && l.need[*i as usize] != DEAD);
        let columns: Vec<u32> = state.iter().chain(&counters).copied().chain(fixed).collect();
        for (r, &c) in columns.iter().enumerate() {
            l.f[c as usize] = r as u32;
        }
        l.e.regs = columns.len() as u32;
        l.nodes(&roots);
        let mut home: HashMap<u32, u32, Fast> = HashMap::default();
        for (to, &r) in roots.iter().enumerate() {
            let mut v = l.get_f(r);
            // Una entrada, una constante o un resultado que va a dos sitios se copia.
            if v & PRE != 0 || (v as usize) < columns.len() || home.contains_key(&v) {
                v = l.e.put(K::Copy, &[v], &[]);
            }
            home.insert(v, to as u32);
        }
        // Las constantes, detrás de las entradas; los demás registros se corren.
        let (mut e, pre) = (l.e, l.pre?.out);
        let (inputs, shift) = (columns.len() as u32, pre.len() as u32);
        let place = |v: u32| match v {
            v if v & PRE != 0 => (v & !PRE) + inputs,
            v if v >= inputs => v + shift,
            v => v,
        };
        for i in &mut e.out {
            i.d = place(i.d);
            i.s = i.s.map(place);
        }
        e.regs += shift;
        let home = home.into_iter().map(|(v, h)| (place(v), h)).collect();
        let pre = pre.into_iter().map(|i| Ins { d: i.d + inputs, ..i }).collect();
        let code = allocate(e, (inputs + shift) as usize, &home);
        let (state, counters) = (state.len(), counters.len());
        self.stages.push(Stage::Loop(Loop { code, pre, count, columns, state, counters }));
        Some(())
    }

    /// Devuelve lo que ha costado de verdad, en la unidad de `cost`: un bucle acaba en cuanto nada cambia.
    pub fn eval(
        &self,
        inputs: &[&[f64]],
        outs: &mut [&mut [f64]],
        domain: &[Interval],
        range: &[Interval],
    ) -> Result<u64> {
        let mut spent = 0;
        let total = inputs[0].len();
        let lot = total.min(LOT).next_multiple_of(LANES);
        let mut cols = try_vec(self.columns * lot, 0.0f64)?;
        let mut files = Files::default();
        for at in (0..total).step_by(LOT) {
            let n = (total - at).min(LOT);
            for ((c, x), &d) in cols.chunks_exact_mut(lot).zip(inputs).zip(domain) {
                c.iter_mut().zip(&x[at..at + n]).for_each(|(c, &x)| *c = clip(x, d));
            }
            for s in &self.stages {
                match s {
                    Stage::Line(code) => {
                        let tile = lot.min(TILE);
                        files.fit(code.regs, tile)?;
                        spent += code.weight * n as u64;
                        for i in (0..n).step_by(TILE) {
                            run(&code.ins, &mut files, tile, (n - i).min(TILE), &mut cols, lot, i);
                        }
                    }
                    Stage::Loop(l) => spent += l.run(&mut files, &mut cols, lot, n)?,
                }
            }
            for ((o, c), &r) in outs.iter_mut().zip(cols.chunks_exact(lot).skip(self.first_out)).zip(range) {
                o[at..at + n].iter_mut().zip(c).for_each(|(o, &v)| *o = clip(v, r));
            }
        }
        Ok(spent / 2)
    }
}

/// ¿Es la entrada `i` un contador? Lo es si nadie más la lee y cada vuelta le suma constantes elegidas sin mirarla:
/// entonces lo que gana en un ciclo del resto del estado es siempre lo mismo.
fn is_counter(g: &Dag, stack: &[u32], i: u32) -> bool {
    let mut depends = vec![false; g.nodes.len()];
    let mut counts = vec![false; g.nodes.len()];
    for (j, n) in g.nodes.iter().enumerate() {
        let on = |k: u32| depends[k as usize];
        (depends[j], counts[j]) = match n.op {
            NodeOp::Slot => (j as u32 == i, j as u32 == i),
            NodeOp::Const => (false, false),
            NodeOp::Select => (on(n.a) || on(n.b) || on(n.c), !on(n.a) && counts[n.b as usize] && counts[n.c as usize]),
            NodeOp::Prim(p) => {
                let step = |a: u32, b: u32| counts[a as usize] && matches!(g.constant(b), Some(Value::Int(_)));
                (on(n.a) || on(n.b), p == Prim::Add && (step(n.a, n.b) || step(n.b, n.a)))
            }
        };
    }
    stack.iter().enumerate().all(|(j, &v)| if j as u32 == i { counts[v as usize] } else { !depends[v as usize] })
}

/// Memoria de los registros: f64, u16 y u32.
#[derive(Default)]
struct Files {
    f: Vec<f64>,
    h: Vec<u16>,
    z: Vec<u32>,
}

impl Files {
    fn fit(&mut self, regs: [usize; 3], lanes: usize) -> Result<()> {
        fn grow<T: Copy + Default>(v: &mut Vec<T>, n: usize) -> Result<()> {
            if v.len() < n {
                *v = try_vec(n, T::default())?;
            }
            Ok(())
        }
        grow(&mut self.f, regs[0] * lanes)?;
        grow(&mut self.h, regs[1] * lanes)?;
        grow(&mut self.z, regs[2] * lanes)
    }
}

impl Loop {
    /// Lleva hasta `ACTIVE` carriles a la vez. Cuando uno acaba, su sitio lo ocupa el siguiente del lote.
    ///
    /// El trozo es una función pura del estado, así que si el estado se repite bit a bit el resto se deduce: los
    /// contadores ganan lo mismo en cada ciclo y solo hay que dar las vueltas que sobran.
    fn run(&self, files: &mut Files, cols: &mut [f64], lot: usize, n: usize) -> Result<u64> {
        const W: usize = ACTIVE;
        files.fit(self.code.regs, W)?;
        run(&self.pre, files, W, W, &mut [], 0, 0);
        let (moving, cycle) = (self.state + self.counters, self.state);
        let mut prev = try_vec(moving * W, 0.0f64)?;
        let mut snap = try_vec(moving * W, 0.0f64)?;
        // Por carril: punto del lote, vueltas que quedan, y vueltas desde la instantánea y hasta la siguiente.
        let (mut id, mut left, mut age, mut until) = ([0usize; W], [0u32; W], [0u32; W], [0u32; W]);
        let (mut active, mut next, mut turns) = (0, 0, 0u64);
        loop {
            while active < W && next < n {
                self.load(files, cols, lot, next, active);
                (id[active], left[active], age[active], until[active]) = (next, self.count, 0, 0);
                active += 1;
                next += 1;
            }
            if active == 0 {
                return Ok(turns * self.code.weight);
            }
            turns += STEP as u64 * active as u64;
            for _ in 1..STEP {
                run(&self.code.ins, files, W, active, &mut [], 0, 0);
            }
            prev.copy_from_slice(&files.f[..moving * W]);
            run(&self.code.ins, files, W, active, &mut [], 0, 0);
            let still = same(&files.f, &prev, moving);
            let back = same(&files.f, &snap, cycle);
            let mut event = [false; W];
            for l in 0..W {
                left[l] = left[l].wrapping_sub(STEP);
                age[l] = age[l].wrapping_add(STEP);
                event[l] = (still[l] | back[l] != 0) | (left[l] == 0) | (age[l] >= until[l]);
            }
            for l in (0..active).rev().filter(|&l| event[l]) {
                let r = |s: usize| s * W + l;
                if still[l] == 0 && left[l] > 0 {
                    if back[l] != 0 && until[l] > 0 {
                        let turns = (left[l] / age[l]) as f64;
                        for s in cycle..moving {
                            // Enteros exactos: el compilador ha demostrado que el total cabe en 32 bits.
                            files.f[r(s)] += turns * (files.f[r(s)] - snap[r(s)]);
                        }
                        left[l] %= age[l];
                    } else if age[l] >= until[l] {
                        (0..moving).for_each(|s| snap[r(s)] = files.f[r(s)]);
                        until[l] = (until[l] + until[l] / 2).max(STEP);
                        age[l] = 0;
                    }
                    if left[l] > 0 {
                        continue;
                    }
                }
                for s in 0..moving {
                    cols[self.columns[s] as usize * lot + id[l]] = files.f[r(s)];
                }
                if next < n {
                    self.load(files, cols, lot, next, l);
                    (id[l], left[l], age[l], until[l]) = (next, self.count, 0, 0);
                    next += 1;
                } else {
                    active -= 1;
                    for s in 0..self.columns.len() {
                        files.f[r(s)] = files.f[s * W + active];
                    }
                    (0..moving).for_each(|s| snap[r(s)] = snap[s * W + active]);
                    (id[l], left[l], age[l], until[l]) = (id[active], left[active], age[active], until[active]);
                }
            }
        }
    }

    fn load(&self, files: &mut Files, cols: &[f64], lot: usize, point: usize, lane: usize) {
        for (s, &c) in self.columns.iter().enumerate() {
            files.f[s * ACTIVE + lane] = cols[c as usize * lot + point];
        }
    }
}

/// Por carril, distinto de cero si los primeros `n` registros tienen los mismos bits en los dos sitios.
fn same(a: &[f64], b: &[f64], n: usize) -> [u64; ACTIVE] {
    let mut eq = [u64::MAX; ACTIVE];
    for (a, b) in a.as_chunks::<ACTIVE>().0.iter().zip(b.as_chunks::<ACTIVE>().0).take(n) {
        for ((e, a), b) in eq.iter_mut().zip(a).zip(b) {
            *e &= if a.to_bits() == b.to_bits() { u64::MAX } else { 0 };
        }
    }
    eq
}

/// Carriles de cada paso de un núcleo. Se redondea hacia arriba: calcular de más en un carril vacío no molesta.
const LANES: usize = 32;

/// Pasa por `f` los registros `s` y deja el resultado en los `d`, de `C` en `C` carriles. Cada grupo se lee entero
/// antes de escribir, así que un destino puede ser también origen.
#[inline(always)]
pub fn blocks<T: Copy, const C: usize, const N: usize, const D: usize>(
    m: &mut [T],
    (stride, lanes): (usize, usize),
    d: [u32; D],
    s: [u32; N],
    f: impl Fn([[T; C]; N]) -> [[T; C]; D],
) {
    let fits = |r: u32| (r as usize + 1).checked_mul(stride).is_some_and(|end| end <= m.len());
    assert!(s.into_iter().chain(d).all(fits) && lanes <= stride && stride.is_multiple_of(C));
    let (d, s) = (d.map(|r| r as usize * stride), s.map(|r| r as usize * stride));
    let m = m.as_mut_ptr();
    for i in (0..lanes).step_by(C) {
        // SAFETY: i + C <= stride, porque i < lanes <= stride y los dos son múltiplos de C; y cada registro, de
        // `stride` elementos, cabe entero en `m`, que aquí solo se toca por este puntero.
        let x = s.map(|s| unsafe { m.add(s + i).cast::<[T; C]>().read_unaligned() });
        for (d, v) in d.into_iter().zip(f(x)) {
            // SAFETY: igual que la lectura.
            unsafe { m.add(d + i).cast::<[T; C]>().write_unaligned(v) }
        }
    }
}

/// `d[i] = f(s[..][i])` carril a carril; con tamaños fijos el compilador lo convierte en NEON, o en lo que haya.
#[inline(always)]
fn each<T: Copy + Default, const C: usize, const N: usize>(
    m: &mut [T],
    dim: (usize, usize),
    d: u32,
    s: [u32; N],
    f: impl Fn([T; N]) -> T,
) {
    blocks::<T, C, N, 1>(m, dim, [d], s, |x| {
        let mut o = [T::default(); C];
        for (j, o) in o.iter_mut().enumerate() {
            *o = f(std::array::from_fn(|k| x[k][j]));
        }
        [o]
    });
}

fn blend(m: f64, a: f64, b: f64) -> f64 {
    f64::from_bits(m.to_bits() & a.to_bits() | !m.to_bits() & b.to_bits())
}

/// Operadores enteros sobre enteros de 32 bits guardados en f64: cocientes y productos caben exactos.
#[inline(always)]
fn int_prim(p: Prim, a: f64, b: f64) -> f64 {
    let bits = |f: fn(i32, i32) -> i32| f(a as i32, b as i32) as f64;
    match p {
        Prim::Cvi => a as i32 as f64,
        Prim::Idiv => {
            let q = (a / b).trunc();
            if b == 0.0 { 0.0 } else { if q > i32::MAX as f64 { i32::MAX as f64 } else { q } }
        }
        Prim::Mod => {
            let r = a - (a / b).trunc() * b;
            if b == 0.0 { 0.0 } else { r }
        }
        Prim::Not => bits(|a, _| !a),
        Prim::And => bits(|a, b| a & b),
        Prim::Or => bits(|a, b| a | b),
        Prim::Xor => bits(|a, b| a ^ b),
        _ => bits(ps::shift),
    }
}

/// Ejecuta el código sobre `lanes` carriles. `Load` y `Store` van contra `cols`, con `lot` puntos por columna y
/// empezando en `at`.
fn run(code: &[Ins], files: &mut Files, stride: usize, lanes: usize, cols: &mut [f64], lot: usize, at: usize) {
    let dim = (stride, lanes);
    let round = lanes.next_multiple_of(LANES);
    let Files { f, h, z } = files;
    for &Ins { op, d, s, k } in code {
        let (ds, ss) = (d as usize * stride, s[0] as usize * stride);
        macro_rules! per {
            ($p:expr; $v:ident => $call:expr; $($name:ident)*) => {
                match $p { $(Prim::$name => { const $v: Prim = Prim::$name; $call })* _ => {} }
            };
        }
        match op {
            K::Load => {
                let c = k[0] as usize * lot + at;
                f[ds..ds + round].copy_from_slice(&cols[c..c + round]);
            }
            K::Store => {
                let c = k[0] as usize * lot + at;
                cols[c..c + lanes].copy_from_slice(&f[ss..ss + lanes]);
            }
            K::Fill => f[ds..ds + round].fill(f64::from_bits((k[1] as u64) << 32 | k[0] as u64)),
            K::Copy => f.copy_within(ss..ss + round, ds),
            K::Select => each::<_, 8, 3>(f, dim, d, [s[0], s[1], s[2]], |[m, a, b]| blend(m, a, b)),
            K::B(p) => {
                let f = &mut f[..];
                let both =
                    |op: fn(u64, u64) -> u64| move |[a, b]: [f64; 2]| f64::from_bits(op(a.to_bits(), b.to_bits()));
                let s = [s[0], s[1]];
                match p {
                    Prim::Not => each::<_, 8, 2>(f, dim, d, s, both(|a, _| !a)),
                    Prim::And => each::<_, 8, 2>(f, dim, d, s, both(|a, b| a & b)),
                    Prim::Or => each::<_, 8, 2>(f, dim, d, s, both(|a, b| a | b)),
                    Prim::Xor => each::<_, 8, 2>(f, dim, d, s, both(|a, b| a ^ b)),
                    _ => each::<_, 8, 2>(f, dim, d, s, both(|a, b| !(a ^ b))),
                }
            }
            K::F(p @ (Prim::Sin | Prim::Cos)) => {
                // Los ángulos enormes, aparte: la división rompería el vector.
                f.copy_within(ss..ss + round, ds);
                let x = &mut f[ds..ds + round];
                if x.as_chunks::<8>().0.iter().any(|x| x.iter().fold(false, |big, x| big | (x.abs() >= BIG_ANGLE))) {
                    x.iter_mut().filter(|x| x.abs() >= BIG_ANGLE).for_each(|x| *x %= 360.0);
                }
                if p == Prim::Sin {
                    each::<_, 8, 1>(f, dim, d, [d], |[x]| ps::sin_deg::<0>(x));
                } else {
                    each::<_, 8, 1>(f, dim, d, [d], |[x]| ps::sin_deg::<1>(x));
                }
            }
            K::F(p @ (Prim::Lt | Prim::Eq)) => {
                let s = [s[0], s[1]];
                if p == Prim::Lt {
                    each::<_, 8, 2>(f, dim, d, s, |[a, b]| mask(a < b));
                } else {
                    each::<_, 8, 2>(f, dim, d, s, |[a, b]| mask(a == b));
                }
            }
            K::F(p) if p.unary() => {
                per!(p; P => each::<_, 8, 1>(f, dim, d, [s[0]], |[a]| ps::math1(P, a));
                    Abs Neg Ceil Floor Round Trunc Sqrt Ln Log Cvr);
                per!(p; P => each::<_, 8, 1>(f, dim, d, [s[0]], |[a]| int_prim(P, a, 0.0)); Cvi Not);
            }
            K::F(p) => {
                let s = [s[0], s[1]];
                per!(p; P => each::<_, 8, 2>(f, dim, d, s, |[a, b]| ps::math2(P, a, b)); Add Sub Mul Div Exp Atan);
                per!(p; P => each::<_, 8, 2>(f, dim, d, s, |[a, b]| int_prim(P, a, b)); Idiv Mod And Or Xor Shift);
            }
            K::Tree(code) => TREE[code as usize](f, dim, d, s, [k[0], k[1], k[2], k[3]]),
            K::ToH => {
                for (h, f) in h[ds..ds + round].iter_mut().zip(&f[ss..ss + round]) {
                    *h = *f as i32 as u16;
                }
            }
            K::FromH => {
                for (f, h) in f[ds..ds + round].iter_mut().zip(&h[ss..ss + round]) {
                    *f = (*h & k[0] as u16) as f64;
                }
            }
            K::FillH => h[ds..ds + round].fill(k[0] as u16),
            K::H(p) => {
                let s = [s[0], s[1]];
                match p {
                    Prim::Add => each::<_, 32, 2>(h, dim, d, s, |[a, b]| a.wrapping_add(b)),
                    Prim::Sub => each::<_, 32, 2>(h, dim, d, s, |[a, b]| a.wrapping_sub(b)),
                    Prim::Mul => each::<_, 32, 2>(h, dim, d, s, |[a, b]| a.wrapping_mul(b)),
                    Prim::And => each::<_, 32, 2>(h, dim, d, s, |[a, b]| a & b),
                    Prim::Or => each::<_, 32, 2>(h, dim, d, s, |[a, b]| a | b),
                    Prim::Xor => each::<_, 32, 2>(h, dim, d, s, |[a, b]| a ^ b),
                    Prim::Neg => each::<_, 32, 2>(h, dim, d, s, |[a, _]| a.wrapping_neg()),
                    _ => each::<_, 32, 2>(h, dim, d, s, |[a, _]| !a),
                }
            }
            K::Mac { square, xor } => {
                let (c, k) = (k[0] as u16, k[1] as u16);
                match (square, xor) {
                    (false, false) => each::<_, 32, 2>(h, dim, d, [s[0], s[1]], |[x, y]| mac(x, y, c, k, false, false)),
                    (false, true) => each::<_, 32, 2>(h, dim, d, [s[0], s[1]], |[x, y]| mac(x, y, c, k, false, true)),
                    (true, false) => each::<_, 32, 2>(h, dim, d, [s[0], s[1]], |[x, y]| mac(x, y, c, k, true, false)),
                    (true, true) => each::<_, 32, 2>(h, dim, d, [s[0], s[1]], |[x, y]| mac(x, y, c, k, true, true)),
                }
            }
            K::Mac4(mode) => MAC4[mode as usize](h, dim, s, k),
            K::ToZ => {
                for (z, f) in z[ds..ds + round].iter_mut().zip(&f[ss..ss + round]) {
                    *z = (*f as i64).rem_euclid(k[0] as i64) as u32;
                }
            }
            K::FromZ => {
                for (f, z) in f[ds..ds + round].iter_mut().zip(&z[ss..ss + round]) {
                    *f = (*z).min(z.wrapping_sub(k[0])) as f64;
                }
            }
            K::FillZ => z[ds..ds + round].fill(k[0]),
            K::Lin | K::Quad | K::Quad4 => crate::modp::run(op, z, dim, d, s, k),
        }
    }
}

/// Tabla con un núcleo por cada valor de un byte. Decidir las opciones dentro costaría más que las cuentas.
macro_rules! kernels {
    ($f:ident) => { kernels!(@ $f [0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15]) };
    (@ $f:ident [$($hi:literal)*]) => { kernels!(@ $f $($hi [0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15])*) };
    (@ $f:ident $($hi:literal [$($lo:literal)*])*) => { [$($($f::<{ $hi * 16 + $lo }>,)*)*] };
}

type Tree = fn(&mut [f64], (usize, usize), u32, [u32; 6], [u32; 4]);
static TREE: [Tree; 256] = kernels!(tree);

/// Hasta seis operaciones sin pasar por memoria. Con los registros `a b c e m o` y las constantes `k` y `l`:
///
/// | bits | elige |
/// |---|---|
/// | 0-1 | `p` = a·a, a·b, a·abs(b), a + b |
/// | 2 | `q` = c, c·c |
/// | 3-4 | `r` = p + q, p - q, q - p, p·k |
/// | 5-6 | `t` = r, r + e, r < l, l < r |
/// | 7 | t, o bien `m ? t : o` |
fn tree<const CODE: usize>(f: &mut [f64], dim: (usize, usize), d: u32, s: [u32; 6], k: [u32; 4]) {
    let bits = |lo: u32, hi: u32| f64::from_bits((hi as u64) << 32 | lo as u64);
    let (k, l) = (bits(k[0], k[1]), bits(k[2], k[3]));
    each::<_, 8, 6>(f, dim, d, s, |[a, b, c, e, m, o]| {
        let p = match CODE & 3 {
            0 => a * a,
            1 => a * b,
            2 => a * b.abs(),
            _ => a + b,
        };
        let q = if CODE & 4 == 0 { c } else { c * c };
        let r = match CODE >> 3 & 3 {
            0 => p + q,
            1 => p - q,
            2 => q - p,
            _ => p * k,
        };
        let t = match CODE >> 5 & 3 {
            0 => r,
            1 => r + e,
            2 => mask(r < l),
            _ => mask(l < r),
        };
        if CODE & 128 == 0 { t } else { blend(m, t, o) }
    });
}

#[inline(always)]
fn mac(x: u16, y: u16, c: u16, k: u16, square: bool, xor: bool) -> u16 {
    let t = y.wrapping_mul(if square { y } else { c });
    if xor { x ^ t.wrapping_add(k) } else { x.wrapping_add(t).wrapping_add(k) }
}

type Mac4 = fn(&mut [u16], (usize, usize), [u32; 6], [u32; 10]);
static MAC4: [Mac4; 256] = kernels!(mac4);

fn mac4<const MODE: usize>(m: &mut [u16], dim: (usize, usize), s: [u32; 6], k: [u32; 10]) {
    let k = k.map(|k| k as u16);
    let turn = |n: usize, x: &mut [u16; LANES], y: &[u16; LANES]| {
        let (square, xor, at) =
            (MODE >> (2 * n) & 1 != 0, MODE >> (2 * n) & 2 != 0, if n == 0 { 0 } else { 2 * n + 2 });
        x.iter_mut().zip(y).for_each(|(x, &y)| *x = mac(*x, y, k[at], k[at + 1], square, xor));
    };
    blocks(m, dim, [s[0], s[1]], [s[0], s[1]], |[mut x, mut y]| {
        turn(0, &mut x, &y);
        turn(1, &mut y, &x);
        turn(2, &mut x, &y);
        turn(3, &mut y, &x);
        [x, y]
    });
}
