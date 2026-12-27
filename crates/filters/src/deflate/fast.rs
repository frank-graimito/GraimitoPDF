//! Tabla directa para el bucle interior: una entrada resuelve casi siempre un par longitud/distancia o dos
//! literales, y las copias cortas no miran la distancia. Un fallo vuelve al árbol de dos niveles sin consumir
//! el símbolo. Solo se entra con margen para lecturas y copias enteras.
use super::*;

/// Bits del índice de la tabla de literales y longitudes.
const WIDE: usize = 11;
/// Marca de una entrada con uno o dos literales; su número va en los bits 16 y 17.
const LITERAL: u64 = 1 << 31;

/// Cada entrada: bits totales (0), bits hasta los extra (8), máscara de estos (16) y base (32).
/// Longitud sola: base = longitud + 256. Par: base de la distancia, y la longitud en 48.
#[derive(Default)]
pub(super) struct Fast {
    lit: Vec<u64>,
    dist: Vec<u64>,
}
fn pack(base: usize, extra: usize, bits: usize) -> u64 {
    ((base as u64) << 32) | (((1u64 << extra) - 1) << 16) | ((bits as u64) << 8) | (bits + extra) as u64
}
fn literal(e: Entry) -> u64 {
    let (code, bits) = (e.value as usize, e.bits as usize);
    match code {
        _ if bits == 0 || bits > WIDE => 0,
        0..=255 => LITERAL | ((code as u64) << 32) | (1 << 16) | bits as u64,
        257..=285 => {
            pack(256 + LENGTH[code - 257], if code == 285 { 0 } else { ((code - 257) / 4).saturating_sub(1) }, bits)
        }
        _ => 0,
    }
}
fn distance(e: &Entry) -> u64 {
    let (code, bits) = (e.value as usize, e.bits as usize);
    match code {
        _ if e.extra != 0 || bits == 0 => 0,
        0..=3 => pack(code + 1, 0, bits),
        4..=29 => {
            let n = code / 2 - 1;
            pack(1 + ((2 + (code & 1)) << n), n, bits)
        }
        _ => 0,
    }
}
/// Escribe en `ptr` los 16 valores que siguen a un periodo de `d`: lo que copia un par de hasta 16.
///
/// # Safety
/// Tiene que haber `d >= 1` valores antes de `ptr` y 16 desde él, todos escribibles e iniciados.
#[inline(always)]
unsafe fn copy_short<T: Copy>(ptr: *mut T, d: usize) {
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    if size_of::<T>() == 1 {
        use std::arch::aarch64::*;
        /// De los 16 bytes que hay desde `d` atrás, cuál va en cada sitio.
        const PERIOD: [[u8; 16]; 17] = {
            let mut t = [[0; 16]; 17];
            let mut d = 1;
            while d < 17 {
                let mut i = 0;
                while i < 16 {
                    t[d][i] = (i % d) as u8;
                    i += 1;
                }
                d += 1;
            }
            t
        };
        let ptr = ptr.cast::<u8>();
        // SAFETY: lo garantiza quien llama; T ocupa un byte. Con d < 16 se leen bytes aún sin escribir, pero
        // iniciados, que la tabla descarta: así no hay que preguntar por la distancia.
        unsafe {
            let v = vld1q_u8(PERIOD.get_unchecked(d.min(16)).as_ptr());
            vst1q_u8(ptr, vqtbl1q_u8(vld1q_u8(ptr.sub(d)), v));
        }
        return;
    }
    // SAFETY: lo garantiza quien llama.
    unsafe {
        if d >= 16 {
            std::ptr::copy_nonoverlapping(ptr.sub(d), ptr, 16);
        } else {
            for i in 0..16 {
                *ptr.add(i) = *ptr.add(i).sub(d);
            }
        }
    }
}
impl Fast {
    pub(super) fn build(&mut self, tables: &Tables) -> Option<()> {
        self.dist.clear();
        self.dist.try_reserve(tables.dist.mask + 1).ok()?;
        self.dist.extend(tables.dist.table[..=tables.dist.mask].iter().map(distance));
        self.lit.clear();
        self.lit.try_reserve(1 << WIDE).ok()?;
        let root = tables.lit.mask + 1;
        self.lit.extend(tables.lit.table[..root].iter().map(|&e| if e.extra == 0 { literal(e) } else { 0 }));
        while self.lit.len() < 1 << WIDE {
            self.lit.extend_from_within(..);
        }
        for i in (0..root).filter(|&i| tables.lit.table[i].extra != 0) {
            for j in (i..1 << WIDE).step_by(root) {
                self.lit[j] = tables.lit.lookup(j as u64).map_or(0, literal);
            }
        }
        // Lo que sobra del índice puede traer ya el código siguiente. De mayor a menor: solo se consultan
        // índices menores, que siguen siendo entradas simples. El 0 se consulta a sí mismo.
        let (lit, dist, dm) = (&mut self.lit[..1 << WIDE], &self.dist[..], tables.dist.mask);
        for i in (0..1 << WIDE).rev() {
            let one = lit[i];
            let shift = one as u8 as u32;
            let rest = i >> shift;
            let two = if one & LITERAL != 0 {
                let next = lit[rest];
                let fits = next & LITERAL != 0 && shift + (next as u8 as u32) <= WIDE as u32;
                let both = one + (1 << 16) + ((next >> 32 & 255) << 40) + (next & 255);
                if fits { both } else { one }
            } else {
                let far = dist[rest & dm];
                let fits = one != 0 && far != 0 && shift + (far >> 8 & 255) as u32 <= WIDE as u32;
                let n = (one >> 32).wrapping_sub(256) + ((i as u64 >> (one >> 8 & 63)) & (one >> 16 & 65535));
                if fits { (n << 48) | (far + 257 * shift as u64) } else { one }
            };
            lit[i] = two;
        }
        Some(())
    }
    #[inline(always)]
    pub(super) fn run<T: From<u8> + Copy>(&self, b: &mut Bits, out: &mut [T], pos: &mut usize, stop: usize) {
        let Some(mut lane) = self.lane(b, out, *pos, stop) else { return };
        while lane.more() && lane.step() {}
        (b.pos, *pos) = lane.close();
    }

