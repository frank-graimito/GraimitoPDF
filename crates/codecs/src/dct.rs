//! JPEG (ITU-T T.81) para `/DCTDecode`: secuencial y progresivo, Huffman, 8 bits, 1, 3 o 4 componentes.
//!
//! El resultado coincide con el de libjpeg muestra a muestra, que es con quien se compara un PDF: IDCT entera
//! de Loeffler, Ligtenberg y Moschytz con su misma precisión, sobremuestreo triangular del croma y conversión
//! de color en punto fijo de 16 bits (procedencias en NOTICE.md). Un flujo cortado o con un código imposible
//! deja lo decodificado hasta ahí. CMYK sale como está guardado: de invertirlo se encarga el /Decode del PDF.
//!
//! **Reducida** ([`decode_scaled`]): cada muestra es la media de un cuadrado de 2, 4 u 8 de lado de la imagen
//! entera, sacada de la misma IDCT antes de redondear (la de 8 es el coeficiente DC). Un croma submuestreado
//! se reduce menos, hasta igualar al brillo, en vez de reducirlo y volver a ampliarlo.
//!
//! **Hilos**: con marcas de reinicio que caen en filas de MCU, cada tramo se lee y se transforma en su hilo. Sin
//! ellas, se buscan sitios por los que partirlo (ver [`cuts`]); y si no se puede, un hilo lee Huffman por tandas de
//! filas y entre todos hacen la IDCT de cada tanda. El paso final
//! (submuestreo y color) se reparte por franjas. El resultado no depende de cuántos hilos haya.

use crate::{Image8, Limits, alloc, alloc_i16};
use gr_base::{Error, Result, pool, try_vec};
use std::num::Wrapping as W;
use std::ops::{Add, Mul, Range, Sub};
use std::sync::{Mutex, MutexGuard, PoisonError};

const BAD: Error = Error::Syntax("JPEG");

const ZZ: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21,
    28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54,
    47, 55, 62, 63,
];

/// Tablas típicas del anexo K, por si el flujo no trae DHT.
const DC_L_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_L_VAL: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const DC_C_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_C_VAL: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const AC_L_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
const AC_L_VAL: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14,
    0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09,
    0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a,
    0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65,
    0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88,
    0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9,
    0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca,
    0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea,
    0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];
const AC_C_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
const AC_C_VAL: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22, 0x32,
    0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0, 0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16,
    0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39,
    0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64,
    0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86,
    0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
    0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8,
    0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9,
    0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];

/// Bits del prefijo que se mira de una vez.
const LOOK: u32 = 10;

/// Códigos de Huffman canónicos (anexo C): los de hasta `LOOK` bits, por tabla; el resto, por longitud (F.2.2.3).
struct Huff {
    /// `longitud << 8 | símbolo` de cada prefijo de `LOOK` bits; 0 si el código es más largo.
    fast: [u16; 1 << LOOK],
    /// Para coeficientes AC, cuando en el prefijo caben el código y los bits de su valor:
    /// `valor << 8 | ceros << 4 | bits gastados`, con valor 0 en los símbolos que no lo llevan; 0 si no caben.
    both: [i32; 1 << LOOK],
    /// Mayor código de cada longitud, o -1.
    maxcode: [i32; 17],
    /// Lo que hay que sumar a un código para dar con su símbolo.
    offset: [i32; 17],
    vals: [u8; 256],
    count: usize,
}

impl Huff {
    fn build(bits: &[u8], vals: &[u8]) -> Result<Box<Huff>> {
        let mut h = Box::new(Huff {
            fast: [0; 1 << LOOK],
            both: [0; 1 << LOOK],
            maxcode: [-1; 17],
            offset: [0; 17],
            vals: [0; 256],
            count: vals.len().min(256),
        });
        h.vals[..h.count].copy_from_slice(&vals[..h.count]);
        let (mut code, mut k) = (0usize, 0usize);
        for len in 1..=16 {
            let n = bits[len - 1] as usize;
            h.offset[len] = k as i32 - code as i32;
            if code + n > 1 << len || k + n > h.count {
                return Err(BAD);
            }
            if len <= LOOK as usize {
                let up = LOOK as usize - len;
                for i in 0..n {
                    let entry = (len as u16) << 8 | u16::from(vals[k + i]);
                    h.fast[(code + i) << up..(code + i + 1) << up].fill(entry);
                }
            }
            if n > 0 {
                h.maxcode[len] = (code + n) as i32 - 1;
            }
            (code, k) = ((code + n) << 1, k + n);
        }
        for i in 0..1usize << LOOK {
            let (len, rs) = (u32::from(h.fast[i] >> 8), i32::from(h.fast[i] & 255));
            let s = (rs & 15) as u32;
            if len > 0 && len + s <= LOOK {
                let v = (i >> (LOOK - len - s)) as i32 & ((1 << s) - 1);
                let v = if v < (1 << s) >> 1 { v - (1 << s) + 1 } else { v };
                h.both[i] = v << 8 | (rs >> 4) << 4 | (len + s) as i32;
            }
        }
        Ok(h)
    }

    #[inline]
    fn decode(&self, bits: &mut Bits) -> Result<u8> {
        let e = self.fast[bits.peek(LOOK) as usize];
        if e != 0 {
            bits.skip(u32::from(e >> 8));
            return Ok(e as u8);
        }
        for len in LOOK + 1..=16 {
            let code = bits.peek(len) as i32;
            if code <= self.maxcode[len as usize] {
                bits.skip(len);
                return self.vals[..self.count].get((code + self.offset[len as usize]) as usize).copied().ok_or(BAD);
            }
        }
        Err(BAD)
    }
}

/// ¿Algún byte de `w` es 0xFF?
#[inline]
fn has_ff(w: u64) -> bool {
    let v = !w;
    v.wrapping_sub(0x0101_0101_0101_0101) & !v & 0x8080_8080_8080_8080 != 0
}

/// Posición del siguiente marcador desde `i` (un 0xFF seguido de algo que no sea 0 ni 0xFF), o el final.
fn next_marker(d: &[u8], mut i: usize) -> usize {
    while i + 1 < d.len() {
        if let Some(w) = d.get(i..i + 8)
            && !has_ff(u64::from_ne_bytes([w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]]))
        {
            i += 8;
        } else if d[i] == 0xFF && !matches!(d[i + 1], 0 | 0xFF) {
            return i;
        } else {
            i += 1;
        }
    }
    d.len()
}

/// Bits de un barrido. Se detiene ante un marcador o el final y sirve ceros: `pad` cuenta cuántos.
struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
    buf: u64,
    n: u32,
    pad: u32,
}

impl<'a> Bits<'a> {
    fn new(d: &'a [u8], pos: usize) -> Self {
        Bits { d, pos, buf: 0, n: 0, pad: 0 }
    }

    /// Bit por el que va, contando los de relleno de los `FF 00`. `None` si no se puede saber desde aquí.
    fn key(&self) -> Option<usize> {
        let (mut pos, mut n) = (self.pos, self.n as usize);
        if self.pad > 0 {
            return None;
        }
        while n >= 8 {
            pos -= match self.d[..pos] {
                [.., 0xFF, 0] => 2,
                [.., 0xFF] | [] => return None,
                _ => 1,
            };
            n -= 8;
        }
        match self.d[..pos] {
            _ if n == 0 => Some(pos * 8),
            [.., 0xFF, 0] => Some((pos - 1) * 8 - n),
            [.., 0xFF] | [] => None,
            _ => Some(pos * 8 - n),
        }
    }

    /// En el bit que dijo `key`.
    fn at(d: &'a [u8], key: usize) -> Self {
        let mut bits = Bits::new(d, key / 8);
        bits.fill();
        bits.skip((key % 8) as u32);
        bits
    }

