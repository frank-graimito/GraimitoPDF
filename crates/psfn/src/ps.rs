//! Tipo 4: analizador e intérprete de referencia.
use gr_base::{Error, Result};

/// Tope de la pila (ISO 32000, anexo C).
pub const MAX_STACK: usize = 100;

/// Operadores que calculan un valor a partir de uno o dos.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Prim {
    // Un operando.
    Abs,
    Neg,
    Ceil,
    Floor,
    Round,
    Trunc,
    Sqrt,
    Sin,
    Cos,
    Ln,
    Log,
    Cvi,
    Cvr,
    Not,
    // Dos operandos.
    Add,
    Sub,
    Mul,
    Div,
    Idiv,
    Mod,
    Atan,
    Exp,
    And,
    Or,
    Xor,
    Shift,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Prim {
    pub fn unary(self) -> bool {
        self as u8 <= Prim::Not as u8
    }
}

/// Programa plano: los procedimientos son saltos relativos, así que un trozo no depende de dónde esté y anidar
/// no gasta pila del proceso.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Op {
    Int(i32),
    /// Bits de un f64.
    Real(u64),
    Bool(bool),
    Prim(Prim),
    Pop,
    Exch,
    Dup,
    Copy,
    Index,
    Roll,
    /// Saca un booleano y, si es falso, salta ese número de instrucciones contando desde la siguiente.
    Jz(u32),
    Jmp(u32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Value {
    Int(i32),
    Real(f64),
    Bool(bool),
}

pub struct Program {
    pub code: Vec<Op>,
    /// Final de cada `if` o `ifelse` que no está dentro de otro.
    pub units: Vec<u32>,
}

impl std::fmt::Debug for Program {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} instrucciones", self.code.len())
    }
}

/// Nombre de hasta 8 letras metido en un entero, para compararlo de una vez.
const fn name(s: &[u8]) -> u64 {
    let (mut k, mut i) = (0, 0);
    while i < s.len() {
        k = k << 8 | s[i] as u64;
        i += 1;
    }
    k
}

const OPERATORS: [(&[u8], Op); 40] = {
    use Op::Prim as P;
    [
        (b"abs", P(Prim::Abs)),
        (b"add", P(Prim::Add)),
        (b"and", P(Prim::And)),
        (b"atan", P(Prim::Atan)),
        (b"bitshift", P(Prim::Shift)),
        (b"ceiling", P(Prim::Ceil)),
        (b"copy", Op::Copy),
        (b"cos", P(Prim::Cos)),
        (b"cvi", P(Prim::Cvi)),
        (b"cvr", P(Prim::Cvr)),
        (b"div", P(Prim::Div)),
        (b"dup", Op::Dup),
        (b"eq", P(Prim::Eq)),
        (b"exch", Op::Exch),
        (b"exp", P(Prim::Exp)),
        (b"false", Op::Bool(false)),
        (b"floor", P(Prim::Floor)),
        (b"ge", P(Prim::Ge)),
        (b"gt", P(Prim::Gt)),
        (b"idiv", P(Prim::Idiv)),
        (b"index", Op::Index),
        (b"le", P(Prim::Le)),
        (b"ln", P(Prim::Ln)),
        (b"log", P(Prim::Log)),
        (b"lt", P(Prim::Lt)),
        (b"mod", P(Prim::Mod)),
        (b"mul", P(Prim::Mul)),
        (b"ne", P(Prim::Ne)),
        (b"neg", P(Prim::Neg)),
        (b"not", P(Prim::Not)),
        (b"or", P(Prim::Or)),
        (b"pop", Op::Pop),
        (b"roll", Op::Roll),
        (b"round", P(Prim::Round)),
        (b"sin", P(Prim::Sin)),
        (b"sqrt", P(Prim::Sqrt)),
        (b"sub", P(Prim::Sub)),
        (b"true", Op::Bool(true)),
        (b"truncate", P(Prim::Trunc)),
        (b"xor", P(Prim::Xor)),
    ]
};

