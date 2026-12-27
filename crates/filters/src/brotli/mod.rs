//! Decodificación Brotli (RFC 7932). La ventana se consulta en la propia salida.
use crate::{
    Decoded, MAX_COST, UNPAYABLE,
    deflate::{Bits, Tree},
};
use gr_base::try_vec;
mod transforms;
use transforms::TRANSFORMS;

enum Code {
    One(usize),
    Many(Tree),
}
impl Code {
    fn read(&self, b: &mut Bits) -> Option<usize> {
        match self {
            Self::One(v) => Some(*v),
            Self::Many(t) => t.read(b),
        }
    }
    fn tree(lens: &[u8]) -> Option<Self> {
        let mut tree = Tree::default();
        tree.build(lens, 8, false)?;
        Some(Self::Many(tree))
    }
    fn parse(b: &mut Bits, size: usize) -> Option<Self> {
        let skip = b.take(2)?;
        let mut lengths = [0u8; 704];
        let lens = lengths.get_mut(..size)?;
        if skip == 1 {
            let count = 1 + b.take(2)?;
            let width = (size - 1).ilog2() as usize + 1;
            let mut ids = [0; 4];
            for v in &mut ids[..count] {
                *v = b.take(width)?;
                if *lens.get(*v)? != 0 {
                    return None;
                }
                lens[*v] = 1;
            }
            match count {
                1 => return Some(Self::One(ids[0])),
                2 => {}
                3 => {
                    lens[ids[1]] = 2;
                    lens[ids[2]] = 2;
                }
                _ => {
                    let values = if b.take(1)? == 0 { [2; 4] } else { [1, 2, 3, 3] };
                    for (i, n) in ids.into_iter().zip(values) {
                        lens[i] = n
                    }
                }
            }
        } else {
            let mut cl = [0; 18];
            let mut space = 32usize;
            for &i in &[1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15][skip..] {
                cl[i] = match b.take(2)? {
                    0 => 0,
                    1 => 4,
                    2 => 3,
                    _ if b.take(1)? == 0 => 2,
                    _ if b.take(1)? == 0 => 1,
                    _ => 5,
                };
                if cl[i] != 0 {
                    space = space.checked_sub(32 >> cl[i])?;
                    if space == 0 {
                        break;
                    }
                }
            }
            let code = if cl.iter().filter(|&&n| n != 0).count() == 1 {
                Self::One(cl.iter().position(|&n| n != 0)?)
            } else {
                Self::tree(&cl)?
            };
            let (mut pos, mut prev, mut repeat, mut last) = (0usize, 8, 0usize, 0);
            let mut free = 32768usize;
            while free != 0 {
                let v = code.read(b)?;
                if last != v {
                    repeat = 0
                }
                last = v;
                let (n, len) = if v < 16 {
                    if v != 0 {
                        prev = v
                    }
                    (1, v)
                } else {
                    let width = v - 14;
                    let old = repeat;
                    repeat = (old.saturating_sub(2) << width) + 3 + b.take(width)?;
                    (repeat - old, if v == 16 { prev } else { 0 })
                };
                lens.get_mut(pos..pos + n)?.fill(len as u8);
                pos += n;
                if len != 0 {
                    free = free.checked_sub(n * (32768 >> len))?
                }
            }
        }
        Self::tree(lens)
    }
}
fn number(b: &mut Bits) -> Option<usize> {
    if b.take(1)? == 0 {
        return Some(1);
    }
    let width = b.take(3)?;
    Some(1 + (1 << width) + b.take(width)?)
}
const RUN: [usize; 26] = [2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 7, 8, 9, 10, 11, 12, 13, 24];
const INSERT: [usize; 24] = [0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 12, 14, 24];
const COPY: [usize; 24] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 24];
fn length(b: &mut Bits, widths: &[usize], index: usize, base: usize) -> Option<usize> {
    Some(base + widths[..index].iter().map(|n| 1usize << n).sum::<usize>() + b.take(widths[index])?)
}
struct Switch {
    types: usize,
    prev: usize,
    current: usize,
    remaining: usize,
    kind: Code,
    count: Code,
}
impl Switch {
    fn parse(b: &mut Bits) -> Option<Self> {
        let types = number(b)?;
        let (kind, count, remaining) = if types == 1 {
            (Code::One(0), Code::One(0), usize::MAX)
        } else {
            let kind = Code::parse(b, types + 2)?;
            let count = Code::parse(b, 26)?;
            let index = count.read(b)?;
            (kind, count, length(b, &RUN, index, 1)?)
        };
        Some(Self { types, kind, count, prev: 1, current: 0, remaining })
    }
    /// El tipo de lo que toca. Suma a `cost` los cambios de tipo, que puede haber uno por letra.
    fn next(&mut self, b: &mut Bits, cost: &mut u64) -> Option<usize> {
        if self.remaining == 0 {
            *cost += 20;
            let next = match self.kind.read(b)? {
                0 => self.prev,
                1 => (self.current + 1) % self.types,
                n => n - 2,
            };
            self.prev = self.current;
            self.current = next;
            let index = self.count.read(b)?;
            self.remaining = length(b, &RUN, index, 1)?;
        }
        self.remaining -= 1;
        Some(self.current)
    }
}
fn map(b: &mut Bits, size: usize) -> Option<(usize, Vec<u8>)> {
    let n = number(b)?;
    let mut ids = try_vec(size, 0u8).ok()?;
    if n > 1 {
        let rle = if b.take(1)? == 0 { 0 } else { 1 + b.take(4)? };
        let code = Code::parse(b, n + rle)?;
        let mut pos = 0;
        while pos < size {
            let v = code.read(b)?;
            if v != 0 && v <= rle {
                pos += (1 << v) + b.take(v)?;
                if pos > size {
                    return None;
                }
            } else {
                ids[pos] = v.saturating_sub(rle) as u8;
                pos += 1;
            }
        }
        if b.take(1)? != 0 {
            let mut mtf: [u8; 256] = std::array::from_fn(|i| i as u8);
            for v in &mut ids {
                mtf[..=*v as usize].rotate_right(1);
                *v = mtf[0];
            }
        }
        let mut seen = [false; 256];
        for &v in &ids {
            seen[v as usize] = true
        }
        if seen[..n].contains(&false) {
            return None;
        }
    }
    Some((n, ids))
}
fn codes(b: &mut Bits, n: usize, size: usize) -> Option<Vec<Code>> {
    let mut result = Vec::new();
    result.try_reserve_exact(n).ok()?;
    for _ in 0..n {
        result.push(Code::parse(b, size)?)
    }
    Some(result)
}
fn context(data: &[u8], mode: usize) -> usize {
    const LUT: &[u8; 768] = include_bytes!("context.bin");
    let mut iter = data.iter().rev().copied();
    let x = iter.next().unwrap_or(0) as usize;
    let y = iter.next().unwrap_or(0) as usize;
    match mode {
        0 => x & 63,
        1 => x >> 2,
        2 => (LUT[x] | LUT[256 + y]) as usize,
        _ => ((LUT[512 + x] << 3) | LUT[512 + y]) as usize,
    }
}
fn dictionary(out: &mut Decoded, id: usize, len: usize, limit: usize) -> Option<()> {
    const DICT: &[u8; 122784] = include_bytes!("dictionary.bin");
    const DEPTH: [usize; 25] = [0, 0, 0, 0, 10, 10, 11, 11, 10, 10, 10, 10, 10, 9, 9, 8, 7, 7, 8, 7, 7, 6, 6, 5, 5];
    if !(4..=24).contains(&len) {
        return None;
    }
    let depth = DEPTH[len];
    let base = (4..len).map(|i| i << DEPTH[i]).sum::<usize>() + len * (id & ((1 << depth) - 1));
    let &(prefix, op, suffix) = TRANSFORMS.get(id >> depth)?;
    let mut buf = [0; 24];
    buf[..len].copy_from_slice(&DICT[base..base + len]);
    let word = match op {
        3..=11 => &buf[(op as usize - 2).min(len)..len],
        12..=20 => &buf[..len.saturating_sub(op as usize - 11)],
        _ => {
            if op != 0 {
                let mut i = 0;
                while i < len {
                    let step = match buf[i] {
                        0..=191 => 1,
                        192..=223 => 2,
                        _ => 3,
                    };
                    if i + step <= len && (step > 1 || buf[i].is_ascii_lowercase()) {
                        buf[i + step - 1] ^= if step == 3 { 5 } else { 32 };
                    }
                    if op == 1 {
                        break;
                    }
                    i += step;
                }
            }
            &buf[..len]
        }
    };
    for part in [prefix, word, suffix] {
        out.append(part, limit)?
    }
    Some(())
}
fn distance(b: &mut Bits, code: usize, recent: &[usize; 4], direct: usize, post: usize) -> Option<usize> {
    match code {
        0..=3 => Some(recent[code]),
        4..=15 => {
            let d = recent[(code - 4) / 6];
            let shift = 1 + (code - 4) % 6 / 2;
            if code & 1 == 0 { d.checked_sub(shift).filter(|&v| v > 0) } else { Some(d + shift) }
        }
        _ if code < 16 + direct => Some(code - 15),
        _ => {
            let x = code - direct - 16;
            let high = x >> post;
            let extra = 1 + (high >> 1);
            let offset = ((2 + (high & 1)) << extra) - 4;
            Some(((offset + b.take(extra)?) << post) + (x & ((1 << post) - 1)) + direct + 1)
        }
    }
}