    /// Deja más de 32 bits: un código y sus bits de magnitud caben sin volver a mirar.
    #[inline]
    fn fill(&mut self) {
        if self.n > 32 {
            return;
        }
        // Ocho bytes sin ningún 0xFF entran de una vez; se cuentan solo los que caben enteros.
        if let Some(w) = self.d.get(self.pos..self.pos + 8) {
            let w = u64::from_be_bytes([w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]]);
            if !has_ff(w) {
                let bytes = (64 - self.n) / 8;
                let spare = 64 - 8 * bytes;
                self.buf |= (w >> spare << spare) >> self.n;
                self.pos += bytes as usize;
                self.n += 8 * bytes;
                return;
            }
        }
        self.fill_slow();
    }

    fn fill_slow(&mut self) {
        while self.n <= 56 {
            let b = match (self.d.get(self.pos), self.d.get(self.pos + 1)) {
                (Some(&0xFF), Some(&0)) => {
                    self.pos += 2;
                    0xFF
                }
                (Some(&0xFF), Some(&0xFF)) => {
                    self.pos += 1; // relleno ante un marcador
                    continue;
                }
                (Some(&b), _) if b != 0xFF => {
                    self.pos += 1;
                    b
                }
                _ => {
                    self.pad += 8;
                    0
                }
            };
            self.buf |= u64::from(b) << (56 - self.n);
            self.n += 8;
        }
    }

    #[inline]
    fn peek(&self, k: u32) -> u32 {
        (self.buf >> (64 - k)) as u32
    }

    #[inline]
    fn skip(&mut self, k: u32) {
        self.buf <<= k;
        self.n -= k;
    }

    /// Valor con signo de `s` bits (F.2.2.1).
    #[inline]
    fn extend(&mut self, s: u32) -> i32 {
        if s == 0 {
            return 0;
        }
        let v = self.peek(s) as i32;
        self.skip(s);
        if v < 1 << (s - 1) { v - (1 << s) + 1 } else { v }
    }

    fn bit(&mut self) -> bool {
        self.fill();
        let b = self.peek(1) != 0;
        self.skip(1);
        b
    }

    /// ¿Se han gastado ya bits que no venían en el flujo?
    fn starved(&self) -> bool {
        self.pad > self.n
    }
}

struct Comp {
    id: u8,
    h: usize,
    v: usize,
    tq: usize,
    td: usize,
    ta: usize,
    /// Bloques a lo ancho, con los que completan la última MCU.
    bw: usize,
    /// Muestras reales del componente en la imagen entera.
    cw: usize,
    ch: usize,
    /// Muestras que se sacan de cada bloque, a lo ancho y a lo alto: 8, 4, 2 o 1.
    bx: usize,
    by: usize,
    /// Muestras de este componente por cada una de la salida, como fracción: `[1, n]` es una cada `n`.
    rx: [usize; 2],
    ry: [usize; 2],
    /// Muestras reconstruidas: `bx * bw` por fila.
    plane: Vec<u8>,
    /// Coeficientes sin cuantificar, en orden natural: solo en progresivo.
    coef: Vec<i16>,
}

impl Comp {
    fn stride(&self) -> usize {
        self.bx * self.bw
    }

    /// Muestras reales por fila y filas reales, ya reducidas.
    fn size(&self) -> (usize, usize) {
        ((self.cw * self.bx).div_ceil(8), (self.ch * self.by).div_ceil(8))
    }
}

struct Decoder<'a> {
    d: &'a [u8],
    limits: Limits,
    /// Lado del cuadrado que se promedia en cada muestra de salida: 1, 2, 4 u 8.
    shrink: usize,
    /// Tablas de cuantificación en orden natural.
    q: [[u16; 64]; 4],
    dc: [Option<Box<Huff>>; 4],
    ac: [Option<Box<Huff>>; 4],
    comps: Vec<Comp>,
    w: usize,
    h: usize,
    hmax: usize,
    vmax: usize,
    progressive: bool,
    restart: usize,
    jfif: bool,
    adobe: Option<u8>,
    /// Bloques que han recorrido los barridos.
    walked: u64,
    /// Tablas de Huffman hechas.
    built: u32,
    /// Lo que ha costado hasta aquí (ver [`decode_scaled_counted`]).
    cost: &'a mut u64,
}

/// Bloques que pueden recorrer entre todos los barridos: tantas veces los de la imagen, o este mínimo si es pequeña.
/// Los diez barridos de un progresivo corriente la recorren unas cinco veces; sin tope, 3 KB de barridos vacíos
/// recorren una enorme cien mil. Al pasarse vale lo leído hasta ahí.
const MAX_WALKS: u64 = 64;
const FREE_WALK: u64 = 1 << 22;
/// Tablas de Huffman que se hacen. Un progresivo corriente trae unas decenas; en medio giga caben treinta millones.
const MAX_TABLES: u32 = 1 << 16;

/// Decodifica un JPEG a muestras intercaladas.
pub fn decode(data: &[u8], limits: Limits) -> Result<Image8> {
    decode_scaled(data, limits, 1).map(|(image, _)| image)
}

/// Como [`decode`], con cada muestra hecha de la media de un cuadrado de `shrink` de lado (1, 2, 4 u 8; otro valor
/// se toma como 1). Devuelve además el ancho y el alto de la imagen entera: la reducida mide eso entre `shrink`,
/// redondeado hacia arriba, y su última columna y su última fila pueden promediar relleno del propio JPEG.
pub fn decode_scaled(data: &[u8], limits: Limits, shrink: usize) -> Result<(Image8, [u32; 2])> {
    decode_scaled_counted(data, limits, shrink).0
}

/// Como [`decode_scaled`], con lo que ha costado. Por byte, 7 ns en secuencial y 25 en progresivo, que se lee en un
/// solo hilo; por barrido, 400, y por bloque que recorre, 3; por tabla de Huffman, 1.000; y la décima parte de uno por byte de
/// planos, coeficientes e imagen.
pub fn decode_scaled_counted(data: &[u8], limits: Limits, shrink: usize) -> (Result<(Image8, [u32; 2])>, u64) {
    // Con las cuatro tablas de serie.
    let mut cost = 4000 + data.len() as u64 / 2;
    (read(data, limits, shrink, &mut cost), cost)
}

fn read(data: &[u8], limits: Limits, shrink: usize, cost: &mut u64) -> Result<(Image8, [u32; 2])> {
    let mut d = Decoder {
        d: data,
        limits,
        shrink: if matches!(shrink, 2 | 4 | 8) { shrink } else { 1 },
        q: [[1; 64]; 4],
        dc: [Some(Huff::build(&DC_L_BITS, &DC_L_VAL)?), Some(Huff::build(&DC_C_BITS, &DC_C_VAL)?), None, None],
        ac: [Some(Huff::build(&AC_L_BITS, &AC_L_VAL)?), Some(Huff::build(&AC_C_BITS, &AC_C_VAL)?), None, None],
        comps: Vec::new(),
        w: 0,
        h: 0,
        hmax: 1,
        vmax: 1,
        progressive: false,
        restart: 0,
        jfif: false,
        adobe: None,
        walked: 0,
        built: 0,
        cost,
    };
    let mut pos = 0;
    // Segmentos, uno tras otro. Lo que no sea un marcador se salta: hay flujos con basura delante o en medio.
    while pos + 4 <= data.len() {
        let m = data[pos + 1];
        if data[pos] != 0xFF || matches!(m, 0 | 0xFF) {
            pos += 1;
            continue;
        }
        pos += 2;
        if matches!(m, 0x01 | 0xD0..=0xD8) {
            continue;
        }
        if m == 0xD9 {
            break;
        }
        let len = usize::from(data[pos]) << 8 | usize::from(data[pos + 1]);
        let Some(seg) = data.get(pos + 2..pos + len) else { break };
        pos += len;
        match m {
            0xC0..=0xC2 => d.frame(seg, m == 0xC2)?,
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                return Err(Error::Unsupported("JPEG sin pérdida o aritmético"));
            }
            0xC4 => d.tables(seg)?,
            0xDB => d.quantization(seg)?,
            0xDD if seg.len() >= 2 => d.restart = usize::from(seg[0]) << 8 | usize::from(seg[1]),
            0xE0 => d.jfif |= seg.starts_with(b"JFIF"),
            0xEE if seg.starts_with(b"Adobe") && seg.len() >= 12 => d.adobe = Some(seg[11]),
            0xDA => pos = d.scan(seg, pos)?,
            _ => {}
        }
    }
    let full = [d.w as u32, d.h as u32];
    d.finish().map(|image| (image, full))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Un componente dentro de un barrido secuencial.
