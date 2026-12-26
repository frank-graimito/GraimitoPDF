//! Solo diccionarios de fuentes y CharStrings; no se ejecuta PostScript de propósito general.
use crate::{cmap::Tokens, names};
use gr_base::{Matrix, Path, try_vec};
use std::{collections::HashMap, ops::Range, sync::Arc};

mod charstring;
type Index = Vec<Range<usize>>;

#[derive(Default)]
struct Private {
    subrs: Index,
    matrix: Matrix,
    default: f64,
    nominal: f64,
}

#[derive(Default)]
pub(crate) struct Program {
    data: Arc<[u8]>,
    glyphs: Index,
    global: Index,
    private: Vec<Private>,
    select: Vec<u8>,
    pub(crate) names: HashMap<String, u16>,
    pub(crate) cids: HashMap<u16, u16>,
    pub(crate) encoding: HashMap<u8, u16>,
    type1: bool,
}

impl Program {
    /// Bytes que ocupa aparte de los de su flujo. Cada nombre y cada CID llevan además su sitio en la tabla.
    pub(crate) fn tables(&self) -> usize {
        let ranges = |i: &Index| size_of_val(&i[..]);
        ranges(&self.glyphs)
            + ranges(&self.global)
            + self.private.iter().map(|p| size_of::<Private>() + ranges(&p.subrs)).sum::<usize>()
            + self.names.keys().map(|s| 64 + s.len()).sum::<usize>()
            + 8 * self.cids.len()
            + self.select.len()
    }
    /// El contorno y los pasos que ha costado.
    pub(crate) fn outline(&self, gid: u16) -> (Option<Path>, u32) {
        let (drawn, work) = self.draw(gid);
        (drawn.map(|d| d.0), work)
    }
    /// El avance, que obliga a interpretar la letra entera, y los pasos que ha costado.
    pub(crate) fn advance(&self, gid: u16) -> (Option<f64>, u32) {
        let (drawn, work) = self.draw(gid);
        (drawn.map(|d| d.1), work)
    }
}

fn take<'a>(s: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (a, b) = s.split_at_checked(n)?;
    *s = b;
    Some(a)
}
fn byte(s: &mut &[u8]) -> Option<u8> {
    Some(take(s, 1)?[0])
}
fn number(s: &mut &[u8], n: usize) -> Option<usize> {
    Some(take(s, n)?.iter().fold(0, |a, &b| (a << 8) | usize::from(b)))
}
fn operand(b: u8, s: &mut &[u8]) -> Option<f64> {
    Some(match b {
        28 => f64::from(number(s, 2)? as i16),
        29 | 255 => f64::from(number(s, 4)? as i32),
        32..=246 => f64::from(b) - 139.,
        247..=250 => f64::from(b - 247) * 256. + f64::from(byte(s)?) + 108.,
        251..=254 => -(f64::from(b - 251) * 256. + f64::from(byte(s)?) + 108.),
        30 => {
            let mut value = String::new();
            loop {
                let b = byte(s)?;
                for n in [b >> 4, b & 15] {
                    if value.len() > 63 {
                        return None;
                    }
                    match n {
                        0..=9 => value.push(char::from(b'0' + n)),
                        10 => value.push('.'),
                        11 => value.push('E'),
                        12 => value.push_str("E-"),
                        14 => value.push('-'),
                        // Un real vacío o ilegible vale cero: el operando sigue delimitado y
                        // casi siempre pertenece a una pista que no se usa.
                        15 => return Some(value.parse().unwrap_or(0.)),
                        _ => return None,
                    }
                }
            }
        }
        _ => return None,
    })
}

fn index(data: &[u8], at: &mut usize) -> Option<Index> {
    let mut s = data.get(*at..)?;
    let n = number(&mut s, 2)?;
    if n == 0 {
        *at += 2;
        return Some(Vec::new());
    }
    let size = usize::from(byte(&mut s)?);
    if !(1..=4).contains(&size) {
        return None;
    }
    let base = *at + 3 + (n + 1) * size - 1;
    if number(&mut s, size)? != 1 {
        return None;
    }
    let mut start = base + 1;
    let mut ranges = try_vec(n, 0..0).ok()?;
    for r in &mut ranges {
        let end = base.checked_add(number(&mut s, size)?)?;
        if end < start || end > data.len() {
            return None;
        }
        *r = start..end;
        start = end;
    }
    *at = start;
    Some(ranges)
}

