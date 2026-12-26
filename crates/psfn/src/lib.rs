//! Funciones PDF 0, 2, 3 y 4 (ISO 32000 §7.10): intérprete de referencia y compilador vectorial.
//!
//! - [`Function::eval`] evalúa un punto. Para el tipo 4 es un intérprete de pila en f64: la referencia.
//! - [`Function::compile`] da un [`Compiled`] que evalúa columnas de puntos y devuelve **los mismos bits**.
//!
//! Errores de valor (dividir por cero, raíz de un negativo, `cvi` fuera de rango): PLRM manda un error, pero un
//! píxel malo no puede dejar sin dibujar el resto, así que valen lo que en IEEE 754 (o saturan, si el resultado
//! es entero) y el recorte a `Range` los deja en un número. Los errores de tipo y de pila sí son `Err`.
mod code;
mod dag;
mod modp;
mod ps;

use gr_base::{Error, Result};
use std::sync::Arc;

pub type Interval = [f64; 2];

/// Diccionario de función ya leído. `range` vacío significa que no está (solo es obligatorio en los tipos 0 y 4);
/// `encode` y `decode` vacíos, que valen lo que dice la norma por omisión.
#[derive(Debug, Clone)]
pub enum FnSpec {
    /// Tipo 0. `samples` es el flujo ya descomprimido.
    Sampled {
        domain: Vec<Interval>,
        range: Vec<Interval>,
        size: Vec<u32>,
        bits: u8,
        encode: Vec<Interval>,
        decode: Vec<Interval>,
        samples: Vec<u8>,
    },
    /// Tipo 2.
    Exponential { domain: Vec<Interval>, range: Vec<Interval>, c0: Vec<f64>, c1: Vec<f64>, n: f64 },
    /// Tipo 3.
    Stitching {
        domain: Vec<Interval>,
        range: Vec<Interval>,
        functions: Vec<FnSpec>,
        bounds: Vec<f64>,
        encode: Vec<Interval>,
    },
    /// Tipo 4. `code` es el flujo ya descomprimido, con sus llaves.
    PostScript { domain: Vec<Interval>, range: Vec<Interval>, code: Vec<u8> },
}

/// Topes de entradas y salidas (DeviceN llega a 32 componentes) y de funciones anidadas.
const MAX_ARGS: usize = 64;
const MAX_NESTING: usize = 16;

#[derive(Debug)]
enum Kind {
    Sampled { size: Vec<u32>, bits: u32, encode: Vec<Interval>, decode: Vec<Interval>, samples: Vec<u8> },
    Exponential { c0: Vec<f64>, c1: Vec<f64>, n: f64 },
    Stitching { functions: Vec<Function>, bounds: Vec<f64>, encode: Vec<Interval> },
    PostScript(ps::Program),
}

#[derive(Debug)]
struct Inner {
    domain: Vec<Interval>,
    range: Vec<Interval>,
    outputs: usize,
    kind: Kind,
}

/// Función lista para evaluar. Clonarla es barato.
#[derive(Debug, Clone)]
pub struct Function(Arc<Inner>);

/// Recorte a un intervalo; NaN cae en el extremo inferior y `-0` sale como `+0`.
fn clip(v: f64, [lo, hi]: Interval) -> f64 {
    let v = if v > lo { v } else { lo };
    (if v < hi { v } else { hi }) + 0.0
}

/// Interpolación lineal de la norma. Con un intervalo de partida degenerado da el primer extremo.
fn remap(x: f64, [x0, x1]: Interval, [y0, y1]: Interval) -> f64 {
    if x1 == x0 { y0 } else { y0 + (x - x0) * (y1 - y0) / (x1 - x0) }
}

/// Muestra `i` de `bits` bits (1 a 32), la de más peso primero. Lo que falte del flujo vale 0.
fn sample(data: &[u8], i: u64, bits: u32) -> u32 {
    let at = i * bits as u64;
    let word = (0..5).fold(0u64, |w, k| w << 8 | data.get((at / 8) as usize + k).copied().unwrap_or(0) as u64);
    (word >> (40 - bits as u64 - at % 8) & ((1u64 << bits) - 1)) as u32
}

