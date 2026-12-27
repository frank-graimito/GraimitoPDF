use crate::{Decoded, MAX_COST, UNPAYABLE};
use std::io::Read;

const WINDOW: usize = 32768;
const CHUNK: usize = 128 * 1024;
const LENGTH: [usize; 29] =
    [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];

#[derive(Clone, Copy)]
pub(crate) struct Bits<'a> {
    pub data: &'a [u8],
    pub pos: usize,
}

impl Bits<'_> {
    #[inline(always)]
    pub fn peek(&self) -> u64 {
        let bytes = &self.data[self.pos >> 3..];
        let word = if let Some(head) = bytes.first_chunk() {
            *head
        } else {
            let mut word = [0; 8];
            word[..bytes.len()].copy_from_slice(bytes);
            word
        };
        u64::from_le_bytes(word) >> (self.pos & 7)
    }
    #[inline(always)]
    pub fn skip(&mut self, n: usize) -> Option<()> {
        let end = self.pos.checked_add(n)?;
        if end > self.data.len().saturating_mul(8) {
            return None;
        }
        self.pos = end;
        Some(())
    }
    pub fn take(&mut self, n: usize) -> Option<usize> {
        let value = self.peek() as usize & ((1 << n) - 1);
        self.skip(n)?;
        Some(value)
    }
    pub fn bytes(&mut self, n: usize) -> Option<&[u8]> {
        let start = self.pos.div_ceil(8);
        let end = start.checked_add(n)?;
        let bytes = self.data.get(start..end)?;
        self.pos = end.checked_mul(8)?;
        Some(bytes)
    }
}

#[derive(Clone, Copy, Default)]
struct Entry {
    bits: u8,
    extra: u8,
    value: u16,
}

/// Las ramas del primer nivel contienen el desplazamiento del segundo y su anchura.
#[derive(Default)]
pub(crate) struct Tree {
    table: Vec<Entry>,
    mask: usize,
}
impl Tree {
    pub fn build(&mut self, lens: &[u8], root: usize, allow_single: bool) -> Option<()> {
        let mut count = [0usize; 16];
        for &n in lens {
            count[n as usize] += 1;
        }
        count[0] = 0;
        let mut codes = [0usize; 16];
        for i in 1..16 {
            codes[i] = (codes[i - 1] + count[i - 1]) * 2;
        }
        let max = (1..16).rev().find(|&i| count[i] != 0)?;
        if codes[max] + count[max] != 1 << max && !(allow_single && max == 1 && count[1] == 1) {
            return None;
        }
        let root = root.min(max);
        self.mask = (1 << root) - 1;
        self.table.clear();
        self.table.try_reserve(1 << root).ok()?;
        self.table.resize(1 << root, Entry::default());
        let mut reversed = [0usize; 704];
        for (i, &n) in lens.iter().enumerate() {
            if n == 0 {
                continue;
            }
            let code = &mut codes[n as usize];
            let rev = code.reverse_bits() >> (usize::BITS - n as u32);
            *code += 1;
            *reversed.get_mut(i)? = rev;
            if n as usize > root {
                let item = &mut self.table[rev & self.mask];
                item.extra = item.extra.max(n - root as u8);
            }
        }
        if max > root {
            for i in 0..=self.mask {
                let extra = self.table[i].extra;
                if extra != 0 {
                    self.table[i].value = u16::try_from(self.table.len()).ok()?;
                    self.table[i].bits = root as u8;
                    self.table.try_reserve(1 << extra).ok()?;
                    self.table.resize(self.table.len() + (1 << extra), Entry::default());
                }
            }
        }
        for (i, &n) in lens.iter().enumerate() {
            if n == 0 {
                continue;
            }
            let rev = reversed[i];
            let e = Entry { bits: n, extra: 0, value: i as u16 };
            let (mut slot, step, end) = if n as usize <= root {
                (rev, 1 << n, 1 << root)
            } else {
                let branch = self.table[rev & self.mask];
                let base = branch.value as usize;
                (base + (rev >> root), 1 << (n as usize - root), base + (1 << branch.extra))
            };
            while slot < end {
                self.table[slot] = e;
                slot += step;
            }
        }
        Some(())
    }
    #[inline(always)]
    pub fn read(&self, b: &mut Bits) -> Option<usize> {
        let e = self.lookup(b.peek())?;
        b.skip(e.bits as usize)?;
        Some(e.value as usize)
    }
    #[inline(always)]
    fn lookup(&self, word: u64) -> Option<Entry> {
        let word = word as usize;
        let mut e = self.table[word & self.mask];
        if e.extra != 0 {
            e = self.table[e.value as usize + ((word >> e.bits) & ((1 << e.extra) - 1))];
        }
        if e.bits == 0 {
            return None;
        }
        Some(e)
    }
}