#[derive(Default)]
struct Dict {
    charset: usize,
    encoding: usize,
    chars: usize,
    private: Range<usize>,
    subrs: usize,
    matrix: Option<Matrix>,
    fdarray: usize,
    fdselect: usize,
    cid: bool,
    nominal: f64,
    default: f64,
}

impl Dict {
    fn parse(mut s: &[u8]) -> Option<Self> {
        if s.len() > 1 << 20 {
            return None;
        }
        let mut d = Self::default();
        let mut args = Vec::new();
        while !s.is_empty() {
            let b = byte(&mut s)?;
            // 31 y 255 están reservados en un DICT: se saltan como un operador desconocido.
            if b >= 28 && !matches!(b, 31 | 255) {
                if args.len() >= 64 {
                    return None;
                }
                args.push(operand(b, &mut s)?);
                continue;
            }
            let op = if b == 12 { 256 + u16::from(byte(&mut s)?) } else { u16::from(b) };
            let last = || args.last().copied().map(|v| v as usize);
            match op {
                15 => d.charset = last()?,
                16 => d.encoding = last()?,
                17 => d.chars = last()?,
                18 => {
                    let at = last()?;
                    d.private = at..at.checked_add(*args.first()? as usize)?;
                }
                19 => d.subrs = last()?,
                20 => d.default = *args.last()?,
                21 => d.nominal = *args.last()?,
                263 => d.matrix = Some(matrix(&args)?),
                286 => d.cid = true,
                292 => d.fdarray = last()?,
                293 => d.fdselect = last()?,
                _ => {}
            }
            args.clear();
        }
        Some(d)
    }

    fn private(&self, data: &[u8], matrix: Matrix) -> Option<Private> {
        let d = Self::parse(data.get(self.private.clone())?)?;
        let subrs = if d.subrs == 0 { vec![] } else { index(data, &mut self.private.start.checked_add(d.subrs)?)? };
        Some(Private { subrs, matrix, default: d.default, nominal: d.nominal })
    }
}

fn matrix(args: &[f64]) -> Option<Matrix> {
    let &[a, b, c, d, e, f] = args else { return None };
    Some(Matrix::new(a, b, c, d, e, f))
}
fn scaled(m: Option<Matrix>) -> Matrix {
    m.map_or(Matrix::IDENTITY, |m| m.then(&Matrix::new(1000., 0., 0., 1000., 0., 0.)))
}

