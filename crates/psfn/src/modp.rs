//! Aritmética perezosa módulo `p` para cadenas de `add`, `sub`, `mul` y `mod` de las que solo importa el resto.
//!
//! Cada valor es una forma lineal sobre unos pocos registros, y sumar o multiplicar por constantes no cuesta nada:
//! solo cambia coeficientes. Lo único que da instrucciones es elevar al cuadrado. Al hacerlo se elige qué guardar:
//! de `a·r² + b·r + c·v + k` se guarda `(r + h)² + c'·v + k'`, completando el cuadrado con un desplazamiento de `r`
//! y dividiendo por `a`, que son cambios de variable invertibles. Así una recurrencia cuadrática de cualquier
//! número de operadores cuesta una instrucción por cuadrado. Si falta un inverso (módulo compuesto) se guarda la
//! forma sin normalizar y sale una instrucción más.
use crate::code::{Emit, Ins, K, blocks};

/// Módulo máximo: con restos en [0, 2p), `q² + c·v + k` se queda por debajo de 2^31.
pub const MAX: u32 = 18_900;

const NONE: u32 = u32::MAX;
const TERMS: usize = 6;

/// `Σ coeficiente·símbolo + k`, sin coeficientes nulos.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Form {
    n: usize,
    t: [(u32, u32); TERMS],
    k: u32,
}

impl Form {
    pub fn constant(k: u32) -> Form {
        Form { n: 0, t: [(0, 0); TERMS], k }
    }

    fn of(sym: u32, coef: u32, k: u32) -> Form {
        let mut f = Form::constant(k);
        f.t[0] = (sym, coef);
        f.n = 1;
        f
    }

    fn terms(&self) -> &[(u32, u32)] {
        &self.t[..self.n]
    }

    fn coef(&self, sym: u32) -> u32 {
        self.terms().iter().find(|t| t.0 == sym).map_or(0, |t| t.1)
    }
}

struct Sym {
    /// Registro, que guarda el valor más `off`. `NONE` si es el cuadrado de `of`, aún sin calcular.
    reg: u32,
    off: u32,
    /// Instrucción que lo escribe, mientras nadie lo haya leído: todavía se puede cambiar `off`.
    def: u32,
    /// Símbolo del que es cuadrado, o su propio cuadrado pendiente.
    of: u32,
    /// Forma equivalente sobre símbolos más nuevos.
    sub: Option<Form>,
}

pub struct Zp {
    p: u32,
    half: Option<u32>,
    syms: Vec<Sym>,
}

impl Zp {
    pub fn new(p: u32) -> Zp {
        let mut z = Zp { p, half: None, syms: Vec::new() };
        z.half = z.inverse(2 % p);
        z
    }

    fn times(&self, a: u32, b: u32) -> u32 {
        a * b % self.p // los dos son menores que MAX
    }

    fn plus(&self, a: u32, b: u32) -> u32 {
        (a + b) % self.p
    }

    fn minus(&self, a: u32, b: u32) -> u32 {
        (a + self.p - b) % self.p
    }

    fn inverse(&self, a: u32) -> Option<u32> {
        let (mut r, mut s) = ((self.p as i32, a as i32), (0i32, 1i32));
        while r.1 != 0 {
            let q = r.0 / r.1;
            (r, s) = ((r.1, r.0 - q * r.1), (s.1, s.0 - q * s.1));
        }
        (r.0 == 1).then(|| s.0.rem_euclid(self.p as i32) as u32)
    }

    fn symbol(&mut self, reg: u32, def: u32, of: u32) -> u32 {
        self.syms.push(Sym { reg, off: 0, def, of, sub: None });
        self.syms.len() as u32 - 1
    }

    /// Valor que ya está en un registro, en [0, 2p).
    pub fn input(&mut self, reg: u32) -> Form {
        Form::of(self.symbol(reg, NONE, NONE), 1, 0)
    }

    pub fn scale(&self, mut f: Form, c: u32) -> Form {
        let mut n = 0;
        for i in 0..f.n {
            let (s, a) = f.t[i];
            let a = self.times(a, c);
            if a != 0 {
                f.t[n] = (s, a);
                n += 1;
            }
        }
        f.n = n;
        f.k = self.times(f.k, c);
        f
    }

