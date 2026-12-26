//! JBIG2 (ITU-T T.88) para `/JBIG2Decode`.
//!
//! El valor 1 es negro. Los tamaños salen del flujo y se comprueban contra
//! `limits` antes de reservar.

use crate::ccitt::{self, Params as CcittParams};
use crate::{Bitmap, alloc};
use gr_base::{Error, Result, try_vec};
use std::cell::Cell;
use std::rc::Rc;

const MAX_SEGS: usize = 1 << 16;
const MAX_SYMS: u32 = 1 << 20;
const FILE_ID: [u8; 8] = [0x97, 0x4A, 0x42, 0x32, 0x0D, 0x0A, 0x1A, 0x0A];

/// Los de la imagen y el trabajo que queda, en píxeles decodificados: un diccionario puede declarar miles de símbolos
/// enormes, una región citar mil veces el mismo, y al decodificador aritmético nunca se le acaban los datos.
struct Limits {
    image: crate::Limits,
    left: Cell<u64>,
}

impl Limits {
    fn charge(&self, pixels: u64) -> Result<()> {
        self.left.set(self.left.get().checked_sub(pixels).ok_or(Error::Limit("trabajo de JBIG2"))?);
        Ok(())
    }
}

impl std::ops::Deref for Limits {
    type Target = crate::Limits;
    fn deref(&self) -> &crate::Limits {
        &self.image
    }
}

/// Decodifica un flujo JBIG2. `globals` es `/JBIG2Globals` si existe.
pub fn decode(data: &[u8], globals: Option<&[u8]>, limits: crate::Limits) -> Result<Bitmap> {
    decode_counted(data, globals, limits).0
}

/// Como [`decode`], con lo que ha costado: cada píxel decodificado, 8 ns y siempre en un hilo (los
/// 2^29 de `left` tardan 3 s si todo es ruido, y algo más con la página recién pedida).
pub fn decode_counted(data: &[u8], globals: Option<&[u8]>, limits: crate::Limits) -> (Result<Bitmap>, u64) {
    let left = limits.max_pixels.saturating_mul(2) / limits.share() as u64;
    let limits = Limits { image: limits, left: Cell::new(left) };
    let mut dec = Decoder::new(limits);
    let fed = globals.map_or(Ok(()), |g| dec.feed(g, true)).and_then(|()| dec.feed(data, false));
    let bytes = data.len() + globals.map_or(0, <[u8]>::len);
    let done = fed.and_then(|()| dec.finish());
    (done, (left - dec.limits.left.get()).saturating_mul(8) + bytes as u64)
}

struct Decoder {
    limits: Limits,
    segs: Vec<Seg>,
    page: Option<Page>,
    pages_done: u32,
}

struct Page {
    w: u32,
    h: u32,
    unknown_h: bool,
    def_pix: u8,
    bits: Vec<u8>,
    aux: Vec<Aux>,
}

impl Page {
    /// Alarga una página de alto desconocido. Crece de forma amortizada: puede venir en miles de bandas.
    fn grow(&mut self, h: u32, limits: &Limits) -> Result<()> {
        let n = limits.check_bytes(limits.check_pixels(self.w, h)?)?;
        limits.charge((n - self.bits.len()) as u64)?;
        self.bits.try_reserve(n - self.bits.len()).map_err(|_| Error::Limit("memoria"))?;
        self.bits.resize(n, self.def_pix);
        self.h = h;
        Ok(())
    }
}

struct Aux {
    seg: u32,
    bm: Rc<Bm>,
}

/// Lo que un segmento puede citar muchas veces va compartido: copiarlo en cada cita no tendría tope.
enum Payload {
    None,
    Symbols(Vec<Rc<Bm>>),
    Pats(Rc<[Bm]>),
    Region(Rc<Bm>),
    Table(Rc<Huff>),
    GbCtx(Vec<u8>, Vec<u8>),
}

struct Seg {
    num: u32,
    payload: Payload,
}

struct Bm {
    w: u32,
    h: u32,
    p: Vec<u8>,
}

impl Bm {
    fn new(w: u32, h: u32, fill: u8, limits: &Limits) -> Result<Self> {
        if w == 0 || h == 0 {
            return Ok(Bm { w, h, p: Vec::new() });
        }
        limits.charge(limits.check_pixels(w, h)?)?;
        let n = (w as usize).checked_mul(h as usize).ok_or(Error::Limit("JBIG2"))?;
        let mut p = alloc(n, limits)?;
        if fill != 0 {
            p.fill(1);
        }
        Ok(Bm { w, h, p })
    }

    fn get(&self, x: i32, y: i32) -> u8 {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            0
        } else {
            self.p[y as usize * self.w as usize + x as usize]
        }
    }

    fn set(&mut self, x: i32, y: i32, v: u8) {
        if x >= 0 && y >= 0 && x < self.w as i32 && y < self.h as i32 {
            self.p[y as usize * self.w as usize + x as usize] = v;
        }
    }
}

impl Decoder {
    fn new(limits: Limits) -> Self {
        Decoder { limits, segs: Vec::new(), page: None, pages_done: 0 }
    }

    fn feed(&mut self, data: &[u8], globals: bool) -> Result<()> {
        let mut r = Reader::new(data);
        let mut random = false;
        if r.rest().starts_with(&FILE_ID) {
            r.skip(8)?;
            let flags = r.u8()?;
            random = flags & 1 == 0;
            if flags & 2 == 0 {
                let _ = r.u32()?;
            }
        }
        if random { self.feed_random(&mut r, globals) } else { self.feed_seq(&mut r, globals) }
    }

    fn feed_seq(&mut self, r: &mut Reader, globals: bool) -> Result<()> {
        while r.left() > 0 {
            if self.segs.len() >= MAX_SEGS {
                return Err(Error::Limit("JBIG2 segmentos"));
            }
            let hdr = parse_header(r)?;
            let data = take_seg_data(r, &hdr)?;
            self.handle(hdr, data, globals)?;
        }
        Ok(())
    }

    fn feed_random(&mut self, r: &mut Reader, globals: bool) -> Result<()> {
        let mut hdrs = Vec::new();
        loop {
            if hdrs.len() >= MAX_SEGS {
                return Err(Error::Limit("JBIG2 segmentos"));
            }
            let hdr = parse_header(r)?;
            // Se guardan todas: cada cita, cuatro bytes de un byte del fichero.
            self.limits.charge(8 * hdr.refs.len() as u64)?;
            let eof = hdr.kind == 51;
            hdrs.push(hdr);
            if eof {
                break;
            }
            if r.left() == 0 {
                return Err(Error::Syntax("JBIG2 cabeceras"));
            }
        }
        for hdr in hdrs {
            let data = take_seg_data(r, &hdr)?;
            self.handle(hdr, data, globals)?;
        }
        Ok(())
    }

    fn handle(&mut self, hdr: Header, data: &[u8], globals: bool) -> Result<()> {
        match hdr.kind {
            0 => self.sym_dict(&hdr, data)?,
            4 | 6 | 7 => self.text_region(&hdr, data)?,
            16 => self.pat_dict(&hdr, data)?,
            20 | 22 | 23 => self.halftone(&hdr, data)?,
            36 | 38 | 39 => self.generic(&hdr, data)?,
            40 | 42 | 43 => self.refine(&hdr, data)?,
            48 => self.page_info(data)?,
            49 => self.end_page()?,
            50 => self.end_stripe(data)?,
            51 | 52 | 62 => {}
            53 => {
                let t = Huff::from_table(data)?;
                // Ordenarla y repartir los códigos, 70 ns por línea; y se queda hasta el final.
                self.limits.charge(16 * t.lines.len() as u64)?;
                self.segs.push(Seg { num: hdr.num, payload: Payload::Table(Rc::new(t)) });
                return Ok(());
            }
            _ => return Err(Error::Syntax("JBIG2 tipo")),
        }
        if !matches!(hdr.kind, 0 | 4 | 6 | 7 | 16 | 20 | 22 | 23 | 36 | 38 | 39 | 40 | 42 | 43 | 53) {
            self.segs.push(Seg { num: hdr.num, payload: Payload::None });
        }
        let _ = globals;
        Ok(())
    }

    fn finish(&self) -> Result<Bitmap> {
        let page = self.page.as_ref().ok_or(Error::Syntax("JBIG2 sin página"))?;
        pack_bitmap(page, &self.limits)
    }

    fn page_info(&mut self, data: &[u8]) -> Result<()> {
        let mut r = Reader::new(data);
        let w = r.u32()?;
        let hraw = r.u32()?;
        let _ = r.u32()?;
        let _ = r.u32()?;
        let flags = r.u8()?;
        let _strip = r.u16()?;
        let unknown_h = hraw == 0xFFFF_FFFF;
        let h = if unknown_h { 1 } else { hraw };
        if w == 0 || (!unknown_h && h == 0) {
            return Err(Error::Syntax("JBIG2 página vacía"));
        }
        self.limits.charge(self.limits.check_pixels(w, h)?)?;
        let n = (w as usize).checked_mul(h as usize).ok_or(Error::Limit("JBIG2"))?;
        let mut bits = alloc(n, &self.limits)?;
        let def_pix = (flags >> 2) & 1;
        if def_pix != 0 {
            bits.fill(1);
        }
        self.page = Some(Page { w, h, unknown_h, def_pix, bits, aux: Vec::new() });
        Ok(())
    }

    fn end_page(&mut self) -> Result<()> {
        self.pages_done = self.pages_done.saturating_add(1);
        Ok(())
    }

    fn end_stripe(&mut self, data: &[u8]) -> Result<()> {
        let mut r = Reader::new(data);
        let y = r.u32()?;
        if let Some(page) = self.page.as_mut()
            && page.unknown_h
        {
            let nh = y.saturating_add(1);
            if nh > page.h {
                page.grow(nh, &self.limits)?;
            }
        }
        Ok(())
    }

    fn find(&self, num: u32) -> Result<&Seg> {
        self.limits.charge(1 + self.segs.len() as u64 / 8)?;
        self.segs.iter().find(|s| s.num == num).ok_or(Error::Syntax("JBIG2 referencia"))
    }

    fn tables_of(&self, refs: &[u32]) -> Result<Vec<Rc<Huff>>> {
        let mut t = Vec::new();
        for &n in refs {
            if let Ok(s) = self.find(n)
                && let Payload::Table(h) = &s.payload
            {
                t.push(h.clone());
            }
        }
        Ok(t)
    }

    fn symbols_of(&self, refs: &[u32]) -> Result<Vec<Rc<Bm>>> {
        let mut v = Vec::new();
        for &n in refs {
            if let Ok(s) = self.find(n)
                && let Payload::Symbols(sy) = &s.payload
            {
                if v.len().saturating_add(sy.len()) > MAX_SYMS as usize {
                    return Err(Error::Limit("JBIG2 símbolos"));
                }
                self.limits.charge(sy.len() as u64)?;
                v.extend(sy.iter().cloned());
            }
        }
        Ok(v)
    }
}

struct Header {
    num: u32,
    kind: u8,
    refs: Vec<u32>,
    len: u32,
}