impl Program {
    pub(crate) fn cff(data: Arc<[u8]>) -> Option<Self> {
        if *data.first()? != 1 {
            return None;
        }
        let mut at = usize::from(*data.get(2)?);
        index(&data, &mut at)?;
        let top = index(&data, &mut at)?;
        let mut d = Dict::parse(data.get(top.first()?.clone())?)?;
        let strings = index(&data, &mut at)?;
        let global = index(&data, &mut at)?;
        let glyphs = index(&data, &mut d.chars)?;
        let n = glyphs.len();
        if n == 0 {
            return None;
        }
        let mut p = Self { glyphs, global, ..Self::default() };
        let m = scaled(d.matrix);
        if d.fdarray != 0 {
            let fds = index(&data, &mut d.fdarray)?;
            if fds.len() > 256 {
                return None;
            }
            let mut cost = 0usize;
            for range in fds {
                let fd = Dict::parse(&data[range])?;
                let fm = fd.matrix.map_or(m, |v| if d.matrix.is_none() { scaled(Some(v)) } else { v.then(&m) });
                let private = fd.private(&data, fm)?;
                cost += private.subrs.len() + fd.private.len();
                if cost > 524288 {
                    return None;
                }
                p.private.push(private);
            }
            let mut s = data.get(d.fdselect..)?;
            p.select = try_vec(n, 0).ok()?;
            match byte(&mut s)? {
                0 => p.select.copy_from_slice(take(&mut s, n)?),
                3 => {
                    let count = number(&mut s, 2)?;
                    let mut start = number(&mut s, 2)?;
                    for _ in 0..count {
                        let fd = byte(&mut s)?;
                        let end = number(&mut s, 2)?;
                        p.select.get_mut(start..end)?.fill(fd);
                        start = end;
                    }
                }
                _ => return None,
            }
        } else {
            p.private.push(d.private(&data, m)?);
        }
        let mut ids = try_vec(n, 0u16).ok()?;
        if d.charset > 2 {
            let mut s = data.get(d.charset..)?;
            let fmt = byte(&mut s)?;
            if fmt > 2 {
                return None;
            }
            let mut start = 1;
            while start < n {
                let id = number(&mut s, 2)? as u16;
                let end = start + number(&mut s, usize::from(fmt))? + 1;
                for (i, v) in ids.get_mut(start..end)?.iter_mut().enumerate() {
                    *v = id.checked_add(i as u16)?;
                }
                start = end;
            }
        }
        let sid_name = |id: usize| {
            if id < 391 {
                Some(names::sid(id))
            } else {
                std::str::from_utf8(data.get(strings.get(id - 391)?.clone())?).ok()
            }
        };
        for (gid, &id) in ids.iter().enumerate() {
            if d.cid {
                p.cids.insert(if d.charset <= 2 { gid as u16 } else { id }, gid as u16);
            } else {
                let name = if d.charset <= 2 { names::charset(d.charset, gid) } else { sid_name(id.into()) };
                if let Some(s) = name.filter(|s| s.len() <= 255) {
                    p.names.insert(s.into(), gid as u16);
                }
            }
        }
        if !d.cid && d.encoding <= 1 {
            let encoding = if d.encoding == 0 { "StandardEncoding" } else { "MacExpertEncoding" };
            for c in 0..=255 {
                if let Some(&gid) = p.names.get(names::encoded(encoding, c)) {
                    p.encoding.insert(c, gid);
                }
            }
        } else if !d.cid {
            // Una tabla más larga que la fuente o cortada conserva lo ya leído.
            let _ = (|| {
                let mut s = data.get(d.encoding..)?;
                let fmt = byte(&mut s)?;
                let mut gid = 1;
                for _ in 0..byte(&mut s)? {
                    let first = byte(&mut s)?;
                    let extra = if fmt & 127 == 1 { byte(&mut s)? } else { 0 };
                    for code in first..=first.checked_add(extra)? {
                        if gid < n {
                            p.encoding.insert(code, gid as u16);
                        }
                        gid += 1;
                    }
                }
                if fmt & 128 != 0 {
                    for _ in 0..byte(&mut s)? {
                        let code = byte(&mut s)?;
                        if let Some(&gid) = p.names.get(sid_name(number(&mut s, 2)?)?) {
                            p.encoding.insert(code, gid);
                        }
                    }
                }
                Some(())
            })();
        }
        p.data = data;
        Some(p)
    }
}

fn decrypt(data: &mut [u8], mut r: u16) {
    for b in data {
        let c = *b;
        *b ^= (r >> 8) as u8;
        r = r.wrapping_add(u16::from(c)).wrapping_mul(52845).wrapping_add(22719);
    }
}
fn integer(s: &[u8]) -> Option<i32> {
    std::str::from_utf8(s).ok()?.parse().ok()
}