    /// `f + c·g`, o nada si no caben los términos.
    fn sum(&self, mut f: Form, g: &Form, c: u32) -> Option<Form> {
        for &(s, b) in g.terms() {
            let b = self.times(b, c);
            match f.t[..f.n].iter().position(|t| t.0 == s) {
                Some(i) => {
                    f.t[i].1 = self.plus(f.t[i].1, b);
                    if f.t[i].1 == 0 {
                        f.n -= 1;
                        f.t[i] = f.t[f.n];
                    }
                }
                None if b == 0 => {}
                None => {
                    *f.t.get_mut(f.n)? = (s, b);
                    f.n += 1;
                }
            }
        }
        f.k = self.plus(f.k, self.times(g.k, c));
        Some(f)
    }

    /// Cambia los símbolos sustituidos por sus formas nuevas. Cada una es posterior a la que sustituye, así que acaba.
    fn resolve(&self, mut f: Form) -> Form {
        let mut i = 0;
        while i < f.n {
            let (s, c) = f.t[i];
            if let Some(g) = &self.syms[s as usize].sub {
                let mut rest = f;
                rest.n -= 1;
                rest.t[i] = rest.t[rest.n];
                // Si no caben se deja como está: el registro viejo (o el cuadrado) sigue valiendo.
                if let Some(new) = self.sum(rest, g, c) {
                    (f, i) = (new, 0);
                    continue;
                }
            }
            i += 1;
        }
        f
    }

    pub fn add(&mut self, f: Form, g: Form, e: &mut Emit) -> Form {
        let (f, g) = (self.resolve(f), self.resolve(g));
        if let Some(s) = self.sum(f, &g, 1) {
            return s;
        }
        let (f, g) = (self.single(f, e), self.single(g, e));
        self.sum(f, &g, 1).expect("dos términos caben")
    }

    pub fn mul(&mut self, f: Form, g: Form, same: bool, e: &mut Emit) -> Form {
        let (f, g) = (self.resolve(f), self.resolve(g));
        match (f.n, g.n) {
            (0, _) => self.scale(g, f.k),
            (_, 0) => self.scale(f, g.k),
            _ if same || f == g => self.square(f, e),
            _ => {
                // 4fg = (f+g)² - (f-g)². Quien llama se asegura de que `p` es impar.
                let (f, g) = (self.single(f, e), self.single(g, e));
                let minus = self.scale(g, self.p - 1);
                let (s, d) = (self.add(f, g, e), self.add(f, minus, e));
                let (s, d) = (self.square(s, e), self.square(d, e));
                let half = self.half.expect("módulo impar");
                let quarter = self.times(half, half);
                let (s, d) = (self.scale(s, quarter), self.scale(d, self.p - quarter));
                self.add(s, d, e)
            }
        }
    }

    fn square(&mut self, f: Form, e: &mut Emit) -> Form {
        let f = self.single(f, e);
        let Some(&(r, a)) = f.terms().first() else { return Form::constant(self.times(f.k, f.k)) };
        if self.syms[r as usize].of == NONE {
            self.syms[r as usize].of = self.symbol(NONE, NONE, r);
        }
        let mut s = Form::of(self.syms[r as usize].of, self.times(a, a), self.times(f.k, f.k));
        let b = self.times(2 % self.p, self.times(a, f.k));
        if b != 0 {
            s = self.sum(s, &Form::of(r, b, 0), 1).expect("dos términos caben");
        }
        self.resolve(s)
    }

    /// Registro de un símbolo para leerlo: desde ahora su desplazamiento es fijo.
    fn read(&mut self, s: u32) -> u32 {
        self.syms[s as usize].def = NONE;
        self.syms[s as usize].reg
    }

    /// Símbolo nuevo con `c0·v0 + c1·v1 + k`.
    fn lin(&mut self, (v0, c0): (u32, u32), (v1, c1): (u32, u32), k: u32, e: &mut Emit) -> u32 {
        let (o0, o1) = (self.syms[v0 as usize].off, self.syms[v1 as usize].off);
        let k = self.minus(self.minus(k, self.times(c0, o0)), self.times(c1, o1));
        let (r0, r1) = (self.read(v0), self.read(v1));
        self.put(K::Lin, &[r0, r1], &[c1, k, self.p, barrett(self.p), c0], e)
    }

    fn put(&mut self, op: K, s: &[u32], k: &[u32], e: &mut Emit) -> u32 {
        let reg = e.put(op, s, k);
        self.symbol(reg, e.out.len() as u32 - 1, NONE)
    }