const fn slot(key: u64) -> usize {
    (key.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as usize
}

/// Los operadores por su huella, con los choques en el hueco siguiente.
static TABLE: [(u64, Op); 256] = {
    let (mut t, mut i) = ([(0, Op::Pop); 256], 0);
    while i < OPERATORS.len() {
        let key = name(OPERATORS[i].0);
        let mut at = slot(key);
        while t[at].0 != 0 {
            at = (at + 1) % 256;
        }
        t[at] = (key, OPERATORS[i].1);
        i += 1;
    }
    t
};

fn operator(tok: &[u8]) -> Result<Op> {
    let key = if tok.len() <= 8 { name(tok) } else { 0 };
    let mut at = slot(key);
    while key != 0 && TABLE[at].0 != 0 {
        if TABLE[at].0 == key {
            return Ok(TABLE[at].1);
        }
        at = (at + 1) % 256;
    }
    Err(Error::Syntax("operador desconocido en una función"))
}

/// Entero si cabe en 32 bits; si no, real (PLRM §3.2.2).
fn number(tok: &[u8]) -> Result<Op> {
    let digits = tok.strip_prefix(b"-").or(tok.strip_prefix(b"+")).unwrap_or(tok);
    if digits.len() <= 9 && !digits.is_empty() && digits.iter().all(u8::is_ascii_digit) {
        let v = digits.iter().fold(0, |v, d| v * 10 + (d - b'0') as i32);
        return Ok(Op::Int(if tok[0] == b'-' { -v } else { v }));
    }
    let bad = Error::Syntax("número en una función");
    // `parse` acepta además «inf» y «nan», que no son números de PostScript.
    if !digits.iter().all(|c| matches!(c, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')) {
        return Err(bad);
    }
    let s = std::str::from_utf8(tok).map_err(|_| bad.clone())?;
    match s.parse::<i32>() {
        Ok(v) => Ok(Op::Int(v)),
        Err(_) => Ok(Op::Real(s.parse::<f64>().map_err(|_| bad)?.to_bits())),
    }
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\n' | b'\r' | b'\t' | 0 | 12)
}

/// Siguiente elemento desde `*i`; vacío al acabar.
fn token<'a>(src: &'a [u8], i: &mut usize) -> &'a [u8] {
    loop {
        match src.get(*i) {
            Some(b'%') => *i += src[*i..].iter().position(|c| matches!(c, b'\n' | b'\r')).unwrap_or(src.len() - *i),
            Some(&c) if is_space(c) => *i += 1,
            _ => break,
        }
    }
    let start = *i;
    if matches!(src.get(start), Some(b'{' | b'}')) {
        *i += 1;
    } else {
        while src.get(*i).is_some_and(|&c| !is_space(c) && !matches!(c, b'{' | b'}' | b'%')) {
            *i += 1;
        }
    }
    &src[start..*i]
}

impl Program {
    pub fn parse(src: &[u8]) -> Result<Program> {
        let bad = Error::Syntax("llaves de una función");
        let mut i = 0;
        if token(src, &mut i) != b"{" {
            return Err(bad);
        }
        let mut code = Vec::new();
        code.try_reserve(src.len() / 4).map_err(|_| Error::Limit("memoria"))?;
        let mut units = Vec::new();
        // Por procedimiento abierto: dónde está su salto y si es el segundo de un `ifelse`.
        let mut open: Vec<(usize, bool)> = Vec::new();
        loop {
            let tok = token(src, &mut i);
            match tok.first() {
                None => return Err(bad),
                Some(b'{') => {
                    open.push((code.len(), false));
                    code.push(Op::Jz(0));
                }
                Some(b'}') => {
                    let Some((at, second)) = open.pop() else { break };
                    match token(src, &mut i) {
                        b"{" if !second => {
                            code.push(Op::Jmp(0));
                            code[at] = Op::Jz((code.len() - at - 1) as u32);
                            open.push((code.len() - 1, true));
                            continue;
                        }
                        b"if" if !second => code[at] = Op::Jz((code.len() - at - 1) as u32),
                        b"ifelse" if second => code[at] = Op::Jmp((code.len() - at - 1) as u32),
                        _ => return Err(Error::Syntax("procedimiento sin if ni ifelse")),
                    }
                    if open.is_empty() {
                        units.push(code.len() as u32);
                    }
                }
                Some(b'0'..=b'9' | b'+' | b'-' | b'.') => code.push(number(tok)?),
                _ => code.push(operator(tok)?),
            }
            if code.len() > u32::MAX as usize / 2 {
                return Err(Error::Limit("programa de una función"));
            }
        }
        Ok(Program { code, units })
    }

