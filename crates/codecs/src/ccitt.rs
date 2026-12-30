//! CCITT Group 3 (T.4) y Group 4 (T.6) para `/CCITTFaxDecode`.
//!
//! Cada línea se guarda como la lista de sus cambios de color, que es como la describe la norma: la
//! codificación bidimensional se resuelve entre dos listas, sin mirar píxeles. Los fines de línea se aceptan
//! aunque el PDF no los anuncie (ISO 32000 §7.4.6). Una línea rota se acaba como iba; en el grupo 4, que no
//! tiene dónde volver a engancharse, ahí acaba la imagen y el resto queda en blanco.

use crate::{Bitmap, Limits};
use gr_base::{Error, Result};
use std::sync::OnceLock;

const BAD: Error = Error::Syntax("CCITT");

/// Parámetros de DecodeParms de ISO 32000 §7.4.6.
#[derive(Clone, Debug)]
pub struct Params {
    pub k: i32,
    pub columns: u32,
    pub rows: u32,
    pub end_of_line: bool,
    pub encoded_byte_align: bool,
    pub end_of_block: bool,
    pub black_is_1: bool,
    pub limits: Limits,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            k: 0,
            columns: 1728,
            rows: 0,
            end_of_line: false,
            encoded_byte_align: false,
            end_of_block: true,
            black_is_1: false,
            limits: Limits::default(),
        }
    }
}

/// Códigos de terminación blancos, carreras 0..63 (T.4 tabla 2).
const WHITE_TERM: [&str; 64] = [
    "00110101", "000111", "0111", "1000", "1011", "1100", "1110", "1111", "10011", "10100", "00111", "01000", "001000",
    "000011", "110100", "110101", "101010", "101011", "0100111", "0001100", "0001000", "0010111", "0000011", "0000100",
    "0101000", "0101011", "0010011", "0100100", "0011000", "00000010", "00000011", "00011010", "00011011", "00010010",
    "00010011", "00010100", "00010101", "00010110", "00010111", "00101000", "00101001", "00101010", "00101011",
    "00101100", "00101101", "00000100", "00000101", "00001010", "00001011", "01010010", "01010011", "01010100",
    "01010101", "00100100", "00100101", "01011000", "01011001", "01011010", "01011011", "01001010", "01001011",
    "00110010", "00110011", "00110100",
];
const BLACK_TERM: [&str; 64] = [
    "0000110111",
    "010",
    "11",
    "10",
    "011",
    "0011",
    "0010",
    "00011",
    "000101",
    "000100",
    "0000100",
    "0000101",
    "0000111",
    "00000100",
    "00000111",
    "000011000",
    "0000010111",
    "0000011000",
    "0000001000",
    "00001100111",
    "00001101000",
    "00001101100",
    "00000110111",
    "00000101000",
    "00000010111",
    "00000011000",
    "000011001010",
    "000011001011",
    "000011001100",
    "000011001101",
    "000001101000",
    "000001101001",
    "000001101010",
    "000001101011",
    "000011010010",
    "000011010011",
    "000011010100",
    "000011010101",
    "000011010110",
    "000011010111",
    "000001101100",
    "000001101101",
    "000011011010",
    "000011011011",
    "000001010100",
    "000001010101",
    "000001010110",
    "000001010111",
    "000001100100",
    "000001100101",
    "000001010010",
    "000001010011",
    "000000100100",
    "000000110111",
    "000000111000",
    "000000100111",
    "000000101000",
    "000001011000",
    "000001011001",
    "000000101011",
    "000000101100",
    "000001011010",
    "000001100110",
    "000001100111",
];
const WHITE_MAKE: [(u16, &str); 27] = [
    (64, "11011"),
    (128, "10010"),
    (192, "010111"),
    (256, "0110111"),
    (320, "00110110"),
    (384, "00110111"),
    (448, "01100100"),
    (512, "01100101"),
    (576, "01101000"),
    (640, "01100111"),
    (704, "011001100"),
    (768, "011001101"),
    (832, "011010010"),
    (896, "011010011"),
    (960, "011010100"),
    (1024, "011010101"),
    (1088, "011010110"),
    (1152, "011010111"),
    (1216, "011011000"),
    (1280, "011011001"),
    (1344, "011011010"),
    (1408, "011011011"),
    (1472, "010011000"),
    (1536, "010011001"),
    (1600, "010011010"),
    (1664, "011000"),
    (1728, "010011011"),
];
const BLACK_MAKE: [(u16, &str); 27] = [
    (64, "0000001111"),
    (128, "000011001000"),
    (192, "000011001001"),
    (256, "000001011011"),
    (320, "000000110011"),
    (384, "000000110100"),
    (448, "000000110101"),
    (512, "0000001101100"),
    (576, "0000001101101"),
    (640, "0000001001010"),
    (704, "0000001001011"),
    (768, "0000001001100"),
    (832, "0000001001101"),
    (896, "0000001110010"),
    (960, "0000001110011"),
    (1024, "0000001110100"),
    (1088, "0000001110101"),
    (1152, "0000001110110"),
    (1216, "0000001110111"),
    (1280, "0000001010010"),
    (1344, "0000001010011"),
    (1408, "0000001010100"),
    (1472, "0000001010101"),
    (1536, "0000001011010"),
    (1600, "0000001011011"),
    (1664, "0000001100100"),
    (1728, "0000001100101"),
];
const MAKE_LONG: [(u16, &str); 13] = [
    (1792, "00000001000"),
    (1856, "00000001100"),
    (1920, "00000001101"),
    (1984, "000000010010"),
    (2048, "000000010011"),
    (2112, "000000010100"),
    (2176, "000000010101"),
    (2240, "000000010110"),
    (2304, "000000010111"),
    (2368, "000000011100"),
    (2432, "000000011101"),
    (2496, "000000011110"),
    (2560, "000000011111"),
];