    /// Deja la forma con un solo término y en un registro (o constante).
    fn single(&mut self, f: Form, e: &mut Emit) -> Form {
        let mut f = self.resolve(f);
        loop {
            let square = f.terms().iter().copied().find(|t| self.syms[t.0 as usize].reg == NONE);
            let Some((s, a)) = square else {
                if f.n <= 1 {
                    return f;
                }
                f = self.merge(f, 0, 1, e);
                continue;
            };
            let r = self.syms[s as usize].of;
            // Los demás términos, salvo el propio `r`, tienen que quedar en uno solo.
            let rest: Vec<usize> = (0..f.n).filter(|&i| f.t[i].0 != s && f.t[i].0 != r).collect();
            if let Some(&i) = rest.iter().find(|&&i| self.syms[f.t[i].0 as usize].reg == NONE) {
                // Otro cuadrado: primero ese, solo.
                let other = f.t[i].0;
                self.quad(other, Form::of(other, 1, 0), e);
                f = self.resolve(f);
                continue;
            }
            if rest.len() > 1 {
                f = self.merge(f, rest[0], rest[1], e);
                continue;
            }
            f = match self.inverse(a) {
                Some(i) if f.coef(r) == 0 || self.half.is_some() => {
                    let u = self.quad(s, self.scale(f, i), e);
                    return Form::of(u, a, 0);
                }
                _ => {
                    self.quad(s, Form::of(s, 1, 0), e);
                    self.resolve(f)
                }
            };
        }
    }

    /// Junta los términos `i` y `j`, que están en registros, en uno nuevo que sustituye al primero.
    fn merge(&mut self, mut f: Form, i: usize, j: usize, e: &mut Emit) -> Form {
        let (mut a, mut b) = (f.t[i], f.t[j]);
        if self.inverse(a.1).is_none() {
            std::mem::swap(&mut a, &mut b);
        }
        let inverse = self.inverse(a.1);
        // Si no queda nada más, la constante va dentro.
        let k = if f.n == 2 { f.k } else { 0 };
        let (scale, unit) = (inverse.map_or(1, |_| a.1), inverse.unwrap_or(1));
        let (c1, k1) = (self.times(b.1, unit), self.times(k, unit));
        let u = self.lin((a.0, self.times(a.1, unit)), (b.0, c1), k1, e);
        if inverse.is_some() {
            let mut g = Form::of(u, 1, self.minus(0, k1));
            g = self.sum(g, &Form::of(b.0, self.minus(0, c1), 0), 1).expect("dos términos caben");
            self.syms[a.0 as usize].sub = Some(g);
        }
        f.t[i] = (u, scale);
        f.n -= 1;
        f.t[j] = f.t[f.n];
        f.k = self.minus(f.k, k);
        f
    }

    /// Calcula `s + b·r + c·v + k`, con `s = r²` pendiente. El símbolo nuevo sustituye a `s`.
    fn quad(&mut self, s: u32, f: Form, e: &mut Emit) -> u32 {
        let mut r = self.syms[s as usize].of;
        let b = f.coef(r);
        let (v, c) = f.terms().iter().copied().find(|t| t.0 != s && t.0 != r).unwrap_or((r, 0));
        // El registro tiene que guardar r + h. Si `b` es 0 y no hay mitad, `h` es 0.
        let h = if b == 0 { 0 } else { self.times(b, self.half.expect("comprobado al llamar")) };
        let off = self.syms[r as usize].off;
        if off != h {
            let def = self.syms[r as usize].def;
            if def != NONE {
                let ins: &mut Ins = &mut e.out[def as usize];
                ins.k[1] = self.plus(ins.k[1], self.minus(h, off));
                self.syms[r as usize].off = h;
            } else {
                let moved = self.lin((r, 1), (r, 0), h, e);
                self.syms[moved as usize].off = h;
                self.syms[moved as usize].of = s;
                self.syms[s as usize].of = moved;
                self.syms[r as usize].of = NONE;
                self.syms[r as usize].sub = Some(Form::of(moved, 1, 0));
                r = moved;
            }
        }
        let k = self.minus(f.k, self.times(h, h));
        let k = self.minus(k, self.times(c, self.syms[v as usize].off));
        let (q, w) = (self.read(r), self.read(v));
        let u = self.put(K::Quad, &[w, q], &[c, k, self.p, barrett(self.p)], e);
        let mut g = Form::of(u, 1, self.minus(0, f.k));
        for (t, c) in [(r, b), (v, c)] {
            g = self.sum(g, &Form::of(t, self.minus(0, c), 0), 1).expect("tres términos caben");
        }
        self.syms[s as usize].sub = Some(g);
        u
    }

