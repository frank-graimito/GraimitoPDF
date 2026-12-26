//! Tablas OpenType y contornos. Las instrucciones TrueType viven en `hint`.
use crate::names;
use gr_base::{Matrix, Path, Point, try_vec};
use std::collections::HashMap;

pub(crate) fn word(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(data.get(at..)?.first_chunk().copied()?))
}

pub(crate) fn long(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..)?.first_chunk().copied()?))
}

/// Las tablas que hacen falta para cada glifo. Se buscan una vez, al abrir la fuente: el directorio puede tener 512.
const TAGS: [&[u8; 4]; 10] = [b"loca", b"glyf", b"head", b"hhea", b"hmtx", b"vhea", b"vmtx", b"maxp", b"fpgm", b"prep"];
pub(crate) const LOCA: usize = 0;
pub(crate) const GLYF: usize = 1;
pub(crate) const HEAD: usize = 2;
pub(crate) const HHEA: usize = 3;
pub(crate) const HMTX: usize = 4;
pub(crate) const VHEA: usize = 5;
pub(crate) const VMTX: usize = 6;
pub(crate) const MAXP: usize = 7;
pub(crate) const FPGM: usize = 8;
pub(crate) const PREP: usize = 9;

/// Dónde está cada cosa en el fichero: con esto, `Face::at` no busca nada.
#[derive(Clone, Copy, Default)]
pub(crate) struct Layout {
    directory: (usize, usize),
    tables: [(usize, usize); TAGS.len()],
    em: f64,
}

pub(crate) struct Face<'a> {
    data: &'a [u8],
    pub(crate) layout: Layout,
    pub(crate) em: f64,
}

impl<'a> Face<'a> {
    pub(crate) fn parse(data: &'a [u8]) -> Option<Self> {
        Self::nth(data, 0)
    }

    /// `index` solo cuenta en las colecciones.
    pub(crate) fn nth(data: &'a [u8], index: usize) -> Option<Self> {
        let at = if data.starts_with(b"ttcf") { long(data, 12 + 4 * index)? as usize } else { 0 };
        if !matches!(data.get(at..)?.first_chunk()?, b"OTTO" | b"true" | b"\0\x01\0\0") {
            return None;
        }
        let count = usize::from(word(data, at + 4)?);
        if count > 512 {
            return None;
        }
        data.get(at + 12..at + 12 + 16 * count)?;
        let mut face =
            Self::at(data, Layout { directory: (at + 12, at + 12 + 16 * count), em: 1000., ..Layout::default() });
        face.layout.tables = TAGS.map(|tag| face.find(tag));
        if let Some(n @ 16..=16384) = word(face.hot(HEAD), 18) {
            face.em = f64::from(n);
        }
        face.layout.em = face.em;
        Some(face)
    }

    /// La de un fichero ya abierto con `nth`.
    pub(crate) fn at(data: &'a [u8], layout: Layout) -> Self {
        Self { data, layout, em: layout.em }
    }