fn parse_header(r: &mut Reader) -> Result<Header> {
    let num = r.u32()?;
    let flags = r.u8()?;
    let kind = flags & 0x3F;
    let page_long = flags & 0x40 != 0;
    let first = r.u8()?;
    let count = if first >> 5 == 7 {
        let rest = r.u24()?;
        ((first as u32 & 0x1F) << 24) | rest
    } else {
        (first >> 5) as u32
    };
    if count > 1 << 16 {
        return Err(Error::Limit("JBIG2 refs"));
    }
    if first >> 5 == 7 {
        let nbytes = ((count + 1) as usize).div_ceil(8);
        r.skip(nbytes)?;
    } else if first >> 5 > 4 {
        return Err(Error::Syntax("JBIG2 refs"));
    }
    let rsize = if num <= 256 {
        1
    } else if num <= 65536 {
        2
    } else {
        4
    };
    let mut refs = Vec::new();
    refs.try_reserve_exact(count as usize).map_err(|_| Error::Limit("memoria"))?;
    for _ in 0..count {
        refs.push(match rsize {
            1 => r.u8()? as u32,
            2 => r.u16()? as u32,
            _ => r.u32()?,
        });
    }
    let _page = if page_long { r.u32()? } else { r.u8()? as u32 };
    let len = r.u32()?;
    Ok(Header { num, kind, refs, len })
}

fn take_seg_data<'a>(r: &mut Reader<'a>, hdr: &Header) -> Result<&'a [u8]> {
    if hdr.len == 0xFFFF_FFFF {
        if hdr.kind != 38 {
            return Err(Error::Syntax("JBIG2 longitud"));
        }
        let start = r.pos;
        let rest = r.rest();
        let mmr = rest.get(17).copied().unwrap_or(0) & 1 != 0;
        let mark: &[u8] = if mmr { &[0x00, 0x00] } else { &[0xFF, 0xAC] };
        let mut i = 18usize;
        while i + 6 <= rest.len() {
            if rest[i..].starts_with(mark) {
                let end = i + 6;
                r.skip(end)?;
                return Ok(&r.data[start..start + end]);
            }
            i += 1;
        }
        return Err(Error::Syntax("JBIG2 longitud desconocida"));
    }
    let n = hdr.len as usize;
    if n > r.left() {
        return Err(Error::Syntax("JBIG2 datos"));
    }
    let s = r.pos;
    r.skip(n)?;
    Ok(&r.data[s..s + n])
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Reader { data, pos: 0 }
    }
    fn left(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }
    fn rest(&self) -> &'a [u8] {
        &self.data[self.pos.min(self.data.len())..]
    }
    fn skip(&mut self, n: usize) -> Result<()> {
        if n > self.left() {
            return Err(Error::Syntax("JBIG2 corto"));
        }
        self.pos += n;
        Ok(())
    }
    fn u8(&mut self) -> Result<u8> {
        let b = *self.data.get(self.pos).ok_or(Error::Syntax("JBIG2 corto"))?;
        self.pos += 1;
        Ok(b)
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(((self.u8()? as u16) << 8) | self.u8()? as u16)
    }
    fn u24(&mut self) -> Result<u32> {
        Ok(((self.u8()? as u32) << 16) | ((self.u8()? as u32) << 8) | self.u8()? as u32)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(((self.u8()? as u32) << 24) | ((self.u8()? as u32) << 16) | ((self.u8()? as u32) << 8) | self.u8()? as u32)
    }
    fn i8(&mut self) -> Result<i8> {
        Ok(self.u8()? as i8)
    }
    fn i32(&mut self) -> Result<i32> {
        Ok(self.u32()? as i32)
    }
}

struct BitIn<'a> {
    data: &'a [u8],
    pos: usize,
    bit: u8,
}

impl<'a> BitIn<'a> {
    fn new(data: &'a [u8]) -> Self {
        BitIn { data, pos: 0, bit: 0 }
    }
    fn get(&mut self) -> Result<u8> {
        if self.pos >= self.data.len() {
            return Err(Error::Syntax("JBIG2 bits"));
        }
        let b = (self.data[self.pos] >> (7 - self.bit)) & 1;
        self.bit += 1;
        if self.bit == 8 {
            self.bit = 0;
            self.pos += 1;
        }
        Ok(b)
    }
    fn bits(&mut self, n: u8) -> Result<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.get()? as u32;
        }
        Ok(v)
    }
    fn align(&mut self) {
        if self.bit != 0 {
            self.bit = 0;
            self.pos += 1;
        }
    }
    fn consumed(&self) -> usize {
        self.pos + if self.bit != 0 { 1 } else { 0 }
    }
}

// --- MQ (T.88 anexo E) ---

const QE: [(u16, u8, u8, u8); 47] = [
    (0x5601, 1, 1, 1),
    (0x3401, 2, 6, 0),
    (0x1801, 3, 9, 0),
    (0x0AC1, 4, 12, 0),
    (0x0521, 5, 29, 0),
    (0x0221, 38, 33, 0),
    (0x5601, 7, 6, 1),
    (0x5401, 8, 14, 0),
    (0x4801, 9, 14, 0),
    (0x3801, 10, 14, 0),
    (0x3001, 11, 17, 0),
    (0x2401, 12, 18, 0),
    (0x1C01, 13, 20, 0),
    (0x1601, 29, 21, 0),
    (0x5601, 15, 14, 1),
    (0x5401, 16, 14, 0),
    (0x5101, 17, 15, 0),
    (0x4801, 18, 16, 0),
    (0x3801, 19, 17, 0),
    (0x3401, 20, 18, 0),
    (0x3001, 21, 19, 0),
    (0x2801, 22, 19, 0),
    (0x2401, 23, 20, 0),
    (0x2201, 24, 21, 0),
    (0x1C01, 25, 22, 0),
    (0x1801, 26, 23, 0),
    (0x1601, 27, 24, 0),
    (0x1401, 28, 25, 0),
    (0x1201, 29, 26, 0),
    (0x1101, 30, 27, 0),
    (0x0AC1, 31, 28, 0),
    (0x09C1, 32, 29, 0),
    (0x08A1, 33, 30, 0),
    (0x0521, 34, 31, 0),
    (0x0441, 35, 32, 0),
    (0x02A1, 36, 33, 0),
    (0x0221, 37, 34, 0),
    (0x0141, 38, 35, 0),
    (0x0111, 39, 36, 0),
    (0x0085, 40, 37, 0),
    (0x0049, 41, 38, 0),
    (0x0025, 42, 39, 0),
    (0x0015, 43, 40, 0),
    (0x0009, 44, 41, 0),
    (0x0005, 45, 42, 0),
    (0x0001, 45, 43, 0),
    (0x5601, 46, 46, 0),
];

struct Mq<'a> {
    data: &'a [u8],
    bp: usize,
    c: u32,
    a: u32,
    ct: u32,
}

impl<'a> Mq<'a> {
    fn new(data: &'a [u8]) -> Result<Self> {
        let mut mq = Mq { data, bp: 0, c: 0, a: 0, ct: 0 };
        mq.init()?;
        Ok(mq)
    }

    fn b(&self, i: usize) -> u8 {
        self.data.get(i).copied().unwrap_or(0xFF)
    }

    fn init(&mut self) -> Result<()> {
        if self.data.is_empty() {
            return Err(Error::Syntax("JBIG2 MQ"));
        }
        self.bp = 0;
        self.c = (self.b(0) as u32) << 16;
        self.bytein();
        self.c <<= 7;
        self.ct = self.ct.saturating_sub(7);
        self.a = 0x8000;
        Ok(())
    }

    fn bytein(&mut self) {
        let b = self.b(self.bp);
        if b == 0xFF {
            let b1 = self.b(self.bp + 1);
            if b1 > 0x8F {
                self.c = self.c.wrapping_add(0xFF00);
                self.ct = 8;
            } else {
                self.bp += 1;
                self.c = self.c.wrapping_add((self.b(self.bp) as u32) << 9);
                self.ct = 7;
            }
        } else {
            self.bp += 1;
            self.c = self.c.wrapping_add((self.b(self.bp) as u32) << 8);
            self.ct = 8;
        }
    }

    fn renorm(&mut self) {
        loop {
            if self.ct == 0 {
                self.bytein();
            }
            self.a <<= 1;
            self.c <<= 1;
            self.ct -= 1;
            if self.a & 0x8000 != 0 {
                break;
            }
        }
    }

    fn decode(&mut self, cx: &mut [u8], i: usize) -> u8 {
        let slot = i.min(cx.len().saturating_sub(1));
        let st = cx[slot];
        let idx = (st & 0x7F) as usize;
        let mps = st >> 7;
        let (qe, nmps, nlps, switch) = QE[idx.min(46)];
        let qe = qe as u32;
        self.a = self.a.wrapping_sub(qe);
        let chigh = self.c >> 16;
        let d;
        if chigh < qe {
            // LPS path
            if self.a < qe {
                self.a = qe;
                d = mps;
                cx[slot] = (mps << 7) | nmps;
            } else {
                self.a = qe;
                d = 1 - mps;
                let nm = if switch == 1 { 1 - mps } else { mps };
                cx[slot] = (nm << 7) | nlps;
            }
            self.renorm();
        } else {
            self.c = self.c.wrapping_sub(qe << 16);
            if self.a & 0x8000 == 0 {
                if self.a < qe {
                    d = 1 - mps;
                    let nm = if switch == 1 { 1 - mps } else { mps };
                    cx[slot] = (nm << 7) | nlps;
                } else {
                    d = mps;
                    cx[slot] = (mps << 7) | nmps;
                }
                self.renorm();
            } else {
                d = mps;
            }
        }
        d
    }
}

/// Contextos a cero. Un segmento de veinte bytes pide 64 KB, y se cobra con ellos lo demás que cuesta aunque no traiga
/// nada, que son 5 µs.
fn cx_zero(n: usize, limits: &Limits) -> Result<Vec<u8>> {
    limits.check_bytes(n as u64)?;
    limits.charge(n as u64 / 128)?;
    try_vec(n, 0u8)
}

// --- Huffman (T.88 anexo B) ---

struct Huff {
    lines: Vec<HLine>,
}

#[derive(Clone, Copy)]
struct HLine {
    preflen: u8,
    rangelen: u8,
    low: i32,
    kind: u8, // 0 normal, 1 lower, 2 upper, 3 oob
    code: u32,
}

impl Huff {
    fn new(mut lines: Vec<HLine>) -> Result<Self> {
        assign_codes(&mut lines)?;
        lines.sort_by_key(|l| (l.preflen, l.code));
        Ok(Huff { lines })
    }

    fn decode(&self, bits: &mut BitIn) -> Result<Option<i32>> {
        let mut v = 0u32;
        let mut len = 0u8;
        loop {
            v = (v << 1) | bits.get()? as u32;
            len += 1;
            if len > 32 {
                return Err(Error::Syntax("JBIG2 Huffman"));
            }
            // Una tabla propia puede tener miles de líneas: no se recorren todas en cada bit.
            let i = self.lines.partition_point(|l| (l.preflen, l.code) < (len, v));
            if let Some(line) = self.lines.get(i)
                && (line.preflen, line.code) == (len, v)
            {
                if line.kind == 3 {
                    return Ok(None);
                }
                let off = if line.rangelen == 0 { 0 } else { bits.bits(line.rangelen)? as i32 };
                let val = if line.kind == 1 { line.low.wrapping_sub(off) } else { line.low.wrapping_add(off) };
                return Ok(Some(val));
            }
        }
    }