struct Part<'a> {
    /// Bloques por MCU, a lo ancho y a lo alto.
    nh: usize,
    nv: usize,
    bx: usize,
    by: usize,
    stride: usize,
    q: &'a [u16; 64],
    dc: &'a Huff,
    ac: &'a Huff,
    /// El plano, partido por filas de MCU.
    rows: Vec<Mutex<&'a mut [u8]>>,
}

impl Part<'_> {
    /// Donde empieza, dentro de una fila de MCU, el bloque `i` de la MCU `m` de esa fila.
    fn at(&self, m: usize, i: usize) -> usize {
        (i / self.nh) * self.by * self.stride + (m * self.nh + i % self.nh) * self.bx
    }
}

/// Bloques de un barrido desde los que compensa repartirlo entre hilos.
const SHARE: usize = 4096;
/// Bytes de coeficientes que se leen antes de transformarlos, cuando no hay marcas de reinicio.
const BATCH: usize = 4 << 20;

impl Decoder<'_> {
    fn quantization(&mut self, mut seg: &[u8]) -> Result<()> {
        while let Some((&pt, rest)) = seg.split_first() {
            let (wide, t) = (pt >> 4 == 1, usize::from(pt & 15));
            let size = if wide { 128 } else { 64 };
            if pt >> 4 > 1 || t > 3 || rest.len() < size {
                return Err(BAD);
            }
            for k in 0..64 {
                self.q[t][ZZ[k]] =
                    if wide { u16::from(rest[2 * k]) << 8 | u16::from(rest[2 * k + 1]) } else { u16::from(rest[k]) };
            }
            seg = &rest[size..];
        }
        Ok(())
    }

    fn tables(&mut self, mut seg: &[u8]) -> Result<()> {
        while let Some((&ct, rest)) = seg.split_first() {
            let (class, t) = (ct >> 4, usize::from(ct & 15));
            let bits = rest.get(..16).ok_or(BAD)?;
            let n: usize = bits.iter().map(|&b| usize::from(b)).sum();
            let vals = rest.get(16..16 + n).ok_or(BAD)?;
            if class > 1 || t > 3 || n > 256 {
                return Err(BAD);
            }
            self.built += 1;
            if self.built > MAX_TABLES {
                return Err(BAD);
            }
            *self.cost += 1000;
            let table = Some(Huff::build(bits, vals)?);
            if class == 0 {
                self.dc[t] = table
            } else {
                self.ac[t] = table
            }
            seg = &rest[16 + n..];
        }
        Ok(())
    }

    fn frame(&mut self, seg: &[u8], progressive: bool) -> Result<()> {
        let &[precision, h1, h0, w1, w0, n, ref comps @ ..] = seg else { return Err(BAD) };
        if !self.comps.is_empty() || !matches!(n, 1 | 3 | 4) || comps.len() < 3 * usize::from(n) {
            return Err(BAD);
        }
        if precision != 8 {
            return Err(Error::Unsupported("JPEG de 12 bits"));
        }
        (self.w, self.h) = (usize::from(w1) << 8 | usize::from(w0), usize::from(h1) << 8 | usize::from(h0));
        self.limits.check_pixels(self.w as u32, self.h as u32)?;
        self.progressive = progressive;
        let mut list = Vec::new();
        for c in comps.as_chunks::<3>().0.iter().take(usize::from(n)) {
            // Con un solo componente los factores de muestreo no pintan nada (A.2.2).
            let (h, v) = if n == 1 { (1, 1) } else { (usize::from(c[1] >> 4), usize::from(c[1] & 15)) };
            if !(1..=4).contains(&h) || !(1..=4).contains(&v) || c[2] > 3 {
                return Err(BAD);
            }
            list.push((c[0], h, v, usize::from(c[2])));
        }
        self.hmax = list.iter().map(|c| c.1).max().unwrap_or(1);
        self.vmax = list.iter().map(|c| c.2).max().unwrap_or(1);
        let (mx, my) = (self.w.div_ceil(8 * self.hmax), self.h.div_ceil(8 * self.vmax));
        let mut total = 0u64;
        // Muestras por bloque en un eje y, como fracción, cuántas tocan por cada una de la salida. Un
        // componente submuestreado un número entero de veces se reduce menos, hasta igualar al más fino.
        let axis = |f: usize, max: usize| {
            let up = if max.is_multiple_of(f) { max / f } else { 0 };
            let same = if up.is_power_of_two() { up.min(self.shrink) } else { 1 };
            (8 * same / self.shrink, if up > 0 { [1, up / same] } else { [f, max] })
        };
        for (id, h, v, tq) in list {
            let (bw, bh) = (mx * h, my * v);
            let blocks = bw.checked_mul(bh).filter(|&b| b < usize::MAX / 256).ok_or(Error::Limit("JPEG"))?;
            total += blocks as u64 * if progressive { 192 } else { 64 };
            self.limits.check_bytes(total)?;
            let ((bx, rx), (by, ry)) = (axis(h, self.hmax), axis(v, self.vmax));
            *self.cost += blocks as u64 * (bx * by + if progressive { 128 } else { 0 }) as u64 / 10;
            let mut plane = alloc(blocks * bx * by, &self.limits)?;
            // Lo que no llegue a leerse queda gris, como un bloque sin datos.
            plane.fill(128);
            self.comps.push(Comp {
                id,
                h,
                v,
                tq,
                td: 0,
                ta: 0,
                bw,
                cw: (self.w * h).div_ceil(self.hmax),
                ch: (self.h * v).div_ceil(self.vmax),
                bx,
                by,
                rx,
                ry,
                plane,
                coef: if progressive { alloc_i16(blocks * 64, &self.limits)? } else { Vec::new() },
            });
        }
        Ok(())
    }

    /// Dónde empieza cada tramo entre marcas de reinicio; `usize::MAX` si no tiene datos. Las marcas van
    /// numeradas: una que va una o dos por delante dice que se perdieron tramos, y esos se quedan sin datos; una
    /// que va una o dos por detrás no es la de aquí y vale la siguiente; cualquier otra se acepta como venga.
    fn intervals(&self, start: usize, count: usize) -> Result<Vec<usize>> {
        let mut starts = try_vec(count, usize::MAX)?;
        let (mut i, mut pos) = (0, start);
        while i < count {
            starts[i] = pos;
            i += 1;
            let mut m = next_marker(self.d, pos);
            loop {
                let Some(&k @ 0xD0..=0xD7) = self.d.get(m + 1) else { return Ok(starts) };
                match (usize::from(k - 0xD0) + 8 - (i - 1) % 8) % 8 {
                    6 | 7 => m = next_marker(self.d, m + 2),
                    ahead @ (1 | 2) => {
                        i += ahead;
                        break;
                    }
                    _ => break,
                }
            }
            pos = m + 2;
        }
        Ok(starts)
    }

    fn scan(&mut self, seg: &[u8], start: usize) -> Result<usize> {
        let ns = usize::from(*seg.first().ok_or(BAD)?);
        let tail = seg.get(1 + 2 * ns..).filter(|t| t.len() >= 3 && (1..=4).contains(&ns)).ok_or(BAD)?;
        let mut order = Vec::new();
        for s in seg[1..1 + 2 * ns].as_chunks::<2>().0 {
            let ci = self.comps.iter().position(|c| c.id == s[0]).ok_or(BAD)?;
            let c = &mut self.comps[ci];
            (c.td, c.ta) = (usize::from(s[1] >> 4), usize::from(s[1] & 15));
            if c.td > 3 || c.ta > 3 || order.contains(&ci) {
                return Err(BAD);
            }
            order.push(ci);
        }
        // En secuencial la selección espectral no se usa, y hay codificadores que escriben cualquier cosa.
        let (ss, se, ah, al) = match self.progressive {
            true => (usize::from(tail[0]), usize::from(tail[1]), tail[2] >> 4, u32::from(tail[2] & 15)),
            false => (0, 63, 0, 0),
        };
        if ss > se || se > 63 || al > 13 || (ss == 0 && se != 0 && self.progressive) || (ss > 0 && ns != 1) {
            return Err(BAD);
        }
        // Un barrido de un solo componente recorre sus bloques reales, sin los de relleno de la MCU (A.2.3).
        let single = ns == 1;
        let (cols, rows) = match single {
            true => (self.comps[order[0]].cw.div_ceil(8), self.comps[order[0]].ch.div_ceil(8)),
            false => (self.w.div_ceil(8 * self.hmax), self.h.div_ceil(8 * self.vmax)),
        };
        // Cada tramo entre marcas de reinicio se lee por su cuenta: un fallo solo estropea el suyo.
        let total = cols * rows;
        let step = if self.restart > 0 { self.restart } else { total };
        let each: usize = order.iter().map(|&ci| if single { 1 } else { self.comps[ci].h * self.comps[ci].v }).sum();
        self.walked += (total * each) as u64;
        let whole: usize = self.comps.iter().map(|c| c.bw * c.ch.div_ceil(8).next_multiple_of(c.v)).sum();
        if self.walked > (MAX_WALKS * whole as u64).max(FREE_WALK) {
            return Ok(self.d.len());
        }
        let starts = self.intervals(start, total.div_ceil(step))?;
        let end = scan_end(self.d, start);
        *self.cost += 400 + (total * each) as u64 * 3 + (end - start) as u64 * if self.progressive { 24 } else { 6 };
        if self.progressive {
            for (i, &pos) in starts.iter().enumerate().filter(|s| *s.1 != usize::MAX) {
                let (mut bits, mut eobrun, mut pred) = (Bits::new(self.d, pos), 0u32, [0i32; 4]);
                'interval: for mcu in i * step..total.min((i + 1) * step) {
                    for (&ci, pred) in order.iter().zip(&mut pred) {
                        let c = &mut self.comps[ci];
                        let (nh, nv) = if single { (1, 1) } else { (c.h, c.v) };
                        let table = if ss == 0 { &self.dc[c.td] } else { &self.ac[c.ta] };
                        let Some(table) = table.as_deref() else { break 'interval };
                        for k in 0..nh * nv {
                            let (x, y) = (mcu % cols * nh + k % nh, mcu / cols * nv + k / nh);
                            let coef = &mut c.coef[(y * c.bw + x) * 64..][..64];
                            if progressive(&mut bits, table, coef, pred, &mut eobrun, (ss, se, ah, al)).is_err() {
                                break 'interval;
                            }
                        }
                    }
                    if bits.starved() {
                        break;
                    }
                }
            }
            return Ok(end);
        }
        let mut planes: Vec<Vec<u8>> = order.iter().map(|&ci| std::mem::take(&mut self.comps[ci].plane)).collect();
        let mut parts = Vec::new();
        for (&ci, plane) in order.iter().zip(&mut planes) {
            let c = &self.comps[ci];
            let (nh, nv) = if single { (1, 1) } else { (c.h, c.v) };
            let (Some(dc), Some(ac)) = (self.dc[c.td].as_deref(), self.ac[c.ta].as_deref()) else { return Err(BAD) };
            let rows = plane.chunks_mut(nv * c.by * c.stride()).map(Mutex::new).collect();
            parts.push(Part { nh, nv, bx: c.bx, by: c.by, stride: c.stride(), q: &self.q[c.tq], dc, ac, rows });
        }
        // Los tramos se agrupan hasta acabar en fin de fila de MCU: así cada grupo escribe en filas suyas y
        // se puede dar a un hilo. Sin marcas de reinicio, o si nunca cuadran, hay un solo grupo.
        let group = step / gcd(step, cols);
        let per =
            if group.checked_mul(cols).is_some_and(|unit| unit < total) { group * cols / step } else { starts.len() };
        let work = |g: usize| {
            for (i, &pos) in starts.iter().enumerate().skip(g * per).take(per).filter(|s| *s.1 != usize::MAX) {
                interval(&parts, Bits::new(self.d, pos), [0; 4], i * step..total.min((i + 1) * step), cols);
            }
        };
        let groups = starts.len().div_ceil(per);
        if each * total < SHARE {
            (0..groups).for_each(work);
        } else if starts.len() == 1
            && (!self.limits.nested || self.limits.spare)
            && let Some(cuts) = cuts(&parts, self.d, start..end)
        {
            pool::run(cuts.len(), |i| {
                let Cut { key, pred, mcus } = cuts[i];
                let last = cuts.get(i + 1).map_or(total, |c| c.mcus.min(total));
                interval(&parts, Bits::at(self.d, key), pred, mcus..last, cols);
            });
        } else if starts.len() == 1 {
            // De corrido solo se puede leer: los coeficientes de unas filas de MCU, y su IDCT entre todos. Se
            // hace igual con un solo hilo: que una imagen quepa o no en memoria no puede depender de cuántos haya.
            let batch = (BATCH / (256 * each * cols)).clamp(1, rows) * cols * each;
            self.limits.check_bytes(257 * batch as u64)?;
            let (mut coefs, mut state) = (try_vec(batch, [0i32; 64])?, try_vec(batch, 0u8)?);
            batched(&parts, self.d, start, (cols, rows), &mut coefs, &mut state);
        } else {
            pool::run(groups, work);
        }
        drop(parts);
        for (&ci, plane) in order.iter().zip(planes) {
            self.comps[ci].plane = plane;
        }
        Ok(end)
    }

    fn finish(mut self) -> Result<Image8> {
        if self.comps.is_empty() {
            return Err(BAD);
        }
        if self.progressive {
            for c in &mut self.comps {
                let (q, coef, bw, bx, by) = (&self.q[c.tq], &c.coef, c.bw, c.bx, c.by);
                let rows: Vec<Mutex<&mut [u8]>> = c.plane.chunks_mut(by * bx * bw).map(Mutex::new).collect();
                pool::run(rows.len(), |y| {
                    let mut out = lock(&rows[y]);
                    let mut block = [0i32; 64];
                    for x in 0..bw {
                        let src = &coef[(y * bw + x) * 64..][..64];
                        block.iter_mut().zip(src).zip(q).for_each(|((b, &c), &q)| *b = i32::from(c) * i32::from(q));
                        samples(&block, false, bx, by, &mut out[x * bx..], bx * bw);
                    }
                });
            }
        }
        // Espacio de color: manda el marcador de Adobe; si no, /ColorTransform; y sin ninguno, tres
        // componentes son YCbCr salvo que se llamen R, G y B y no haya JFIF que diga lo contrario.
        let n = self.comps.len();
        let named_rgb = !self.jfif && self.comps.iter().map(|c| c.id).eq(*b"RGB");
        let ycc = match (self.adobe, self.limits.color_transform) {
            (Some(t), _) => t != 0,
            (None, Some(t)) => t != 0,
            (None, None) => n == 3 && !named_rgb,
        } && n >= 3;
        let (w, h) = (self.w.div_ceil(self.shrink), self.h.div_ceil(self.shrink));
        let size = w.checked_mul(h).and_then(|p| p.checked_mul(n)).ok_or(Error::Limit("JPEG"))?;
        let mut data = alloc(size, &self.limits)?;
        *self.cost += size as u64 / 10;
        // A franjas de filas, en paralelo: cada fila de salida solo lee de los planos.
        let band = (65536 / w.max(1)).max(8);
        let bands: Vec<Mutex<&mut [u8]>> = data.chunks_mut(band * w * n).map(Mutex::new).collect();
        let d = &self;
        pool::run(bands.len(), |i| {
            let mut out = lock(&bands[i]);
            let (mut rows, mut mix) = (vec![0u8; w * n], Vec::new());
            for (j, px) in out.chunks_exact_mut(w * n).enumerate() {
                for (c, row) in d.comps.iter().zip(rows.chunks_exact_mut(w)) {
                    upsample(c, i * band + j, row, &mut mix);
                }
                // YCbCr a RGB (JFIF) en punto fijo de 16 bits.
                let rgb = |y: u8, cb: u8, cr: u8| {
                    let (y, cb, cr) = (i32::from(y), i32::from(cb) - 128, i32::from(cr) - 128);
                    let v = [
                        y + ((91881 * cr + 32768) >> 16),
                        y + ((-22554 * cb - 46802 * cr + 32768) >> 16),
                        y + ((116130 * cb + 32768) >> 16),
                    ];
                    v.map(|v| v.clamp(0, 255) as u8)
                };
                // Sin índices, para que el compilador lo vectorice.
                let of = |k: usize| &rows[k * w..(k + 1) * w];
                match (n, ycc) {
                    (1, _) => px.copy_from_slice(&rows),
                    (3, true) => {
                        for (((px, &y), &cb), &cr) in
                            px.as_chunks_mut::<3>().0.iter_mut().zip(of(0)).zip(of(1)).zip(of(2))
                        {
                            *px = rgb(y, cb, cr);
                        }
                    }
                    (3, false) => {
                        for (((px, &r), &g), &b) in
                            px.as_chunks_mut::<3>().0.iter_mut().zip(of(0)).zip(of(1)).zip(of(2))
                        {
                            *px = [r, g, b];
                        }
                    }
                    _ => {
                        let cmy = px.as_chunks_mut::<4>().0.iter_mut().zip(of(0)).zip(of(1)).zip(of(2));
                        for ((((px, &c), &m), &y), &k) in cmy.zip(of(3)) {
                            // En YCCK lo codificado es el complemento.
                            let [c, m, y] = if ycc { rgb(c, m, y).map(|v| 255 - v) } else { [c, m, y] };
                            *px = [c, m, y, k];
                        }
                    }
                }
            }
        });
        Ok(Image8 { width: w as u32, height: h as u32, components: n as u8, data })
    }
}

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Final del barrido que empieza en `i`: el primer marcador que no sea de reinicio.
fn scan_end(d: &[u8], mut i: usize) -> usize {
    loop {
        i = next_marker(d, i);
        if !matches!(d.get(i + 1), Some(0xD0..=0xD7)) {
            return i;
        }
        i += 2;
    }
}