/// Por color, y para cada prefijo de 13 bits: carrera y longitud del código (0 si no es ninguno).
fn tables() -> &'static [Vec<(u16, u8)>; 2] {
    static T: OnceLock<[Vec<(u16, u8)>; 2]> = OnceLock::new();
    T.get_or_init(|| {
        let build = |term: &[&str], make: &[(u16, &str)]| {
            let mut t = vec![(0, 0); 1 << 13];
            let codes = term.iter().enumerate().map(|(run, &code)| (run as u16, code));
            for (run, code) in codes.chain(make.iter().copied()).chain(MAKE_LONG) {
                let (len, value) = (code.len(), usize::from_str_radix(code, 2).unwrap_or(0));
                t[value << (13 - len)..(value + 1) << (13 - len)].fill((run, len as u8));
            }
            t
        };
        [build(&WHITE_TERM, &WHITE_MAKE), build(&BLACK_TERM, &BLACK_MAKE)]
    })
}

/// Bits del flujo, del más significativo al menos. Pasado el final da ceros.
struct Bits<'a> {
    d: &'a [u8],
    /// Bits ya leídos.
    at: usize,
}

impl Bits<'_> {
    fn peek(&self, n: usize) -> u32 {
        let byte = |i: usize| u32::from(self.d.get(self.at / 8 + i).copied().unwrap_or(0));
        let word = byte(0) << 24 | byte(1) << 16 | byte(2) << 8 | byte(3);
        (word << (self.at % 8)) >> (32 - n)
    }

    fn done(&self) -> bool {
        self.at >= self.d.len() * 8
    }

    /// Carrera de un color: códigos de relleno hasta el de terminación (T.4 §4.1).
    fn run(&mut self, black: bool) -> Result<u32> {
        let mut total = 0u32;
        loop {
            let (run, len) = tables()[usize::from(black)][self.peek(13) as usize];
            if len == 0 || self.done() {
                return Err(BAD);
            }
            self.at += usize::from(len);
            total = total.saturating_add(u32::from(run));
            if run < 64 {
                return Ok(total);
            }
        }
    }

    /// Pasa un fin de línea, con los ceros de relleno que traiga delante. Ningún otro código empieza por
    /// once ceros.
    fn eol(&mut self) -> bool {
        if self.peek(11) != 0 {
            return false;
        }
        while !self.done() && self.peek(1) == 0 {
            self.at += 1;
        }
        self.at += 1;
        !self.done()
    }
}

/// Línea codificada en una dimensión: carreras alternas, empezando por blanco.
fn line_1d(bits: &mut Bits, cur: &mut Vec<u32>, columns: u32) -> Result<()> {
    let mut x = 0u32;
    while x < columns {
        x = x.saturating_add(bits.run(cur.len() % 2 == 1)?).min(columns);
        cur.push(x);
    }
    Ok(())
}