    /// Dos flujos a la vez: cada símbolo espera al anterior del suyo, y mientras tanto el núcleo adelanta el otro. Se para
    /// en cuanto uno llega a su tope de `stop` o no puede seguir por aquí, y dice cuáles.
    #[inline(never)]
    pub(super) fn both<T: From<u8> + Copy, U: From<u8> + Copy>(
        [f, g]: [&Fast; 2],
        [b, c]: &mut [Bits; 2],
        out: &mut [T],
        other: &mut [U],
        [p, q]: [&mut usize; 2],
        stop: [usize; 2],
    ) -> [bool; 2] {
        let (Some(mut x), Some(mut y)) = (f.lane(b, out, *p, stop[0]), g.lane(c, other, *q, stop[1])) else {
            return [f.lane(b, out, *p, stop[0]).is_none(), g.lane(c, other, *q, stop[1]).is_none()];
        };
        let mut stuck = [false; 2];
        while x.more() & y.more() && stuck == [false; 2] {
            stuck = [!x.step(), !y.step()];
        }
        stuck = [stuck[0] | !x.more(), stuck[1] | !y.more()];
        (b.pos, *p) = x.close();
        (c.pos, *q) = y.close();
        stuck
    }

    #[inline(always)]
    fn lane<'a, T>(&'a self, b: &Bits<'a>, out: &'a mut [T], pos: usize, stop: usize) -> Option<Lane<'a, T>> {
        let end = b.data.len().checked_sub(16)?;
        // Tras `stop` cabe el par más largo, redondeado, y el bloque que se escribe de más.
        if b.pos / 8 > end || pos >= stop || out.len().saturating_sub(stop) < 258 + 48 {
            return None;
        }
        let lit = <&[u64; 1 << WIDE]>::try_from(&self.lit[..]).ok()?;
        let (word, left, cursor) = (b.peek(), 64 - (b.pos & 7), b.pos / 8 + 8);
        Some(Lane { lit, dist: &self.dist, data: b.data, end, word, left, cursor, out, pos, stop })
    }
}