/// Lee las MCU de `mcus`, que van seguidas, desde donde está `bits`, y deja las muestras de cada bloque en su sitio.
/// Se para en el primer código imposible o cuando se acaban los datos.
fn interval(parts: &[Part], mut bits: Bits, mut pred: [i32; 4], mcus: Range<usize>, cols: usize) {
    let mut block = [0i32; 64];
    let mut m = mcus.start;
    while m < mcus.end {
        let last = mcus.end.min((m / cols + 1) * cols);
        let mut out: Vec<MutexGuard<&mut [u8]>> = parts.iter().map(|p| lock(&p.rows[m / cols])).collect();
        for x in m % cols..m % cols + last - m {
            for ((p, out), pred) in parts.iter().zip(&mut out).zip(&mut pred) {
                for i in 0..p.nh * p.nv {
                    block.fill(0);
                    let read = sequential(&mut bits, p.dc, p.ac, p.q, pred, &mut block);
                    samples(&block, read == Ok(true), p.bx, p.by, &mut out[p.at(x, i)..], p.stride);
                    if read.is_err() {
                        return;
                    }
                }
            }
            if bits.starved() {
                return;
            }
        }
        m = last;
    }
}

/// Un sitio del barrido por el que se puede empezar a leer: el bit, los predictores de DC y las MCU que hay antes.
#[derive(Clone, Copy, Default)]
struct Cut {
    key: usize,
    pred: [i32; 4],
    mcus: usize,
}