impl Function {
    pub fn parse(spec: &FnSpec) -> Result<Function> {
        Self::parse_at(spec, 0)
    }

    fn parse_at(spec: &FnSpec, depth: usize) -> Result<Function> {
        if depth > MAX_NESTING {
            return Err(Error::Limit("funciones anidadas"));
        }
        let or = |v: &[Interval], d: Vec<Interval>| if v.is_empty() { d } else { v.to_vec() };
        let (domain, range, outputs, kind) = match spec {
            FnSpec::Sampled { domain, range, size, bits, encode, decode, samples } => {
                let encode = or(encode, size.iter().map(|&s| [0.0, s as f64 - 1.0]).collect());
                let decode = or(decode, range.clone());
                let fits = size.iter().try_fold(range.len() as u64 * 32, |p, &s| p.checked_mul(s as u64));
                if size.len() != domain.len() || encode.len() < size.len() || decode.len() < range.len() {
                    return Err(Error::Syntax("tamaños de una función de tipo 0"));
                }
                if !(1..=32).contains(bits) || range.is_empty() || fits.is_none_or(|p| p == 0) {
                    return Err(Error::Syntax("función de tipo 0"));
                }
                if size.len() > 16 {
                    return Err(Error::Limit("entradas de una función de tipo 0"));
                }
                let (size, samples) = (size.clone(), samples.clone());
                (domain, range, range.len(), Kind::Sampled { size, bits: *bits as u32, encode, decode, samples })
            }
            FnSpec::Exponential { domain, range, c0, c1, n } => {
                let c0 = if c0.is_empty() { vec![0.0] } else { c0.clone() };
                let c1 = if c1.is_empty() { vec![1.0] } else { c1.clone() };
                if domain.len() != 1 || c0.len() != c1.len() {
                    return Err(Error::Syntax("función de tipo 2"));
                }
                (domain, range, c0.len(), Kind::Exponential { c0, c1, n: *n })
            }
            FnSpec::Stitching { domain, range, functions, bounds, encode } => {
                let functions =
                    functions.iter().map(|f| Self::parse_at(f, depth + 1)).collect::<Result<Vec<Function>>>()?;
                let outputs = functions.first().map_or(0, |f| f.outputs());
                if domain.len() != 1
                    || bounds.len() + 1 != functions.len()
                    || encode.len() < functions.len()
                    || functions.iter().any(|f| f.inputs() != 1 || f.outputs() != outputs)
                {
                    return Err(Error::Syntax("función de tipo 3"));
                }
                let (bounds, encode) = (bounds.clone(), encode.clone());
                (domain, range, outputs, Kind::Stitching { functions, bounds, encode })
            }
            FnSpec::PostScript { domain, range, code } => {
                (domain, range, range.len(), Kind::PostScript(ps::Program::parse(code)?))
            }
        };
        if domain.is_empty() || outputs == 0 || (!range.is_empty() && range.len() != outputs) {
            return Err(Error::Syntax("Domain o Range de una función"));
        }
        if domain.len() > MAX_ARGS || outputs > MAX_ARGS {
            return Err(Error::Limit("argumentos de una función"));
        }
        if domain.iter().chain(range).flatten().any(|v| v.is_nan()) {
            return Err(Error::Syntax("intervalo de una función"));
        }
        Ok(Function(Arc::new(Inner { domain: domain.clone(), range: range.clone(), outputs, kind })))
    }

    /// Operaciones por punto. En una cosida contamos la búsqueda y la pieza
    /// más cara, pues solo se evalúa una de ellas.
    pub fn cost(&self) -> u64 {
        match &self.0.kind {
            Kind::PostScript(p) => p.code.len() as u64,
            Kind::Sampled { size, .. } => (1 << size.len()) * self.outputs() as u64,
            Kind::Stitching { functions, .. } => {
                functions.len() as u64 + functions.iter().map(Self::cost).max().unwrap_or(0)
            }
            Kind::Exponential { .. } => self.outputs() as u64,
        }
    }