/// Línea codificada contra la anterior (T.4 §4.2, T.6 §2.2). `prev` acaba en centinelas en `columns`.
fn line_2d(bits: &mut Bits, prev: &[u32], cur: &mut Vec<u32>, columns: u32) -> Result<()> {
    // a0, y el índice en `prev` de b1: el primer cambio a su derecha hacia el color contrario al de a0.
    let (mut a0, mut b) = (-1i64, 0usize);
    while a0 < i64::from(columns) {
        while i64::from(prev[b]) <= a0 && prev[b] < columns {
            b += 2;
        }
        let (b1, b2) = (prev[b], prev[b + 1]);
        let mode = bits.peek(7);
        let vertical = |skip: usize, delta: i64| (skip, Some(delta));
        let (skip, delta) = match mode {
            0x40.. => vertical(1, 0),
            0x30..=0x3F => vertical(3, 1),
            0x20..=0x2F => vertical(3, -1),
            0x10..=0x1F => (3, None),
            0x08..=0x0F => {
                // Paso: a0 salta a b2 sin cambiar de color.
                bits.at += 4;
                a0 = i64::from(b2);
                continue;
            }
            0x06 | 0x07 => vertical(6, 2),
            0x04 | 0x05 => vertical(6, -2),
            0x03 => vertical(7, 3),
            0x02 => vertical(7, -3),
            _ => return Err(BAD), // extensiones y fin de línea
        };
        if bits.done() {
            return Err(BAD);
        }
        bits.at += skip;
        match delta {
            // Vertical: a1 a una distancia pequeña de b1. Cambia el color, así que b1 retrocede un cambio.
            Some(delta) => {
                let a1 = i64::from(b1) + delta;
                if a1 < a0.max(0) || a1 > i64::from(columns) {
                    return Err(BAD);
                }
                cur.push(a1 as u32);
                a0 = a1;
                b = if b > 0 { b - 1 } else { b + 1 };
            }
            // Horizontal: dos carreras, la primera del color de a0.
            None => {
                let black = cur.len() % 2 == 1;
                let a1 = (a0.max(0) as u32).saturating_add(bits.run(black)?).min(columns);
                let a2 = a1.saturating_add(bits.run(!black)?).min(columns);
                cur.extend([a1, a2]);
                a0 = i64::from(a2);
            }
        }
    }
    Ok(())
}

/// Decodifica un flujo CCITT a un bit por píxel. Lo que no llegue a decodificarse queda en blanco.
pub fn decode(data: &[u8], p: &Params) -> Result<Bitmap> {
    decode_counted(data, p).0
}

/// Como [`decode`], con lo que ha costado, salga o no: 25 ns por byte leído, 20 por fila y 0,2 por cada byte que sale.
pub fn decode_counted(data: &[u8], p: &Params) -> (Result<Bitmap>, u64) {
    let (mut bits, mut rows, mut wrote) = (Bits { d: data, at: 0 }, 0, 0);
    let done = lines(&mut bits, p, false, (&mut rows, &mut wrote));
    (done, (bits.at / 8) as u64 * 25 + u64::from(rows) * 20 + wrote as u64 / 5)
}

/// Los bytes que ocupa la imagen, sin contar y contando el cierre de bloque que pueda seguir a la última línea, y lo
/// que ha costado mirarlo, como en [`decode_counted`]. `false`: está rota, o no están todas sus líneas. No pasa de la primera
/// rota: buscar la siguiente llevaría hasta el final de otra imagen, o del contenido entero.
pub fn end(data: &[u8], p: &Params) -> (bool, [usize; 2], u64) {
    let (mut bits, mut rows, mut wrote) = (Bits { d: data, at: 0 }, 0, 0);
    let done = lines(&mut bits, p, true, (&mut rows, &mut wrote));
    let first = bits.at.div_ceil(8);
    // Siete ceros de relleno y el blanco que sigue también parecen un fin de línea: por eso se dan los dos.
    while bits.eol() {
        bits.at += usize::from(p.k > 0);
    }
    let whole = done.is_ok() && rows == p.rows && first <= data.len();
    (whole, [first, bits.at.div_ceil(8)], (bits.at / 8) as u64 * 25 + u64::from(rows) * 20 + wrote as u64 / 5)
}