/// Lo menos que se da a un hilo de un barrido sin marcas de reinicio, en bytes, y MCU que se miran para casar un
/// trozo con el siguiente.
const PIECE: usize = 8 << 10;
const MARKS: usize = 2048;

/// Parte en trozos un barrido sin marcas de reinicio. Cada hilo empieza a leer en un byte cualquiera, y como los
/// códigos de Huffman se resincronizan solos, a las pocas MCU suele ir por donde iría de haber leído desde el
/// principio. No se supone: el trozo anterior sigue leyendo hasta pasar por un bit en el que el siguiente también
/// empezó una MCU, y desde ahí los dos leen lo mismo. Si alguno no casa, o hay un error, `None`.
fn cuts(parts: &[Part], d: &[u8], scan: Range<usize>) -> Option<Vec<Cut>> {
    let n = (scan.len() / PIECE).min(2 * pool::threads());
    // Si todos los componentes leen con las mismas tablas (CMYK de libjpeg), un trozo puede quedarse para siempre
    // desfasado de componente: casi nunca casan todos, y se habría leído dos veces.
    let same = |p: &Part| std::ptr::eq(p.dc, parts[0].dc) && std::ptr::eq(p.ac, parts[0].ac);
    if n < 2 || pool::threads() == 1 || (parts.len() > 1 && parts.iter().all(same)) {
        return None;
    }
    let mcu = |bits: &mut Bits, at: &mut Cut| -> Result<()> {
        let mut block = [0i32; 64];
        for (p, pred) in parts.iter().zip(&mut at.pred) {
            for _ in 0..p.nh * p.nv {
                sequential(bits, p.dc, p.ac, p.q, pred, &mut block)?;
            }
        }
        at.mcus += 1;
        at.key = bits.key().ok_or(BAD)?;
        Ok(())
    };
    // El byte 0 de un `FF 00` no es de nadie.
    let from = |i: usize| {
        let at = scan.start + scan.len() / n * i;
        at + usize::from(i > 0 && d[at - 1] == 0xFF)
    };
    // De cada trozo, por dónde pasa al principio y dónde acaba.
    let read = pool::map(n, |i| {
        let mut at = Cut { key: from(i) * 8, ..Cut::default() };
        let (mut bits, mut marks) = (Bits::new(d, from(i)), vec![at]);
        let end = if i + 1 < n { from(i + 1) * 8 } else { usize::MAX };
        while at.key < end && (i + 1 < n || marks.len() < MARKS) {
            if mcu(&mut bits, &mut at).is_ok() {
                if marks.len() < MARKS {
                    marks.push(at);
                }
            } else if bits.pad > 0 && i + 1 == n {
                break;
            } else if i == 0 {
                return None;
            } else {
                // Aún no iba bien: vuelve a empezar algo más allá.
                let next = bits.key()? / 8 + 1;
                let next = next + usize::from(*d.get(next)? == 0 && d[next - 1] == 0xFF);
                at = Cut { key: next * 8, ..Cut::default() };
                bits = Bits::new(d, next);
                marks.clear();
                marks.push(at);
            }
        }
        Some((marks, at))
    });
    let read: Vec<(Vec<Cut>, Cut)> = read.into_iter().collect::<Option<_>>()?;
    // Dónde casa cada uno con el siguiente, contado como lo cuenta cada cual.
    let meet = pool::map(n - 1, |i| {
        let (mut at, marks) = (read[i].1, &read[i + 1].0);
        let mut bits = Bits::at(d, at.key);
        loop {
            match marks.binary_search_by_key(&at.key, |m| m.key) {
                Ok(k) => return Some((at, marks[k])),
                Err(k) if k == marks.len() => return None,
                Err(_) => mcu(&mut bits, &mut at).ok()?,
            }
        }
    });
    let mut out = vec![Cut { key: scan.start * 8, ..Cut::default() }];
    let mut own = out[0];
    for m in meet {
        let ((end, next), last) = (m?, out[out.len() - 1]);
        let mut cut = Cut { mcus: last.mcus + end.mcus.checked_sub(own.mcus)?, ..next };
        for c in 0..4 {
            cut.pred[c] = last.pred[c].wrapping_add(end.pred[c]).wrapping_sub(own.pred[c]);
        }
        out.push(cut);
        own = next;
    }
    Some(out)
}