    /// Memoria retenida por la función, sin contar sus referencias compartidas.
    pub fn bytes(&self) -> u64 {
        let f = &self.0;
        let extra = match &f.kind {
            Kind::PostScript(p) => p.code.capacity() * size_of::<ps::Op>() + p.units.capacity() * 4,
            Kind::Sampled { size, encode, decode, samples, .. } => {
                size.capacity() * 4 + (encode.capacity() + decode.capacity()) * 16 + samples.capacity()
            }
            Kind::Stitching { functions, bounds, encode } => {
                functions.capacity() * size_of::<Function>()
                    + bounds.capacity() * 8
                    + encode.capacity() * 16
                    + functions.iter().map(|f| f.bytes() as usize).sum::<usize>()
            }
            Kind::Exponential { c0, c1, .. } => (c0.capacity() + c1.capacity()) * 8,
        };
        (size_of::<Inner>() + 16 + (f.domain.capacity() + f.range.capacity()) * 16 + extra) as u64
    }

    pub fn inputs(&self) -> usize {
        self.0.domain.len()
    }

    pub fn outputs(&self) -> usize {
        self.0.outputs
    }

    /// Evalúa un punto. `input` y `out` tienen que medir justo [`inputs`](Self::inputs) y [`outputs`](Self::outputs).
    pub fn eval(&self, input: &[f64], out: &mut [f64]) -> Result<()> {
        let f = &*self.0;
        if input.len() != f.domain.len() || out.len() != f.outputs {
            return Err(Error::Syntax("número de argumentos de una función"));
        }
        // Con una sola entrada, que es lo corriente en un degradado, vaciar el hueco de las 64 costaba más que evaluar.
        let (one, mut many);
        let x = if let [v] = input {
            one = [clip(*v, f.domain[0])];
            &one[..]
        } else {
            many = [0.0; MAX_ARGS];
            for ((x, &v), &d) in many.iter_mut().zip(input).zip(&f.domain) {
                *x = clip(v, d);
            }
            &many[..input.len()]
        };
        match &f.kind {
            // La misma cuenta que abajo.
            Kind::Sampled { size, bits, encode, decode, samples } if size.len() == 1 => {
                let e = clip(remap(x[0], f.domain[0], encode[0]), [0.0, size[0] as f64 - 1.0]);
                let at = e as u32;
                let up = e - at as f64;
                let top = ((1u64 << bits) - 1) as f64;
                let row = |i: u32, j: usize| {
                    let i = i as u64 * f.outputs as u64 + j as u64;
                    if *bits == 8 {
                        samples.get(i as usize).copied().unwrap_or(0) as f64
                    } else {
                        sample(samples, i, *bits) as f64
                    }
                };
                for (j, (o, &d)) in out.iter_mut().zip(decode).enumerate() {
                    let mut v = 0.0;
                    if up != 1.0 {
                        v += (1.0 - up) * row(at, j);
                    }
                    if up != 0.0 {
                        v += up * row(at + 1, j);
                    }
                    *o = remap(v, [0.0, top], d);
                }
            }
            Kind::Sampled { size, bits, encode, decode, samples } => {
                let (mut at, mut frac) = ([0u32; 16], [0.0; 16]);
                for i in 0..size.len() {
                    let e = clip(remap(x[i], f.domain[i], encode[i]), [0.0, size[i] as f64 - 1.0]);
                    at[i] = e as u32;
                    frac[i] = e - at[i] as f64;
                }
                out.fill(0.0);
                // Las 2^m esquinas de la celda; las de peso 0 (incluidas las que se saldrían) no se leen.
                for corner in 0..1u32 << size.len() {
                    let (mut w, mut index, mut stride) = (1.0, 0u64, 1u64);
                    for i in 0..size.len() {
                        let up = corner >> i & 1;
                        w *= if up == 1 { frac[i] } else { 1.0 - frac[i] };
                        index += stride * (at[i] + up) as u64;
                        stride *= size[i] as u64;
                    }
                    if w != 0.0 {
                        for (j, o) in out.iter_mut().enumerate() {
                            *o += w * sample(samples, index * f.outputs as u64 + j as u64, *bits) as f64;
                        }
                    }
                }
                let top = ((1u64 << bits) - 1) as f64;
                out.iter_mut().zip(decode).for_each(|(o, &d)| *o = remap(*o, [0.0, top], d));
            }
            Kind::Exponential { c0, c1, n } => {
                let p = if *n == 1.0 { x[0] } else { x[0].powf(*n) };
                out.iter_mut().zip(c0.iter().zip(c1)).for_each(|(o, (a, b))| *o = a + p * (b - a));
            }
            Kind::Stitching { functions, bounds, encode } => {
                let i = bounds.partition_point(|&b| b <= x[0]).min(functions.len() - 1);
                let lo = if i == 0 { f.domain[0][0] } else { bounds[i - 1] };
                let hi = bounds.get(i).copied().unwrap_or(f.domain[0][1]);
                functions[i].eval(&[remap(x[0], [lo, hi], encode[i])], out)?;
            }
            Kind::PostScript(p) => p.eval(x, out)?,
        }
        out.iter_mut().zip(&f.range).for_each(|(o, &r)| *o = clip(*o, r));
        Ok(())
    }