impl Program {
    pub(crate) fn type1(raw: &[u8]) -> Option<Self> {
        let mut pfb = Vec::new();
        let mut raw = raw;
        if raw.starts_with(&[128, 1]) {
            pfb.try_reserve(raw.len()).ok()?;
            while raw.starts_with(&[128]) {
                if *raw.get(1)? == 3 {
                    break;
                }
                let len = u32::from_le_bytes(raw.get(2..6)?.try_into().ok()?) as usize;
                raw = raw.get(6..)?;
                // El último segmento, los ceros tras `eexec`, puede venir cortado.
                let len = len.min(raw.len());
                pfb.extend_from_slice(take(&mut raw, len)?);
            }
            raw = &pfb;
        }
        let cut = raw.windows(5).position(|s| s == b"eexec");
        let mut clear = Tokens(&raw[..cut.unwrap_or(raw.len())]);
        let mut private = Private::default();
        let mut encoding = HashMap::new();
        while let Some(t) = clear.next() {
            match t {
                b"/FontMatrix" => {
                    clear.next()?;
                    let mut a = [0.; 6];
                    for v in &mut a {
                        *v = std::str::from_utf8(clear.next()?).ok()?.parse().ok()?;
                    }
                    private.matrix = scaled(matrix(&a));
                }
                b"dup" => {
                    if let Some(c) = clear.clone().next().and_then(integer).and_then(|n| u8::try_from(n).ok()) {
                        clear.next();
                        if let Some(name) = clear.next()?.strip_prefix(b"/") {
                            encoding.insert(c, name);
                        }
                    }
                }
                _ => {}
            }
        }
        let mut data = Vec::new();
        data.try_reserve(raw.len()).ok()?;
        if let Some(cut) = cut {
            let s = &raw[cut + 5..];
            let s = if s.starts_with(b"\r\n") {
                &s[2..]
            } else if s.first()?.is_ascii_whitespace() {
                &s[1..]
            } else {
                s
            };
            if s.get(..4)?.iter().all(u8::is_ascii_hexdigit) {
                let mut digits =
                    s.iter().copied().filter(|c| !c.is_ascii_whitespace()).map_while(|b| char::from(b).to_digit(16));
                while let (Some(a), Some(b)) = (digits.next(), digits.next()) {
                    data.push((a * 16 + b) as u8);
                }
            } else {
                data.extend_from_slice(s);
            }
            decrypt(&mut data, 55665);
        } else {
            data.extend_from_slice(raw);
        }
        let mut tokens = Tokens(data.get(if cut.is_some() { 4 } else { 0 }..)?);
        let mut p = Self { type1: true, ..Self::default() };
        let mut glyphs = false;
        let mut iv = 4;
        let mut buf = Vec::new();
        buf.try_reserve(data.len()).ok()?;
        while let Some(t) = tokens.next() {
            match t {
                b"/lenIV" => iv = integer(tokens.next()?)?,
                b"/CharStrings" => glyphs = true,
                b"/Subrs" => glyphs = false,
                _ => {}
            }
            if !((glyphs && t.starts_with(b"/")) || (!glyphs && t == b"dup")) {
                continue;
            }
            let mut r = tokens.clone();
            let idx = if glyphs {
                p.glyphs.len()
            } else {
                let Some(i) = r.next().and_then(integer).and_then(|v| u16::try_from(v).ok()) else { continue };
                usize::from(i)
            };
            let Some(n) = r.next().and_then(integer).and_then(|n| usize::try_from(n).ok()) else { continue };
            if !matches!(r.next(), Some(b"RD" | b"-|" | b"-!")) {
                continue;
            }
            tokens = r;
            take(&mut tokens.0, 1)?;
            let start = buf.len();
            buf.extend_from_slice(take(&mut tokens.0, n)?);
            if iv >= 0 {
                decrypt(&mut buf[start..], 4330);
            }
            let range = start.checked_add(iv.max(0) as usize)?..buf.len();
            if range.start > range.end || idx > 65535 {
                return None;
            }
            if glyphs {
                if t.len() > 256 {
                    return None;
                }
                p.names.insert(String::from_utf8_lossy(&t[1..]).into_owned(), idx as u16);
                p.glyphs.push(range);
            } else {
                if private.subrs.len() <= idx {
                    private.subrs.resize(idx + 1, 0..0);
                }
                // Las fuentes híbridas repiten /Subrs para otra resolución: vale la primera.
                if private.subrs[idx].is_empty() {
                    private.subrs[idx] = range;
                }
            }
        }
        if p.glyphs.is_empty() {
            return None;
        }
        for c in 0..=255 {
            let k = encoding.get(&c).and_then(|s| std::str::from_utf8(s).ok()).unwrap_or_else(|| names::encoded("", c));
            if let Some(&gid) = p.names.get(k) {
                p.encoding.insert(c, gid);
            }
        }
        p.private.push(private);
        p.data = buf.into();
        Some(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_dict_operands() {
        // Un real que acaba nada más empezar deja sueltos sus dígitos: 31 y 255 no son operandos.
        let d = Dict::parse(&[30, 0xfc, 3, 31, 30, 0xc5, 0x7f, 255, 239, 20]).unwrap();
        assert_eq!(d.default, 100.);
    }
}