#[derive(Default)]
struct Tables {
    lit: Tree,
    dist: Tree,
}
impl Tables {
    fn fixed(&mut self) -> Option<()> {
        let mut lens = [8; 288];
        lens[144..256].fill(9);
        lens[256..280].fill(7);
        self.lit.build(&lens, 9, true)?;
        self.dist.build(&[5; 32], 5, true)
    }
    fn dynamic(&mut self, b: &mut Bits) -> Option<()> {
        let nl = 257 + b.take(5)?;
        let nd = 1 + b.take(5)?;
        if nl > 286 {
            return None;
        }
        let nc = 4 + b.take(4)?;
        let mut cl = [0; 19];
        for &idx in &[16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15][..nc] {
            cl[idx] = b.take(3)? as u8;
        }
        self.lit.build(&cl, 7, false)?;
        let mut lens = [0; 318];
        let mut i: usize = 0;
        while i < nl + nd {
            let (value, n) = match self.lit.read(b)? {
                16 => (lens[i.checked_sub(1)?], 3 + b.take(2)?),
                17 => (0, 3 + b.take(3)?),
                18 => (0, 11 + b.take(7)?),
                c => (c as u8, 1),
            };
            if i + n > nl + nd {
                return None;
            }
            lens[i..i + n].fill(value);
            i += n;
        }
        if lens[256] == 0 {
            return None;
        }
        self.lit.build(&lens[..nl], 10, true)?;
        if lens[nl..nl + nd].iter().all(|&x| x == 0) {
            self.dist.mask = 0;
            self.dist.table = vec![Entry::default()];
            Some(())
        } else {
            self.dist.build(&lens[nl..nl + nd], 8, true)
        }
    }
}

#[derive(Default)]
struct Decoder {
    /// Las de los códigos fijos, que son siempre las mismas y se montan una vez, y las del bloque dinámico en curso.
    codes: [(fast::Fast, Tables); 2],
    /// El bloque en curso es dinámico.
    dynamic: bool,
    active: bool,
    last: bool,
    /// Nanosegundos gastados en empezar bloques, que la salida no enseña: los hay que no dan ni un byte. Depende solo de
    /// los bloques: montar las tablas fijas, una vez por hilo, no se cuenta.
    cost: u64,
}
/// Lo que se tarda en empezar un bloque, y en montar tablas.
const BLOCK: u64 = 12;
const TABLES: u64 = 4500;

#[inline(always)]
fn copy_match<T: Copy>(out: &mut [T], p: usize, d: usize, n: usize) {
    if d >= 16 && n <= 16 {
        let word: [T; 16] = *out[p - d..].first_chunk().unwrap();
        out[p..p + 16].copy_from_slice(&word);
    } else if d >= n {
        out.copy_within(p - d..p - d + n, p);
    } else if d == 1 {
        let value = out[p - 1];
        out[p..p + n].fill(value);
    } else {
        let mut copied = 0;
        while copied < n {
            let take = (n - copied).min(d + copied);
            out.copy_within(p - d..p - d + take, p + copied);
            copied += take;
        }
    }
}