    /// Prepara la evaluación por lotes. Nunca falla: lo que el compilador no sabe demostrar se interpreta.
    pub fn compile(&self) -> Compiled {
        let prog = match &self.0.kind {
            Kind::PostScript(p) => code::compile(p, &self.0.domain, self.0.outputs),
            _ => None,
        };
        Compiled { f: self.clone(), prog }
    }
}

/// Función preparada para lotes.
#[derive(Debug)]
pub struct Compiled {
    f: Function,
    prog: Option<code::Compiled>,
}

impl Compiled {
    /// Trabajo por muestra del camino que realmente se usará.
    pub fn cost(&self) -> u64 {
        self.prog.as_ref().map_or_else(|| self.f.cost(), code::Compiled::cost)
    }

    /// Memoria adicional del código por lotes, aparte de la función.
    pub fn bytes(&self) -> u64 {
        self.prog.as_ref().map_or(0, code::Compiled::bytes)
    }

    /// `false` si se acabará llamando al intérprete punto por punto.
    pub fn is_vector(&self) -> bool {
        self.prog.is_some()
    }

    /// Una columna por variable; el punto `i` es `inputs[..][i]`. Da los mismos bits que [`Function::eval`] sea cual
    /// sea el reparto en lotes; los de varios miles de puntos aprovechan mejor los carriles que acaban pronto.
    pub fn eval_batch(&self, inputs: &[&[f64]], outs: &mut [&mut [f64]]) -> Result<()> {
        let f = &*self.f.0;
        let n = inputs.first().map_or(0, |c| c.len());
        if inputs.len() != f.domain.len()
            || outs.len() != f.outputs
            || inputs.iter().any(|c| c.len() != n)
            || outs.iter().any(|c| c.len() != n)
        {
            return Err(Error::Syntax("columnas de una función"));
        }
        if let Some(p) = &self.prog {
            return p.eval(inputs, outs, &f.domain, &f.range);
        }
        let (mut x, mut y) = ([0.0; MAX_ARGS], [0.0; MAX_ARGS]);
        for i in 0..n {
            x.iter_mut().zip(inputs).for_each(|(x, c)| *x = c[i]);
            self.f.eval(&x[..inputs.len()], &mut y[..f.outputs])?;
            outs.iter_mut().zip(&y).for_each(|(c, y)| c[i] = *y);
        }
        Ok(())
    }
}