/// Deja en `rows` y en `wrote` las filas que ha leído y los bytes que ha escrito. `strict`: una línea rota es un error.
fn lines(bits: &mut Bits, p: &Params, strict: bool, (rows, wrote): (&mut u32, &mut usize)) -> Result<Bitmap> {
    let columns = if p.columns == 0 { 1728 } else { p.columns };
    // Un byte por cada ocho muestras. La lista de cambios de una fila sigue limitada por su ancho.
    let stride = (columns as usize).div_ceil(8);
    p.limits.check_pixels(columns, 1)?;
    p.limits.check_pixels(stride as u32, p.rows.max(1))?;
    let (white, black) = if p.black_is_1 { (0, 0xFF) } else { (0xFF, 0) };
    let mut out: Vec<u8> = Vec::new();
    // Cambios de color de la línea anterior y de la actual. La de antes de la primera es toda blanca.
    let (mut prev, mut cur) = (vec![columns; 3], Vec::new());
    // Sin /Rows, las líneas que den los datos.
    while (*rows < p.rows || p.rows == 0) && !bits.done() {
        // Delante de cada línea puede haber un fin de línea, con ceros de relleno si las líneas se alinean a
        // byte; sin él, la alineación se salta aquí. Dos seguidos cierran el bloque (T.4 §4.1.4, T.6 §2.4.1).
        let align_first = p.encoded_byte_align && !(p.end_of_line && p.k >= 0);
        if align_first {
            bits.at = bits.at.next_multiple_of(8);
        }
        let mut eols = 0;
        while bits.eol() {
            eols += 1;
        }
        if eols >= 2 {
            break;
        }
        if eols == 0 && p.encoded_byte_align {
            bits.at = bits.at.next_multiple_of(8);
        }
        // Grupo 3 bidimensional: tras el fin de línea, un bit dice cómo viene la línea (T.4 §4.2.2). Si el
        // flujo no trae fines de línea, la primera de cada K es unidimensional.
        let one_d = match p.k {
            0 => true,
            1.. if eols > 0 => {
                let tag = bits.peek(1);
                bits.at += 1;
                if bits.peek(11) == 0 {
                    break; // otro fin de línea: es el cierre
                }
                tag == 1
            }
            1.. => *rows % p.k as u32 == 0,
            _ => false,
        };
        cur.clear();
        let line = if one_d { line_1d(bits, &mut cur, columns) } else { line_2d(bits, &prev, &mut cur, columns) };
        if line.is_err() && bits.done() && cur.is_empty() {
            break; // solo quedaba relleno
        }
        if strict {
            line.clone()?;
        }
        // A la salida: blanco, y cada par de cambios es una carrera negra.
        p.limits.check_pixels(stride as u32, *rows + 1)?;
        out.try_reserve(stride).map_err(|_| Error::Limit("memoria"))?;
        out.resize(out.len() + stride, white);
        *wrote = out.len();
        let row = &mut out[*rows as usize * stride..];
        for pair in cur.chunks(2) {
            let (from, to) = (pair[0] as usize, pair.get(1).map_or(columns, |&v| v) as usize);
            let edge = from.next_multiple_of(8);
            (from..to.min(edge)).for_each(|x| row[x / 8] ^= 0x80 >> (x % 8));
            if to > edge {
                row[edge / 8..to / 8].fill(black);
                (to / 8 * 8..to).for_each(|x| row[x / 8] ^= 0x80 >> (x % 8));
            }
        }
        *rows += 1;
        if line.is_err() && (p.k < 0 || !resync(bits)) {
            break;
        }
        cur.extend([columns; 3]);
        std::mem::swap(&mut prev, &mut cur);
    }
    let rows = if p.rows == 0 { *rows } else { p.rows };
    if rows == 0 {
        return Err(BAD);
    }
    out.try_reserve(rows as usize * stride - out.len()).map_err(|_| Error::Limit("memoria"))?;
    out.resize(rows as usize * stride, white);
    *wrote = out.len();
    Ok(Bitmap { width: columns, height: rows, stride, data: out })
}

/// Tras una línea rota del grupo 3, busca el siguiente fin de línea sin pasarlo.
fn resync(bits: &mut Bits) -> bool {
    while !bits.done() && bits.peek(12) != 1 {
        bits.at += 1;
    }
    !bits.done()
}