impl Decoder {
    /// Se detiene entre símbolos. El destino incluye espacio para el último match o bloque literal.
    fn block<T: From<u8> + Copy>(&mut self, b: &mut Bits, out: &mut [T], pos: &mut usize, stop: usize) -> Option<()> {
        if !self.active {
            // Los fijos vacíos, de diez bits, se saltan de un tirón: caben cientos de millones en lo que infla otro filtro.
            while b.peek() & 1023 == 2 && b.skip(10).is_some() {}
            self.cost += BLOCK;
            self.last = b.take(1)? != 0;
            match b.take(2)? {
                0 => {
                    let n = u16::from_le_bytes(b.bytes(2)?.try_into().ok()?) as usize;
                    if n ^ b.take(16)? != 65535 {
                        return None;
                    }
                    let available = n.min(b.data.len() - (b.pos >> 3));
                    let bytes = b.bytes(available)?;
                    for (dst, &v) in out[*pos..*pos + available].iter_mut().zip(bytes) {
                        *dst = T::from(v)
                    }
                    *pos += available;
                    return (available == n).then_some(());
                }
                1 => {
                    let (fast, tables) = &mut self.codes[0];
                    if tables.lit.mask == 0 {
                        tables.fixed()?;
                        fast.build(tables)?;
                    }
                    self.dynamic = false;
                }
                2 => {
                    self.cost += TABLES;
                    let (fast, tables) = &mut self.codes[1];
                    tables.dynamic(b)?;
                    fast.build(tables)?;
                    self.dynamic = true;
                }
                _ => return None,
            }
            self.active = true;
        }
        let (fast, tables) = &self.codes[self.dynamic as usize];
        while *pos < stop {
            fast.run(b, out, pos, stop);
            if *pos >= stop {
                break;
            }

            // Un par longitud/distancia ocupa como máximo 15+5+15+13 bits.
            let word = b.peek();
            let e = tables.lit.lookup(word)?;
            let c = e.value as usize;
            if c <= 256 {
                b.skip(e.bits as usize)?;
                if c == 256 {
                    self.active = false;
                    break;
                }
                out[*pos] = T::from(c as u8);
                *pos += 1;
            } else {
                let k = c - 257;
                let le = if k == 28 { 0 } else { (k / 4).saturating_sub(1) };
                let n = *LENGTH.get(k)? + ((word >> e.bits) as usize & ((1 << le) - 1));
                let shift = e.bits as usize + le;
                let de = tables.dist.lookup(word >> shift)?;
                let code = de.value as usize;
                if code >= 30 {
                    return None;
                }
                let extra = (code / 2).saturating_sub(1);
                let used = shift + de.bits as usize;
                let d = if code < 4 {
                    code + 1
                } else {
                    1 + ((2 + (code & 1)) << extra) + ((word >> used) as usize & ((1 << extra) - 1))
                };
                b.skip(used + extra)?;
                if d > *pos {
                    return None;
                }
                copy_match(out, *pos, d, n);
                *pos += n;
            }
        }
        Some(())
    }
}

#[derive(Clone, Copy, Default)]
struct Adler(u32, u32);
impl Adler {
    fn update(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(5552) {
            #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
            let tail = self.neon(chunk);
            #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
            let tail = chunk;
            for &v in tail {
                self.0 += v as u32;
                self.1 += self.0;
            }
            self.0 %= 65521;
            self.1 %= 65521;
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    fn neon<'a>(&mut self, chunk: &'a [u8]) -> &'a [u8] {
        use std::arch::aarch64::*;
        let (words, tail) = chunk.as_chunks::<32>();
        // En cada grupo el primer byte pesa 32, el último 1. Los grupos
        // anteriores aportan 32 veces su suma. Con 5552 bytes todo cabe en u32.
        // SAFETY: NEON habilitado y cargas de 16 bytes dentro de cada grupo de 32.
        unsafe {
            let weights: [u8; 32] = std::array::from_fn(|i| 32 - i as u8);
            let u = vld1q_u8(weights.as_ptr());
            let v = vld1q_u8(weights.as_ptr().add(16));
            let mut sums = vdupq_n_u32(0);
            let mut cross = sums;
            let mut inner = sums;
            for word in words {
                let x = vld1q_u8(word.as_ptr());
                let y = vld1q_u8(word.as_ptr().add(16));
                cross = vaddq_u32(cross, sums);
                sums = vpadalq_u16(sums, vaddq_u16(vpaddlq_u8(x), vpaddlq_u8(y)));
                let w = vmull_u8(vget_low_u8(x), vget_low_u8(u));
                let w = vmlal_high_u8(w, x, u);
                let w = vmlal_u8(w, vget_low_u8(y), vget_low_u8(v));
                inner = vpadalq_u16(inner, vmlal_high_u8(w, y, v));
            }
            self.1 += self.0 * (words.len() * 32) as u32 + 32 * vaddvq_u32(cross) + vaddvq_u32(inner);
            self.0 += vaddvq_u32(sums);
        }
        tail
    }
    fn value(self) -> usize {
        ((self.1 << 16) | self.0) as usize
    }
}

fn header(data: &[u8]) -> bool {
    data.len() >= 2 && data[0] & 15 == 8 && data[0] <= 120 && u16::from_be_bytes([data[0], data[1]]).is_multiple_of(31)
}