/// Como [`interval`] con el barrido entero, de `total` filas de MCU y `coefs.len()` bloques en cada tanda: se
/// leen los coeficientes de unas filas y sus muestras se sacan entre todos los hilos, fila a fila. `state` dice
/// de cada bloque de la tanda: 0, sin leer; 1, solo DC; 2, entero.
fn batched(
    parts: &[Part],
    d: &[u8],
    pos: usize,
    (cols, total): (usize, usize),
    coefs: &mut [[i32; 64]],
    state: &mut [u8],
) {
    let each: usize = parts.iter().map(|p| p.nh * p.nv).sum();
    let (mut bits, mut pred, mut more) = (Bits::new(d, pos), [0i32; 4], true);
    for first in (0..total).step_by(coefs.len() / (each * cols)) {
        if !more {
            break;
        }
        let rows = (coefs.len() / (each * cols)).min(total - first);
        state.fill(0);
        let mut next = coefs.iter_mut().zip(state.iter_mut());
        'read: for _ in 0..rows * cols {
            for (p, pred) in parts.iter().zip(&mut pred) {
                for (block, state) in (&mut next).take(p.nh * p.nv) {
                    block.fill(0);
                    let read = sequential(&mut bits, p.dc, p.ac, p.q, pred, block);
                    *state = if read == Ok(true) { 1 } else { 2 };
                    if read.is_err() {
                        more = false;
                        break 'read;
                    }
                }
            }
            if bits.starved() {
                more = false;
                break;
            }
        }
        pool::run(rows, |r| {
            let mut out: Vec<MutexGuard<&mut [u8]>> = parts.iter().map(|p| lock(&p.rows[first + r])).collect();
            let mut next = coefs.iter().zip(state.iter()).skip(r * cols * each);
            for x in 0..cols {
                for (p, out) in parts.iter().zip(&mut out) {
                    for (i, (block, &state)) in (&mut next).take(p.nh * p.nv).enumerate() {
                        if state != 0 {
                            samples(block, state == 1, p.bx, p.by, &mut out[p.at(x, i)..], p.stride);
                        }
                    }
                }
            }
        });
    }
}

/// Bloque de un barrido secuencial (F.2.2), ya multiplicado por la cuantificación y en orden natural. Dice si
/// solo trae el coeficiente DC.
#[inline]
fn sequential(
    bits: &mut Bits,
    dc: &Huff,
    ac: &Huff,
    q: &[u16; 64],
    pred: &mut i32,
    out: &mut [i32; 64],
) -> Result<bool> {
    bits.fill();
    let s = u32::from(dc.decode(bits)?).min(16);
    *pred = pred.wrapping_add(bits.extend(s));
    out[0] = pred.wrapping_mul(i32::from(q[0]));
    let (mut k, mut flat) = (1, true);
    while k < 64 {
        bits.fill();
        let both = ac.both[bits.peek(LOOK) as usize];
        let (r, v) = if both != 0 {
            bits.skip((both & 15) as u32);
            ((both >> 4 & 15) as usize, both >> 8)
        } else {
            let rs = ac.decode(bits)?;
            (usize::from(rs >> 4), bits.extend(u32::from(rs & 15)))
        };
        // Sin valor: 16 ceros o, si no, fin de bloque.
        if v == 0 {
            if r != 15 {
                break;
            }
            k += 16;
            continue;
        }
        k += r;
        if k > 63 {
            return Err(BAD);
        }
        // El `& 63` no cambia nada: le dice al compilador que el índice cabe.
        let z = ZZ[k] & 63;
        out[z] = v * i32::from(q[z]);
        (k, flat) = (k + 1, false);
    }
    Ok(flat)
}

/// Bloque de un barrido progresivo (G.1.2 y G.2): primera pasada o refinamiento, de DC o de una banda de AC.
fn progressive(
    bits: &mut Bits,
    table: &Huff,
    coef: &mut [i16],
    pred: &mut i32,
    eobrun: &mut u32,
    (ss, se, ah, al): (usize, usize, u8, u32),
) -> Result<()> {
    let one = 1i16 << al;
    if ss == 0 {
        if ah != 0 {
            coef[0] |= if bits.bit() { one } else { 0 };
        } else {
            bits.fill();
            let s = u32::from(table.decode(bits)?).min(16);
            *pred = pred.wrapping_add(bits.extend(s));
            coef[0] = pred.wrapping_shl(al) as i16;
        }
        return Ok(());
    }
    // Corrección de un coeficiente ya distinto de cero: un bit más de magnitud.
    let refine = |bits: &mut Bits, c: &mut i16| {
        if bits.bit() && *c & one == 0 {
            *c = c.saturating_add(if *c > 0 { one } else { -one });
        }
    };
    let mut k = ss;
    if *eobrun == 0 {
        while k <= se {
            bits.fill();
            let rs = table.decode(bits)?;
            let (mut r, s) = (usize::from(rs >> 4), u32::from(rs & 15));
            let mut value = 0;
            if s == 0 && r < 15 {
                // Fin de banda para este bloque y `eobrun - 1` siguientes.
                *eobrun = (1 << r) + bits.peek(r as u32 + 1).wrapping_shr(1) * u32::from(r > 0);
                bits.skip(r as u32);
                break;
            } else if s != 0 && ah == 0 {
                value = bits.extend(s).wrapping_shl(al) as i16;
            } else if s != 0 {
                value = if bits.bit() { one } else { -one };
            }
            if ah == 0 {
                k += r;
                if k > se {
                    return Err(BAD);
                }
                coef[ZZ[k]] = value;
                k += 1;
                continue;
            }
            // Refinamiento: la carrera cuenta solo los ceros; los demás reciben su corrección por el camino.
            while k <= se {
                let c = &mut coef[ZZ[k]];
                k += 1;
                if *c != 0 {
                    refine(bits, c);
                } else if r == 0 {
                    *c = value;
                    break;
                } else {
                    r -= 1;
                }
            }
        }
    }
    if *eobrun > 0 {
        *eobrun -= 1;
        if ah != 0 {
            for k in k..=se {
                if coef[ZZ[k]] != 0 {
                    refine(bits, &mut coef[ZZ[k]]);
                }
            }
        }
    }
    Ok(())
}