    fn directory(&self) -> &'a [[u8; 16]] {
        let (from, to) = self.layout.directory;
        self.data.get(from..to).unwrap_or_default().as_chunks().0
    }

    fn find(&self, tag: &[u8; 4]) -> (usize, usize) {
        let place = |r: &[u8; 16]| {
            let from = long(r, 8)? as usize;
            let to = from.checked_add(long(r, 12)? as usize)?;
            self.data.get(from..to).map(|_| (from, to))
        };
        self.directory().iter().find(|r| r.starts_with(tag)).and_then(place).unwrap_or_default()
    }

    pub(crate) fn table(&self, tag: &[u8; 4]) -> &'a [u8] {
        let (from, to) = self.find(tag);
        &self.data[from..to]
    }

    /// La tabla `TAGS[i]`, sin buscarla.
    pub(crate) fn hot(&self, i: usize) -> &'a [u8] {
        let (from, to) = self.layout.tables[i];
        &self.data[from..to]
    }

    /// El directorio anuncia contornos que no están: programa cortado, no una fuente vacía.
    pub(crate) fn truncated(&self) -> bool {
        self.directory().iter().any(|r| {
            let tag = r.first_chunk().unwrap();
            matches!(tag, b"glyf" | b"loca" | b"head") && long(r, 12) != Some(0) && self.table(tag).is_empty()
        })
    }

    pub(crate) fn advance(&self, gid: u16) -> Option<f64> {
        let last = word(self.hot(HHEA), 34)?.checked_sub(1)?;
        Some(f64::from(word(self.hot(HMTX), 4 * usize::from(gid.min(last)))?) * (1000. / self.em))
    }

    pub(crate) fn post(&self) -> HashMap<&'a str, u16> {
        let data = self.table(b"post");
        let mut map = HashMap::new();
        match long(data, 0) {
            Some(0x10000) => {
                for i in 0..258 {
                    map.insert(names::post(i), i as u16);
                }
            }
            Some(0x20000) => {
                let n = usize::from(word(data, 32).unwrap_or(0));
                let Some(mut strings) = data.get(34 + n * 2..) else { return map };
                let mut custom = Vec::new();
                while let Some((&len, rest)) = strings.split_first() {
                    let Some((s, next)) = rest.split_at_checked(len as usize) else { break };
                    custom.push(std::str::from_utf8(s).unwrap_or(""));
                    strings = next;
                    if custom.len() == 65536 {
                        break;
                    }
                }
                for i in 0..n {
                    let Some(k) = word(data, 34 + 2 * i) else { break };
                    let k = usize::from(k);
                    if k < 258 {
                        map.insert(names::post(k), i as u16);
                    } else if let Some(&s) = custom.get(k - 258) {
                        map.insert(s, i as u16);
                    }
                }
            }
            Some(0x25000) => {
                for (i, &d) in data.get(34..).unwrap_or_default().iter().take(258).enumerate() {
                    if let Some(k @ 0..258) = i.checked_add_signed(d as i8 as isize) {
                        map.insert(names::post(k), i as u16);
                    }
                }
            }
            _ => {}
        }
        map
    }

    pub(crate) fn cmaps(&self) -> Cmaps<'a> {
        let d = self.table(b"cmap");
        let mut cmaps = Cmaps::default();
        for k in 0..usize::from(word(d, 2).unwrap_or(0)).min(256) {
            let at = 4 + 8 * k;
            let Some(off) = long(d, at + 4) else { break };
            let Some(t) = d.get(off as usize..) else { continue };
            let len = match word(t, 0) {
                Some(0 | 2 | 4 | 6) => word(t, 2).map(usize::from),
                Some(10 | 12 | 13) => long(t, 4).map(|n| n as usize),
                _ => None,
            };
            // Hay subconjuntos cuyo cmap anuncia unos bytes más de los que trae: vale lo que haya.
            let Some(t) = len.map(|n| &t[..n.min(t.len())]) else { continue };
            match long(d, at) {
                Some(0x30000) => cmaps.symbol = t,
                Some(0x10000) => cmaps.mac = t,
                Some(0x30001) => cmaps.bmp = t,
                Some(0x3000a) => cmaps.full = t,
                Some(0..=65535) => cmaps.unicode = t,
                _ => {}
            }
        }
        cmaps
    }

    pub(crate) fn glyph_count(&self) -> u16 {
        word(self.hot(MAXP), 4).unwrap_or(0)
    }

    fn glyf(&self) -> Glyf<'a> {
        let loca = self.hot(LOCA);
        let wide = word(self.hot(HEAD), 50)
            .map_or_else(|| loca.len() == (usize::from(self.glyph_count()) + 1) * 4, |v| v != 0);
        Glyf { loca, glyf: self.hot(GLYF), wide, stack: [0; 24] }
    }

    pub(crate) fn is_composite(&self, gid: u16) -> bool {
        self.glyf().data(gid).and_then(|d| word(d, 0)).is_some_and(|n| n >= 0x8000)
    }

    /// Los `n` primeros compuestos con programa propio, sin leer contornos. Suma a `work` los glifos y las
    /// componentes que mira, con un tope que ninguna fuente alcanza.
    pub(crate) fn composite_programs(&self, n: usize, work: &mut u32) -> Vec<u16> {
        let glyf = self.glyf();
        let mut found = Vec::new();
        for gid in 0..self.glyph_count() {
            if found.len() == n || *work > 1 << 20 {
                break;
            }
            *work += 1;
            let Some(d) = glyf.data(gid).filter(|d| word(d, 0).is_some_and(|n| n >= 0x8000)) else { continue };
            let mut at = 10;
            while let Some(f) = word(d, at).filter(|_| *work <= 1 << 20) {
                *work += 1;
                at += if f & 1 != 0 { 8 } else { 6 };
                at += [(8, 2), (64, 4), (128, 8)].iter().find(|v| f & v.0 != 0).map_or(0, |v| v.1);
                if f & 32 == 0 {
                    if f & 0x100 != 0 && word(d, at).is_some_and(|n| n != 0) {
                        found.push(gid);
                    }
                    break;
                }
            }
        }
        found
    }

    pub(crate) fn units(&self) -> u16 {
        word(self.hot(HEAD), 18).unwrap_or(1000)
    }

    /// Gasta de `work` una unidad por punto que lee o recoloca y 32 por componente.
    pub(crate) fn shape(&self, gid: u16, work: &mut u32) -> Option<Shape<'a>> {
        let mut shape = Shape::default();
        let (gid, x_min) = self.glyf().read(gid, 0, work, &mut shape)?;
        let (advance, bearing) = self.hmetric(gid);
        // Sin métricas no hay de qué deducir el origen; con una hmtx corta, los bearings que faltan valen cero.
        let known = !self.hot(HHEA).is_empty() && !self.hot(HMTX).is_empty();
        let origin = if known { f64::from(i32::from(x_min) - bearing) } else { 0. };
        shape.sides = [origin, origin + f64::from(advance)];
        Some(shape)
    }

    /// Avance y bearing izquierdo en unidades de diseño.
    pub(crate) fn hmetric(&self, gid: u16) -> (i32, i32) {
        metric(self.hot(HHEA), self.hot(HMTX), gid)
    }

    pub(crate) fn vmetric(&self, gid: u16) -> (i32, i32) {
        let vhea = self.hot(VHEA);
        let vmtx = self.hot(VMTX);
        if vhea.is_empty() || vmtx.is_empty() {
            let (adv, _) = self.hmetric(gid);
            (adv, 0)
        } else {
            metric(vhea, vmtx, gid)
        }
    }

    #[cfg(test)]
    pub(crate) fn points(&self, gid: u16) -> (Vec<(Point, bool)>, Vec<usize>) {
        let s = self.shape(gid, &mut MAX_SHAPE.clone()).unwrap();
        (s.points.into_iter().map(|k| (k.p, k.on())).collect(), s.ends)
    }

    /// El contorno sin instruir y el trabajo de leerlo.
    pub(crate) fn outline(&self, gid: u16) -> (Option<Path>, u32) {
        let mut left = MAX_SHAPE;
        let path = self.shape(gid, &mut left).and_then(|s| self.path_of(&s));
        (path, MAX_SHAPE - left)
    }

    pub(crate) fn path_of(&self, shape: &Shape<'_>) -> Option<Path> {
        let mut path = Path::new();
        let mut start = 0;
        for &end in &shape.ends {
            contour(&mut path, shape.points.get(start..end)?);
            start = end;
        }
        // El origen no es el cero del contorno, sino lo que deja su xMin a la distancia que dice hmtx.
        let (s, x) = (1000. / self.em, shape.sides[0]);
        Some(if (s, x) == (1., 0.) { path } else { path.transform(&Matrix::new(s, 0., 0., s, -x * s, 0.)) })
    }
}