    fn from_table(data: &[u8]) -> Result<Self> {
        let mut bits = BitIn::new(data);
        let flags = bits.bits(8)? as u8;
        let oob = flags & 1 != 0;
        let htps = ((flags >> 1) & 7) + 1;
        let htrs = ((flags >> 4) & 7) + 1;
        let low = bits.bits(32)? as i32;
        let high = bits.bits(32)? as i32;
        let mut lines = Vec::new();
        let mut cur = low;
        let mut guard = 0u32;
        while cur < high {
            guard += 1;
            if guard > 1 << 16 {
                return Err(Error::Limit("JBIG2 tabla"));
            }
            let preflen = bits.bits(htps)? as u8;
            let rangelen = bits.bits(htrs)? as u8;
            lines.push(HLine { preflen, rangelen, low: cur, kind: 0, code: 0 });
            let step = 1i64 << rangelen.min(31);
            cur = (cur as i64 + step) as i32;
            if rangelen >= 31 && cur <= lines.last().unwrap().low {
                return Err(Error::Syntax("JBIG2 tabla"));
            }
        }
        let lowpref = bits.bits(htps)? as u8;
        lines.push(HLine { preflen: lowpref, rangelen: 32, low: low.wrapping_sub(1), kind: 1, code: 0 });
        let highpref = bits.bits(htps)? as u8;
        lines.push(HLine { preflen: highpref, rangelen: 32, low: high, kind: 2, code: 0 });
        if oob {
            let p = bits.bits(htps)? as u8;
            lines.push(HLine { preflen: p, rangelen: 0, low: 0, kind: 3, code: 0 });
        }
        Huff::new(lines)
    }

    fn standard(id: u8) -> Result<Self> {
        let (_oob, raw) = std_table(id)?;
        let lines: Vec<HLine> =
            raw.iter().map(|&(preflen, rangelen, low, kind)| HLine { preflen, rangelen, low, kind, code: 0 }).collect();
        Huff::new(lines)
    }
}

fn assign_codes(lines: &mut [HLine]) -> Result<()> {
    let mut hist = [0u32; 33];
    for l in lines.iter() {
        if l.preflen > 32 {
            return Err(Error::Syntax("JBIG2 Huffman"));
        }
        hist[l.preflen as usize] += 1;
    }
    let mut first = [0u32; 33];
    hist[0] = 0;
    for len in 1..=32 {
        first[len] = first[len - 1].wrapping_add(hist[len - 1]) << 1;
        let mut code = first[len];
        for l in lines.iter_mut() {
            if l.preflen as usize == len {
                l.code = code;
                code = code.wrapping_add(1);
            }
        }
    }
    Ok(())
}

type StdTab = &'static [(u8, u8, i32, u8)];

fn std_table(id: u8) -> Result<(bool, StdTab)> {
    Ok(match id {
        1 => (false, &T1),
        2 => (true, &T2),
        3 => (true, &T3),
        4 => (false, &T4),
        5 => (false, &T5),
        6 => (false, &T6),
        7 => (false, &T7),
        8 => (true, &T8),
        9 => (true, &T9),
        10 => (true, &T10),
        11 => (false, &T11),
        14 => (false, &T14),
        15 => (false, &T15),
        _ => return Err(Error::Syntax("JBIG2 tabla")),
    })
}

// kind: 0 normal, 1 lower, 2 upper, 3 oob. low = RANGELOW.
const T1: [(u8, u8, i32, u8); 4] = [(1, 4, 0, 0), (2, 8, 16, 0), (3, 16, 272, 0), (3, 32, 65808, 2)];
const T2: [(u8, u8, i32, u8); 7] =
    [(1, 0, 0, 0), (2, 0, 1, 0), (3, 0, 2, 0), (4, 3, 3, 0), (5, 6, 11, 0), (6, 32, 75, 2), (6, 0, 0, 3)];
const T3: [(u8, u8, i32, u8); 9] = [
    (8, 8, -256, 0),
    (1, 0, 0, 0),
    (2, 0, 1, 0),
    (3, 0, 2, 0),
    (4, 3, 3, 0),
    (5, 6, 11, 0),
    (8, 32, -257, 1),
    (7, 32, 75, 2),
    (6, 0, 0, 3),
];
const T4: [(u8, u8, i32, u8); 6] =
    [(1, 0, 1, 0), (2, 0, 2, 0), (3, 0, 3, 0), (4, 3, 4, 0), (5, 6, 12, 0), (5, 32, 76, 2)];
const T5: [(u8, u8, i32, u8); 8] = [
    (7, 8, -255, 0),
    (1, 0, 1, 0),
    (2, 0, 2, 0),
    (3, 0, 3, 0),
    (4, 3, 4, 0),
    (5, 6, 12, 0),
    (7, 32, -256, 1),
    (6, 32, 76, 2),
];
const T6: [(u8, u8, i32, u8); 14] = [
    (5, 10, -2048, 0),
    (4, 9, -1024, 0),
    (4, 8, -512, 0),
    (4, 7, -256, 0),
    (5, 6, -128, 0),
    (5, 5, -64, 0),
    (4, 5, -32, 0),
    (2, 7, 0, 0),
    (3, 7, 128, 0),
    (3, 8, 256, 0),
    (4, 9, 512, 0),
    (4, 10, 1024, 0),
    (6, 32, -2049, 1),
    (6, 32, 2048, 2),
];
const T7: [(u8, u8, i32, u8); 15] = [
    (4, 9, -1024, 0),
    (3, 8, -512, 0),
    (4, 7, -256, 0),
    (5, 6, -128, 0),
    (5, 5, -64, 0),
    (4, 5, -32, 0),
    (4, 5, 0, 0),
    (5, 5, 32, 0),
    (5, 6, 64, 0),
    (4, 7, 128, 0),
    (3, 8, 256, 0),
    (3, 9, 512, 0),
    (3, 10, 1024, 0),
    (5, 32, -1025, 1),
    (5, 32, 2048, 2),
];
const T8: [(u8, u8, i32, u8); 21] = [
    (8, 3, -15, 0),
    (9, 1, -7, 0),
    (8, 1, -5, 0),
    (9, 0, -3, 0),
    (7, 0, -2, 0),
    (4, 0, -1, 0),
    (2, 1, 0, 0),
    (5, 0, 2, 0),
    (6, 0, 3, 0),
    (3, 4, 4, 0),
    (6, 1, 20, 0),
    (4, 4, 22, 0),
    (4, 5, 38, 0),
    (5, 6, 70, 0),
    (5, 7, 134, 0),
    (6, 7, 262, 0),
    (7, 8, 390, 0),
    (6, 10, 646, 0),
    (9, 32, -16, 1),
    (9, 32, 1670, 2),
    (2, 0, 0, 3),
];
const T9: [(u8, u8, i32, u8); 22] = [
    (8, 4, -31, 0),
    (9, 2, -15, 0),
    (8, 2, -11, 0),
    (9, 1, -7, 0),
    (7, 1, -5, 0),
    (4, 1, -3, 0),
    (3, 1, -1, 0),
    (3, 1, 1, 0),
    (5, 1, 3, 0),
    (6, 1, 5, 0),
    (3, 5, 7, 0),
    (6, 2, 39, 0),
    (4, 5, 43, 0),
    (4, 6, 75, 0),
    (5, 7, 139, 0),
    (5, 8, 267, 0),
    (6, 8, 523, 0),
    (7, 9, 779, 0),
    (6, 11, 1291, 0),
    (9, 32, -32, 1),
    (9, 32, 3339, 2),
    (2, 0, 0, 3),
];
const T10: [(u8, u8, i32, u8); 21] = [
    (7, 4, -21, 0),
    (8, 0, -5, 0),
    (7, 0, -4, 0),
    (5, 0, -3, 0),
    (2, 2, -2, 0),
    (5, 0, 2, 0),
    (6, 0, 3, 0),
    (7, 0, 4, 0),
    (8, 0, 5, 0),
    (2, 6, 6, 0),
    (5, 5, 70, 0),
    (6, 5, 102, 0),
    (6, 6, 134, 0),
    (6, 7, 198, 0),
    (6, 8, 326, 0),
    (6, 9, 582, 0),
    (6, 10, 1094, 0),
    (7, 11, 2118, 0),
    (8, 32, -22, 1),
    (8, 32, 4166, 2),
    (2, 0, 0, 3),
];
const T11: [(u8, u8, i32, u8); 13] = [
    (1, 0, 1, 0),
    (2, 1, 2, 0),
    (4, 0, 4, 0),
    (4, 1, 5, 0),
    (5, 1, 7, 0),
    (5, 2, 9, 0),
    (6, 2, 13, 0),
    (7, 2, 17, 0),
    (7, 3, 21, 0),
    (7, 4, 29, 0),
    (7, 5, 45, 0),
    (7, 6, 77, 0),
    (7, 32, 141, 2),
];
const T12: [(u8, u8, i32, u8); 12] = [
    (1, 0, 1, 0),
    (2, 0, 2, 0),
    (3, 1, 3, 0),
    (5, 0, 5, 0),
    (5, 1, 6, 0),
    (6, 1, 8, 0),
    (7, 0, 10, 0),
    (7, 1, 11, 0),
    (7, 2, 13, 0),
    (7, 3, 17, 0),
    (7, 4, 25, 0),
    (8, 5, 41, 0),
];
const T12B: [(u8, u8, i32, u8); 1] = [(8, 32, 73, 2)];
const T13: [(u8, u8, i32, u8); 12] = [
    (1, 0, 1, 0),
    (3, 0, 2, 0),
    (4, 0, 3, 0),
    (5, 0, 4, 0),
    (4, 1, 5, 0),
    (3, 3, 7, 0),
    (6, 1, 15, 0),
    (6, 2, 17, 0),
    (6, 3, 21, 0),
    (6, 4, 29, 0),
    (6, 5, 45, 0),
    (7, 6, 77, 0),
];
const T14: [(u8, u8, i32, u8); 5] = [(3, 0, -2, 0), (3, 0, -1, 0), (1, 0, 0, 0), (3, 0, 1, 0), (3, 0, 2, 0)];
const T15: [(u8, u8, i32, u8); 13] = [
    (7, 4, -24, 0),
    (6, 2, -8, 0),
    (5, 1, -4, 0),
    (4, 0, -2, 0),
    (3, 0, -1, 0),
    (1, 0, 0, 0),
    (3, 0, 1, 0),
    (4, 0, 2, 0),
    (5, 1, 3, 0),
    (6, 2, 5, 0),
    (7, 4, 9, 0),
    (7, 32, -25, 1),
    (7, 32, 25, 2),
];

impl Huff {
    fn standard_full(id: u8) -> Result<Self> {
        if id == 12 {
            let lines: Vec<HLine> = T12
                .iter()
                .chain(T12B.iter())
                .map(|&(preflen, rangelen, low, kind)| HLine { preflen, rangelen, low, kind, code: 0 })
                .collect();
            return Huff::new(lines);
        }
        if id == 13 {
            let lines: Vec<HLine> = T13
                .iter()
                .chain([(7u8, 32u8, 141i32, 2u8)].iter())
                .map(|&(preflen, rangelen, low, kind)| HLine { preflen, rangelen, low, kind, code: 0 })
                .collect();
            return Huff::new(lines);
        }
        Huff::standard(id)
    }
}