/// Una fila de salida de un componente, deshaciendo su submuestreo. Con factor 2 el filtro es triangular
/// (3/4 de la muestra cercana y 1/4 de la lejana) y los bordes repiten la última muestra real; con otros
/// factores, enteros o no (3:2, 4:3), o con dos columnas o menos, se toma la muestra que cae en cada sitio.
fn upsample(c: &Comp, y: usize, out: &mut [u8], mix: &mut Vec<u16>) {
    let (sw, sh) = c.size();
    let row = |r: usize| &c.plane[r.min(sh - 1) * c.stride()..][..sw];
    let ([nx, hx], [ny, vy]) = (c.rx, c.ry);
    // Fila cercana y, hacia el lado que toca, la vecina.
    let (near, far) = (row(y * ny / vy), row(if y % 2 == 0 { (y / 2).saturating_sub(1) } else { y / 2 + 1 }));
    let last = sw - 1;
    match (nx * ny, hx, vy) {
        (1, 1, 1) => out.copy_from_slice(&near[..out.len()]),
        (1, 1, 2) => {
            let bias = 1 + (y % 2) as u16;
            out.iter_mut()
                .zip(near.iter().zip(far))
                .for_each(|(o, (&n, &f))| *o = ((3 * u16::from(n) + u16::from(f) + bias) >> 2) as u8);
        }
        (1, 2, 1 | 2) if sw > 2 => {
            // En vertical se mezclan primero las dos filas; los redondeos alternan para no sesgar. La mezcla
            // va a `mix` con los extremos repetidos, y de ahí sale cada par sin mirar dónde cae.
            let (even, odd, shift) = if vy == 2 { (8, 7, 4) } else { (1, 2, 2) };
            mix.clear();
            mix.push(0);
            match vy {
                2 => mix.extend(near.iter().zip(far).map(|(&n, &f)| 3 * u16::from(n) + u16::from(f))),
                _ => mix.extend(near.iter().map(|&n| u16::from(n))),
            }
            mix.push(mix[sw]);
            mix[0] = mix[1];
            let (pairs, rest) = out.as_chunks_mut::<2>();
            for (o, m) in pairs.iter_mut().zip(mix.windows(3)) {
                *o = [((3 * m[1] + m[0] + even) >> shift) as u8, ((3 * m[1] + m[2] + odd) >> shift) as u8];
            }
            // Con ancho impar queda media pareja.
            if let ([o], Some([left, here, ..])) = (rest, mix.get(pairs.len()..)) {
                *o = ((3 * here + left + even) >> shift) as u8;
            }
        }
        _ => out.iter_mut().enumerate().for_each(|(x, o)| *o = near[(x * nx / hx).min(last)]),
    }
}

/// Ocho enteros de 32 bits a la vez, uno por carril, con aritmética que da la vuelta al desbordar. La IDCT se
/// escribe una vez sobre esto: en ARM va en registros NEON y en lo demás, en una tabla, con el mismo resultado.
trait Lanes: Copy + Add<Output = Self> + Sub<Output = Self> + Mul<i32, Output = Self> {
    fn load(v: &[i32; 8]) -> Self;
    /// Por 8192.
    fn up(self) -> Self;
    /// Entre `1 << bits`, redondeando.
    fn descale(self, bits: usize) -> Self;
    /// El carril `i` de la salida `j` es el `j` de la entrada `i`.
    fn transpose(m: [Self; 8]) -> [Self; 8];
    /// Más 128 y recortado a un byte.
    fn bytes(self) -> [u8; 8];
}

#[cfg(any(test, not(target_arch = "aarch64")))]
mod plain {
    use std::array::from_fn;

    #[derive(Clone, Copy)]
    pub struct L([i32; 8]);

    impl std::ops::Add for L {
        type Output = L;
        #[inline(always)]
        fn add(self, o: L) -> L {
            L(from_fn(|i| self.0[i].wrapping_add(o.0[i])))
        }
    }

    impl std::ops::Sub for L {
        type Output = L;
        #[inline(always)]
        fn sub(self, o: L) -> L {
            L(from_fn(|i| self.0[i].wrapping_sub(o.0[i])))
        }
    }

    impl std::ops::Mul<i32> for L {
        type Output = L;
        #[inline(always)]
        fn mul(self, k: i32) -> L {
            L(self.0.map(|v| v.wrapping_mul(k)))
        }
    }

    impl super::Lanes for L {
        fn load(v: &[i32; 8]) -> L {
            L(*v)
        }

        #[inline(always)]
        fn up(self) -> L {
            L(self.0.map(|v| v << 13))
        }

        #[inline(always)]
        fn descale(self, bits: usize) -> L {
            L(self.0.map(|v| v.wrapping_add(1 << (bits - 1)) >> bits))
        }

        fn transpose(m: [L; 8]) -> [L; 8] {
            from_fn(|j| L(from_fn(|i| m[i].0[j])))
        }

        fn bytes(self) -> [u8; 8] {
            self.0.map(|v| v.wrapping_add(128).clamp(0, 255) as u8)
        }
    }
}

#[cfg(target_arch = "aarch64")]
mod neon {
    use std::arch::aarch64::*;

    #[derive(Clone, Copy)]
    pub struct L(int32x4_t, int32x4_t);

    impl std::ops::Add for L {
        type Output = L;
        #[inline(always)]
        fn add(self, o: L) -> L {
            // SAFETY: aritmética de registros; NEON es parte de aarch64.
            unsafe { L(vaddq_s32(self.0, o.0), vaddq_s32(self.1, o.1)) }
        }
    }

    impl std::ops::Sub for L {
        type Output = L;
        #[inline(always)]
        fn sub(self, o: L) -> L {
            // SAFETY: aritmética de registros; NEON es parte de aarch64.
            unsafe { L(vsubq_s32(self.0, o.0), vsubq_s32(self.1, o.1)) }
        }
    }

    impl std::ops::Mul<i32> for L {
        type Output = L;
        #[inline(always)]
        fn mul(self, k: i32) -> L {
            // SAFETY: aritmética de registros; NEON es parte de aarch64.
            unsafe { L(vmulq_n_s32(self.0, k), vmulq_n_s32(self.1, k)) }
        }
    }

    impl super::Lanes for L {
        #[inline(always)]
        fn load(v: &[i32; 8]) -> L {
            // SAFETY: `v` tiene ocho enteros legibles.
            unsafe { L(vld1q_s32(v.as_ptr()), vld1q_s32(v.as_ptr().add(4))) }
        }

        #[inline(always)]
        fn up(self) -> L {
            // SAFETY: aritmética de registros; NEON es parte de aarch64.
            unsafe { L(vshlq_n_s32::<13>(self.0), vshlq_n_s32::<13>(self.1)) }
        }

        #[inline(always)]
        fn descale(self, bits: usize) -> L {
            // SAFETY: aritmética de registros; NEON es parte de aarch64. Desplazar a la izquierda una
            // cantidad negativa es desplazar a la derecha con signo y sin redondear.
            unsafe {
                let (half, down) = (vdupq_n_s32(1 << (bits - 1)), vdupq_n_s32(-(bits as i32)));
                L(vshlq_s32(vaddq_s32(self.0, half), down), vshlq_s32(vaddq_s32(self.1, half), down))
            }
        }

        #[inline(always)]
        fn transpose(m: [L; 8]) -> [L; 8] {
            /// Traspone cuatro registros de cuatro carriles.
            #[inline(always)]
            fn four(a: int32x4_t, b: int32x4_t, c: int32x4_t, d: int32x4_t) -> [int32x4_t; 4] {
                // SAFETY: aritmética de registros; NEON es parte de aarch64.
                unsafe {
                    let (ab0, ab1) = (vreinterpretq_s64_s32(vtrn1q_s32(a, b)), vreinterpretq_s64_s32(vtrn2q_s32(a, b)));
                    let (cd0, cd1) = (vreinterpretq_s64_s32(vtrn1q_s32(c, d)), vreinterpretq_s64_s32(vtrn2q_s32(c, d)));
                    [vtrn1q_s64(ab0, cd0), vtrn1q_s64(ab1, cd1), vtrn2q_s64(ab0, cd0), vtrn2q_s64(ab1, cd1)]
                        .map(|v| vreinterpretq_s32_s64(v))
                }
            }
            let top = [four(m[0].0, m[1].0, m[2].0, m[3].0), four(m[0].1, m[1].1, m[2].1, m[3].1)];
            let low = [four(m[4].0, m[5].0, m[6].0, m[7].0), four(m[4].1, m[5].1, m[6].1, m[7].1)];
            std::array::from_fn(|j| L(top[j / 4][j % 4], low[j / 4][j % 4]))
        }

