//! CMaps PDF: la longitud es parte de la clave. No se expanden los rangos a códigos.
use crate::sfnt::{long, word};
use gr_base::{Error, Result};
use std::collections::BTreeMap;

/// Unidades de `Budget` por byte de un CMap, además de la que ya se cobra por su tamaño, y por cambio en la tabla de rangos:
/// nueve nanosegundos el byte si es todo delimitadores, y unos doscientos el rango si van desordenados.
const BYTE: u64 = 5;
const RANGE: u64 = 100;
/// Por `usecmap`: buscar un CMap predefinido son 11 µs, esté o no.
const NAMED: u64 = 7500;

/// Con `STEP` 1 los valores de un rango van seguidos; con 0, todo el rango tiene el mismo.
#[derive(Default)]
pub(crate) struct Ranges<const STEP: u32 = 1>(BTreeMap<u32, (u32, u32)>);
impl<const STEP: u32> Ranges<STEP> {
    /// Devuelve cuántos rangos ha puesto y quitado: uno que cae dentro de otro lo parte en tres.
    fn insert(&mut self, lo: u32, hi: u32, value: u32) -> u64 {
        if hi < lo || value.checked_add((hi - lo) * STEP).is_none() {
            return 1;
        }
        let mut changes = 1;
        while let Some((&a, &(b, v))) = self.0.range(..=hi).next_back() {
            if b < lo {
                break;
            }
            self.0.remove(&a);
            changes += 1 + u64::from(b > hi) + u64::from(a < lo);
            if b > hi {
                self.0.insert(hi + 1, (b, v + (hi + 1 - a) * STEP));
            }
            if a < lo {
                self.0.insert(a, (lo - 1, v));
                break;
            }
        }
        self.0.insert(lo, (hi, value));
        changes
    }
    fn get(&self, code: u32) -> Option<u32> {
        let (&start, &(end, base)) = self.0.range(..=code).next_back()?;
        (code <= end).then(|| base + (code - start) * STEP)
    }
}

#[derive(Default)]
pub(crate) struct CMap {
    pub(crate) vertical: bool,
    identity: bool,
    entries: usize,
    spaces: [Ranges; 4],
    maps: [Ranges; 4],
    /// Lo que se pinta con los códigos sin CID (§9.7.6.3).
    notdef: [Ranges<0>; 4],
    predefined: Vec<Packed>,
    reverse: Option<Packed>,
}

struct Packed {
    parent: &'static str,
    collection: &'static str,
    reverse: bool,
    spaces: &'static [u8],
    ranges: [&'static [u8]; 4],
}

impl Packed {
    fn named(name: &str) -> Option<Self> {
        let mut data: &[u8] = include_bytes!("../data/cjk.bin");
        while !data.is_empty() {
            let end = data.iter().position(|&c| c == b'\n')?;
            let mut fields = std::str::from_utf8(&data[..end]).ok()?.split_whitespace();
            let key = fields.next()?;
            let parent = fields.next()?;
            let collection = fields.next()?;
            let count = usize::from(data[end + 1]);
            let (spaces, mut rest) = data[end + 2..].split_at(9 * count);
            let mut ranges: [&[u8]; 4] = [&[]; 4];
            for range in &mut ranges {
                let len = long(rest, 0)? as usize * 8;
                (*range, rest) = rest[4..].split_at(len);
            }
            if name == key {
                return Some(Self { parent, collection, reverse: key.ends_with("-UCS2"), spaces, ranges });
            }
            data = rest;
        }
        None
    }

    fn get(&self, n: usize, code: u32) -> Option<u32> {
        let rows = self.ranges[n - 1].as_chunks::<8>().0;
        let i = rows.binary_search_by_key(&(code >> 5), |r| long(r, 0).unwrap()).ok()?;
        let pages = include_bytes!("../data/pages.bin");
        let offset = long(&rows[i], 4)? as usize;
        let k = (code & 31) as usize;
        let value = if self.reverse { long(pages, offset + 4 * k)? } else { u32::from(word(pages, offset + 2 * k)?) };
        (value != 0).then_some(value)
    }
}

impl CMap {
    pub(crate) fn named(name: &str) -> Self {
        let mut map = Self::default();
        map.inherit(name);
        map
    }