fn compressed(
    b: &mut Bits,
    out: &mut Decoded,
    end: usize,
    limit: usize,
    window: usize,
    recent: &mut [usize; 4],
) -> Option<()> {
    let mut literals = Switch::parse(b)?;
    let mut commands = Switch::parse(b)?;
    let mut distances = Switch::parse(b)?;
    let post = b.take(2)?;
    let direct = b.take(4)? << post;
    let mut modes = [0; 256];
    for x in &mut modes[..literals.types] {
        *x = b.take(2)?
    }
    let (nl, ml) = map(b, 64 * literals.types)?;
    let (nd, md) = map(b, 4 * distances.types)?;
    let far = 16 + direct + (48 << post);
    let lc = codes(b, nl, 256)?;
    let cc = codes(b, commands.types, 704)?;
    let dc = codes(b, nd, far)?;
    // Un bloque de un byte puede traer cientos de árboles y un mapa de 16.384 entradas.
    let trees = |all: &[Code], symbols| {
        all.iter().map(|c| 30 + if let Code::Many(_) = c { 3 * symbols } else { 0 }).sum::<usize>()
    };
    let maps = if nl > 1 { 4 * ml.len() } else { 0 } + if nd > 1 { 4 * md.len() } else { 0 };
    let tables = maps + trees(&lc, 256) + trees(&cc, 704) + trees(&dc, far);
    out.cost += (250 + tables + 3 * (end - out.data.len())) as u64;
    let limit = end.min(limit);
    while out.data.len() < end {
        out.cost += 50;
        if out.cost > MAX_COST {
            return None;
        }
        let old = (out.data.len(), b.pos);
        let cmd = cc[commands.next(b, &mut out.cost)?].read(b)?;
        let (i, c) =
            [(0, 0), (0, 8), (0, 0), (0, 8), (8, 0), (8, 8), (0, 16), (16, 0), (8, 16), (16, 8), (16, 16)][cmd / 64];
        let insert = length(b, &INSERT, i + ((cmd >> 3) & 7), 0)?;
        let copy = length(b, &COPY, c + (cmd & 7), 2)?;
        for _ in 0..insert {
            let group = literals.next(b, &mut out.cost)?;
            let index = ml[64 * group + context(&out.data, modes[group])];
            out.append(&[lc[index as usize].read(b)? as u8], limit)?;
        }
        if out.data.len() == end {
            break;
        }
        let code = if cmd < 128 {
            0
        } else {
            let index = md[4 * distances.next(b, &mut out.cost)? + (copy - 2).min(3)];
            dc[index as usize].read(b)?
        };
        let d = distance(b, code, recent, direct, post)?;
        let max = window.min(out.data.len());
        if d > max {
            dictionary(out, d - max - 1, copy, limit)?;
        } else {
            if code != 0 {
                recent.rotate_right(1);
                recent[0] = d
            }
            let n = copy.min(limit - out.data.len());
            out.data.try_reserve(n).ok()?;
            for _ in 0..n {
                out.data.push(out.data[out.data.len() - d])
            }
            if n != copy {
                return None;
            }
        }
        if old == (out.data.len(), b.pos) {
            return None;
        }
    }
    Some(())
}
fn align(b: &mut Bits) -> Option<()> {
    (b.take((8 - b.pos % 8) % 8)? == 0).then_some(())
}
fn decode(b: &mut Bits, out: &mut Decoded, limit: usize) -> Option<()> {
    let width = if b.take(1)? == 0 {
        16
    } else {
        match b.take(3)? {
            0 => match b.take(3)? {
                0 => 17,
                1 => return None,
                n => n + 8,
            },
            n => 17 + n,
        }
    };
    let mut recent = [4, 11, 15, 16];
    loop {
        out.cost += 10;
        if out.cost > MAX_COST {
            return None;
        }
        let last = b.take(1)? != 0;
        if last && b.take(1)? != 0 {
            break;
        }
        let n = b.take(2)? + 4;
        if n == 7 {
            if b.take(1)? != 0 {
                return None;
            }
            let bytes = b.take(2)?;
            let len = b.take(8 * bytes)?;
            if bytes > 1 && len >> (8 * (bytes - 1)) == 0 {
                return None;
            }
            align(b)?;
            if bytes > 0 {
                b.bytes(len + 1)?;
            }
        } else {
            let len = b.take(4 * n)?;
            if n > 4 && len >> (4 * (n - 1)) == 0 {
                return None;
            }
            if !last && b.take(1)? != 0 {
                align(b)?;
                let available = b.data.len() - b.pos / 8;
                out.append(b.bytes(available.min(len + 1))?, limit)?;
                if available <= len {
                    return None;
                }
            } else {
                let end = out.data.len().checked_add(len + 1)?;
                compressed(b, out, end, limit, (1 << width) - 16, &mut recent)?;
            }
        }
        if last {
            break;
        }
    }
    align(b)
}
pub fn brotli(data: &[u8], max_out: usize) -> Decoded {
    let mut out = Decoded::default();
    out.complete = decode(&mut Bits { data, pos: 0 }, &mut out, max_out).is_some();
    if out.cost > MAX_COST {
        out.cost = UNPAYABLE;
    }
    out
}
