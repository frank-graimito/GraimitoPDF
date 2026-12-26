//! Lo que comparten las pruebas. `FnSpec` solo se nombra aquí.
#![allow(dead_code)]
use gr_paint::{ColorSpec, Defaults};
use gr_psfn::{FnSpec, Function};

/// Tipo 4 sobre dominios y salidas `[0, 1]`, salvo que se dé otro dominio.
pub fn calc(domain: &[f64], outputs: usize, program: &str) -> Function {
    let (domain, range) = (domain.as_chunks().0.to_vec(), vec![[0.0, 1.0]; outputs]);
    Function::parse(&FnSpec::PostScript { domain, range, code: program.as_bytes().to_vec() }).unwrap()
}

/// Tipo 2 con exponente `n`.
pub fn ramp(domain: [f64; 2], c0: &[f64], c1: &[f64], n: f64) -> Function {
    Function::parse(&FnSpec::Exponential { domain: vec![domain], range: vec![], c0: c0.to_vec(), c1: c1.to_vec(), n })
        .unwrap()
}

/// xorshift: reproducible y sin dependencias.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() >> 20) as usize % n
    }
    pub fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn range(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.unit()
    }
    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| (self.next() >> 30) as u8).collect()
    }
}

pub fn space(spec: ColorSpec) -> gr_paint::ColorSpace {
    gr_paint::ColorSpace::new(&spec, &Defaults::default()).unwrap()
}

/// Perfil ICC mínimo de matriz (o gris, con una sola curva).
pub fn icc(curves: &[Vec<u8>], columns: &[[f64; 3]]) -> Vec<u8> {
    let fixed = |v: f64| ((v * 65536.0).round() as i32).to_be_bytes();
    let mut tags: Vec<(&[u8; 4], Vec<u8>)> = Vec::new();
    let names: [&[u8; 4]; 3] = [b"rTRC", b"gTRC", b"bTRC"];
    let axes: [&[u8; 4]; 3] = [b"rXYZ", b"gXYZ", b"bXYZ"];
    for (i, c) in curves.iter().enumerate() {
        tags.push((if curves.len() == 1 { b"kTRC" } else { names[i] }, c.clone()));
    }
    for (i, c) in columns.iter().enumerate() {
        let mut t = b"XYZ \0\0\0\0".to_vec();
        c.iter().for_each(|&v| t.extend(fixed(v)));
        tags.push((axes[i], t));
    }
    let mut d = vec![0; 128];
    d[16..20].copy_from_slice(if curves.len() == 1 { b"GRAY" } else { b"RGB " });
    d[20..24].copy_from_slice(b"XYZ ");
    d[36..40].copy_from_slice(b"acsp");
    d.extend((tags.len() as u32).to_be_bytes());
    let mut at = 132 + 12 * tags.len();
    for (name, t) in &tags {
        d.extend(*name);
        d.extend((at as u32).to_be_bytes());
        d.extend((t.len() as u32).to_be_bytes());
        at += t.len();
    }
    tags.iter().for_each(|(_, t)| d.extend(t));
    d
}

/// `parametricCurveType` de tipo `kind`.
pub fn para(kind: u16, p: &[f64]) -> Vec<u8> {
    let mut t = b"para\0\0\0\0".to_vec();
    t.extend(kind.to_be_bytes());
    t.extend([0, 0]);
    p.iter().for_each(|v| t.extend(((v * 65536.0).round() as i32).to_be_bytes()));
    t
}

/// `curveType` con una tabla de `n` puntos de `f`, o su exponente si `n == 1`.
pub fn curv(n: u32, f: impl Fn(f64) -> f64) -> Vec<u8> {
    let mut t = b"curv\0\0\0\0".to_vec();
    t.extend(n.to_be_bytes());
    for i in 0..n {
        let v = if n == 1 { f(0.0) * 256.0 } else { f(i as f64 / (n - 1) as f64) * 65535.0 };
        t.extend((v.round() as u16).to_be_bytes());
    }
    t
}

/// La fila entera de una pintura.
pub fn row(p: &dyn gr_base::Paint, x: i32, y: i32, n: usize) -> Vec<gr_base::Rgba> {
    let mut out = vec![[9.0; 4]; n];
    p.row(x, y, &mut out);
    out
}

/// Comprueba que pedir la fila a trozos da los mismos bits.
pub fn split_rows(p: &dyn gr_base::Paint, w: usize, ys: std::ops::Range<i32>, r: &mut Rng) {
    for y in ys {
        let whole = row(p, -3, y, w);
        let mut i = 0;
        while i < w {
            let n = (1 + r.below(90)).min(w - i);
            let part = row(p, -3 + i as i32, y, n);
            assert!(part.iter().zip(&whole[i..]).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)), "fila {y}");
            i += n;
        }
    }
}