// --- región genérica y refinamiento ---

struct GbAt {
    t: u8,
    x: [i8; 4],
    y: [i8; 4],
}

fn gb_nom_at(t: u8) -> GbAt {
    match t {
        0 => GbAt { t, x: [3, -3, 2, -2], y: [-1, -1, -2, -2] },
        1 => GbAt { t, x: [3, 0, 0, 0], y: [-1, 0, 0, 0] },
        _ => GbAt { t, x: [2, 0, 0, 0], y: [-1, 0, 0, 0] },
    }
}

fn gb_context(bm: &Bm, x: i32, y: i32, at: &GbAt, sltp: bool) -> u32 {
    let a = if sltp { gb_nom_at(at.t) } else { GbAt { t: at.t, x: at.x, y: at.y } };
    let g = |dx: i32, dy: i32| bm.get(x + dx, y + dy) as u32;
    let mut c = 0u32;
    let mut put = |v: u32| {
        c = (c << 1) | v;
    };
    match at.t {
        0 => {
            put(g(a.x[3] as i32, a.y[3] as i32));
            put(g(-1, -2));
            put(g(0, -2));
            put(g(1, -2));
            put(g(a.x[2] as i32, a.y[2] as i32));
            put(g(a.x[1] as i32, a.y[1] as i32));
            put(g(-2, -1));
            put(g(-1, -1));
            put(g(0, -1));
            put(g(1, -1));
            put(g(2, -1));
            put(g(a.x[0] as i32, a.y[0] as i32));
            put(g(-4, 0));
            put(g(-3, 0));
            put(g(-2, 0));
            put(g(-1, 0));
        }
        1 => {
            put(g(-1, -2));
            put(g(0, -2));
            put(g(1, -2));
            put(g(2, -2));
            put(g(-2, -1));
            put(g(-1, -1));
            put(g(0, -1));
            put(g(1, -1));
            put(g(2, -1));
            put(g(a.x[0] as i32, a.y[0] as i32));
            put(g(-3, 0));
            put(g(-2, 0));
            put(g(-1, 0));
        }
        2 => {
            put(g(-1, -2));
            put(g(0, -2));
            put(g(1, -2));
            put(g(-2, -1));
            put(g(-1, -1));
            put(g(0, -1));
            put(g(1, -1));
            put(g(a.x[0] as i32, a.y[0] as i32));
            put(g(-2, 0));
            put(g(-1, 0));
        }
        _ => {
            put(g(-3, -1));
            put(g(-2, -1));
            put(g(-1, -1));
            put(g(0, -1));
            put(g(1, -1));
            put(g(a.x[0] as i32, a.y[0] as i32));
            put(g(-4, 0));
            put(g(-3, 0));
            put(g(-2, 0));
            put(g(-1, 0));
        }
    }
    c
}

fn sltp_cx(t: u8) -> u32 {
    gb_context(&Bm { w: 0, h: 0, p: vec![] }, 0, 0, &gb_nom_at(t), true)
}

#[allow(clippy::too_many_arguments)]
fn decode_generic_arith(
    mq: &mut Mq,
    cx: &mut [u8],
    w: u32,
    h: u32,
    at: &GbAt,
    tpgd: bool,
    skip: Option<&Bm>,
    limits: &Limits,
) -> Result<Bm> {
    let mut bm = Bm::new(w, h, 0, limits)?;
    let mut ltp = 0u8;
    let sltp_c = match at.t {
        0 => 0b1001_1011_0010_0101,
        1 => 0b00_0111_1001_0101,
        2 => 0b00_1110_0101,
        _ => 0b01_1001_0101,
    };
    let _ = sltp_cx;
    for y in 0..h as i32 {
        if tpgd {
            let s = mq.decode(cx, sltp_c as usize);
            ltp ^= s;
        }
        if ltp == 1 {
            for x in 0..w as i32 {
                let v = bm.get(x, y - 1);
                bm.set(x, y, v);
            }
            continue;
        }
        for x in 0..w as i32 {
            if let Some(sk) = skip
                && sk.get(x, y) == 1
            {
                bm.set(x, y, 0);
                continue;
            }
            let ctx = gb_context(&bm, x, y, at, false);
            let d = mq.decode(cx, ctx as usize);
            bm.set(x, y, d);
        }
    }
    Ok(bm)
}

fn mmr_consumed(data: &[u8]) -> usize {
    let mut bits = BitIn::new(data);
    let mut window = 0u32;
    let mut n = 0u32;
    while bits.pos < data.len() {
        let Ok(b) = bits.get() else { break };
        window = ((window << 1) | b as u32) & 0x00FF_FFFF;
        n += 1;
        if n >= 24 && window == 0x0000_1001 {
            bits.align();
            return bits.pos.min(data.len());
        }
    }
    data.len()
}