    /// Intérprete de referencia: una pila de valores con tipo y las instrucciones una a una.
    pub fn eval(&self, input: &[f64], out: &mut [f64]) -> Result<()> {
        let mut s = Stack { v: [Value::Int(0); MAX_STACK], n: 0 };
        for &x in input {
            s.push(Value::Real(x))?;
        }
        let mut pc = 0;
        while let Some(&op) = self.code.get(pc) {
            pc += 1;
            match op {
                Op::Int(v) => s.push(Value::Int(v))?,
                Op::Real(v) => s.push(Value::Real(f64::from_bits(v)))?,
                Op::Bool(v) => s.push(Value::Bool(v))?,
                Op::Prim(p) => {
                    let b = s.pop()?;
                    let v = if p.unary() { unary(p, b)? } else { binary(p, s.pop()?, b)? };
                    s.push(v)?;
                }
                Op::Pop => drop(s.pop()?),
                Op::Exch => s.top(2)?.swap(0, 1),
                Op::Dup => {
                    let v = s.top(1)?[0];
                    s.push(v)?;
                }
                Op::Copy => {
                    let n = s.count()?;
                    s.top(n)?;
                    for _ in 0..n {
                        let v = s.top(n)?[0];
                        s.push(v)?;
                    }
                }
                Op::Index => {
                    let n = s.count()?;
                    let v = s.top(n + 1)?[0];
                    s.push(v)?;
                }
                Op::Roll => {
                    let Value::Int(j) = s.pop()? else { return Err(TYPE) };
                    let n = s.count()?;
                    if n > 0 {
                        s.top(n)?.rotate_right(j.rem_euclid(n as i32) as usize);
                    }
                }
                Op::Jz(k) => match s.pop()? {
                    Value::Bool(true) => {}
                    Value::Bool(false) => pc += k as usize,
                    _ => return Err(TYPE),
                },
                Op::Jmp(k) => pc += k as usize,
            }
        }
        let top = s.top(out.len())?;
        for (o, v) in out.iter_mut().zip(top) {
            *o = real(*v)?;
        }
        Ok(())
    }
}

const TYPE: Error = Error::Syntax("tipo de operando en una función");

struct Stack {
    v: [Value; MAX_STACK],
    n: usize,
}

impl Stack {
    fn push(&mut self, v: Value) -> Result<()> {
        *self.v.get_mut(self.n).ok_or(Error::Limit("pila de una función"))? = v;
        self.n += 1;
        Ok(())
    }

    fn pop(&mut self) -> Result<Value> {
        let v = self.top(1)?[0];
        self.n -= 1;
        Ok(v)
    }

    /// Los `n` de arriba, el más hondo primero.
    fn top(&mut self, n: usize) -> Result<&mut [Value]> {
        let from = self.n.checked_sub(n).ok_or(Error::Syntax("pila vacía en una función"))?;
        Ok(&mut self.v[from..self.n])
    }

    fn count(&mut self) -> Result<usize> {
        match self.pop()? {
            Value::Int(n) => usize::try_from(n).map_err(|_| Error::Syntax("cuenta negativa en una función")),
            _ => Err(TYPE),
        }
    }
}