#[derive(Default)]
pub(crate) struct Cmaps<'a> {
    symbol: &'a [u8],
    mac: &'a [u8],
    bmp: &'a [u8],
    full: &'a [u8],
    unicode: &'a [u8],
}

impl Cmaps<'_> {
    pub(crate) fn unicode(&self, u: u32) -> Option<u16> {
        [self.bmp, self.full, self.unicode].into_iter().find_map(|t| lookup(t, u))
    }

    pub(crate) fn only_symbol(&self) -> bool {
        !self.symbol.is_empty() && [self.bmp, self.full, self.unicode].iter().all(|t| t.is_empty())
    }

    pub(crate) fn mac(&self, c: u8) -> Option<u16> {
        lookup(self.mac, u32::from(c))
    }

    pub(crate) fn symbol(&self, c: u8) -> Option<u16> {
        [0, 0xf000, 0xf100, 0xf200]
            .into_iter()
            .find_map(|p| lookup(self.symbol, p + u32::from(c)))
            .or_else(|| self.mac(c))
            .or_else(|| self.unicode(c.into()))
            .or_else(|| self.unicode(0xf000 + u32::from(c)))
    }
}

fn lookup(t: &[u8], c: u32) -> Option<u16> {
    let u = c as usize;
    let indexed = |at, i, delta: u16| {
        let offset = word(t, at)?;
        if offset == 0 {
            return Some((c as u16).wrapping_add(delta));
        }
        let g = word(t, at + usize::from(offset) + i * 2)?;
        (g != 0).then(|| g.wrapping_add(delta))
    };
    let gid = match word(t, 0)? {
        0 if u < 256 => u16::from(*t.get(6 + u)?),
        2 if u <= 65535 => {
            let key = word(t, 6 + 2 * if u < 256 { u } else { u >> 8 })?;
            if (u < 256) != (key == 0) {
                return None;
            }
            let at = 518 + usize::from(key);
            let i = (u & 255).checked_sub(usize::from(word(t, at)?))?;
            if i >= usize::from(word(t, at + 2)?) {
                return None;
            }
            indexed(at + 6, i, word(t, at + 4)?)?
        }
        4 if u <= 65535 => {
            let n = usize::from(word(t, 6)? / 2);
            let ends = t.get(14..14 + 2 * n)?;
            let mut lo = 0;
            let mut hi = n;
            while lo < hi {
                let m = (lo + hi) / 2;
                if usize::from(word(ends, 2 * m)?) < u {
                    lo = m + 1;
                } else {
                    hi = m;
                }
            }
            if lo == n {
                return None;
            }
            let at = 16 + 2 * (n + lo);
            let i = u.checked_sub(usize::from(word(t, at)?))?;
            indexed(at + 4 * n, i, word(t, at + 2 * n)?)?
        }
        6 => {
            let i = u.checked_sub(usize::from(word(t, 6)?))?;
            if i >= usize::from(word(t, 8)?) {
                return None;
            }
            word(t, 10 + 2 * i)?
        }
        10 => {
            let i = c.checked_sub(long(t, 12)?)?;
            if i >= long(t, 16)? {
                return None;
            }
            word(t, 20 + 2 * i as usize)?
        }
        fmt @ (12 | 13) => {
            let mut lo = 0;
            let mut hi = (long(t, 12)? as usize).min(t.len().saturating_sub(16) / 12);
            loop {
                if lo >= hi {
                    return None;
                }
                let m = (lo + hi) / 2;
                let at = 16 + 12 * m;
                let start = long(t, at)?;
                if c < start {
                    hi = m;
                } else if c > long(t, at + 4)? {
                    lo = m + 1;
                } else {
                    break u16::try_from(long(t, at + 8)?.checked_add(if fmt == 12 { c - start } else { 0 })?).ok()?;
                }
            }
        }
        _ => return None,
    };
    (gid != 0).then_some(gid)
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Knot {
    pub(crate) p: Point,
    pub(crate) flags: u8,
}
impl Knot {
    pub(crate) fn on(self) -> bool {
        self.flags & 1 != 0
    }
}
#[derive(Default)]
pub(crate) struct Shape<'a> {
    pub(crate) points: Vec<Knot>,
    pub(crate) ends: Vec<usize>,
    /// Programa del glifo pedido, sin los de sus componentes.
    pub(crate) instructions: &'a [u8],
    /// Abscisas del origen y del avance (los dos puntos fantasma horizontales).
    pub(crate) sides: [f64; 2],
    /// Sus componentes directas.
    pub(crate) parts: Vec<Part>,
}