fn decode_mmr(data: &[u8], w: u32, h: u32, limits: &Limits) -> Result<Bm> {
    let params = CcittParams {
        k: -1,
        columns: w,
        rows: h,
        end_of_line: false,
        encoded_byte_align: false,
        end_of_block: true,
        black_is_1: true,
        limits: limits.image,
    };
    let bm = ccitt::decode(data, &params)?;
    let mut out = Bm::new(w, h, 0, limits)?;
    for y in 0..h as usize {
        for x in 0..w as usize {
            let bit = (bm.data[y * bm.stride + x / 8] >> (7 - (x % 8))) & 1;
            out.p[y * w as usize + x] = bit;
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn decode_generic(
    data: &[u8],
    w: u32,
    h: u32,
    mmr: bool,
    at: &GbAt,
    tpgd: bool,
    skip: Option<&Bm>,
    mq_cx: Option<(&mut Mq, &mut [u8])>,
    limits: &Limits,
) -> Result<Bm> {
    if w == 0 || h == 0 {
        return Bm::new(w.max(1), h.max(1), 0, limits).and_then(|_| Bm::new(w, h, 0, limits));
    }
    if mmr {
        decode_mmr(data, w, h, limits)
    } else if let Some((mq, cx)) = mq_cx {
        decode_generic_arith(mq, cx, w, h, at, tpgd, skip, limits)
    } else {
        let mut mq = Mq::new(data)?;
        let mut cx = cx_zero(1 << 16, limits)?;
        decode_generic_arith(&mut mq, &mut cx, w, h, at, tpgd, skip, limits)
    }
}

#[allow(clippy::too_many_arguments)]
fn gr_context(cur: &Bm, refr: &Bm, x: i32, y: i32, t: u8, atx: [i8; 2], aty: [i8; 2], dx: i32, dy: i32) -> u32 {
    let g = |bm: &Bm, xx: i32, yy: i32| bm.get(xx, yy) as u32;
    let mut c = 0u32;
    let mut put = |v: u32| c = (c << 1) | v;
    if t == 0 {
        put(g(cur, x + atx[0] as i32, y + aty[0] as i32));
        put(g(cur, x, y - 1));
        put(g(cur, x + 1, y - 1));
        put(g(cur, x - 1, y));
        let rx = x - dx;
        let ry = y - dy;
        put(g(refr, rx + atx[1] as i32, ry + aty[1] as i32));
        put(g(refr, rx, ry - 1));
        put(g(refr, rx + 1, ry - 1));
        put(g(refr, rx - 1, ry));
        put(g(refr, rx, ry));
        put(g(refr, rx + 1, ry));
        put(g(refr, rx - 1, ry + 1));
        put(g(refr, rx, ry + 1));
        put(g(refr, rx + 1, ry + 1));
    } else {
        put(g(cur, x - 1, y - 1));
        put(g(cur, x, y - 1));
        put(g(cur, x + 1, y - 1));
        put(g(cur, x - 1, y));
        let rx = x - dx;
        let ry = y - dy;
        put(g(refr, rx, ry - 1));
        put(g(refr, rx - 1, ry));
        put(g(refr, rx, ry));
        put(g(refr, rx + 1, ry));
        put(g(refr, rx, ry + 1));
        put(g(refr, rx + 1, ry + 1));
    }
    c
}

#[allow(clippy::too_many_arguments)]
fn decode_refine(
    mq: &mut Mq,
    cx: &mut [u8],
    w: u32,
    h: u32,
    t: u8,
    refr: &Bm,
    dx: i32,
    dy: i32,
    tpgr: bool,
    atx: [i8; 2],
    aty: [i8; 2],
    limits: &Limits,
) -> Result<Bm> {
    let mut bm = Bm::new(w, h, 0, limits)?;
    let mut ltp = 0u8;
    let sltp_cx = {
        let cur = Bm { w: 3, h: 3, p: vec![0; 9] };
        let mut refr = Bm { w: 3, h: 3, p: vec![0; 9] };
        refr.p[4] = 1;
        gr_context(&cur, &refr, 1, 1, t, atx, aty, 0, 0) as usize
    };
    for y in 0..h as i32 {
        if tpgr {
            let s = mq.decode(cx, sltp_cx);
            ltp ^= s;
        }
        for x in 0..w as i32 {
            if ltp == 1 && tpgr {
                let rx = x - dx;
                let ry = y - dy;
                let v = refr.get(rx, ry);
                let mut same = true;
                for oy in -1..=1 {
                    for ox in -1..=1 {
                        if refr.get(rx + ox, ry + oy) != v {
                            same = false;
                        }
                    }
                }
                if same {
                    bm.set(x, y, v);
                    continue;
                }
            }
            let ctx = gr_context(&bm, refr, x, y, t, atx, aty, dx, dy);
            let d = mq.decode(cx, ctx as usize);
            bm.set(x, y, d);
        }
    }
    Ok(bm)
}

// --- enteros aritméticos (anexo A) ---

struct Iadec {
    iadh: Vec<u8>,
    iadw: Vec<u8>,
    iaex: Vec<u8>,
    iaai: Vec<u8>,
    iadt: Vec<u8>,
    iafs: Vec<u8>,
    iads: Vec<u8>,
    iait: Vec<u8>,
    iari: Vec<u8>,
    iardw: Vec<u8>,
    iardh: Vec<u8>,
    iardx: Vec<u8>,
    iardy: Vec<u8>,
    iaid: Vec<u8>,
}

impl Iadec {
    fn new(symbits: u8, limits: &Limits) -> Result<Self> {
        let z = || cx_zero(512, limits);
        let n = 1usize << (symbits as u32 + 1).min(21);
        Ok(Iadec {
            iadh: z()?,
            iadw: z()?,
            iaex: z()?,
            iaai: z()?,
            iadt: z()?,
            iafs: z()?,
            iads: z()?,
            iait: z()?,
            iari: z()?,
            iardw: z()?,
            iardh: z()?,
            iardx: z()?,
            iardy: z()?,
            iaid: cx_zero(n.max(2), limits)?,
        })
    }
}

fn ia_decode(mq: &mut Mq, cx: &mut [u8]) -> Result<Option<i32>> {
    let mut prev = 1u32;
    let bit = |mq: &mut Mq, cx: &mut [u8], prev: &mut u32| -> u8 {
        let d = mq.decode(cx, (*prev & 0x1FF) as usize);
        if *prev < 256 {
            *prev = (*prev << 1) | d as u32;
        } else {
            *prev = (((*prev << 1) | d as u32) & 511) | 256;
        }
        d
    };
    let s = bit(mq, cx, &mut prev);
    let b1 = bit(mq, cx, &mut prev);
    let (v, extra) = if b1 == 0 {
        (0, 2)
    } else {
        let b2 = bit(mq, cx, &mut prev);
        if b2 == 0 {
            (4, 4)
        } else {
            let b3 = bit(mq, cx, &mut prev);
            if b3 == 0 {
                (20, 6)
            } else {
                let b4 = bit(mq, cx, &mut prev);
                if b4 == 0 {
                    (84, 8)
                } else {
                    let b5 = bit(mq, cx, &mut prev);
                    if b5 == 0 { (340, 12) } else { (4436, 32) }
                }
            }
        }
    };
    let mut off = 0i64;
    for _ in 0..extra {
        off = (off << 1) | bit(mq, cx, &mut prev) as i64;
    }
    let val = v as i64 + off;
    let val = val.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
    if s == 0 {
        Ok(Some(val))
    } else if val == 0 {
        Ok(None)
    } else {
        Ok(Some(val.saturating_neg()))
    }
}

fn iaid_decode(mq: &mut Mq, cx: &mut [u8], nbits: u8) -> u32 {
    if nbits == 0 {
        return 0;
    }
    let mut prev = 1u32;
    for _ in 0..nbits {
        let mask = (1u32 << (nbits as u32 + 1)) - 1;
        let d = mq.decode(cx, (prev & mask) as usize);
        prev = (prev << 1) | d as u32;
    }
    prev - (1 << nbits)
}

fn ceil_log2(n: u32) -> u8 {
    if n <= 1 { 1 } else { (32 - (n - 1).leading_zeros()) as u8 }
}

// --- diccionario de símbolos y región de texto ---

struct TextParams<'a> {
    huff: bool,
    refine: bool,
    w: u32,
    h: u32,
    ninst: u32,
    strips: u32,
    syms: &'a [Rc<Bm>],
    def_pix: u8,
    comb: u8,
    transp: bool,
    refcorner: u8,
    dsoffset: i32,
    fs: Option<&'a Huff>,
    ds: Option<&'a Huff>,
    dt: Option<&'a Huff>,
    rdw: Option<&'a Huff>,
    rdh: Option<&'a Huff>,
    rdx: Option<&'a Huff>,
    rdy: Option<&'a Huff>,
    rsize: Option<&'a Huff>,
    rtempl: u8,
    ratx: [i8; 2],
    raty: [i8; 2],
    symcodes: Option<&'a [(u8, u32)]>,
    symcodelen: u8,
}

fn comb_pix(op: u8, a: u8, b: u8) -> u8 {
    match op {
        0 => a | b,
        1 => a & b,
        2 => a ^ b,
        3 => 1 - (a ^ b),
        _ => b,
    }
}

fn draw_bm(dst: &mut Bm, src: &Bm, x0: i32, y0: i32, op: u8, limits: &Limits) -> Result<()> {
    limits.charge(combine(&mut dst.p, dst.w, dst.h, src, x0, y0, op) / 8 + 8)
}

/// Combina `src` en (`x0`, `y0`) de un mapa de `w` × `h`. Devuelve cuántos píxeles ha tocado.
fn combine(dst: &mut [u8], w: u32, h: u32, src: &Bm, x0: i32, y0: i32, op: u8) -> u64 {
    let clip = |at: i32, n: u32, max: u32| {
        let at = at as i64;
        (at.clamp(0, max as i64), (at + n as i64).clamp(0, max as i64))
    };
    let ((l, r), (t, b)) = (clip(x0, src.w, w), clip(y0, src.h, h));
    if l >= r || t >= b {
        return 0;
    }
    let n = (r - l) as usize;
    for y in t..b {
        let from = (y - y0 as i64) as usize * src.w as usize + (l - x0 as i64) as usize;
        let to = y as usize * w as usize + l as usize;
        for (d, &s) in dst[to..to + n].iter_mut().zip(&src.p[from..from + n]) {
            *d = comb_pix(op, *d, s);
        }
    }
    (r - l) as u64 * (b - t) as u64
}

#[allow(clippy::too_many_arguments)]
fn decode_text(
    data: &[u8],
    bits: &mut BitIn,
    mq: &mut Mq,
    ia: &mut Iadec,
    gb: &mut [u8],
    gr: &mut [u8],
    p: &TextParams,
    limits: &Limits,
) -> Result<Bm> {
    let mut reg = Bm::new(p.w, p.h, p.def_pix, limits)?;
    let mut codes: Vec<_> = p.symcodes.unwrap_or_default().iter().zip(0..).map(|(&(l, c), i)| (l, c, i)).collect();
    codes.sort_unstable();
    let dt0 = if p.huff { p.dt.unwrap().decode(bits)?.unwrap_or(0) } else { ia_decode(mq, &mut ia.iadt)?.unwrap_or(0) };
    let mut stript = dt0.saturating_mul(p.strips as i32).saturating_neg();
    let mut firsts = 0i32;
    let mut ninst = 0u32;
    let mut guard = 0u32;
    while ninst < p.ninst {
        guard += 1;
        if guard > p.ninst.saturating_add(8) {
            return Err(Error::Syntax("JBIG2 texto"));
        }
        let dt =
            if p.huff { p.dt.unwrap().decode(bits)?.unwrap_or(0) } else { ia_decode(mq, &mut ia.iadt)?.unwrap_or(0) };
        stript = stript.saturating_add(dt.saturating_mul(p.strips as i32));
        let mut first = true;
        let mut curs = 0i32;
        loop {
            if first {
                let dfs = if p.huff {
                    p.fs.unwrap().decode(bits)?.unwrap_or(0)
                } else {
                    ia_decode(mq, &mut ia.iafs)?.unwrap_or(0)
                };
                firsts = firsts.saturating_add(dfs);
                curs = firsts;
                first = false;
            } else {
                let ids = if p.huff { p.ds.unwrap().decode(bits)? } else { ia_decode(mq, &mut ia.iads)? };
                let Some(ids) = ids else { break };
                curs = curs.saturating_add(ids).saturating_add(p.dsoffset);
            }
            let curt = if p.strips == 1 {
                0
            } else if p.huff {
                bits.bits(ceil_log2(p.strips).min(3))? as i32
            } else {
                ia_decode(mq, &mut ia.iait)?.unwrap_or(0)
            };
            let ti = stript.saturating_add(curt);
            let idi = if p.huff { decode_symid(bits, &codes)? } else { iaid_decode(mq, &mut ia.iaid, p.symcodelen) };
            if idi as usize >= p.syms.len() {
                return Err(Error::Syntax("JBIG2 símbolo"));
            }
            limits.charge(32)?;
            let mut ib = p.syms[idi as usize].clone();
            let ri = if !p.refine {
                0
            } else if p.huff {
                bits.get()?
            } else {
                ia_decode(mq, &mut ia.iari)?.unwrap_or(0) as u8
            };
            if ri == 1 {
                let rdw = if p.huff {
                    p.rdw.unwrap().decode(bits)?.unwrap_or(0)
                } else {
                    ia_decode(mq, &mut ia.iardw)?.unwrap_or(0)
                };
                let rdh = if p.huff {
                    p.rdh.unwrap().decode(bits)?.unwrap_or(0)
                } else {
                    ia_decode(mq, &mut ia.iardh)?.unwrap_or(0)
                };
                let rdx = if p.huff {
                    p.rdx.unwrap().decode(bits)?.unwrap_or(0)
                } else {
                    ia_decode(mq, &mut ia.iardx)?.unwrap_or(0)
                };
                let rdy = if p.huff {
                    p.rdy.unwrap().decode(bits)?.unwrap_or(0)
                } else {
                    ia_decode(mq, &mut ia.iardy)?.unwrap_or(0)
                };
                let mut rsize = 0usize;
                if p.huff {
                    rsize = p.rsize.unwrap().decode(bits)?.unwrap_or(0).max(0) as usize;
                    bits.align();
                }
                let rw = (ib.w as i32).saturating_add(rdw).max(0) as u32;
                let rh = (ib.h as i32).saturating_add(rdh).max(0) as u32;
                let rdx0 = (rdw >> 1).wrapping_add(rdx);
                let rdy0 = (rdh >> 1).wrapping_add(rdy);
                if p.huff {
                    let start = bits.pos;
                    let end = start.saturating_add(rsize).min(data.len());
                    let mut sub = Mq::new(&data[start..end.max(start + 1).min(data.len())])?;
                    ib = Rc::new(decode_refine(
                        &mut sub, gr, rw, rh, p.rtempl, &ib, rdx0, rdy0, false, p.ratx, p.raty, limits,
                    )?);
                    bits.pos = end;
                    bits.bit = 0;
                } else {
                    ib = Rc::new(decode_refine(
                        mq, gr, rw, rh, p.rtempl, &ib, rdx0, rdy0, false, p.ratx, p.raty, limits,
                    )?);
                }
            }
            let wi = ib.w as i32;
            let hi = ib.h as i32;
            if !p.transp && (p.refcorner == 2 || p.refcorner == 3) {
                curs = curs.saturating_add(wi - 1);
            }
            if p.transp && (p.refcorner == 0 || p.refcorner == 2) {
                curs = curs.saturating_add(hi - 1);
            }
            let si = curs;
            let (x0, y0) = place_symbol(p.transp, p.refcorner, si, ti, wi, hi);
            draw_bm(&mut reg, &ib, x0, y0, p.comb, limits)?;
            if !p.transp && (p.refcorner == 0 || p.refcorner == 1) {
                curs = curs.saturating_add(wi - 1);
            }
            if p.transp && (p.refcorner == 1 || p.refcorner == 3) {
                curs = curs.saturating_add(hi - 1);
            }
            ninst += 1;
            if ninst > p.ninst {
                return Err(Error::Syntax("JBIG2 texto"));
            }
        }
    }
    let _ = gb;
    Ok(reg)
}

fn place_symbol(transp: bool, corner: u8, s: i32, t: i32, w: i32, h: i32) -> (i32, i32) {
    let (mut x, mut y) = if transp { (t, s) } else { (s, t) };
    match corner {
        1 => {}
        3 => x = x.saturating_sub(w - 1),
        0 => y = y.saturating_sub(h - 1),
        _ => {
            x = x.saturating_sub(w - 1);
            y = y.saturating_sub(h - 1);
        }
    }
    (x, y)
}

/// `codes`: longitud, código e índice de cada símbolo, en orden: con miles de símbolos no se puede recorrer la
/// tabla entera en cada bit.
fn decode_symid(bits: &mut BitIn, codes: &[(u8, u32, u32)]) -> Result<u32> {
    let mut v = 0u32;
    let mut len = 0u8;
    loop {
        v = (v << 1) | bits.get()? as u32;
        len += 1;
        if len > 32 {
            return Err(Error::Syntax("JBIG2 ID"));
        }
        if let Some(&(l, c, i)) = codes.get(codes.partition_point(|&(l, c, _)| (l, c) < (len, v)))
            && (l, c) == (len, v)
        {
            return Ok(i);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_symbol_dict(
    data: &[u8],
    huff: bool,
    refagg: bool,
    mut syms: Vec<Rc<Bm>>,
    nnew: u32,
    nex: u32,
    tables: &SymHuff<'_>,
    templ: u8,
    at: &GbAt,
    rtempl: u8,
    ratx: [i8; 2],
    raty: [i8; 2],
    gb: &mut [u8],
    gr: &mut [u8],
    limits: &Limits,
) -> Result<Vec<Rc<Bm>>> {
    if nnew > MAX_SYMS || nex > MAX_SYMS {
        return Err(Error::Limit("JBIG2 símbolos"));
    }
    let mut bits = BitIn::new(data);
    let mut mq = if huff { Mq { data, bp: 0, c: 0, a: 0x8000, ct: 0 } } else { Mq::new(data)? };
    // Los que entran y, detrás, los nuevos.
    let scl = ceil_log2((syms.len() as u32).saturating_add(nnew));
    let mut ia = Iadec::new(scl, limits)?;
    let std = AggHuff::new()?;
    syms.try_reserve_exact(nnew as usize).map_err(|_| Error::Limit("memoria"))?;
    let mut widths = Vec::new();
    let mut hcheight = 0i32;
    let mut nsd = 0u32;
    let mut guard = 0u32;
    while nsd < nnew {
        guard += 1;
        if guard > nnew.saturating_add(8) {
            return Err(Error::Syntax("JBIG2 diccionario"));
        }
        let hcdh = if huff {
            tables.dh.unwrap().decode(&mut bits)?.unwrap_or(0)
        } else {
            ia_decode(&mut mq, &mut ia.iadh)?.unwrap_or(0)
        };
        hcheight = hcheight.saturating_add(hcdh);
        if !(0..=1 << 16).contains(&hcheight) {
            return Err(Error::Syntax("JBIG2 alto"));
        }
        let mut symw = 0i32;
        let mut totw = 0i32;
        let first = nsd;
        loop {
            let dw = if huff { tables.dw.unwrap().decode(&mut bits)? } else { ia_decode(&mut mq, &mut ia.iadw)? };
            let Some(dw) = dw else { break };
            limits.charge(32)?;
            symw = symw.saturating_add(dw);
            if !(0..=1 << 16).contains(&symw) {
                return Err(Error::Syntax("JBIG2 ancho"));
            }
            totw = totw.saturating_add(symw);
            if !huff || refagg {
                let bm = decode_sym_bm(
                    data,
                    &mut bits,
                    &mut mq,
                    &mut ia,
                    huff,
                    refagg,
                    &syms,
                    scl,
                    symw as u32,
                    hcheight as u32,
                    templ,
                    at,
                    rtempl,
                    ratx,
                    raty,
                    tables,
                    &std,
                    gb,
                    gr,
                    limits,
                )?;
                syms.push(Rc::new(bm));
            } else {
                widths.push(symw as u32);
            }
            nsd += 1;
            if nsd > nnew {
                return Err(Error::Syntax("JBIG2 diccionario"));
            }
        }
        if huff && !refagg {
            let bmsize = tables.bmsize.unwrap().decode(&mut bits)?.unwrap_or(0);
            let bmsize = usize::try_from(bmsize).map_err(|_| Error::Syntax("JBIG2 MMR"))?;
            bits.align();
            let collective = if bmsize == 0 {
                let stride = (totw as u32).div_ceil(8) as usize;
                let nbytes = stride.checked_mul(hcheight as usize).ok_or(Error::Limit("JBIG2"))?;
                if bits.pos.saturating_add(nbytes) > data.len() {
                    return Err(Error::Syntax("JBIG2 colectivo"));
                }
                let raw = &data[bits.pos..bits.pos + nbytes];
                bits.pos += nbytes;
                unpack_rows(raw, totw as u32, hcheight as u32, limits)?
            } else {
                if bits.pos + bmsize > data.len() {
                    return Err(Error::Syntax("JBIG2 MMR"));
                }
                let raw = &data[bits.pos..bits.pos + bmsize];
                bits.pos += bmsize;
                decode_mmr(raw, totw as u32, hcheight as u32, limits)?
            };
            bits.align();
            let mut x0 = 0u32;
            for i in first..nsd {
                let w = widths[i as usize];
                let mut s = Bm::new(w.max(1), (hcheight as u32).max(1), 0, limits)?;
                s.w = w;
                s.h = hcheight as u32;
                if w == 0 || hcheight == 0 {
                    s.p.clear();
                }
                for y in 0..hcheight {
                    for x in 0..w as i32 {
                        s.set(x, y, collective.get(x0 as i32 + x, y));
                    }
                }
                syms.push(Rc::new(s));
                x0 += w;
            }
        }
    }
    // exportación
    let total = syms.len();
    let mut flags = try_vec(total, 0u8)?;
    let mut exi = 0usize;
    let mut cur = 0u8;
    let mut g2 = 0u32;
    while exi < total {
        g2 += 1;
        if g2 > total as u32 + 8 {
            return Err(Error::Syntax("JBIG2 export"));
        }
        let run =
            if huff { std.t1.decode(&mut bits)?.unwrap_or(0) } else { ia_decode(&mut mq, &mut ia.iaex)?.unwrap_or(0) };
        if run < 0 {
            return Err(Error::Syntax("JBIG2 export"));
        }
        let run = (run as usize).min(total - exi);
        flags[exi..exi + run].fill(cur);
        exi += run;
        cur ^= 1;
        if run == 0 {
            // evita bucle infinito en flujos hostiles
            if g2 > 4 && exi == 0 {
                return Err(Error::Syntax("JBIG2 export"));
            }
        }
    }
    let out: Vec<_> = syms.into_iter().zip(&flags).filter(|(_, f)| **f == 1).map(|(s, _)| s).collect();
    if out.len() as u32 != nex && out.is_empty() && nex > 0 {
        return Err(Error::Syntax("JBIG2 export"));
    }
    Ok(out)
}

struct SymHuff<'a> {
    dh: Option<&'a Huff>,
    dw: Option<&'a Huff>,
    bmsize: Option<&'a Huff>,
    agg: Option<&'a Huff>,
}

/// Las tablas normalizadas que usan los símbolos hechos con otros (6.5.8.2).
struct AggHuff {
    t1: Huff,
    t6: Huff,
    t8: Huff,
    t11: Huff,
    t15: Huff,
}

impl AggHuff {
    fn new() -> Result<Self> {
        let t = Huff::standard_full;
        Ok(AggHuff { t1: t(1)?, t6: t(6)?, t8: t(8)?, t11: t(11)?, t15: t(15)? })
    }
}

fn unpack_rows(raw: &[u8], w: u32, h: u32, limits: &Limits) -> Result<Bm> {
    let mut bm = Bm::new(w, h, 0, limits)?;
    let stride = w.div_ceil(8) as usize;
    for y in 0..h as usize {
        for x in 0..w as usize {
            let bit = (raw[y * stride + x / 8] >> (7 - (x % 8))) & 1;
            bm.p[y * w as usize + x] = bit;
        }
    }
    Ok(bm)
}

#[allow(clippy::too_many_arguments)]
fn decode_sym_bm(
    data: &[u8],
    bits: &mut BitIn,
    mq: &mut Mq,
    ia: &mut Iadec,
    huff: bool,
    refagg: bool,
    syms: &[Rc<Bm>],
    scl: u8,
    w: u32,
    h: u32,
    _templ: u8,
    at: &GbAt,
    rtempl: u8,
    ratx: [i8; 2],
    raty: [i8; 2],
    tables: &SymHuff<'_>,
    std: &AggHuff,
    gb: &mut [u8],
    gr: &mut [u8],
    limits: &Limits,
) -> Result<Bm> {
    if !refagg {
        return decode_generic_arith(mq, gb, w, h, at, false, None, limits);
    }
    let ninst =
        if huff { tables.agg.unwrap().decode(bits)?.unwrap_or(0) } else { ia_decode(mq, &mut ia.iaai)?.unwrap_or(0) };
    if ninst <= 0 {
        return Err(Error::Syntax("JBIG2 agregación"));
    }
    if ninst == 1 {
        let idi = if huff { bits.bits(scl)? } else { iaid_decode(mq, &mut ia.iaid, scl) };
        let refr = syms.get(idi as usize).ok_or(Error::Syntax("JBIG2 ref"))?;
        let rdx = if huff { std.t15.decode(bits)?.unwrap_or(0) } else { ia_decode(mq, &mut ia.iardx)?.unwrap_or(0) };
        let rdy = if huff { std.t15.decode(bits)?.unwrap_or(0) } else { ia_decode(mq, &mut ia.iardy)?.unwrap_or(0) };
        if huff {
            let sz = std.t1.decode(bits)?.unwrap_or(0).max(0) as usize;
            bits.align();
            let start = bits.pos;
            let end = start.saturating_add(sz).min(data.len());
            let mut sub = Mq::new(&data[start..end])?;
            let bm = decode_refine(&mut sub, gr, w, h, rtempl, refr, rdx, rdy, false, ratx, raty, limits)?;
            bits.pos = end;
            bits.bit = 0;
            return Ok(bm);
        }
        return decode_refine(mq, gr, w, h, rtempl, refr, rdx, rdy, false, ratx, raty, limits);
    }
    // Todos los identificadores miden lo mismo: el código es el propio número.
    let mut codes = Vec::new();
    if huff {
        limits.charge(syms.len() as u64)?;
        codes = (0..syms.len() as u32).map(|i| (scl, i)).collect();
    }
    let p = TextParams {
        huff,
        refine: true,
        w,
        h,
        ninst: ninst as u32,
        strips: 1,
        syms,
        def_pix: 0,
        comb: 0,
        transp: false,
        refcorner: 1,
        dsoffset: 0,
        fs: Some(&std.t6),
        ds: Some(&std.t8),
        dt: Some(&std.t11),
        rdw: Some(&std.t15),
        rdh: Some(&std.t15),
        rdx: Some(&std.t15),
        rdy: Some(&std.t15),
        rsize: Some(&std.t1),
        rtempl,
        ratx,
        raty,
        symcodes: if huff { Some(&codes) } else { None },
        symcodelen: scl,
    };
    if huff {
        decode_text(data, bits, mq, ia, gb, gr, &p, limits)
    } else {
        let mut dummy = BitIn::new(data);
        decode_text(data, &mut dummy, mq, ia, gb, gr, &p, limits)
    }
}

fn pack_bitmap(page: &Page, limits: &Limits) -> Result<Bitmap> {
    let stride = (page.w as usize).div_ceil(8);
    let n = stride.checked_mul(page.h as usize).ok_or(Error::Limit("JBIG2"))?;
    let mut data = alloc(n, limits)?;
    for y in 0..page.h as usize {
        for x in 0..page.w as usize {
            if page.bits[y * page.w as usize + x] != 0 {
                data[y * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    Ok(Bitmap { width: page.w, height: page.h, stride, data })
}

fn read_region(r: &mut Reader) -> Result<(u32, u32, i32, i32, u8)> {
    Ok((r.u32()?, r.u32()?, r.i32()?, r.i32()?, r.u8()? & 7))
}

impl Decoder {
    fn ensure_page_h(&mut self, y2: u32) -> Result<()> {
        let Some(page) = self.page.as_mut() else {
            return Err(Error::Syntax("JBIG2 página"));
        };
        if y2 > page.h {
            if !page.unknown_h {
                return Ok(());
            }
            page.grow(y2, &self.limits)?;
        }
        Ok(())
    }

    fn generic(&mut self, hdr: &Header, data: &[u8]) -> Result<()> {
        let mut r = Reader::new(data);
        let (w, h, x, y, op) = read_region(&mut r)?;
        let flags = r.u8()?;
        let mmr = flags & 1 != 0;
        let templ = (flags >> 1) & 3;
        let tpgd = flags & 8 != 0;
        let mut at = gb_nom_at(templ);
        if !mmr {
            at.x[0] = r.i8()?;
            at.y[0] = r.i8()?;
            if templ == 0 {
                for i in 1..4 {
                    at.x[i] = r.i8()?;
                    at.y[i] = r.i8()?;
                }
            }
        }
        let body = r.rest();
        let mut hh = h;
        if hdr.len == 0xFFFF_FFFF && body.len() >= 6 {
            hh = u32::from_be_bytes(body[body.len() - 4..].try_into().unwrap());
        }
        let bm = decode_generic(body, w, hh, mmr, &at, tpgd, None, None, &self.limits)?;
        self.place_region(hdr, bm, x, y, op, w, hh)
    }

    fn refine(&mut self, hdr: &Header, data: &[u8]) -> Result<()> {
        let mut r = Reader::new(data);
        let (w, h, x, y, op) = read_region(&mut r)?;
        let flags = r.u8()?;
        let templ = flags & 1;
        let tpgr = flags & 2 != 0;
        let mut atx = [-1i8, -1];
        let mut aty = [-1i8, -1];
        if templ == 0 {
            atx[0] = r.i8()?;
            aty[0] = r.i8()?;
            atx[1] = r.i8()?;
            aty[1] = r.i8()?;
        }
        let body = r.rest();
        let refr =
            if hdr.refs.is_empty() { Rc::new(self.page_slice(x, y, w, h)?) } else { self.aux_or_region(hdr.refs[0])? };
        let mut mq = Mq::new(body)?;
        let mut cx = cx_zero(1 << 13, &self.limits)?;
        let bm = decode_refine(&mut mq, &mut cx, w, h, templ, &refr, 0, 0, tpgr, atx, aty, &self.limits)?;
        if hdr.kind == 40 {
            self.replace_aux(hdr, Rc::new(bm), x, y)?;
        } else if hdr.refs.is_empty() {
            self.ensure_page_h((y as u32).saturating_add(h))?;
            if let Some(page) = self.page.as_mut() {
                combine(&mut page.bits, page.w, page.h, &bm, x, y, 4);
            }
        } else {
            self.place_region(hdr, bm, x, y, op, w, h)?;
            self.drop_aux(hdr.refs[0]);
        }
        Ok(())
    }

    fn page_slice(&self, x: i32, y: i32, w: u32, h: u32) -> Result<Bm> {
        let page = self.page.as_ref().ok_or(Error::Syntax("JBIG2 página"))?;
        let mut bm = Bm::new(w, h, 0, &self.limits)?;
        for yy in 0..h as i32 {
            for xx in 0..w as i32 {
                let px = x + xx;
                let py = y + yy;
                if px >= 0 && py >= 0 && px < page.w as i32 && py < page.h as i32 {
                    bm.set(xx, yy, page.bits[py as usize * page.w as usize + px as usize]);
                }
            }
        }
        Ok(bm)
    }

    fn aux_or_region(&self, num: u32) -> Result<Rc<Bm>> {
        if let Some(page) = &self.page
            && let Some(a) = page.aux.iter().find(|a| a.seg == num)
        {
            return Ok(a.bm.clone());
        }
        match &self.find(num)?.payload {
            Payload::Region(b) => Ok(b.clone()),
            _ => Err(Error::Syntax("JBIG2 aux")),
        }
    }

    fn drop_aux(&mut self, num: u32) {
        if let Some(page) = self.page.as_mut() {
            page.aux.retain(|a| a.seg != num);
        }
    }

    fn replace_aux(&mut self, hdr: &Header, bm: Rc<Bm>, _x: i32, _y: i32) -> Result<()> {
        if let Some(&r) = hdr.refs.first() {
            self.drop_aux(r);
        }
        if let Some(page) = self.page.as_mut() {
            page.aux.push(Aux { seg: hdr.num, bm: bm.clone() });
        }
        self.segs.push(Seg { num: hdr.num, payload: Payload::Region(bm) });
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn place_region(&mut self, hdr: &Header, bm: Bm, x: i32, y: i32, op: u8, w: u32, h: u32) -> Result<()> {
        let intermediate = matches!(hdr.kind, 4 | 20 | 36 | 40);
        if intermediate {
            self.replace_aux(hdr, Rc::new(bm), x, y)?;
            return Ok(());
        }
        self.ensure_page_h((y.max(0) as u32).saturating_add(h))?;
        if let Some(page) = self.page.as_mut() {
            combine(&mut page.bits, page.w, page.h, &bm, x, y, op);
        }
        self.segs.push(Seg { num: hdr.num, payload: Payload::Region(Rc::new(bm)) });
        let _ = w;
        Ok(())
    }

    fn pick_table(std_id: u8, user: bool, custom: &mut std::vec::IntoIter<Rc<Huff>>) -> Result<Rc<Huff>> {
        if user { custom.next().ok_or(Error::Syntax("JBIG2 tabla")) } else { Huff::standard_full(std_id).map(Rc::new) }
    }

    fn sym_dict(&mut self, hdr: &Header, data: &[u8]) -> Result<()> {
        let mut r = Reader::new(data);
        let flags = r.u16()?;
        let huff = flags & 1 != 0;
        let refagg = flags & 2 != 0;
        let dh_sel = (flags >> 2) & 3;
        let dw_sel = (flags >> 4) & 3;
        let bmsize_user = flags & 0x40 != 0;
        let agg_user = flags & 0x80 != 0;
        let ctx_used = flags & 0x100 != 0;
        let ctx_retain = flags & 0x200 != 0;
        let templ = ((flags >> 10) & 3) as u8;
        let rtempl = ((flags >> 12) & 1) as u8;
        let mut at = gb_nom_at(templ);
        if !huff {
            at.x[0] = r.i8()?;
            at.y[0] = r.i8()?;
            if templ == 0 {
                for i in 1..4 {
                    at.x[i] = r.i8()?;
                    at.y[i] = r.i8()?;
                }
            }
        }
        let mut ratx = [-1i8, -1];
        let mut raty = [-1i8, -1];
        if refagg && rtempl == 0 {
            ratx[0] = r.i8()?;
            raty[0] = r.i8()?;
            ratx[1] = r.i8()?;
            raty[1] = r.i8()?;
        }
        let nex = r.u32()?;
        let nnew = r.u32()?;
        let body = r.rest();
        let syms = self.symbols_of(&hdr.refs)?;
        let custom = self.tables_of(&hdr.refs)?;
        let mut cit = custom.into_iter();
        let dh =
            if huff { Some(Self::pick_table(if dh_sel == 1 { 5 } else { 4 }, dh_sel == 3, &mut cit)?) } else { None };
        let dw =
            if huff { Some(Self::pick_table(if dw_sel == 1 { 3 } else { 2 }, dw_sel == 3, &mut cit)?) } else { None };
        let bmsize = if huff { Some(Self::pick_table(1, bmsize_user, &mut cit)?) } else { None };
        let agg = if huff && refagg { Some(Self::pick_table(1, agg_user, &mut cit)?) } else { None };
        let mut gb = if ctx_used {
            self.last_gb_ctx(&hdr.refs).unwrap_or(cx_zero(1 << 16, &self.limits)?)
        } else {
            cx_zero(1 << 16, &self.limits)?
        };
        let mut gr = if ctx_used {
            self.last_gr_ctx(&hdr.refs).unwrap_or(cx_zero(1 << 13, &self.limits)?)
        } else {
            cx_zero(1 << 13, &self.limits)?
        };
        let tables = SymHuff { dh: dh.as_deref(), dw: dw.as_deref(), bmsize: bmsize.as_deref(), agg: agg.as_deref() };
        let exported = decode_symbol_dict(
            body,
            huff,
            refagg,
            syms,
            nnew,
            nex,
            &tables,
            templ,
            &at,
            rtempl,
            ratx,
            raty,
            &mut gb,
            &mut gr,
            &self.limits,
        )?;
        self.segs.push(Seg { num: hdr.num, payload: Payload::Symbols(exported) });
        if ctx_retain {
            self.limits.charge((gb.len() + gr.len()) as u64)?;
            self.segs.push(Seg { num: hdr.num, payload: Payload::GbCtx(gb, gr) });
        }
        Ok(())
    }

    fn last_gb_ctx(&self, refs: &[u32]) -> Option<Vec<u8>> {
        for &n in refs.iter().rev() {
            for s in self.segs.iter().rev() {
                if s.num == n
                    && let Payload::GbCtx(gb, _) = &s.payload
                {
                    return Some(gb.clone());
                }
            }
        }
        None
    }

    fn last_gr_ctx(&self, refs: &[u32]) -> Option<Vec<u8>> {
        for &n in refs.iter().rev() {
            for s in self.segs.iter().rev() {
                if s.num == n
                    && let Payload::GbCtx(_, gr) = &s.payload
                {
                    return Some(gr.clone());
                }
            }
        }
        None
    }

    fn text_region(&mut self, hdr: &Header, data: &[u8]) -> Result<()> {
        let mut r = Reader::new(data);
        let (w, h, x, y, op) = read_region(&mut r)?;
        let flags = r.u16()?;
        let huff = flags & 1 != 0;
        let refine = flags & 2 != 0;
        let strips = 1u32 << ((flags >> 2) & 3);
        let refcorner = ((flags >> 4) & 3) as u8;
        let transp = flags & 0x40 != 0;
        let comb = ((flags >> 7) & 3) as u8;
        let def_pix = ((flags >> 9) & 1) as u8;
        let mut dsoff = ((flags >> 10) & 0x1F) as i32;
        if dsoff & 0x10 != 0 {
            dsoff -= 32;
        }
        let rtempl = ((flags >> 15) & 1) as u8;
        let mut fs = None;
        let mut ds = None;
        let mut dt = None;
        let mut rdw = None;
        let mut rdh = None;
        let mut rdx = None;
        let mut rdy = None;
        let mut rsize = None;
        let custom = self.tables_of(&hdr.refs)?;
        let mut cit = custom.into_iter();
        if huff {
            let hf = r.u16()?;
            let fs_sel = hf & 3;
            let ds_sel = (hf >> 2) & 3;
            let dt_sel = (hf >> 4) & 3;
            fs = Some(Self::pick_table(if fs_sel == 1 { 7 } else { 6 }, fs_sel == 3, &mut cit)?);
            ds = Some(Self::pick_table(
                match ds_sel {
                    1 => 9,
                    2 => 10,
                    _ => 8,
                },
                ds_sel == 3,
                &mut cit,
            )?);
            dt = Some(Self::pick_table(
                match dt_sel {
                    1 => 12,
                    2 => 13,
                    _ => 11,
                },
                dt_sel == 3,
                &mut cit,
            )?);
            if refine {
                let rdw_sel = (hf >> 6) & 3;
                let rdh_sel = (hf >> 8) & 3;
                let rdx_sel = (hf >> 10) & 3;
                let rdy_sel = (hf >> 12) & 3;
                rdw = Some(Self::pick_table(if rdw_sel == 1 { 15 } else { 14 }, rdw_sel == 3, &mut cit)?);
                rdh = Some(Self::pick_table(if rdh_sel == 1 { 15 } else { 14 }, rdh_sel == 3, &mut cit)?);
                rdx = Some(Self::pick_table(if rdx_sel == 1 { 15 } else { 14 }, rdx_sel == 3, &mut cit)?);
                rdy = Some(Self::pick_table(if rdy_sel == 1 { 15 } else { 14 }, rdy_sel == 3, &mut cit)?);
                rsize = Some(Self::pick_table(1, hf & 0x4000 != 0, &mut cit)?);
            }
        }
        let mut ratx = [-1i8, -1];
        let mut raty = [-1i8, -1];
        if refine && rtempl == 0 {
            ratx[0] = r.i8()?;
            raty[0] = r.i8()?;
            ratx[1] = r.i8()?;
            raty[1] = r.i8()?;
        }
        let ninst = r.u32()?;
        if ninst > 1 << 20 {
            return Err(Error::Limit("JBIG2 instancias"));
        }
        let syms = self.symbols_of(&hdr.refs)?;
        let mut codes = Vec::new();
        let mut body_off = r.pos;
        if huff {
            self.limits.charge(8 * syms.len() as u64)?;
            let (c, used) = decode_symid_table(&data[r.pos..], syms.len() as u32)?;
            codes = c;
            body_off = r.pos + used;
        }
        let body = &data[body_off.min(data.len())..];
        let scl = if syms.len() <= 1 { 0 } else { ceil_log2(syms.len() as u32) };
        let mut gb = cx_zero(1 << 16, &self.limits)?;
        let mut gr = cx_zero(1 << 13, &self.limits)?;
        let p = TextParams {
            huff,
            refine,
            w,
            h,
            ninst,
            strips,
            syms: &syms,
            def_pix,
            comb,
            transp,
            refcorner,
            dsoffset: dsoff,
            fs: fs.as_deref(),
            ds: ds.as_deref(),
            dt: dt.as_deref(),
            rdw: rdw.as_deref(),
            rdh: rdh.as_deref(),
            rdx: rdx.as_deref(),
            rdy: rdy.as_deref(),
            rsize: rsize.as_deref(),
            rtempl,
            ratx,
            raty,
            symcodes: if huff { Some(&codes) } else { None },
            symcodelen: scl,
        };
        let mut bits = BitIn::new(body);
        let mut mq = if huff { Mq { data: body, bp: 0, c: 0, a: 0x8000, ct: 0 } } else { Mq::new(body)? };
        let mut ia = Iadec::new(scl, &self.limits)?;
        let bm = decode_text(body, &mut bits, &mut mq, &mut ia, &mut gb, &mut gr, &p, &self.limits)?;
        self.place_region(hdr, bm, x, y, op, w, h)
    }

    fn pat_dict(&mut self, hdr: &Header, data: &[u8]) -> Result<()> {
        let mut r = Reader::new(data);
        let flags = r.u8()?;
        let mmr = flags & 1 != 0;
        let templ = (flags >> 1) & 3;
        let pw = r.u8()? as u32;
        let ph = r.u8()? as u32;
        let graymax = r.u32()?;
        if pw == 0 || ph == 0 || graymax > 1 << 16 {
            return Err(Error::Limit("JBIG2 patrones"));
        }
        let n = graymax.saturating_add(1);
        let cw = pw.checked_mul(n).ok_or(Error::Limit("JBIG2"))?;
        let mut at = gb_nom_at(templ);
        at.x[0] = -(pw as i8);
        at.y[0] = 0;
        let body = r.rest();
        let coll = decode_generic(body, cw, ph, mmr, &at, false, None, None, &self.limits)?;
        let mut pats = Vec::new();
        for g in 0..n {
            let mut p = Bm::new(pw, ph, 0, &self.limits)?;
            for y in 0..ph as i32 {
                for x in 0..pw as i32 {
                    p.set(x, y, coll.get((g * pw) as i32 + x, y));
                }
            }
            pats.push(p);
        }
        self.segs.push(Seg { num: hdr.num, payload: Payload::Pats(pats.into()) });
        Ok(())
    }

    fn halftone(&mut self, hdr: &Header, data: &[u8]) -> Result<()> {
        let mut r = Reader::new(data);
        let (w, h, x, y, op) = read_region(&mut r)?;
        let flags = r.u8()?;
        let mmr = flags & 1 != 0;
        let templ = (flags >> 1) & 3;
        let skip = flags & 8 != 0;
        let comb = (flags >> 4) & 7;
        let def_pix = flags >> 7;
        let hgw = r.u32()?;
        let hgh = r.u32()?;
        let hgx = r.i32()?;
        let hgy = r.i32()?;
        let hrx = r.u16()? as i32;
        let hry = r.u16()? as i32;
        let pats = {
            let n = *hdr.refs.first().ok_or(Error::Syntax("JBIG2 patrones"))?;
            match &self.find(n)?.payload {
                Payload::Pats(p) => p.clone(),
                _ => return Err(Error::Syntax("JBIG2 patrones")),
            }
        };
        if pats.is_empty() {
            return Err(Error::Syntax("JBIG2 patrones"));
        }
        let pw = pats[0].w;
        let ph = pats[0].h;
        let mut hskip = None;
        if skip {
            let mut sk = Bm::new(hgw, hgh, 0, &self.limits)?;
            for mg in 0..hgh as i32 {
                for ng in 0..hgw as i32 {
                    let xx = hgx.wrapping_add(mg.wrapping_mul(hry)).wrapping_add(ng.wrapping_mul(hrx)) >> 8;
                    let yy = hgy.wrapping_add(mg.wrapping_mul(hrx)).wrapping_sub(ng.wrapping_mul(hry)) >> 8;
                    if xx + pw as i32 <= 0 || xx >= w as i32 || yy + ph as i32 <= 0 || yy >= h as i32 {
                        sk.set(ng, mg, 1);
                    }
                }
            }
            hskip = Some(sk);
        }
        // Cada celda ocupa cuatro bytes, aunque con un solo patrón no haya planos que leer.
        self.limits.charge((hgw as u64).saturating_mul(hgh as u64).saturating_mul(4))?;
        let bpp = ceil_log2(pats.len() as u32);
        let body = r.rest();
        let gi = decode_gray(body, hgw, hgh, bpp, mmr, templ, hskip.as_ref(), &self.limits)?;
        let mut reg = Bm::new(w, h, def_pix, &self.limits)?;
        for mg in 0..hgh as i32 {
            for ng in 0..hgw as i32 {
                let xx = hgx.wrapping_add(mg.wrapping_mul(hry)).wrapping_add(ng.wrapping_mul(hrx)) >> 8;
                let yy = hgy.wrapping_add(mg.wrapping_mul(hrx)).wrapping_sub(ng.wrapping_mul(hry)) >> 8;
                let idx = gi[mg as usize * hgw as usize + ng as usize] as usize;
                if idx < pats.len() {
                    draw_bm(&mut reg, &pats[idx], xx, yy, comb, &self.limits)?;
                }
            }
        }
        self.place_region(hdr, reg, x, y, op, w, h)
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_gray(
    data: &[u8],
    w: u32,
    h: u32,
    bpp: u8,
    mmr: bool,
    templ: u8,
    skip: Option<&Bm>,
    limits: &Limits,
) -> Result<Vec<u32>> {
    if bpp == 0 {
        let n = (w as usize).checked_mul(h as usize).ok_or(Error::Limit("JBIG2"))?;
        return try_vec(n, 0u32);
    }
    if bpp > 16 {
        return Err(Error::Limit("JBIG2 bpp"));
    }
    let mut at = gb_nom_at(templ);
    if templ >= 2 {
        at.x[0] = 2;
    } else {
        at.x[0] = 3;
    }
    at.y[0] = -1;
    let mut planes = Vec::new();
    let mut mq = if mmr { None } else { Some(Mq::new(data)?) };
    let mut cx = cx_zero(1 << 16, limits)?;
    let mut off = 0usize;
    for j in (0..bpp).rev() {
        let plane = if mmr {
            let rest = &data[off.min(data.len())..];
            let p = decode_mmr(rest, w, h, limits)?;
            let used = mmr_consumed(rest);
            off = off.saturating_add(used);
            p
        } else {
            decode_generic_arith(mq.as_mut().unwrap(), &mut cx, w, h, &at, false, skip, limits)?
        };
        planes.push(plane);
        let _ = j;
    }
    planes.reverse();
    // Gray: el plano real es XOR con el más significativo ya decodificado.
    for j in (0..bpp as usize - 1).rev() {
        for i in 0..planes[j].p.len() {
            planes[j].p[i] ^= planes[j + 1].p[i];
        }
    }
    let n = (w as usize).checked_mul(h as usize).ok_or(Error::Limit("JBIG2"))?;
    let mut gi = try_vec(n, 0u32)?;
    for i in 0..n {
        let mut v = 0u32;
        for (j, pl) in planes.iter().enumerate() {
            v |= (pl.p[i] as u32) << j;
        }
        gi[i] = v;
    }
    Ok(gi)
}

fn decode_symid_table(data: &[u8], nsyms: u32) -> Result<(Vec<(u8, u32)>, usize)> {
    let mut bits = BitIn::new(data);
    let mut lens = [0u8; 35];
    for l in &mut lens {
        *l = bits.bits(4)? as u8;
    }
    let mut run = Vec::new();
    for (i, &l) in lens.iter().enumerate() {
        run.push(HLine { preflen: l, rangelen: 0, low: i as i32, kind: 0, code: 0 });
    }
    assign_codes(&mut run)?;
    let mut idlen = Vec::new();
    let mut prev = 0u8;
    let mut guard = 0u32;
    while (idlen.len() as u32) < nsyms {
        guard += 1;
        if guard > nsyms.saturating_add(8) {
            return Err(Error::Syntax("JBIG2 IDs"));
        }
        let mut v = 0u32;
        let mut len = 0u8;
        let code = loop {
            v = (v << 1) | bits.get()? as u32;
            len += 1;
            if len > 32 {
                return Err(Error::Syntax("JBIG2 IDs"));
            }
            if let Some(i) = run.iter().position(|l| l.preflen == len && l.code == v) {
                break i;
            }
        };
        match code {
            0..=31 => {
                idlen.push(code as u8);
                prev = code as u8;
            }
            32 => {
                let n = bits.bits(2)? + 3;
                for _ in 0..n {
                    idlen.push(prev);
                }
            }
            33 => {
                let n = bits.bits(3)? + 3;
                idlen.extend(std::iter::repeat_n(0, n as usize));
                prev = 0;
            }
            _ => {
                let n = bits.bits(7)? + 11;
                idlen.extend(std::iter::repeat_n(0, n as usize));
                prev = 0;
            }
        }
    }
    idlen.truncate(nsyms as usize);
    bits.align();
    let mut lines: Vec<HLine> = idlen
        .iter()
        .enumerate()
        .map(|(i, &l)| HLine { preflen: l, rangelen: 0, low: i as i32, kind: 0, code: 0 })
        .collect();
    assign_codes(&mut lines)?;
    let codes = lines.iter().map(|l| (l.preflen, l.code)).collect();
    Ok((codes, bits.consumed()))
}