fn real(v: Value) -> Result<f64> {
    match v {
        Value::Int(v) => Ok(v as f64),
        Value::Real(v) => Ok(v),
        Value::Bool(_) => Err(TYPE),
    }
}

/// Resultado entero, o real si no cabe en 32 bits (PLRM: `add`, `sub`, `mul`, `neg`, `abs`).
fn int(v: i64) -> Value {
    i32::try_from(v).map_or(Value::Real(v as f64), Value::Int)
}

pub fn unary(p: Prim, a: Value) -> Result<Value> {
    use Value::*;
    Ok(match (p, a) {
        (Prim::Not, Bool(a)) => Bool(!a),
        (Prim::Not, Int(a)) => Int(!a),
        (Prim::Not, _) => return Err(TYPE),
        (Prim::Abs, Int(a)) => int((a as i64).abs()),
        (Prim::Neg, Int(a)) => int(-(a as i64)),
        (Prim::Ceil | Prim::Floor | Prim::Round | Prim::Trunc | Prim::Cvi, Int(a)) => Int(a),
        (Prim::Cvi, Real(a)) => Int(a as i32), // trunca y satura; NaN da 0
        _ => Real(math1(p, real(a)?)),
    })
}

pub fn binary(p: Prim, a: Value, b: Value) -> Result<Value> {
    use Value::*;
    Ok(match (p, a, b) {
        (Prim::Add, Int(a), Int(b)) => int(a as i64 + b as i64),
        (Prim::Sub, Int(a), Int(b)) => int(a as i64 - b as i64),
        (Prim::Mul, Int(a), Int(b)) => int(a as i64 * b as i64),
        (Prim::Idiv, Int(a), Int(b)) => Int(if b == 0 { 0 } else { a.saturating_div(b) }),
        (Prim::Mod, Int(a), Int(b)) => Int(if b == 0 { 0 } else { a.wrapping_rem(b) }),
        (Prim::And, Int(a), Int(b)) => Int(a & b),
        (Prim::Or, Int(a), Int(b)) => Int(a | b),
        (Prim::Xor, Int(a), Int(b)) => Int(a ^ b),
        (Prim::And, Bool(a), Bool(b)) => Bool(a & b),
        (Prim::Or, Bool(a), Bool(b)) => Bool(a | b),
        (Prim::Xor, Bool(a), Bool(b)) => Bool(a ^ b),
        (Prim::Shift, Int(a), Int(s)) => Int(shift(a, s)),
        (Prim::Idiv | Prim::Mod | Prim::And | Prim::Or | Prim::Xor | Prim::Shift, ..) => return Err(TYPE),
        // De tipos distintos nunca son iguales, sin error.
        (Prim::Eq | Prim::Ne, Bool(a), Bool(b)) => Bool((a == b) == (p == Prim::Eq)),
        (Prim::Eq | Prim::Ne, Bool(_), _) | (Prim::Eq | Prim::Ne, _, Bool(_)) => Bool(p == Prim::Ne),
        _ => {
            let (a, b) = (real(a)?, real(b)?);
            match p {
                Prim::Eq => Bool(a == b),
                Prim::Ne => Bool(a != b),
                // `ge` es «no `lt`» también con NaN: PostScript no los tiene y así las dos formas valen lo mismo.
                Prim::Lt => Bool(a < b),
                Prim::Ge => Bool(!matches!(a.partial_cmp(&b), Some(std::cmp::Ordering::Less))),
                Prim::Gt => Bool(b < a),
                Prim::Le => Bool(!matches!(b.partial_cmp(&a), Some(std::cmp::Ordering::Less))),
                _ => Real(math2(p, a, b)),
            }
        }
    })
}

/// Hacia la izquierda si `s > 0`. Hacia la derecha entran ceros (PLRM solo define el caso positivo).
pub fn shift(a: i32, s: i32) -> i32 {
    let a = a as u32;
    (if s >= 0 { a.checked_shl(s as u32) } else { a.checked_shr(s.unsigned_abs()) }).unwrap_or(0) as i32
}