/// Un flujo en el bucle rápido. Antes de cada [`Lane::step`] hay que mirar [`Lane::more`].
struct Lane<'a, T> {
    lit: &'a [u64; 1 << WIDE],
    dist: &'a [u64],
    data: &'a [u8],
    end: usize,
    word: u64,
    left: usize,
    cursor: usize,
    out: &'a mut [T],
    pos: usize,
    stop: usize,
}

impl<T: From<u8> + Copy> Lane<'_, T> {
    #[inline(always)]
    fn more(&self) -> bool {
        (self.pos < self.stop) & (self.cursor <= self.end + 8)
    }
    #[inline(always)]
    fn close(self) -> (usize, usize) {
        (self.cursor * 8 - self.left, self.pos)
    }
    /// Un símbolo, un par o dos literales. `false`, sin tocar nada, si no está en las tablas.
    #[inline(always)]
    fn step(&mut self) -> bool {
        let (word, p) = (self.word, self.pos);
        // SAFETY: cursor deja ocho bytes de lectura: `more`.
        let next = u64::from_le(unsafe { self.data.as_ptr().add(self.cursor).cast::<u64>().read_unaligned() });
        let e = self.lit[word as usize & ((1 << WIDE) - 1)];
        let mut used = e as u8 as usize;
        if e & LITERAL != 0 {
            // SAFETY: p < stop, y detrás de stop hay sitio de sobra: `more` y `lane`.
            unsafe {
                *self.out.get_unchecked_mut(p) = T::from((e >> 32) as u8);
                *self.out.get_unchecked_mut(p + 1) = T::from((e >> 40) as u8);
            }
            self.pos = p + ((e >> 16) as usize & 3);
        } else {
            let mut n = (e >> 48) as usize;
            let mut d = (e >> 32) as u16 as usize + (word.wrapping_shr((e >> 8) as u32) & (e >> 16)) as u16 as usize;
            if n == 0 {
                let w = word.wrapping_shr(e as u32);
                let far = self.dist[w as usize & (self.dist.len() - 1)];
                if e == 0 || far == 0 {
                    return false;
                }
                n = d - 256;
                d = (far >> 32) as usize + (w.wrapping_shr((far >> 8) as u32) & (far >> 16)) as u16 as usize;
                used += far as u8 as usize;
            }
            if d > p {
                return false;
            }
            if n <= 32 && d >= 32 {
                // Lo normal en un texto. Preguntar además si caben en 16 es una moneda al aire: se copian los 32.
                // SAFETY: d <= p < stop, detrás de stop hay sitio de sobra y no se pisan.
                unsafe {
                    let to = self.out.as_mut_ptr().add(p);
                    std::ptr::copy_nonoverlapping(to.sub(d), to, 32);
                }
            } else if n <= 16 {
                // SAFETY: 1 <= d <= p < stop, y detrás de stop hay sitio de sobra.
                unsafe { copy_short(self.out.as_mut_ptr().add(p), d) };
            } else {
                copy_match(self.out, p, d, n);
            }
            self.pos = p + n;
        }
        // Quedan siempre 57..64 bits al entrar y se gastan a lo sumo 48.
        let left = self.left - used;
        self.word = (word >> used) | (next << left);
        self.cursor += (64 - left) / 8;
        self.left = 64 - ((64 - left) & 7);
        true
    }
}