    /// Registro f64 con el resto exacto.
    pub fn exact(&mut self, f: Form, e: &mut Emit) -> u32 {
        let f = self.single(f, e);
        let reg = match f.terms().first() {
            Some(&(s, a)) if a == 1 && f.k == self.syms[s as usize].off => self.read(s),
            Some(&(s, a)) => {
                let u = self.lin((s, a), (s, 0), f.k, e);
                self.read(u)
            }
            // Una constante: `0·x + k` necesita algún registro que leer.
            None => e.put(K::FillZ, &[], &[f.k]),
        };
        e.put(K::FromZ, &[reg], &[self.p])
    }
}

/// `floor(2^31 / p)`: el cociente que sale se queda corto en uno como mucho.
fn barrett(p: u32) -> u32 {
    (1 << 31) / p
}

/// `t` reducido a [0, 2p), con t < 2^31.
#[cfg(target_arch = "aarch64")]
mod lanes {
    use std::arch::aarch64::*;

    #[derive(Clone, Copy)]
    pub struct V(uint32x4_t);
    pub const WIDTH: usize = 4;

    // SAFETY (todo el módulo): NEON está siempre en aarch64, y las lecturas y escrituras son de trozos con tamaño.
    #[inline(always)]
    pub fn splat(v: u32) -> V {
        unsafe { V(vdupq_n_u32(v)) }
    }
    #[inline(always)]
    pub fn load(m: &[u32; WIDTH]) -> V {
        unsafe { V(vld1q_u32(m.as_ptr())) }
    }
    #[inline(always)]
    pub fn store(m: &mut [u32; WIDTH], v: V) {
        unsafe { vst1q_u32(m.as_mut_ptr(), v.0) }
    }
    /// `a + b·c`
    #[inline(always)]
    pub fn mla(a: V, b: V, c: V) -> V {
        unsafe { V(vmlaq_u32(a.0, b.0, c.0)) }
    }
    #[inline(always)]
    pub fn reduce(t: V, p: V, m: V) -> V {
        unsafe {
            let q = vqdmulhq_s32(vreinterpretq_s32_u32(t.0), vreinterpretq_s32_u32(m.0));
            V(vmlsq_u32(t.0, vreinterpretq_u32_s32(q), p.0))
        }
    }
}

#[cfg(not(target_arch = "aarch64"))]
mod lanes {
    pub type V = u32;
    pub const WIDTH: usize = 1;

    pub fn splat(v: u32) -> V {
        v
    }
    pub fn load(m: &[u32; WIDTH]) -> V {
        m[0]
    }
    pub fn store(m: &mut [u32; WIDTH], v: V) {
        m[0] = v;
    }
    pub fn mla(a: V, b: V, c: V) -> V {
        a.wrapping_add(b.wrapping_mul(c))
    }
    pub fn reduce(t: V, p: V, m: V) -> V {
        t - ((t as u64 * m as u64) >> 31) as u32 * p
    }
}

/// Carriles que se llevan a la vez: varios vectores, para que el bucle no cueste.
const BLOCK: usize = 32;
type Block = [u32; BLOCK];

/// `Lin`, `Quad` y `Quad4` (véase [`K`]). `k` es `[c, k, p, barrett, ...]`.
pub fn run(op: K, z: &mut [u32], dim: (usize, usize), d: u32, s: [u32; 6], k: [u32; 10]) {
    use lanes::{V, mla, reduce, splat};
    let c = k.map(splat);
    let s = [s[0], s[1]];
    // Con las constantes que empiezan en `i`: x·c + q² + k.
    let quad = |i: usize| move |x: V, q: V| reduce(mla(mla(c[i + 1], q, q), x, c[i]), c[2], c[3]);
    match op {
        K::Lin => {
            blocks(z, dim, [d], s, |[x, y]| [each(x, &y, |x, y| reduce(mla(mla(c[1], x, c[4]), y, c[0]), c[2], c[3]))])
        }
        K::Quad => blocks(z, dim, [d], s, |[x, y]| [each(x, &y, quad(0))]),
        _ => blocks(z, dim, s, s, |[mut x, mut y]| {
            x = each(x, &y, quad(0));
            y = each(y, &x, quad(4));
            x = each(x, &y, quad(6));
            y = each(y, &x, quad(8));
            [x, y]
        }),
    }
}

#[inline(always)]
fn each(mut x: Block, y: &Block, f: impl Fn(lanes::V, lanes::V) -> lanes::V) -> Block {
    for (x, y) in x.as_chunks_mut().0.iter_mut().zip(y.as_chunks().0) {
        let v = f(lanes::load(x), lanes::load(y));
        lanes::store(x, v);
    }
    x
}