/// Aritmética real de un operando. La comparte el código vectorial: de aquí sale que den los mismos bits.
///
/// En todo el módulo **el signo del cero no se puede observar** (se quita en `div`, `atan`, `exp` y al salir), y
/// por eso `a b sub neg` es exactamente `b a sub`.
#[inline(always)]
pub fn math1(p: Prim, a: f64) -> f64 {
    match p {
        Prim::Abs => a.abs(),
        Prim::Neg => -a,
        Prim::Ceil => a.ceil(),
        Prim::Floor => a.floor(),
        // Al entero más cercano y, a media distancia, al mayor. Sumar 0,5 antes redondearía mal cerca de 0,5.
        Prim::Round => {
            let f = a.floor();
            if a - f >= 0.5 { f + 1.0 } else { f }
        }
        Prim::Trunc => a.trunc(),
        Prim::Sqrt => a.sqrt(),
        Prim::Sin => sin_deg::<0>(reduce(a)),
        Prim::Cos => sin_deg::<1>(reduce(a)),
        Prim::Ln => a.ln(),
        Prim::Log => a.log10(),
        _ => a,
    }
}

#[inline(always)]
pub fn math2(p: Prim, a: f64, b: f64) -> f64 {
    match p {
        Prim::Add => a + b,
        Prim::Sub => a - b,
        Prim::Mul => a * b,
        Prim::Div => a / (b + 0.0),
        Prim::Exp => (a + 0.0).powf(b),
        // En grados, de 0 a 360 sin llegar.
        Prim::Atan => {
            let d = (a + 0.0).atan2(b + 0.0).to_degrees();
            let d = if d < 0.0 { d + 360.0 } else { d };
            if d >= 360.0 { 0.0 } else { d }
        }
        _ => a,
    }
}

/// A partir de aquí la resta de `sin_deg` ya no sería exacta.
pub const BIG_ANGLE: f64 = (1u64 << 51) as f64;

#[inline(always)]
fn reduce(a: f64) -> f64 {
    if a.abs() < BIG_ANGLE { a } else { a % 360.0 }
}

/// Seno de `x` grados más `QUARTER` (0 o 1) cuartos de vuelta, con |x| < `BIG_ANGLE`. Se reduce en grados, donde la
/// resta es exacta, a r en ±90° y sigue con un solo polinomio r·P(r²) minimax (error relativo 3e-19, algoritmo de Remez
/// propio). El último coeficiente lleva 2e-16 de más en 90° para que, con el recorte, el seno de 90° sea 1 justo.
/// Sin ramas para que se vectorice.
#[inline(always)]
pub fn sin_deg<const QUARTER: u64>(x: f64) -> f64 {
    let quarter = QUARTER as f64;
    const P: [f64; 9] = [
        0.017453292519943295,
        -8.86096155701298e-07,
        1.3496016231632281e-11,
        -9.78838486158418e-17,
        4.141267415178486e-22,
        -1.1468201048813836e-27,
        2.2393530017520094e-33,
        -3.246532113673104e-39,
        3.5201668898217416e-45,
    ];
    // Sumar 1,5·2^52 redondea al entero más próximo y deja su paridad en el último bit.
    const ROUND: f64 = (3u64 << 51) as f64;
    let q = (x * (1.0 / 180.0) - 0.5 * quarter) + ROUND;
    let r = (x - (q - ROUND) * 180.0) - 90.0 * quarter;
    let w = r * r;
    let p = P[4] + w * (P[5] + w * (P[6] + w * (P[7] + w * P[8])));
    let v = r * P[0] + (r * w) * (P[1] + w * (P[2] + w * (P[3] + w * p)));
    let odd = q.to_bits() ^ QUARTER;
    f64::from_bits(v.clamp(-1.0, 1.0).to_bits() ^ odd << 63)
}