    fn inherit(&mut self, mut name: &str) {
        if name.is_empty() {
            return;
        }
        self.vertical |= name == "V" || name.ends_with("-V");
        if matches!(name, "Identity-H" | "Identity-V" | "Identity") {
            self.spaces[1].insert(0, 65535, 0);
            self.identity = true;
        } else {
            while self.predefined.len() < 8 {
                let Some(packed) = Packed::named(name) else { break };
                for row in packed.spaces.as_chunks::<9>().0 {
                    self.spaces[row[0] as usize - 1].insert(long(row, 1).unwrap(), long(row, 5).unwrap(), 0);
                }
                if self.reverse.is_none() {
                    self.reverse = Packed::named(&format!("{}-UCS2", packed.collection));
                }
                name = packed.parent;
                self.predefined.push(packed);
                if name == "-" {
                    break;
                }
            }
        }
    }

    /// Con Identity o un CMap propio, la colección solo consta en CIDSystemInfo.
    pub(crate) fn collection(&mut self, ordering: &str) {
        if self.reverse.is_none() {
            self.reverse = Packed::named(&format!("Adobe-{ordering}-UCS2"));
        }
    }

    pub(crate) fn cid_unicode(&self, cid: u16) -> Option<u32> {
        self.reverse.as_ref()?.get(2, cid.into())
    }

    pub(crate) fn single_space(&self) -> bool {
        self.spaces[0].get(32).is_some() || self.maps[0].get(32).is_some()
    }

    pub(crate) fn get(&self, len: usize, code: u32) -> Option<u32> {
        self.maps[len - 1]
            .get(code)
            .or_else(|| self.predefined.iter().find_map(|p| p.get(len, code)))
            .or_else(|| (self.identity && len == 2).then_some(code))
    }

    pub(crate) fn next(&self, bytes: &[u8]) -> (u32, usize, u16) {
        let mut code = 0;
        let mut first = None;
        for (i, &b) in bytes.iter().take(4).enumerate() {
            code = (code << 8) | u32::from(b);
            if !self.spaces[i].0.is_empty() {
                first.get_or_insert((code, i + 1, 0));
            }
            if self.spaces[i].get(code).is_some() || (first.is_none() && self.maps[i].get(code).is_some()) {
                let cid = self.get(i + 1, code).or_else(|| self.notdef[i].get(code));
                let cid = cid.and_then(|c| u16::try_from(c).ok()).unwrap_or(0);
                return (code, i + 1, cid);
            }
        }
        first.unwrap_or((bytes[0].into(), 1, 0))
    }

    /// Bytes que ocupan sus rangos, con los nodos del árbol a medio llenar.
    pub(crate) fn tables(&self) -> usize {
        let notdef = self.notdef.iter().map(|r| r.0.len());
        self.spaces.iter().chain(&self.maps).map(|r| r.0.len()).chain(notdef).sum::<usize>() * 32
    }

    /// Trabajo por byte de texto, en unidades de `Budget`: de partirlo en códigos y de buscarlos. Cada mitad que se
    /// descarta de una tabla son unos 4 ns; los códigos de las tablas grandes son de dos bytes, pero un byte que no es de
    /// ninguno prueba las cuatro longitudes.
    pub(crate) fn search(&self) -> (u64, u64) {
        let halves = |n: usize| u64::from(n.checked_ilog2().unwrap_or(0));
        let own = |t: &[Ranges]| t.iter().map(|r| halves(r.0.len())).sum::<u64>();
        let tried = if self.spaces.iter().all(|s| s.0.is_empty()) { &self.maps } else { &self.spaces };
        let packed =
            self.predefined.iter().chain(&self.reverse).flat_map(|p| p.ranges.iter().map(|r| r.len() / 8).max());
        let notdef = self.notdef.iter().map(|r| halves(r.0.len())).sum::<u64>();
        (3 * own(tried), own(&self.maps) + notdef + packed.map(halves).sum::<u64>())
    }