        #[inline(always)]
        fn bytes(self) -> [u8; 8] {
            let mut out = [0; 8];
            // SAFETY: aritmética de registros (los estrechamientos saturan: de 0 a 255) y ocho bytes en `out`.
            unsafe {
                let k = vdupq_n_s32(128);
                let wide = vcombine_u16(vqmovun_s32(vaddq_s32(self.0, k)), vqmovun_s32(vaddq_s32(self.1, k)));
                vst1_u8(out.as_mut_ptr(), vqmovn_u16(wide));
            }
            out
        }
    }
}

#[cfg(target_arch = "aarch64")]
use neon::L as Fast;
#[cfg(not(target_arch = "aarch64"))]
use plain::L as Fast;

/// Una pasada de la IDCT de 8 puntos, sin redondear, con la factorización de Loeffler, Ligtenberg y Moschytz
/// (ICASSP 1989): 11 productos. Constantes con 13 bits de fracción.
#[inline(always)]
fn pass<T: Lanes>(v: [T; 8]) -> [T; 8] {
    const fn fix(x: f64) -> i32 {
        (x * 8192.0 + 0.5) as i32
    }
    // Mitad par: rotación de 2 y 6, suma y resta de 0 y 4.
    let z = (v[2] + v[6]) * fix(0.541_196_100);
    let (e2, e3) = (z - v[6] * fix(1.847_759_065), z + v[2] * fix(0.765_366_865));
    let (e0, e1) = ((v[0] + v[4]).up(), (v[0] - v[4]).up());
    let even = [e0 + e3, e1 + e2, e1 - e2, e0 - e3];
    // Mitad impar: 7, 5, 3 y 1.
    let (z1, z2, z3, z4) = (v[7] + v[1], v[5] + v[3], v[7] + v[3], v[5] + v[1]);
    let z5 = (z3 + z4) * fix(1.175_875_602);
    let (z1, z2) = (z1 * -fix(0.899_976_223), z2 * -fix(2.562_915_447));
    let (z3, z4) = (z3 * -fix(1.961_570_560) + z5, z4 * -fix(0.390_180_644) + z5);
    let odd = [
        v[1] * fix(1.501_321_110) + z1 + z4,
        v[3] * fix(3.072_711_026) + z2 + z3,
        v[5] * fix(2.053_119_869) + z2 + z4,
        v[7] * fix(0.298_631_336) + z1 + z3,
    ];
    std::array::from_fn(|i| if i < 4 { even[i] + odd[i] } else { even[7 - i] - odd[7 - i] })
}

/// Muestras de un bloque de coeficientes: `bx` por `by`, cada una la media de las que promedia de las 8×8 que
/// da la IDCT. Primero las columnas y luego las filas, con 2 bits de guarda entre pasadas; las medias se suman
/// antes de redondear, así que a tamaño entero (8×8) no cambian nada. `flat` avisa de que solo hay DC.
fn samples(coef: &[i32; 64], flat: bool, bx: usize, by: usize, out: &mut [u8], stride: usize) {
    if flat || bx * by == 1 {
        // Las mismas cuentas cuando todo el bloque vale lo mismo: cada pasada deja el DC por 8192.
        let (lx, ly) = ((8 / bx).trailing_zeros() as usize, (8 / by).trailing_zeros() as usize);
        let t = (((W(coef[0]) << 13) << ly) + W(1 << (10 + ly))) >> (11 + ly);
        let v = ((((t << 13) << lx) + W(1 << (17 + lx))) >> (18 + lx)).0 + 128;
        let v = v.clamp(0, 255) as u8;
        match bx {
            8 => out.chunks_mut(stride).take(by).for_each(|row| row[..8].copy_from_slice(&[v; 8])),
            _ => out.chunks_mut(stride).take(by).for_each(|row| row[..bx].fill(v)),
        }
        return;
    }
    // Con los tamaños a la vista el compilador deshace los bucles; el de casi siempre es el entero.
    match (bx, by) {
        (8, 8) => block::<Fast>(coef, 8, 8, out, stride),
        _ => block::<Fast>(coef, bx, by, out, stride),
    }
}

#[inline(always)]
fn block<T: Lanes>(coef: &[i32; 64], bx: usize, by: usize, out: &mut [u8], stride: usize) {
    let (gx, gy) = (8 / bx, 8 / by);
    let (lx, ly) = (gx.trailing_zeros() as usize, gy.trailing_zeros() as usize);
    // Columnas: las ocho a la vez, un carril por columna. Cada fila de salida suma las que promedia.
    let col = pass(std::array::from_fn(|y| T::load(&coef.as_chunks::<8>().0[y])));
    let mut mid = [T::load(&[0; 8]); 8];
    for y in 0..by {
        mid[y] = (1..gy).fold(col[y * gy], |s, k| s + col[y * gy + k]).descale(11 + ly);
    }
    // Filas: traspuesto, un carril por fila, y de vuelta para escribirlas.
    let row = pass(T::transpose(mid));
    let mut px = [T::load(&[0; 8]); 8];
    for x in 0..bx {
        px[x] = (1..gx).fold(row[x * gx], |s, k| s + row[x * gx + k]).descale(18 + lx);
    }
    for (out, px) in out.chunks_mut(stride).zip(T::transpose(px)).take(by) {
        out[..bx].copy_from_slice(&px.bytes()[..bx]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// La IDCT da lo mismo en registros vectoriales que en una tabla, y el atajo de solo DC, lo mismo que el
    /// camino entero, a cualquier tamaño y también con valores que desbordan.
    #[test]
    fn lanes_agree() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as i32
        };
        for round in 0..2000 {
            let mut coef = [0i32; 64];
            let wild = round % 10 == 0;
            for c in coef.iter_mut().take(if round % 3 == 0 { 1 } else { 64 }) {
                *c = if wild { next() << 4 } else { next() % 1024 - 512 };
            }
            for (bx, by) in [(8, 8), (4, 4), (2, 2), (1, 1), (8, 4), (2, 1), (4, 8), (1, 2)] {
                let (mut a, mut b, mut c) = ([7u8; 80], [7u8; 80], [7u8; 80]);
                block::<plain::L>(&coef, bx, by, &mut a, 10);
                block::<Fast>(&coef, bx, by, &mut b, 10);
                assert_eq!(a, b, "{bx}x{by} {coef:?}");
                if round % 3 == 0 {
                    samples(&coef, true, bx, by, &mut c, 10);
                    assert_eq!(a, c, "solo DC {bx}x{by} {}", coef[0]);
                }
            }
        }
    }

    /// Con las mismas tablas en todos los componentes, un trozo no sabe en cuál empieza: no se intenta.
    #[test]
    fn one_table_for_all_is_not_split() {
        let table = |bits: &[u8], vals: &[u8]| Huff::build(bits, vals).unwrap();
        let (dc, ac) = (table(&DC_L_BITS, &DC_L_VAL), table(&AC_L_BITS, &AC_L_VAL));
        let part = |dc, ac| Part { nh: 1, nv: 1, bx: 8, by: 8, stride: 8, q: &[1; 64], dc, ac, rows: Vec::new() };
        // Bloques sin nada: el DC no cambia y no hay más, 6 bits cada uno. Todos los trozos empiezan en una MCU.
        let data = [0b0010_1000, 0b1010_0010, 0b1000_1010].repeat(20_160);
        let cut = |parts: &[Part]| cuts(parts, &data, 0..data.len()).is_some();
        assert!(!cut(&[part(&dc, &ac), part(&dc, &ac)]));
        assert_eq!(cut(&[part(&dc, &ac)]), pool::threads() > 1);
        let (copy_dc, copy_ac) = (table(&DC_L_BITS, &DC_L_VAL), table(&AC_L_BITS, &AC_L_VAL));
        assert_eq!(cut(&[part(&dc, &ac), part(&copy_dc, &copy_ac)]), pool::threads() > 1);
    }
}