pub(crate) struct Part {
    pub(crate) gid: u16,
    pub(crate) m: Matrix,
    /// Punto de lo ya montado y punto de la componente que han de coincidir, si se coloca así.
    pub(crate) anchor: Option<(usize, usize)>,
    /// El compuesto toma de ella su origen y su avance.
    pub(crate) metrics: bool,
}

/// Trabajo máximo de leer un glifo.
const MAX_SHAPE: u32 = 262_144;

struct Glyf<'a> {
    loca: &'a [u8],
    glyf: &'a [u8],
    wide: bool,
    stack: [u16; 24],
}

struct Reader<'a>(&'a [u8]);
impl Reader<'_> {
    fn byte(&mut self) -> Option<u8> {
        let (&b, next) = self.0.split_first()?;
        self.0 = next;
        Some(b)
    }
    fn word(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes([self.byte()?, self.byte()?]))
    }
    fn fixed(&mut self) -> Option<f64> {
        Some(f64::from(self.word()? as i16) / 16384.)
    }
}

impl<'a> Glyf<'a> {
    fn offset(&self, i: usize) -> Option<usize> {
        if self.wide { Some(long(self.loca, i * 4)? as usize) } else { Some(usize::from(word(self.loca, i * 2)?) * 2) }
    }

    /// Algunos subconjuntos reordenan loca sin mover los contornos. Si el siguiente empieza antes, dejar que el
    /// propio glifo delimite sus datos con el número de puntos o la última componente, sin salir de glyf.
    fn data(&self, gid: u16) -> Option<&'a [u8]> {
        let (start, end) = (self.offset(gid.into())?, self.offset(usize::from(gid) + 1)?);
        self.glyf.get(start..if end < start { self.glyf.len() } else { end.min(self.glyf.len()) })
    }

    /// Devuelve de qué glifo son las métricas y el xMin de su cabecera.
    fn read(&mut self, gid: u16, depth: usize, work: &mut u32, shape: &mut Shape<'a>) -> Option<(u16, i16)> {
        if depth == self.stack.len() || self.stack[..depth].contains(&gid) {
            return None;
        }
        self.stack[depth] = gid;
        *work = work.checked_sub(32)?;
        let glyph = self.data(gid)?;
        if glyph.is_empty() {
            return Some((gid, 0));
        }
        let mut metrics = (gid, word(glyph, 2)? as i16);
        let count = word(glyph, 0)? as i16;
        let mut r = Reader(glyph.get(10..)?);
        let base = shape.points.len();
        if count >= 0 {
            let n = count as usize;
            if n == 0 {
                return Some((gid, 0));
            }
            *work = work.checked_sub(n as u32)?;
            shape.ends.try_reserve(n).ok()?;
            let mut len = 0;
            for _ in 0..n {
                let end = usize::from(r.word()?) + 1;
                if end <= len {
                    return None;
                }
                len = end;
                shape.ends.push(base + end);
            }
            *work = work.checked_sub(len as u32)?;
            let skip = usize::from(r.word()?);
            if depth == 0 {
                shape.instructions = r.0.get(..skip)?;
            }
            r.0 = r.0.get(skip..)?;
            let mut points = try_vec(len, Knot::default()).ok()?;
            let mut i = 0;
            while i < len {
                let flags = r.byte()?;
                let next = i + 1 + if flags & 8 != 0 { usize::from(r.byte()?) } else { 0 };
                points.get_mut(i..next)?.fill(Knot { flags, ..Knot::default() });
                i = next;
            }
            for short in [2, 4] {
                let mut v = 0.;
                for k in &mut points {
                    let positive = k.flags & (short << 3) != 0;
                    v += if k.flags & short != 0 {
                        let d = f64::from(r.byte()?);
                        if positive { d } else { -d }
                    } else if positive {
                        0.
                    } else {
                        f64::from(r.word()? as i16)
                    };
                    if short == 2 {
                        k.p.x = v;
                    } else {
                        k.p.y = v;
                    }
                }
            }
            if base == 0 {
                shape.points = points;
            } else {
                shape.points.try_reserve(len).ok()?;
                shape.points.extend(points);
            }
            return Some(metrics);
        }
        let mut last;
        loop {
            let f = r.word()?;
            last = f;
            let component = r.word()?;
            let mut arg = || Some(if f & 1 != 0 { r.word()? } else { u16::from(r.byte()?) });
            let (a, b) = (arg()?, arg()?);
            let mut m = Matrix::IDENTITY;
            if f & 8 != 0 {
                m.a = r.fixed()?;
                m.d = m.a;
            } else if f & 64 != 0 {
                m.a = r.fixed()?;
                m.d = r.fixed()?;
            } else if f & 128 != 0 {
                m = Matrix::new(r.fixed()?, r.fixed()?, r.fixed()?, r.fixed()?, 0., 0.);
            }
            let start = shape.points.len();
            let own = self.read(component, depth + 1, work, shape)?;
            if f & 0x200 != 0 {
                metrics = own;
            }
            *work = work.checked_sub((shape.points.len() - start) as u32)?;
            let offset = if f & 2 != 0 {
                let signed = |a: u16| if f & 1 != 0 { f64::from(a as i16) } else { f64::from(a as i8) };
                let v = Point { x: signed(a), y: signed(b) };
                if f & 0x800 != 0 { m.apply_vec(v) } else { v }
            } else {
                let target = shape.points[base..start].get(usize::from(a))?.p;
                let src = m.apply_vec(shape.points[start..].get(usize::from(b))?.p);
                Point { x: target.x - src.x, y: target.y - src.y }
            };
            m.e = offset.x;
            m.f = offset.y;
            for k in &mut shape.points[start..] {
                k.p = m.apply(k.p);
            }
            if depth == 0 {
                let anchor = (f & 2 == 0).then_some((a.into(), b.into()));
                shape.parts.push(Part { gid: component, m, anchor, metrics: f & 0x200 != 0 });
            }
            if f & 32 == 0 {
                break;
            }
        }
        if depth == 0 && last & 0x100 != 0 {
            let n = usize::from(r.word()?);
            shape.instructions = r.0.get(..n)?;
        }
        Some(metrics)
    }
}