    /// Suma a `work` lo que cuesta, en unidades de `Budget`, se lea entero o no.
    pub(crate) fn parse(&mut self, data: &[u8], work: &mut u64) -> Result<()> {
        if data.len() > 16 << 20 {
            return Err(Error::Limit("CMap"));
        }
        *work += BYTE * data.len() as u64;
        let mut tokens = Tokens(data);
        let mut prev: &[u8] = b"";
        let mut mode: &[u8] = b"";
        // El límite conjunto de los nueve flujos que se admitían antes.
        let mut count = 0;
        let mut inherited = 0;
        while let Some(token) = tokens.next() {
            if prev == b"/WMode" {
                self.vertical = token == b"1";
            }
            match token {
                b"usecmap" => {
                    *work += NAMED;
                    inherited += 1;
                    if inherited > 8 {
                        return Err(Error::Limit("usecmap"));
                    }
                    if let Some(name) = prev.strip_prefix(b"/").and_then(|v| std::str::from_utf8(v).ok()) {
                        self.inherit(name);
                    }
                }
                b"begincodespacerange"
                | b"begincidchar"
                | b"beginbfchar"
                | b"begincidrange"
                | b"beginbfrange"
                | b"beginnotdefchar"
                | b"beginnotdefrange" => mode = token,
                t if t.starts_with(b"end") => mode = b"",
                t if t.starts_with(b"<") && !mode.is_empty() => {
                    let Some((lo, n)) = hex(t) else { continue };
                    let hi = if mode.ends_with(b"range") {
                        let Some((hi, _)) = tokens.next().and_then(hex) else { continue };
                        hi
                    } else {
                        lo
                    };
                    count += 1;
                    self.entries += 1;
                    if count > 262144 || self.entries > 9 * 262144 {
                        return Err(Error::Limit("rangos CMap"));
                    }
                    if mode == b"begincodespacerange" {
                        *work += RANGE * self.spaces[n - 1].insert(lo, hi, 0);
                        continue;
                    }
                    let Some(dst) = tokens.next() else { break };
                    if mode.starts_with(b"beginnotdef") {
                        if let Some(v) = destination(dst) {
                            *work += RANGE * self.notdef[n - 1].insert(lo, hi, v);
                        }
                    } else if dst == b"[" {
                        for (code, value) in (lo..=hi).zip(tokens.by_ref()) {
                            if value == b"]" {
                                break;
                            }
                            count += 1;
                            self.entries += 1;
                            if count > 262144 || self.entries > 9 * 262144 {
                                return Err(Error::Limit("entradas CMap"));
                            }
                            if let Some(v) = destination(value) {
                                *work += RANGE * self.maps[n - 1].insert(code, code, v);
                            }
                        }
                    } else if let Some(v) = destination(dst) {
                        *work += RANGE * self.maps[n - 1].insert(lo, hi, v);
                    }
                }
                _ => {}
            }
            prev = token;
        }
        Ok(())
    }
}

fn hex(s: &[u8]) -> Option<(u32, usize)> {
    let mut v = 0;
    let mut digits = 0;
    for &b in s.strip_prefix(b"<")?.strip_suffix(b">")? {
        if b.is_ascii_whitespace() {
            continue;
        }
        if digits == 8 {
            return None;
        }
        v = (v << 4) | char::from(b).to_digit(16)?;
        digits += 1;
    }
    if digits % 2 != 0 {
        v <<= 4;
        digits += 1;
    }
    (digits != 0).then_some((v, digits / 2))
}

fn destination(s: &[u8]) -> Option<u32> {
    if !s.starts_with(b"<") {
        return std::str::from_utf8(s).ok()?.parse().ok();
    }
    let (v, n) = hex(s)?;
    if n == 4 { Some(char::decode_utf16([(v >> 16) as u16, v as u16]).next()?.ok()? as u32) } else { Some(v) }
}

#[derive(Clone)]
pub(crate) struct Tokens<'a>(pub(crate) &'a [u8]);
impl<'a> Iterator for Tokens<'a> {
    type Item = &'a [u8];
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            self.0 = self.0.trim_ascii_start();
            let &c = self.0.first()?;
            if c != b'%' {
                break;
            }
            self.0 = self.0.get(self.0.iter().position(|b| matches!(b, b'\r' | b'\n'))?..)?;
        }
        let n = match self.0[0] {
            b'<' if self.0.starts_with(b"<<") => 2,
            b'<' => self.0.iter().position(|&c| c == b'>')? + 1,
            b'[' | b']' | b'{' | b'}' | b'>' => 1,
            _ => self.0[1..]
                .iter()
                .position(|b| b.is_ascii_whitespace() || b"<>[]{}/%".contains(b))
                .map_or(self.0.len(), |i| i + 1),
        };
        let (s, rest) = self.0.split_at(n);
        self.0 = rest;
        Some(s)
    }
}