/// Entrada prestada, ventana y un solo trozo de salida. Al llegar a EOF, consultar `complete()`.
pub struct InflateReader<'a> {
    bits: Bits<'a>,
    decoder: Decoder,
    wrapped: bool,
    damaged: bool,
    adler: Adler,
    buffer: Vec<u8>,
    start: usize,
    end: usize,
    remaining: usize,
    done: bool,
    valid: bool,
    /// Con más `Decoder::cost` que esto, se para.
    most: u64,
}
impl<'a> InflateReader<'a> {
    pub fn new(data: &'a [u8], max_out: usize) -> Self {
        Self::open(data, max_out, u64::MAX)
    }
    /// Se para si sus bloques cuestan más de `most`: ver [`Self::cost`].
    pub fn open(data: &'a [u8], max_out: usize, most: u64) -> Self {
        // Un primer bloque sin comprimir puede empezar con un CMF aparente:
        // los cinco bits de relleno no tienen significado en DEFLATE crudo.
        let stored = data.len() >= 5 && data[0] & 6 == 0 && data[1] ^ data[3] == 255 && data[2] ^ data[4] == 255;
        let mut reader = Self { most, ..Self::start(data, max_out, header(data)) };
        if data.len() < 2 || (reader.wrapped && !stored) {
            return reader;
        }
        if stored {
            if reader.wrapped {
                reader.refill();
                if !reader.done || reader.valid {
                    return reader;
                }
            }
            return reader.raw(max_out);
        }
        // CMF o FLG dañado. Si también podría ser crudo, dar prioridad a ese
        // formato cuando el primer trozo se puede leer correctamente.
        if data[0] & 15 == 8 || matches!(data[1], 1 | 94 | 156 | 218) {
            if data[0] & 15 != 8 {
                reader.refill();
                if !reader.done || reader.valid || reader.remaining == 0 {
                    return reader;
                }
            }
            let mut repaired = reader.raw(max_out);
            repaired.bits.pos = 16;
            repaired.damaged = true;
            if reader.end != 0 {
                repaired.refill();
                if !repaired.valid && repaired.end <= reader.end {
                    reader.decoder.cost = repaired.decoder.cost;
                    return reader;
                }
            }
            return repaired;
        }
        reader
    }
    fn start(data: &'a [u8], max_out: usize, wrapped: bool) -> Self {
        let dict = wrapped && data[1] & 32 != 0;
        Self {
            bits: Bits { data, pos: if wrapped { 16 } else { 0 } },
            decoder: Decoder::default(),
            wrapped,
            damaged: false,
            adler: Adler(1, 0),
            buffer: Vec::new(),
            start: 0,
            end: 0,
            remaining: max_out,
            done: dict || data.len() > usize::MAX / 8,
            valid: false,
            most: u64::MAX,
        }
    }
    /// Desde el principio otra vez, sin cabecera. Lo gastado hasta aquí, gastado está.
    fn raw(&self, max_out: usize) -> Self {
        let mut reader = Self { most: self.most, ..Self::start(self.bits.data, max_out, false) };
        reader.decoder.cost = self.decoder.cost;
        reader
    }
    /// Lo de [`Decoded::cost`], de lo leído hasta ahora.
    pub fn cost(&self) -> u64 {
        if self.decoder.cost > self.most { UNPAYABLE } else { self.decoder.cost }
    }
    pub fn complete(&self) -> bool {
        self.valid && !self.damaged && self.start == self.end
    }
    fn refill(&mut self) {
        let keep = self.end.min(WINDOW);
        self.buffer.copy_within(self.end - keep..self.end, 0);
        self.start = keep;
        self.end = keep;
        let stop = keep + CHUNK.min(self.remaining.saturating_add(1));
        let needed = stop + 65535;
        if self.buffer.len() < needed {
            if self.buffer.try_reserve_exact(needed - self.buffer.len()).is_err() {
                self.done = true;
                return;
            }
            self.buffer.resize(needed, 0);
        }
        while self.end < stop {
            if self.decoder.block(&mut self.bits, &mut self.buffer, &mut self.end, stop).is_none() {
                self.done = true;
                break;
            }
            if self.decoder.last && !self.decoder.active {
                self.done = true;
                self.valid = true;
                break;
            }
            if self.decoder.cost > self.most {
                self.done = true;
                break;
            }
        }
        if self.end - keep > self.remaining {
            self.done = true;
            self.valid = false;
            self.end = keep + self.remaining;
        }
        self.remaining -= self.end - keep;
        if self.wrapped {
            self.adler.update(&self.buffer[keep..self.end]);
            if self.valid {
                self.valid = self.bits.bytes(4).is_some_and(|s| s == (self.adler.value() as u32).to_be_bytes());
            }
        }
    }
    pub fn next_chunk(&mut self) -> Option<&[u8]> {
        if self.start == self.end && !self.done {
            self.refill()
        }
        let s = self.start;
        self.start = self.end;
        (s != self.end).then(|| &self.buffer[s..self.end])
    }
}
impl Read for InflateReader<'_> {
    fn read(&mut self, dst: &mut [u8]) -> std::io::Result<usize> {
        if self.start == self.end && !self.done && !dst.is_empty() {
            self.refill()
        }
        let n = dst.len().min(self.end - self.start);
        dst[..n].copy_from_slice(&self.buffer[self.start..self.start + n]);
        self.start += n;
        Ok(n)
    }
}