fn metric(hea: &[u8], mtx: &[u8], gid: u16) -> (i32, i32) {
    let n = word(hea, 34).unwrap_or(0);
    if n == 0 {
        return (0, 0);
    }
    let at = 4 * usize::from(gid.min(n - 1)) + 2 + 2 * usize::from(gid.saturating_sub(n - 1));
    let bearing = word(mtx, at).unwrap_or(0) as i16;
    (word(mtx, 4 * usize::from(gid.min(n - 1))).unwrap_or(0).into(), bearing.into())
}

fn contour(path: &mut Path, knots: &[Knot]) {
    let mid = |p: Point, q: Point| Point { x: (p.x + q.x) * 0.5, y: (p.y + q.y) * 0.5 };
    let first = knots[0];
    let last = knots[knots.len() - 1];
    let (start, rest) = if first.on() {
        (first.p, &knots[1..])
    } else if last.on() {
        (last.p, &knots[..knots.len() - 1])
    } else {
        (mid(first.p, last.p), knots)
    };
    path.move_to(start);
    let mut from = start;
    let mut control = None;
    for (i, &k) in rest.iter().chain([Knot { p: start, flags: 1 }].iter()).enumerate() {
        if let Some(q) = control {
            let end = if k.on() { k.p } else { mid(q, k.p) };
            let cubic = |p: Point| Point { x: p.x + (2. / 3.) * (q.x - p.x), y: p.y + (2. / 3.) * (q.y - p.y) };
            path.curve_to(cubic(from), cubic(end), end);
            from = end;
        } else if k.on() && i < rest.len() {
            path.line_to(k.p);
            from = k.p;
        }
        control = (!k.on()).then_some(k.p);
    }
    path.close();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        let mut d = [0; 540];
        d[71] = 9;
        assert_eq!(lookup(&d, 65), Some(9));
        d[1] = 2;
        d[519] = 65;
        d[521] = 1;
        d[525] = 2;
        d[527] = 9;
        assert_eq!(lookup(&d, 65), Some(9));
        assert_eq!(
            lookup(&[0, 4, 0, 24, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 65, 0, 0, 0, 65, 255, 200, 0, 0], 65),
            Some(9)
        );
        assert_eq!(lookup(&[0, 6, 0, 12, 0, 0, 0, 65, 0, 1, 0, 9], 65), Some(9));
        assert_eq!(lookup(&[0, 10, 0, 0, 0, 0, 0, 22, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 9], 65536), Some(9));
        assert_eq!(
            lookup(&[0, 12, 0, 0, 0, 0, 0, 28, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 1, 0, 1, 0, 0, 0, 8], 65537),
            Some(9)
        );
    }

    /// Con el directorio lleno, cada tabla de `TAGS` es la que se encuentra buscándola, y el programa no se copia.
    #[test]
    fn hot_tables_and_borrowed_program() {
        let glyph = [&[0, 1][..], &[0; 8], &[0, 0, 0, 3, 1, 2, 3, 1, 0, 5, 0, 7], &[0]].concat();
        let loca = [0u8, 0, 0, 12, 0, 12];
        let mut tables: Vec<([u8; 4], &[u8])> = (0..500u32).map(|i| (i.to_be_bytes(), &[][..])).collect();
        tables.extend([(*b"glyf", &glyph[..]), (*b"loca", &loca), (*b"fpgm", &[9, 9])]);
        let mut data = [&[0, 1, 0, 0][..], &(tables.len() as u16).to_be_bytes(), &[0; 6]].concat();
        let mut at = 12 + 16 * tables.len();
        for (tag, t) in &tables {
            data.extend([&tag[..], &[0; 4], &(at as u32).to_be_bytes(), &(t.len() as u32).to_be_bytes()].concat());
            at += t.len();
        }
        tables.iter().for_each(|t| data.extend(t.1));
        let face = Face::parse(&data).unwrap();
        let again = Face::at(&data, face.layout);
        for (i, tag) in TAGS.into_iter().enumerate() {
            assert_eq!(again.hot(i), face.table(tag));
        }
        assert_eq!((again.hot(FPGM), again.em), (&[9, 9][..], 1000.));
        let shape = again.shape(0, &mut MAX_SHAPE.clone()).unwrap();
        assert_eq!(shape.instructions, [1, 2, 3]);
        assert!(data.as_ptr_range().contains(&shape.instructions.as_ptr()));
    }

    #[test]
    fn cycle() {
        let mut g = Glyf {
            loca: &[0, 0, 0, 8],
            glyf: &[255, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0],
            wide: false,
            stack: [0; 24],
        };
        assert!(g.read(0, 0, &mut 1000, &mut Shape::default()).is_none());
        // loca se pasa del final de glyf: el último glifo llega hasta donde haya datos.
        g.loca = &[0, 0, 0, 9];
        assert_eq!(g.data(0), Some(g.glyf));
    }
}