fn collect(mut reader: InflateReader) -> Decoded {
    let mut out = Decoded::default();
    while let Some(bytes) = reader.next_chunk() {
        if out.data.try_reserve(bytes.len()).is_err() {
            return out;
        }
        out.data.extend_from_slice(bytes);
    }
    out.complete = reader.complete();
    out.cost = reader.cost();
    out
}

/// zlib o DEFLATE crudo. Conserva el prefijo aunque falte el final o falle Adler-32.
pub fn inflate(data: &[u8], max_out: usize) -> Decoded {
    collect(InflateReader::open(data, max_out, MAX_COST))
}

/// Verifica el flujo por trozos sin retener la salida. Devuelve si está
/// completo, los bytes leídos (incluido Adler si hay zlib) y lo que ha costado:
/// un nanosegundo por byte producido y lo de sus bloques, como en [`Decoded::cost`].
pub fn inflate_counted(data: &[u8], max_out: usize) -> (bool, usize, usize) {
    let mut r = InflateReader::open(data, max_out, MAX_COST);
    let mut produced = 0;
    while let Some(bytes) = r.next_chunk() {
        produced += bytes.len();
    }
    let blocks = usize::try_from(r.cost()).unwrap_or(usize::MAX / 2);
    (r.complete(), r.bits.pos.div_ceil(8), produced + blocks)
}

#[test]
fn raw_zlib_limit_checksum() {
    let z = [120, 156, 75, 76, 74, 78, 164, 18, 2, 0, 67, 89, 28, 183];
    for data in [&z[..], &z[2..10]] {
        assert_eq!(inflate(data, 75), Decoded { data: b"abc".repeat(25), complete: true, cost: BLOCK });
        assert_eq!(inflate(data, 74), Decoded { data: b"abc".repeat(25)[..74].to_vec(), complete: false, cost: BLOCK });
    }
    assert_eq!(inflate(&z[..12], 100), Decoded { data: b"abc".repeat(25), complete: false, cost: BLOCK });
}

/// Los códigos fijos no se montan en cada bloque, y lo que cuestan los demás se cuenta y tiene un tope.
#[test]
fn blocks_without_output() {
    let repeat = |unit: u128, bits: usize, n: usize| {
        let (mut out, mut acc, mut held) = (Vec::new(), 0u128, 0);
        for _ in 0..n {
            acc |= unit << held;
            held += bits;
            while held >= 8 {
                out.push(acc as u8);
                acc >>= 8;
                held -= 8;
            }
        }
        out
    };
    // Un millón de bloques fijos vacíos y otro de una letra: montando sus tablas en cada uno serían ocho segundos.
    let now = std::time::Instant::now();
    assert!(inflate(&repeat(2, 10, 1 << 20), 9).data.is_empty());
    let letter = 2 | 0b00001010 << 3; // el código de un blanco, 0x50, del revés
    assert_eq!(inflate(&repeat(letter, 18, 1 << 20), 1 << 21).data, vec![b' '; 1 << 20]);
    assert!(now.elapsed().as_secs() < 3);
    // El bloque dinámico más corto, que solo sabe acabar: longitudes 18 y 1 de un bit, 138 + 118 ceros y el 256.
    let unit = 2 << 1 | 14 << 13 | 1 << 23 | 1 << 68 | (1 | 127 << 1 | 1 << 8 | 107 << 9) << 71;
    let data = repeat(unit, 90, 100);
    let all = inflate(&data, 9);
    assert!(all.data.is_empty() && all.cost > 100 * 4000, "{}", all.cost);
    assert_eq!(inflate_counted(&data, 9).2 as u64, all.cost);
    assert_eq!(collect(InflateReader::open(&data, 9, 10 * 4000)).cost, UNPAYABLE);
}

mod ahead;
mod parallel;
pub use ahead::inflate_ahead;
pub use parallel::{inflate_parallel, inflate_parallel_map};

mod fast;
