//! JPEG 2000 (ITU-T T.800 | ISO/IEC 15444-1) para `/JPXDecode`: JP2 o el codestream suelto.
//!
//! Orden del fichero: cajas JP2, cabeceras (anexo A), geometría de teselas, precintos y bloques (B),
//! paquetes (B.9–B.12), codificador de bloques (C y D), cuantificación (E), ondículas (F), transformación
//! de componentes (G) y canales de JP2 (I). Los tamaños salen del fichero: se comprueban contra `limits`
//! antes de reservar. Un flujo truncado reconstruye lo que hayan aportado los paquetes leídos.
//!
//! Los bloques de código de un componente se decodifican en paralelo; cada uno depende solo de sus bytes,
//! así que el resultado no cambia con el número de hilos.

use crate::{Image8, Limits};
use gr_base::{Error, Result, pool, try_vec};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, PoisonError};

const BAD: Error = Error::Syntax("JPX");
const MAX_COMPS: usize = 64;
/// Bloques y precintos de las teselas que se leen a la vez: cada uno ocupa cientos de bytes aunque no traiga datos.
const MAX_BLOCKS: usize = 1 << 21;
const MAX_PRECINCTS: usize = 1 << 21;
/// Precintos entre todas las teselas, repartidos por igual. Una imagen de 2^28 muestras no llega a 400.000 con precintos
/// de 32 × 32, que ya son muy pequeños; con unos bytes se piden 256 millones de 1 × 1.
const ALL_PRECINCTS: usize = 1 << 24;
/// Cambios de progresión de una tesela; los demás se ignoran. OpenJPEG no pasa de 32, y cada uno mira todos los precintos.
const MAX_POC: usize = 64;
/// Segmentos entre todas las cabeceras: unos pocos y, por tesela, otros tantos. Un COD copia lo suyo en cada componente.
const MAX_MARKERS: usize = 1 << 18;
/// Subbandas de un componente, y pasos de cuantificación que se miran.
const MAX_BANDS: usize = 3 * 32 + 1;
/// Lo que puede costar leer las cabeceras de los paquetes, en ns, entre todas las teselas, repartido por igual: pueden ir de
/// una en una. Al pasarse, como si se acabaran los datos: con un byte se anuncia que un millón de bloques no trae nada, y así
/// por capa. Una imagen de 2^28 muestras con veinte capas no llega a la décima parte.
const MAX_HEADERS: u64 = 8_000_000_000;

/// Color y, si el fichero lo trae, opacidad: un byte por píxel.
pub struct Decoded {
    pub image: Image8,
    pub alpha: Option<Vec<u8>>,
}

/// Decodifica a 8 bits intercalados; descarta la opacidad.
pub fn decode(data: &[u8], limits: Limits) -> Result<Image8> {
    Ok(decode_with(data, 0, false, limits)?.image)
}

/// `want` es el número de componentes del espacio de color del PDF (0 si no lo declara): sin caja `cdef`, el
/// canal que sobre es la opacidad. Con `indexed` el PDF trae su propia paleta: se entregan los índices del
/// primer componente tal cual, sin escalar y sin la paleta del fichero.
pub fn decode_with(data: &[u8], want: usize, indexed: bool, limits: Limits) -> Result<Decoded> {
    decode_counted(data, want, indexed, limits).0
}

/// Como [`decode_with`], con lo que ha costado: lo que suma cada tesela (ver [`Tile::cost`]), 3 ns por muestra y, por
/// segmento de cabecera y por tesela, lo de cada componente.
pub fn decode_counted(data: &[u8], want: usize, indexed: bool, limits: Limits) -> (Result<Decoded>, u64) {
    let cost = AtomicU64::new(data.len() as u64);
    let done = split_jp2(data).and_then(|(cs, jp2)| {
        let (siz, planes) = codestream(cs, &limits, &cost)?;
        cost.fetch_add(planes.iter().map(|p| 3 * p.d.len() as u64).sum(), Relaxed);
        assemble(&siz, &planes, &jp2, want, indexed, &limits)
    });
    (done, cost.into_inner())
}

fn be16(d: &[u8], i: usize) -> Result<u32> {
    d.get(i..i.saturating_add(2)).map(|b| u32::from(b[0]) << 8 | u32::from(b[1])).ok_or(BAD)
}

fn be32(d: &[u8], i: usize) -> Result<u32> {
    d.get(i..i.saturating_add(4)).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]])).ok_or(BAD)
}

// ---------------------------------------------------------------- JP2 (anexo I)

#[derive(Default)]
struct Jp2 {
    /// EnumCS de la primera caja `colr` enumerada: 16 sRGB, 17 gris, 18 sYCC, 12 CMYK.
    enum_cs: u32,
    /// Columnas de la paleta, ya a 8 bits.
    palette: Vec<Vec<u8>>,
    /// Por canal: componente, si pasa por la paleta, y columna.
    cmap: Vec<(usize, bool, usize)>,
    /// Canal, tipo (0 color, 1 opacidad, 2 opacidad premultiplicada) y color asociado.
    cdef: Vec<(usize, u32, u32)>,
}

fn next_box<'a>(d: &'a [u8], pos: &mut usize) -> Option<(&'a [u8], &'a [u8])> {
    let h = d.get(*pos..pos.checked_add(8)?)?;
    let (mut len, mut head) = (u64::from(u32::from_be_bytes([h[0], h[1], h[2], h[3]])), 8);
    if len == 1 {
        len = u64::from_be_bytes(d.get(*pos + 8..*pos + 16)?.try_into().ok()?);
        head = 16;
    }
    // Longitud 0: hasta el final. Una que se pasa del fichero se recorta.
    let end = if len == 0 { d.len() } else { (*pos as u64).saturating_add(len).min(d.len() as u64) as usize };
    let body = d.get(*pos + head..end)?;
    let kind = &d[*pos + 4..*pos + 8];
    *pos = end;
    Some((kind, body))
}

fn split_jp2(d: &[u8]) -> Result<(&[u8], Jp2)> {
    let mut jp2 = Jp2::default();
    if d.starts_with(&[0xFF, 0x4F]) {
        return Ok((d, jp2));
    }
    let (mut pos, mut cs) = (0, None);
    while let Some((kind, body)) = next_box(d, &mut pos) {
        match kind {
            b"jp2c" if cs.is_none() => cs = Some(body),
            b"jp2h" => {
                let mut p = 0;
                while let Some((kind, b)) = next_box(body, &mut p) {
                    header_box(kind, b, &mut jp2);
                }
            }
            _ => {}
        }
    }
    // Cajas rotas: el codestream se reconoce por SOC seguido de SIZ.
    let cs = cs
        .filter(|c| c.starts_with(&[0xFF, 0x4F]))
        .or_else(|| d.windows(4).position(|w| w == [0xFF, 0x4F, 0xFF, 0x51]).map(|i| &d[i..]));
    Ok((cs.ok_or(BAD)?, jp2))
}

fn header_box(kind: &[u8], b: &[u8], jp2: &mut Jp2) {
    let u16_at = |i: usize| be16(b, i).unwrap_or(0);
    match kind {
        b"colr" if jp2.enum_cs == 0 && b.first() == Some(&1) => jp2.enum_cs = be32(b, 3).unwrap_or(0),
        b"pclr" if b.len() >= 3 => {
            let (entries, cols) = (u16_at(0) as usize, b[2] as usize);
            let mut at = 3 + cols;
            if entries == 0 || entries > 1024 || cols == 0 || b.len() < at {
                return;
            }
            // Los valores se guardan como vienen: hay ficheros que declaran menos bits de los que usan.
            let mut raw = vec![Vec::with_capacity(entries); cols];
            for _ in 0..entries {
                for (c, col) in raw.iter_mut().enumerate() {
                    let bytes = (usize::from(b[3 + c] & 0x7F) + 1).div_ceil(8).min(4);
                    let Some(v) = b.get(at..at + bytes) else { return };
                    col.push(v.iter().fold(0u32, |a, &x| a << 8 | u32::from(x)));
                    at += bytes;
                }
            }
            let to8 = |(c, col): (usize, &Vec<u32>)| {
                let declared = u32::from(b[3 + c] & 0x7F) + 1;
                let max = col.iter().copied().max().unwrap_or(0);
                let bits = if u64::from(max) >> declared != 0 { declared.div_ceil(8) * 8 } else { declared };
                col.iter().map(|&v| scale8(v >> bits.saturating_sub(16), bits.min(16) as u8)).collect()
            };
            let palette = raw.iter().enumerate().map(to8).collect();
            jp2.palette = palette;
        }
        b"cmap" => {
            jp2.cmap = b
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| (be16(c, 0).unwrap_or(0) as usize, c[2] == 1, c[3] as usize))
                .collect();
        }
        b"cdef" => {
            let n = u16_at(0) as usize;
            jp2.cdef = b[2.min(b.len())..]
                .as_chunks::<6>()
                .0
                .iter()
                .take(n)
                .map(|c| (be16(c, 0).unwrap_or(0) as usize, be16(c, 2).unwrap_or(0), be16(c, 4).unwrap_or(0)))
                .collect();
        }
        _ => {}
    }
}

// ---------------------------------------------------------------- cabeceras (anexo A)

struct Comp {
    prec: u8,
    dx: u32,
    dy: u32,
}

/// Rejilla de referencia: imagen `[x0, x1) × [y0, y1)`, teselas de `tw × th` desde `(tx0, ty0)`.
struct Siz {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    tw: u32,
    th: u32,
    tx0: u32,
    ty0: u32,
    comps: Vec<Comp>,
    /// Resoluciones altas que no se decodifican: la imagen sale `2^reduce` veces menor en cada eje.
    reduce: u32,
}

#[derive(Clone, Default)]
struct Coding {
    levels: u8,
    xcb: u8,
    ycb: u8,
    style: u8,
    reversible: bool,
    /// `PPx | PPy << 4` por resolución; vacío si son los máximos.
    precincts: Vec<u8>,
}

impl Coding {
    fn parse(b: &[u8], user_precincts: bool) -> Result<Coding> {
        let &[levels, xcb, ycb, style, transform, ..] = b else { return Err(BAD) };
        let (xcb, ycb) = ((xcb & 15) + 2, (ycb & 15) + 2);
        if levels > 32 || xcb > 10 || ycb > 10 || xcb + ycb > 12 || transform > 1 {
            return Err(BAD);
        }
        let precincts = if user_precincts { b.get(5..6 + levels as usize).ok_or(BAD)?.to_vec() } else { Vec::new() };
        Ok(Coding { levels, xcb, ycb, style, reversible: transform == 1, precincts })
    }

    fn precinct(&self, r: usize) -> (u32, u32) {
        self.precincts.get(r).map_or((15, 15), |&v| (u32::from(v & 15), u32::from(v >> 4)))
    }
}

#[derive(Clone, Default)]
struct Quant {
    /// 0 sin cuantificar, 1 derivada de la banda LL, 2 una por banda.
    style: u8,
    guard: u8,
    /// Exponente y mantisa.
    steps: Vec<(u8, u16)>,
}

impl Quant {
    fn parse(b: &[u8]) -> Result<Quant> {
        let (&s, rest) = b.split_first().ok_or(BAD)?;
        let steps = match s & 31 {
            0 => rest.iter().take(MAX_BANDS).map(|&v| (v >> 3, 0)).collect(),
            1 | 2 => rest
                .as_chunks::<2>()
                .0
                .iter()
                .take(MAX_BANDS)
                .map(|v| (v[0] >> 3, u16::from(v[0] & 7) << 8 | u16::from(v[1])))
                .collect(),
            _ => return Err(BAD),
        };
        Ok(Quant { style: s & 31, guard: s >> 5, steps })
    }
}

/// Cambio de progresión: resoluciones `[r0, r1)`, componentes `[c0, c1)`, capas `[0, l1)`.
#[derive(Clone, Copy)]
struct Poc {
    r0: u32,
    c0: usize,
    l1: u32,
    r1: u32,
    c1: usize,
    order: u8,
}

/// Parámetros de codificación vigentes: los de la cabecera principal y, sobre ellos, los de cada tesela.
#[derive(Clone)]
struct Params {
    order: u8,
    layers: u32,
    mct: bool,
    coding: Vec<Coding>,
    quant: Vec<Quant>,
    roi: Vec<u8>,
    poc: Vec<Poc>,
    /// Componentes con COC o QCC propio en esta cabecera: un COD o QCD de la misma no los pisa.
    own_coding: Vec<bool>,
    own_quant: Vec<bool>,
}

impl Params {
    fn new(n: usize) -> Params {
        Params {
            order: 0,
            layers: 1,
            mct: false,
            coding: vec![Coding::default(); n],
            quant: vec![Quant::default(); n],
            roi: vec![0; n],
            poc: Vec::new(),
            own_coding: vec![false; n],
            own_quant: vec![false; n],
        }
    }

    fn marker(&mut self, m: u8, b: &[u8]) -> Result<()> {
        let n = self.coding.len();
        let wide = if n > 256 { 2 } else { 1 };
        let index =
            |b: &[u8], at: usize| if wide == 2 { be16(b, at) } else { b.get(at).map(|&v| u32::from(v)).ok_or(BAD) };
        // Segmentos que empiezan por el índice de su componente.
        let own = |b: &'_ [u8]| -> Result<usize> { Some(index(b, 0)? as usize).filter(|&c| c < n).ok_or(BAD) };
        match m {
            0x52 => {
                let &[scod, order, _, _, mct, ..] = b else { return Err(BAD) };
                (self.order, self.layers, self.mct) = (order, be16(b, 2)?, mct != 0);
                let cd = Coding::parse(&b[5..], scod & 1 != 0)?;
                (0..n).filter(|&c| !self.own_coding[c]).for_each(|c| self.coding[c] = cd.clone());
            }
            0x53 => {
                let c = own(b)?;
                let scoc = *b.get(wide).ok_or(BAD)?;
                self.coding[c] = Coding::parse(&b[wide + 1..], scoc & 1 != 0)?;
                self.own_coding[c] = true;
            }
            0x5C => {
                let q = Quant::parse(b)?;
                (0..n).filter(|&c| !self.own_quant[c]).for_each(|c| self.quant[c] = q.clone());
            }
            0x5D => {
                let c = own(b)?;
                self.quant[c] = Quant::parse(&b[wide..])?;
                self.own_quant[c] = true;
            }
            0x5E => {
                let c = own(b)?;
                if let Some(&[0, shift]) = b.get(wide..wide + 2) {
                    self.roi[c] = shift;
                }
            }
            0x5F => {
                for e in b.chunks_exact(5 + 2 * wide).take(MAX_POC - self.poc.len()) {
                    let c1 = index(e, 3 + wide + 1)? as usize;
                    self.poc.push(Poc {
                        r0: u32::from(e[0]),
                        c0: index(e, 1)? as usize,
                        l1: be16(e, 1 + wide)?,
                        r1: u32::from(e[3 + wide]),
                        c1: if c1 == 0 { n } else { c1.min(n) },
                        order: e[4 + 2 * wide],
                    });
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn parse_siz(b: &[u8], limits: &Limits) -> Result<Siz> {
    let at = |i: usize| be32(b, 2 + 4 * i);
    let n = be16(b, 34)? as usize;
    let mut comps = Vec::new();
    for c in b.get(36..).ok_or(BAD)?.as_chunks::<3>().0.iter().take(n) {
        comps.push(Comp { prec: (c[0] & 0x7F) + 1, dx: u32::from(c[1]), dy: u32::from(c[2]) });
    }
    let s = Siz {
        x1: at(0)?,
        y1: at(1)?,
        x0: at(2)?,
        y0: at(3)?,
        tw: at(4)?,
        th: at(5)?,
        tx0: at(6)?,
        ty0: at(7)?,
        comps,
        reduce: 0,
    };
    let inside =
        |o: u32, t0: u32, t: u32, end: u32| t > 0 && t0 <= o && u64::from(t0) + u64::from(t) > u64::from(o) && o < end;
    if s.comps.len() != n
        || n == 0
        || n > MAX_COMPS
        || !inside(s.x0, s.tx0, s.tw, s.x1)
        || !inside(s.y0, s.ty0, s.th, s.y1)
    {
        return Err(BAD);
    }
    if s.comps.iter().any(|c| c.prec > 38 || c.dx == 0 || c.dy == 0) || s.tiles_x() * s.tiles_y() > 65535 {
        return Err(BAD);
    }
    limits.check_pixels(s.x1 - s.x0, s.y1 - s.y0)?;
    Ok(s)
}

impl Siz {
    fn tiles_x(&self) -> u64 {
        u64::from(self.x1 - self.tx0).div_ceil(u64::from(self.tw))
    }

    fn tiles_y(&self) -> u64 {
        u64::from(self.y1 - self.ty0).div_ceil(u64::from(self.th))
    }
}

/// Plano de un componente, en su rejilla: muestras ya desplazadas a sin signo, con `bits` (≤ 16).
struct Plane {
    x0: u32,
    y0: u32,
    w: usize,
    h: usize,
    bits: u8,
    d: Vec<u16>,
}

struct TilePart {
    tile: u32,
    /// Orden de aparición en el fichero: el de las secciones de PPM.
    seq: usize,
    markers: Vec<(u8, Range<usize>)>,
    body: Range<usize>,
}

fn codestream(d: &[u8], limits: &Limits, cost: &AtomicU64) -> Result<(Siz, Vec<Plane>)> {
    if !d.starts_with(&[0xFF, 0x4F]) {
        return Err(BAD);
    }
    let (mut pos, mut siz, mut params, mut ppm) = (2, None, None, Vec::new());
    let mut left = MAX_MARKERS;
    let mut segment = |comps: usize| {
        cost.fetch_add(40 * comps as u64, Relaxed);
        left = left.checked_sub(1).ok_or(BAD)?;
        Ok::<(), Error>(())
    };
    // Cabecera principal: hasta el primer SOT.
    loop {
        let m = match d.get(pos..pos + 2) {
            Some(&[0xFF, m]) => m,
            _ => return Err(BAD),
        };
        if m == 0x90 || m == 0xD9 {
            break;
        }
        let len = be16(d, pos + 2)? as usize;
        let b = d.get(pos + 4..pos + 2 + len).ok_or(BAD)?;
        segment(params.as_ref().map_or(1, |p: &Params| p.coding.len()))?;
        if m == 0x51 {
            let s = parse_siz(b, limits)?;
            params = Some(Params::new(s.comps.len()));
            siz = Some(s);
        } else if m == 0x60 {
            ppm.extend_from_slice(b.get(1..).unwrap_or_default());
        } else if let Some(p) = &mut params {
            p.marker(m, b)?;
        }
        pos += 2 + len;
    }
    let (Some(mut siz), Some(params)) = (siz, params) else { return Err(BAD) };
    // Si entera no cabe en el límite de memoria, se deja sin decodificar lo más fino. Por píxel: 2 bytes por
    // componente en los planos, 4 en los coeficientes, 4 del búfer de la ondícula, y la salida.
    let (n, pixels) = (siz.comps.len() as u64, u64::from(siz.x1 - siz.x0) * u64::from(siz.y1 - siz.y0));
    let levels = params.coding.iter().map(|c| u32::from(c.levels)).min().unwrap_or(0);
    if limits.nested {
        limits.check_bytes(pixels * (7 * n + 5))?;
    }
    while (pixels >> (2 * siz.reduce)) * (7 * n + 5) > limits.max_bytes {
        if siz.reduce == levels {
            return Err(Error::Limit("memoria"));
        }
        siz.reduce += 1;
    }
    // PPM: una sección de cabeceras de paquete por parte de tesela, en el orden del fichero.
    let mut sections = Vec::new();
    let mut at = 0;
    while let Ok(n) = be32(&ppm, at) {
        let end = (at + 4).saturating_add(n as usize).min(ppm.len());
        sections.push(at + 4..end);
        at = end;
    }
    let mut parts: Vec<TilePart> = Vec::new();
    while d.get(pos..pos + 2) == Some(&[0xFF, 0x90]) && pos + 12 <= d.len() {
        let (tile, psot) = (be16(d, pos + 4)?, be32(d, pos + 6)? as usize);
        // Psot 0 es «hasta el final»; uno imposible se trata igual.
        let mut end = if psot < 14 { d.len() } else { pos.saturating_add(psot).min(d.len()) };
        let next = end;
        if end == d.len() && d.ends_with(&[0xFF, 0xD9]) {
            end -= 2;
        }
        let (mut p, mut markers) = (pos + 12, Vec::new());
        let body = loop {
            match d.get(p..p + 2) {
                Some(&[0xFF, 0x93]) => break (p + 2).min(end)..end,
                Some(&[0xFF, m]) => {
                    let len = be16(d, p + 2)? as usize;
                    if len < 2 || p + 2 + len > end {
                        return Err(BAD);
                    }
                    segment(params.coding.len())?;
                    markers.push((m, p + 4..p + 2 + len));
                    p += 2 + len;
                }
                _ => return Err(BAD),
            }
        };
        parts.push(TilePart { tile, seq: parts.len(), markers, body });
        pos = next;
    }
    if parts.is_empty() {
        return Err(BAD);
    }
    let mut planes = Vec::new();
    for c in &siz.comps {
        let (x0, y0) = (up(siz.x0.div_ceil(c.dx), siz.reduce), up(siz.y0.div_ceil(c.dy), siz.reduce));
        let (x1, y1) = (up(siz.x1.div_ceil(c.dx), siz.reduce), up(siz.y1.div_ceil(c.dy), siz.reduce));
        let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
        if w == 0 || h == 0 {
            return Err(BAD);
        }
        limits.check_bytes(2 * w as u64 * h as u64 * siz.comps.len() as u64)?;
        planes.push(Plane { x0, y0, w, h, bits: c.prec.min(16), d: try_vec(w * h, 0u16)? });
    }
    parts.sort_by_key(|p| p.tile);
    let tiles: Vec<_> = parts
        .chunk_by(|a, b| a.tile == b.tile)
        .filter(|group| u64::from(group[0].tile) < siz.tiles_x() * siz.tiles_y())
        .collect();
    let planes: Vec<Mutex<Plane>> = planes.into_iter().map(Mutex::new).collect();
    // Lo que no cabe en su parte se repetirá: no cuenta como coste, que no puede depender de cuántos hilos haya.
    let tile = |i: usize, share: usize| {
        let mut tile = Tile { d, most: MAX_HEADERS / tiles.len() as u64, ..Tile::default() };
        let most = (MAX_PRECINCTS / share).min(ALL_PRECINCTS / tiles.len());
        let done = decode_tile(&mut tile, &siz, &params, (&ppm, &sections), tiles[i], &planes, (limits, share, most));
        if share == 1 || !matches!(done, Err(Error::Limit(_))) {
            cost.fetch_add(tile.cost() + 100 * params.coding.len() as u64, Relaxed);
        }
        done
    };
    // Si no hay teselas para todos los hilos, de una en una, que por dentro también se reparten.
    let few = (limits.nested && !limits.spare) || tiles.len() < pool::threads() || pool::threads() == 1;
    let mut shared = if few { Vec::new() } else { pool::map(tiles.len(), |i| tile(i, pool::threads())) }.into_iter();
    // Aunque una falle se leen todas, que es lo que hacen los hilos: el coste sale igual con uno.
    let mut all = Ok(());
    for i in 0..tiles.len() {
        let done = match shared.next() {
            // La que no cabe en su parte se repite sola.
            None | Some(Err(Error::Limit(_))) => tile(i, limits.share()),
            Some(done) => done,
        };
        if let (true, Err(e @ Error::Limit(_))) = (limits.nested, &done) {
            return Err(e.clone());
        }
        all = all.and(done);
    }
    all?;
    let planes = planes.into_iter().map(|p| p.into_inner().unwrap_or_else(PoisonError::into_inner)).collect();
    Ok((siz, planes))
}

// ---------------------------------------------------------------- geometría (anexo B)

/// Subbanda de una resolución de un componente de la tesela.
struct Band {
    /// 0 LL, 1 HL, 2 LH, 3 HH.
    orient: u8,
    /// Planos de bits de magnitud (ecuación E-2), con el desplazamiento de ROI.
    numbps: u32,
    /// Mitad del paso: los coeficientes salen del bloque multiplicados por dos.
    half_step: f32,
}

#[derive(Default)]
struct Cblk {
    band: usize,
    /// Dónde cae en el búfer del componente, con las subbandas colocadas en pirámide.
    ox: u32,
    oy: u32,
    w: u16,
    h: u16,
    included: bool,
    lblock: u8,
    /// Planos de bits más significativos que faltan.
    zbp: u8,
    passes: u32,
    chunks: Vec<Chunk>,
}

/// Bytes que aporta un paquete a un segmento de un bloque.
struct Chunk {
    at: usize,
    len: usize,
    passes: u32,
}

/// Los bloques de una subbanda que caen en un precinto, y sus dos árboles de etiquetas.
struct PBand {
    ncw: u32,
    nch: u32,
    first: usize,
    incl: Tree,
    zbp: Tree,
}

struct Prec {
    comp: usize,
    res: u32,
    /// Esquina en la rejilla de referencia: decide el orden en las progresiones por posición.
    x: u64,
    y: u64,
    index: u32,
    pbands: Range<usize>,
    /// Capas ya leídas.
    done: u32,
}

struct TComp {
    x0: u32,
    y0: u32,
    w: usize,
    h: usize,
    levels: usize,
    reversible: bool,
    style: u8,
    roi: u8,
    /// `[x0, y0, x1, y1]` de cada resolución.
    res: Vec<[u32; 4]>,
    blocks: Range<usize>,
}

/// Árbol de etiquetas (B.10.2). Por nodo: cota inferior conocida y valor, o `u32::MAX` si aún no se sabe.
struct Tree {
    w: u32,
    h: u32,
    nodes: Vec<(u32, u32)>,
}

impl Tree {
    fn new(w: u32, h: u32) -> Tree {
        let (mut n, mut lw, mut lh) = (0, w, h);
        while lw > 0 && lh > 0 {
            n += lw as usize * lh as usize;
            if lw == 1 && lh == 1 {
                break;
            }
            (lw, lh) = (lw.div_ceil(2), lh.div_ceil(2));
        }
        Tree { w, h, nodes: vec![(0, u32::MAX); n] }
    }

    /// Lee lo que haga falta para saber si el valor de la hoja es menor que `threshold`.
    fn decode(&mut self, bits: &mut Bits, x: u32, y: u32, threshold: u32) -> Result<bool> {
        let (mut path, mut n) = ([0usize; 32], 0);
        let (mut w, mut h, mut x, mut y, mut base) = (self.w, self.h, x, y, 0usize);
        loop {
            path[n] = base + (y * w + x) as usize;
            n += 1;
            if w <= 1 && h <= 1 {
                break;
            }
            base += w as usize * h as usize;
            (x, y, w, h) = (x / 2, y / 2, w.div_ceil(2), h.div_ceil(2));
        }
        let mut low = 0;
        for &i in path[..n].iter().rev() {
            let node = &mut self.nodes[i];
            low = low.max(node.0);
            while low < threshold && low < node.1 {
                if bits.bit()? == 1 {
                    node.1 = low;
                } else {
                    low += 1;
                }
            }
            node.0 = low;
        }
        Ok(self.nodes[path[0]].1 < threshold)
    }
}

/// Bits de una cabecera de paquete: tras un 0xFF, el byte siguiente solo aporta 7 (B.10.1).
struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
    cur: u8,
    left: u8,
}

impl Bits<'_> {
    fn bit(&mut self) -> Result<u32> {
        if self.left == 0 {
            self.left = if self.cur == 0xFF { 7 } else { 8 };
            self.cur = *self.d.get(self.pos).ok_or(BAD)?;
            self.pos += 1;
        }
        self.left -= 1;
        Ok(u32::from(self.cur >> self.left) & 1)
    }

    fn read(&mut self, n: u32) -> Result<u32> {
        (0..n).try_fold(0, |v, _| Ok(v << 1 | self.bit()?))
    }

    /// Posición del primer byte tras la cabecera.
    fn finish(&self) -> usize {
        self.pos + usize::from(self.cur == 0xFF)
    }
}

/// Cuerpos de las partes de la tesela, en orden, y las cabeceras empaquetadas (PPM o PPT) si las hay.
struct Reader<'a> {
    d: &'a [u8],
    bodies: Vec<Range<usize>>,
    part: usize,
    pos: usize,
    packed: Option<Vec<u8>>,
    hpos: usize,
}

impl Reader<'_> {
    /// Final del cuerpo en curso; pasa a la parte siguiente si esta se acabó.
    fn end(&mut self) -> usize {
        while self.part < self.bodies.len() && self.pos >= self.bodies[self.part].end {
            self.part += 1;
            if let Some(b) = self.bodies.get(self.part) {
                self.pos = b.start;
            }
        }
        self.bodies.get(self.part).map_or(self.pos, |b| b.end)
    }
}

const BYPASS: u8 = 1;
const RESET: u8 = 2;
const TERMALL: u8 = 4;
const CAUSAL: u8 = 8;
const SEGSYM: u8 = 32;

/// ¿Acaba un segmento de código en la pasada `k`? (D.6 y tabla D.9.)
fn terminates(k: u32, style: u8) -> bool {
    style & TERMALL != 0 || (style & BYPASS != 0 && k >= 9 && (k - 1) % 3 != 0)
}

#[derive(Default)]
struct Tile<'a> {
    d: &'a [u8],
    comps: Vec<TComp>,
    bands: Vec<Band>,
    cblks: Vec<Cblk>,
    pbands: Vec<PBand>,
    precs: Vec<Prec>,
    /// Bloque, pasadas y bytes de cada segmento anunciado en la cabecera del paquete en curso.
    pending: Vec<(usize, u32, usize)>,
    /// Lo que ha costado leer las cabeceras de los paquetes, y lo que puede costar.
    headers: u64,
    most: u64,
}

fn up(v: u32, k: u32) -> u32 {
    ((u64::from(v) + (1u64 << k) - 1) >> k) as u32
}

#[allow(clippy::too_many_arguments)]
fn decode_tile(
    tile: &mut Tile,
    siz: &Siz,
    main: &Params,
    ppm: (&[u8], &[Range<usize>]),
    parts: &[TilePart],
    planes: &[Mutex<Plane>],
    // `share`: entre cuántas teselas a la vez se dividen los bloques. `most`: precintos que puede tener esta.
    (limits, share, most): (&Limits, usize, usize),
) -> Result<()> {
    let d = tile.d;
    let mut p = main.clone();
    p.own_coding.fill(false);
    p.own_quant.fill(false);
    let main_poc = std::mem::take(&mut p.poc);
    let (mut packed, mut has_packed) = (Vec::new(), false);
    for part in parts {
        if let Some(r) = ppm.1.get(part.seq) {
            packed.extend_from_slice(&ppm.0[r.clone()]);
            has_packed = true;
        }
        for (m, r) in &part.markers {
            let b = &d[r.clone()];
            if *m == 0x61 {
                packed.extend_from_slice(b.get(1..).unwrap_or_default());
                has_packed = true;
            } else {
                p.marker(*m, b)?;
            }
        }
    }
    if p.poc.is_empty() {
        p.poc = main_poc;
    }
    let t = u64::from(parts[0].tile);
    let (col, row) = (t % siz.tiles_x(), t / siz.tiles_x());
    let edge = |t0: u32, size: u32, i: u64, lo: u32, hi: u32| {
        (u64::from(t0) + i * u64::from(size)).clamp(u64::from(lo), u64::from(hi)) as u32
    };
    let (tx0, tx1) = (edge(siz.tx0, siz.tw, col, siz.x0, siz.x1), edge(siz.tx0, siz.tw, col + 1, siz.x0, siz.x1));
    let (ty0, ty1) = (edge(siz.ty0, siz.th, row, siz.y0, siz.y1), edge(siz.ty0, siz.th, row + 1, siz.y0, siz.y1));

    for (c, sc) in siz.comps.iter().enumerate() {
        let (cd, q) = (&p.coding[c], &p.quant[c]);
        if cd.xcb == 0 || q.steps.is_empty() {
            return Err(BAD); // sin COD o sin QCD
        }
        let [x0, y0, x1, y1] = [tx0.div_ceil(sc.dx), ty0.div_ceil(sc.dy), tx1.div_ceil(sc.dx), ty1.div_ceil(sc.dy)];
        let nl = u32::from(cd.levels);
        let mut res: Vec<[u32; 4]> = Vec::new();
        let (first_block, mut kept) = (tile.cblks.len(), 0);
        for r in 0..=nl {
            let k = nl - r;
            let rr = [up(x0, k), up(y0, k), up(x1, k), up(y1, k)];
            let (ppx, ppy) = cd.precinct(r as usize);
            if r > 0 && (ppx == 0 || ppy == 0) {
                return Err(BAD);
            }
            let empty = rr[2] <= rr[0] || rr[3] <= rr[1];
            let (npw, nph) =
                if empty { (0, 0) } else { (up(rr[2], ppx) - (rr[0] >> ppx), up(rr[3], ppy) - (rr[1] >> ppy)) };
            if tile.precs.len() as u64 + u64::from(npw) * u64::from(nph) > most as u64 {
                return Err(Error::Limit("JPX precintos"));
            }
            // Subbandas de esta resolución (B.5), su cuantificación (E.1) y su sitio en la pirámide.
            let nb = if r == 0 { nl } else { nl - r + 1 };
            let first_band = tile.bands.len();
            let mut rects = Vec::new();
            for orient in if r == 0 { 0..1u32 } else { 1..4 } {
                let (xob, yob) = (orient & 1, orient >> 1);
                let f = |v: u32, ob: u32| match nb {
                    0 => v,
                    _ => ((i64::from(v) - (i64::from(ob) << (nb - 1)) + (1i64 << nb) - 1) >> nb) as u32,
                };
                let index = if r == 0 { 0 } else { (3 * (r - 1) + orient) as usize };
                let (eps, mant) = match q.style {
                    1 => (i32::from(q.steps[0].0) - (nl - nb) as i32, q.steps[0].1),
                    _ => q.steps.get(index).map_or((0, 0), |&(e, m)| (i32::from(e), m)),
                };
                let gain = [0, 1, 1, 2][orient as usize];
                let step = 2f32.powi(i32::from(sc.prec) + gain - eps) * (1.0 + f32::from(mant) / 2048.0);
                let (ox, oy) = if r == 0 {
                    (0, 0)
                } else {
                    res.last().map_or((0, 0), |l| (xob * (l[2] - l[0]), yob * (l[3] - l[1])))
                };
                rects.push(([f(x0, xob), f(y0, yob), f(x1, xob), f(y1, yob)], ox, oy));
                tile.bands.push(Band {
                    orient: orient as u8,
                    numbps: (i32::from(q.guard) + eps - 1).max(0) as u32 + u32::from(p.roi[c]),
                    half_step: 0.5 * step,
                });
            }
            // Precintos (B.6) y, dentro de cada uno, los bloques de código de cada subbanda (B.7).
            let (ex, ey) = if r == 0 { (ppx, ppy) } else { (ppx - 1, ppy - 1) };
            let (xcb, ycb) = (u32::from(cd.xcb).min(ex), u32::from(cd.ycb).min(ey));
            for index in 0..npw * nph {
                let (ax, ay) = (u64::from((rr[0] >> ppx) + index % npw), u64::from((rr[1] >> ppy) + index / npw));
                let corner = |a: u64, pp: u32, r0: u32, t0: u32, sub: u32| {
                    if (a << pp) < u64::from(r0) { u64::from(t0) } else { (a << (pp + k)) * u64::from(sub) }
                };
                let first_pband = tile.pbands.len();
                for (j, &(b, ox, oy)) in rects.iter().enumerate() {
                    let cell = |a: u64, e: u32, lo: u32, hi: u32| {
                        ((a << e).max(u64::from(lo)) as u32, ((a + 1) << e).min(u64::from(hi)) as u32)
                    };
                    let ((cx0, cx1), (cy0, cy1)) = (cell(ax, ex, b[0], b[2]), cell(ay, ey, b[1], b[3]));
                    let (ncw, nch) = if cx1 > cx0 && cy1 > cy0 {
                        (up(cx1, xcb) - (cx0 >> xcb), up(cy1, ycb) - (cy0 >> ycb))
                    } else {
                        (0, 0)
                    };
                    if tile.cblks.len() as u64 + u64::from(ncw) * u64::from(nch) > (MAX_BLOCKS / share) as u64 {
                        return Err(Error::Limit("JPX bloques"));
                    }
                    let first = tile.cblks.len();
                    for i in 0..ncw * nch {
                        let (gx, gy) = ((cx0 >> xcb) + i % ncw, (cy0 >> ycb) + i / ncw);
                        let (bx0, bx1) = ((gx << xcb).max(cx0), ((gx + 1) << xcb).min(cx1));
                        let (by0, by1) = ((gy << ycb).max(cy0), ((gy + 1) << ycb).min(cy1));
                        tile.cblks.push(Cblk {
                            band: first_band + j,
                            ox: ox + bx0 - b[0],
                            oy: oy + by0 - b[1],
                            w: (bx1 - bx0) as u16,
                            h: (by1 - by0) as u16,
                            ..Cblk::default()
                        });
                    }
                    tile.pbands.push(PBand { ncw, nch, first, incl: Tree::new(ncw, nch), zbp: Tree::new(ncw, nch) });
                }
                tile.precs.push(Prec {
                    comp: c,
                    res: r,
                    x: corner(ax, ppx, rr[0], tx0, sc.dx),
                    y: corner(ay, ppy, rr[1], ty0, sc.dy),
                    index,
                    pbands: first_pband..tile.pbands.len(),
                    done: 0,
                });
            }
            res.push(rr);
            if r + siz.reduce == nl {
                kept = tile.cblks.len();
            }
        }
        // Con reducción, el componente acaba en una resolución intermedia: sus bloques son los primeros.
        let top = *res.get((nl.checked_sub(siz.reduce).ok_or(BAD)?) as usize).ok_or(BAD)?;
        tile.comps.push(TComp {
            x0: top[0],
            y0: top[1],
            w: (top[2] - top[0]) as usize,
            h: (top[3] - top[1]) as usize,
            levels: (nl - siz.reduce) as usize,
            reversible: cd.reversible,
            style: cd.style,
            roi: p.roi[c],
            res,
            blocks: first_block..kept,
        });
    }

    // Paquetes, en el orden de la progresión o de sus cambios (B.12). Si se acaban los datos, hasta ahí.
    let mut rd = Reader {
        d,
        bodies: parts.iter().map(|p| p.body.clone()).collect(),
        part: 0,
        pos: parts[0].body.start,
        packed: has_packed.then_some(packed),
        hpos: 0,
    };
    let whole = [Poc { r0: 0, c0: 0, l1: p.layers, r1: 33, c1: siz.comps.len(), order: p.order }];
    for pg in if p.poc.is_empty() { &whole[..] } else { &p.poc[..] } {
        if !tile.progression(pg, p.layers, &mut rd) {
            break;
        }
    }

    // Bloques → coeficientes → muestras.
    let mut coefs = tile.coefficients(limits)?;
    for (coef, tc) in coefs.iter_mut().zip(&tile.comps) {
        match coef {
            Coef::Int(v) => idwt(v, tc)?,
            Coef::Real(v) => idwt(v, tc)?,
        }
    }
    if p.mct && coefs.len() >= 3 {
        let (a, rest) = coefs.split_at_mut(1);
        let (b, c) = rest.split_at_mut(1);
        match (&mut a[0], &mut b[0], &mut c[0]) {
            // RCT (G.2).
            (Coef::Int(y), Coef::Int(u), Coef::Int(v)) if y.len() == u.len() && y.len() == v.len() => {
                each3(y, u, v, |y, u, v| {
                    let g = y.wrapping_sub(u.wrapping_add(*v) >> 2);
                    (*y, *u, *v) = (v.wrapping_add(g), g, u.wrapping_add(g));
                });
            }
            // ICT (G.3).
            (Coef::Real(y), Coef::Real(u), Coef::Real(v)) if y.len() == u.len() && y.len() == v.len() => {
                each3(y, u, v, |y, u, v| {
                    (*y, *u, *v) = (*y + 1.402 * *v, *y - 0.34413 * *u - 0.71414 * *v, *y + 1.772 * *u);
                });
            }
            _ => {}
        }
    }
    for (((coef, tc), sc), plane) in coefs.iter().zip(&tile.comps).zip(&siz.comps).zip(planes) {
        let plane = &mut *lock(plane);
        let (px, py) = ((tc.x0 - plane.x0) as usize, (tc.y0 - plane.y0) as usize);
        if tc.w * tc.h == 0 {
            continue;
        }
        // Desplazamiento de nivel (G.1) y recorte al rango; con más de 16 bits se guardan los 16 altos.
        let (half, max, drop) = (1i64 << (sc.prec - 1), (1i64 << sc.prec) - 1, sc.prec.saturating_sub(16));
        let store = |v: i32| ((i64::from(v) + half).clamp(0, max) >> drop) as u16;
        let stride = plane.w;
        let rows = plane.d[py * stride..][..tc.h * stride].chunks_mut(BAND * stride);
        let bands: Vec<_> = rows.map(Mutex::new).collect();
        pool::run(bands.len(), |b| {
            for (y, out) in lock(&bands[b]).chunks_mut(stride).enumerate() {
                let (out, at) = (&mut out[px..][..tc.w], (b * BAND + y) * tc.w);
                match coef {
                    Coef::Int(v) => out.iter_mut().zip(&v[at..]).for_each(|(o, &v)| *o = store(v)),
                    Coef::Real(v) => {
                        out.iter_mut().zip(&v[at..]).for_each(|(o, &v)| *o = store(v.round_ties_even() as i32))
                    }
                }
            }
        });
    }
    Ok(())
}

/// Filas de cada trozo que se da a un hilo.
const BAND: usize = 32;

/// `f` con las tres muestras de cada sitio, repartido entre los hilos.
fn each3<T: Send>(a: &mut [T], b: &mut [T], c: &mut [T], f: impl Fn(&mut T, &mut T, &mut T) + Sync) {
    const N: usize = 1 << 15;
    let parts: Vec<_> = a.chunks_mut(N).zip(b.chunks_mut(N)).zip(c.chunks_mut(N)).map(Mutex::new).collect();
    pool::run(parts.len(), |i| {
        let ((a, b), c) = &mut *lock(&parts[i]);
        a.iter_mut().zip(b.iter_mut()).zip(c.iter_mut()).for_each(|((a, b), c)| f(a, b, c));
    });
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Tile<'_> {
    /// Lo que cuesta, en nanosegundos: cada subbanda, precinto y bloque, cada muestra de un bloque en cada pasada, que al
    /// decodificador aritmético nunca se le acaban los datos, y las cabeceras de los paquetes: 10 por cada uno,
    /// 40 por byte y 20 por cada bloque de los que habla.
    fn cost(&self) -> u64 {
        let passes = |c: &Cblk| c.chunks.iter().map(|c| u64::from(c.passes)).sum::<u64>();
        let samples: u64 = self.cblks.iter().map(|c| u64::from(c.w) * u64::from(c.h) * passes(c)).sum();
        20 * self.bands.len() as u64 + 100 * (self.precs.len() + self.cblks.len()) as u64 + samples + self.headers
    }

    /// Paquetes de una progresión. `false` si los datos se acabaron.
    fn progression(&mut self, pg: &Poc, layers: u32, rd: &mut Reader) -> bool {
        let layers = pg.l1.min(layers);
        // Solo los que tienen algo por leer: así lo que se ordena no pasa de lo que traen los datos.
        let mut list: Vec<usize> = (0..self.precs.len())
            .filter(|&i| {
                let p = &self.precs[i];
                (pg.r0..pg.r1).contains(&p.res) && (pg.c0..pg.c1).contains(&p.comp) && p.done < layers
            })
            .collect();
        let key = |&i: &usize| {
            let p = &self.precs[i];
            let (r, c, n) = (u64::from(p.res), p.comp as u64, u64::from(p.index));
            match pg.order {
                0 | 1 => [r, c, n, 0, 0],
                2 => [r, p.y, p.x, c, n],
                3 => [p.y, p.x, c, r, n],
                _ => [c, p.y, p.x, r, n],
            }
        };
        list.sort_by_key(key);
        self.headers += 100 * list.len() as u64;
        match pg.order {
            // LRCP: capa, resolución, componente, precinto.
            0 => (0..layers).all(|l| list.iter().all(|&i| self.packet(i, l, rd))),
            // RLCP: por resolución, todas sus capas.
            1 => list
                .chunk_by(|&a, &b| self.precs[a].res == self.precs[b].res)
                .map(<[usize]>::to_vec)
                .collect::<Vec<_>>()
                .iter()
                .all(|group| (0..layers).all(|l| group.iter().all(|&i| self.packet(i, l, rd)))),
            // RPCL, PCRL y CPRL: la capa es el bucle de dentro.
            _ => list.iter().all(|&i| (0..layers).all(|l| self.packet(i, l, rd))),
        }
    }

    /// Lee el paquete de la capa `layer` del precinto `pi` (B.10). `false` si no quedan datos.
    fn packet(&mut self, pi: usize, layer: u32, rd: &mut Reader) -> bool {
        if self.headers > self.most {
            return false;
        }
        if layer < self.precs[pi].done {
            self.headers += 2;
            return true; // ya vino en una progresión anterior
        }
        self.precs[pi].done = layer + 1;
        self.pending.clear();
        let end = rd.end();
        if rd.d[rd.pos..end].starts_with(&[0xFF, 0x91]) {
            rd.pos = (rd.pos + 6).min(end); // SOP
        }
        let (src, start) = match &rd.packed {
            Some(p) => (&p[..], rd.hpos),
            None => (&rd.d[..end], rd.pos),
        };
        if start >= src.len() {
            return false;
        }
        let mut bits = Bits { d: src, pos: start, cur: 0, left: 0 };
        let read = self.header(pi, layer, &mut bits);
        self.headers += 10 + 40 * (bits.pos - start) as u64;
        if read.is_err() {
            return false;
        }
        let mut hend = bits.finish().min(src.len());
        if src[hend..].starts_with(&[0xFF, 0x92]) {
            hend += 2; // EPH
        }
        match rd.packed {
            Some(_) => rd.hpos = hend,
            None => rd.pos = hend,
        }
        let mut whole = true;
        for &(cb, passes, len) in &self.pending {
            let take = len.min(end - rd.pos);
            self.cblks[cb].chunks.push(Chunk { at: rd.pos, len: take, passes });
            rd.pos += take;
            whole &= take == len;
        }
        whole
    }

    fn header(&mut self, pi: usize, layer: u32, bits: &mut Bits) -> Result<()> {
        if bits.bit()? == 0 {
            return Ok(());
        }
        let prec = &self.precs[pi];
        let style = self.comps[prec.comp].style;
        for pb in &mut self.pbands[prec.pbands.clone()] {
            self.headers += 20 * u64::from(pb.ncw * pb.nch);
            for i in 0..pb.ncw * pb.nch {
                let (x, y, index) = (i % pb.ncw, i / pb.ncw, pb.first + i as usize);
                let cb = &mut self.cblks[index];
                let included = if cb.included { bits.bit()? == 1 } else { pb.incl.decode(bits, x, y, layer + 1)? };
                if !included {
                    continue;
                }
                if !cb.included {
                    let mut t = 1;
                    while !pb.zbp.decode(bits, x, y, t)? {
                        t += 1;
                        if t > 200 {
                            return Err(BAD);
                        }
                    }
                    (cb.included, cb.zbp, cb.lblock) = (true, (t - 1) as u8, 3);
                }
                // Número de pasadas (tabla B.4).
                let mut n = if bits.bit()? == 0 {
                    1
                } else if bits.bit()? == 0 {
                    2
                } else {
                    match bits.read(2)? {
                        3 => match bits.read(5)? {
                            31 => 37 + bits.read(7)?,
                            v => 6 + v,
                        },
                        v => 3 + v,
                    }
                };
                while bits.bit()? == 1 {
                    cb.lblock += 1;
                    if cb.lblock > 32 {
                        return Err(BAD);
                    }
                }
                // Una longitud por segmento de código (B.10.7).
                while n > 0 {
                    let m = (1..n).find(|&m| terminates(cb.passes + m - 1, style)).unwrap_or(n);
                    let nbits = u32::from(cb.lblock) + m.ilog2();
                    if nbits > 32 {
                        return Err(BAD);
                    }
                    self.pending.push((index, m, bits.read(nbits)? as usize));
                    cb.passes += m;
                    n -= m;
                }
            }
        }
        Ok(())
    }

    /// Decodifica los bloques de todos los componentes y los deja en su sitio.
    fn coefficients(&self, limits: &Limits) -> Result<Vec<Coef>> {
        let (mut coefs, mut jobs) = (Vec::new(), Vec::new());
        for (c, tc) in self.comps.iter().enumerate() {
            let n = tc.w * tc.h;
            limits.check_bytes(8 * n as u64)?;
            let coef = if tc.reversible { Coef::Int(try_vec(n, 0)?) } else { Coef::Real(try_vec(n, 0.0)?) };
            coefs.push(Mutex::new(coef));
            jobs.extend(tc.blocks.clone().filter(|&i| !self.cblks[i].chunks.is_empty()).map(|i| (c, i)));
        }
        // Tandas: acotan lo que hay decodificado a la vez sin colocar. En cada una, primero los que más cuestan.
        for batch in jobs.chunks_mut(1024) {
            batch.sort_by_key(|j| std::cmp::Reverse(self.cblks[j.1].chunks.iter().map(|c| c.len).sum::<usize>()));
            let out = pool::map(batch.len(), |j| {
                let (c, i) = batch[j];
                decode_block(self.d, &self.cblks[i], &self.bands[self.cblks[i].band], self.comps[c].style)
            });
            pool::run(coefs.len(), |c| {
                let (coef, tc) = (&mut *lock(&coefs[c]), &self.comps[c]);
                // Con ROI (H.1), lo que llega a 2^s venía desplazado.
                let unshift = |v: i32| match tc.roi {
                    0 => v,
                    s if v.unsigned_abs() >> s.min(31) == 0 => v,
                    s => v.signum() * (v.unsigned_abs() >> s.min(31)) as i32,
                };
                for (&(_, i), data) in batch.iter().zip(&out).filter(|j| j.0.0 == c) {
                    let cb = &self.cblks[i];
                    let half_step = self.bands[cb.band].half_step;
                    for (y, row) in data.chunks_exact(cb.w as usize).enumerate() {
                        let at = (cb.oy as usize + y) * tc.w + cb.ox as usize;
                        match coef {
                            Coef::Int(c) => {
                                c[at..at + row.len()].iter_mut().zip(row).for_each(|(o, &v)| *o = unshift(v) / 2)
                            }
                            Coef::Real(c) => c[at..at + row.len()]
                                .iter_mut()
                                .zip(row)
                                .for_each(|(o, &v)| *o = unshift(v) as f32 * half_step),
                        }
                    }
                }
            });
        }
        Ok(coefs.into_iter().map(|c| c.into_inner().unwrap_or_else(PoisonError::into_inner)).collect())
    }
}

// ---------------------------------------------------------------- codificador de bloques (anexos C y D)

/// Tabla C.2: Qe, siguiente si MPS, siguiente si LPS, y si el LPS cambia el MPS.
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

/// Por estado de contexto (`índice << 1 | MPS`): Qe y los estados siguientes tras MPS y tras LPS.
static MQ: [(u32, u8, u8); 94] = {
    let mut t = [(0, 0, 0); 94];
    let mut i = 0;
    while i < 94 {
        let (qe, nmps, nlps, switch) = QE[i / 2];
        let mps = (i & 1) as u8;
        t[i] = (qe as u32, nmps << 1 | mps, nlps << 1 | (mps ^ switch));
        i += 1;
    }
    t
};

/// Contextos: 0–8 significación, 9–13 signo, 14–16 refinamiento, 17 carrera, 18 uniforme (tabla D.7).
const CX_RUN: usize = 17;
const CX_UNI: usize = 18;
const CX_INIT: [u8; 19] = {
    let mut c = [0; 19];
    c[0] = 4 << 1;
    c[CX_RUN] = 3 << 1;
    c[CX_UNI] = 46 << 1;
    c
};

/// Decodificador MQ (C.3). Los datos acaban en dos 0xFF de relleno: pasado el final, lee unos.
struct Mq<'a> {
    d: &'a [u8],
    bp: usize,
    c: u32,
    a: u32,
    ct: u32,
    cx: [u8; 19],
}

impl<'a> Mq<'a> {
    fn new(d: &'a [u8], cx: [u8; 19]) -> Mq<'a> {
        let mut m = Mq { d, bp: 0, c: u32::from(d[0]) << 16, a: 0x8000, ct: 0, cx };
        m.byte_in();
        m.c <<= 7;
        m.ct -= 7;
        m
    }

    #[inline]
    fn byte_in(&mut self) {
        if self.d[self.bp] == 0xFF {
            if self.d[self.bp + 1] > 0x8F {
                self.c += 0xFF00;
                self.ct = 8;
            } else {
                self.bp += 1;
                self.c += u32::from(self.d[self.bp]) << 9;
                self.ct = 7;
            }
        } else {
            self.bp += 1;
            self.c += u32::from(self.d[self.bp]) << 8;
            self.ct = 8;
        }
    }

    #[inline]
    fn renorm(&mut self) {
        let mut n = self.a.leading_zeros() - 16;
        while n > 0 {
            if self.ct == 0 {
                self.byte_in();
            }
            let k = n.min(self.ct);
            self.a <<= k;
            self.c <<= k;
            self.ct -= k;
            n -= k;
        }
    }

    #[inline]
    fn decode(&mut self, cx: usize) -> u32 {
        let s = self.cx[cx];
        let (qe, nmps, nlps) = MQ[s as usize];
        let mut d = u32::from(s & 1);
        self.a -= qe;
        if self.c >> 16 < qe {
            // Intercambio condicional de LPS.
            if self.a < qe {
                self.cx[cx] = nmps;
            } else {
                d ^= 1;
                self.cx[cx] = nlps;
            }
            self.a = qe;
            self.renorm();
        } else {
            self.c -= qe << 16;
            if self.a & 0x8000 == 0 {
                if self.a < qe {
                    d ^= 1;
                    self.cx[cx] = nlps;
                } else {
                    self.cx[cx] = nmps;
                }
                self.renorm();
            }
        }
        d
    }
}

/// Pasadas sin codificador aritmético (D.6): bits crudos, 7 tras un 0xFF.
struct Raw<'a> {
    d: &'a [u8],
    pos: usize,
    cur: u8,
    left: u8,
}

/// De dónde salen las decisiones de una pasada.
trait Coder {
    fn bit(&mut self, cx: usize) -> u32;
    /// Signo de un coeficiente recién significativo, visto el estado de sus vecinos.
    fn negative(&mut self, flags: u16) -> bool;
}

impl Coder for Mq<'_> {
    #[inline]
    fn bit(&mut self, cx: usize) -> u32 {
        self.decode(cx)
    }

    #[inline]
    fn negative(&mut self, f: u16) -> bool {
        let s = SC[usize::from((f & 0xF) | (f >> 4 & 0xF0))];
        self.decode(usize::from(s & 0x7F)) != u32::from(s >> 7)
    }
}

impl Coder for Raw<'_> {
    #[inline]
    fn bit(&mut self, _: usize) -> u32 {
        if self.left == 0 {
            self.left = if self.cur == 0xFF { 7 } else { 8 };
            self.cur = self.d.get(self.pos).copied().unwrap_or(0xFF);
            self.pos += 1;
        }
        self.left -= 1;
        u32::from(self.cur >> self.left) & 1
    }

    #[inline]
    fn negative(&mut self, _: u16) -> bool {
        self.bit(0) != 0
    }
}

// Estado de un coeficiente: qué vecinos son significativos (y el signo de los cuatro contiguos), y él mismo.
const N: u16 = 1;
const S: u16 = 2;
const W: u16 = 4;
const E: u16 = 8;
const NW: u16 = 16;
const NE: u16 = 32;
const SW: u16 = 64;
const SE: u16 = 128;
const NEG: u32 = 8; // desplazamiento de N, S, W y E a sus signos
const SIG: u16 = 1 << 12;
const VISITED: u16 = 1 << 13;
const REFINED: u16 = 1 << 14;
const NEIGHBOURS: u16 = 0xFF;

/// Contexto de significación por vecinos (tabla D.1): LL y LH, HL, HH.
static ZC: [[u8; 256]; 3] = {
    let mut t = [[0; 256]; 3];
    let mut kind = 0;
    while kind < 3 {
        let mut i = 0;
        while i < 256 {
            let v = (i & 1) + (i >> 1 & 1);
            let h = (i >> 2 & 1) + (i >> 3 & 1);
            let d = (i >> 4 & 1) + (i >> 5 & 1) + (i >> 6 & 1) + (i >> 7 & 1);
            let (h, v) = if kind == 1 { (v, h) } else { (h, v) };
            t[kind][i] = if kind == 2 {
                match (d, h + v) {
                    (0, hv) => {
                        if hv >= 2 {
                            2
                        } else {
                            hv as u8
                        }
                    }
                    (1, hv) => {
                        if hv >= 2 {
                            5
                        } else {
                            3 + hv as u8
                        }
                    }
                    (2, hv) => {
                        if hv >= 1 {
                            7
                        } else {
                            6
                        }
                    }
                    _ => 8,
                }
            } else {
                match (h, v) {
                    (2, _) => 8,
                    (1, v) => {
                        if v >= 1 {
                            7
                        } else if d >= 1 {
                            6
                        } else {
                            5
                        }
                    }
                    (_, 2) => 4,
                    (_, 1) => 3,
                    _ => {
                        if d >= 2 {
                            2
                        } else {
                            d as u8
                        }
                    }
                }
            };
            i += 1;
        }
        kind += 1;
    }
    t
};

/// Contexto de signo y bit que lo invierte (tablas D.2 y D.3). Índice: significación de N, S, W y E y, en los
/// cuatro bits altos, sus signos.
static SC: [u8; 256] = {
    let mut t = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = [0i32; 4];
        let mut k = 0;
        while k < 4 {
            c[k] = if i >> k & 1 == 0 {
                0
            } else if i >> (k + 4) & 1 == 1 {
                -1
            } else {
                1
            };
            k += 1;
        }
        // Contribuciones vertical y horizontal: cada una se recorta a ±1.
        let (cx, flip) = match ((c[2] + c[3]).signum(), (c[0] + c[1]).signum()) {
            (1, 1) => (13, 0),
            (1, 0) => (12, 0),
            (1, _) => (11, 0),
            (0, 1) => (10, 0),
            (0, 0) => (9, 0),
            (0, _) => (10, 1),
            (_, 1) => (11, 1),
            (_, 0) => (12, 1),
            _ => (13, 1),
        };
        t[i] = cx | flip << 7;
        i += 1;
    }
    t
};

/// Un bloque a medio decodificar. `flags` lleva un borde de una muestra; `data`, el doble de la magnitud con
/// su signo: el bit de más es el medio paso de la reconstrucción (E.1.1.2, r = 1/2).
struct Block {
    w: usize,
    h: usize,
    fw: usize,
    flags: Vec<u16>,
    data: Vec<i32>,
    zc: &'static [u8; 256],
    causal: bool,
}

impl Block {
    /// El coeficiente en `i` pasa a significativo: se lo apunta y avisa a sus ocho vecinos. Con contexto
    /// causal (D.7), la fila de arriba de una banda de cuatro no se entera de lo que pasa en la siguiente.
    #[inline]
    fn set(&mut self, i: usize, at: usize, plane: u32, negative: bool, top: bool) {
        let (f, fw) = (&mut self.flags, self.fw);
        let neg = u16::from(negative) << NEG; // N * neg es el bit de signo de N, o nada
        self.data[at] = if negative { -(3 << plane) } else { 3 << plane };
        f[i] |= SIG;
        f[i - 1] |= E | (E * neg);
        f[i + 1] |= W | (W * neg);
        f[i + fw] |= N | (N * neg);
        f[i + fw - 1] |= NE;
        f[i + fw + 1] |= NW;
        if !(self.causal && top) {
            f[i - fw] |= S | (S * neg);
            f[i - fw - 1] |= SE;
            f[i - fw + 1] |= SW;
        }
    }

    /// Pasada de propagación de significación (D.3.1).
    fn significance(&mut self, c: &mut impl Coder, plane: u32) {
        for y0 in (0..self.h).step_by(4) {
            for x in 0..self.w {
                for y in y0..self.h.min(y0 + 4) {
                    let i = (y + 1) * self.fw + x + 1;
                    let f = self.flags[i];
                    if f & SIG == 0 && f & NEIGHBOURS != 0 {
                        if c.bit(usize::from(self.zc[usize::from(f & NEIGHBOURS)])) != 0 {
                            let negative = c.negative(f);
                            self.set(i, y * self.w + x, plane, negative, y == y0);
                        }
                        self.flags[i] |= VISITED;
                    }
                }
            }
        }
    }

    /// Pasada de refinamiento de magnitud (D.3.3).
    fn refinement(&mut self, c: &mut impl Coder, plane: u32) {
        for y0 in (0..self.h).step_by(4) {
            for x in 0..self.w {
                for y in y0..self.h.min(y0 + 4) {
                    let i = (y + 1) * self.fw + x + 1;
                    let f = self.flags[i];
                    if f & (SIG | VISITED) == SIG {
                        let cx = if f & REFINED != 0 {
                            16
                        } else if f & NEIGHBOURS != 0 {
                            15
                        } else {
                            14
                        };
                        let step = if c.bit(cx) != 0 { 1 << plane } else { -(1 << plane) };
                        let v = &mut self.data[y * self.w + x];
                        *v += if *v < 0 { -step } else { step };
                        self.flags[i] |= REFINED;
                    }
                }
            }
        }
    }

    /// Pasada de limpieza (D.3.4), con su modo de carrera para columnas de cuatro sin nada alrededor.
    fn cleanup(&mut self, mq: &mut Mq, plane: u32) {
        for y0 in (0..self.h).step_by(4) {
            for x in 0..self.w {
                let i0 = (y0 + 1) * self.fw + x + 1;
                let mut first = y0;
                let quiet = |f: &[u16]| (0..4).all(|k| f[i0 + k * self.fw] & (SIG | VISITED | NEIGHBOURS) == 0);
                if y0 + 4 <= self.h && quiet(&self.flags) {
                    if mq.decode(CX_RUN) == 0 {
                        continue;
                    }
                    first = y0 + (mq.decode(CX_UNI) << 1 | mq.decode(CX_UNI)) as usize;
                    let i = (first + 1) * self.fw + x + 1;
                    let negative = mq.negative(self.flags[i]);
                    self.set(i, first * self.w + x, plane, negative, first == y0);
                    first += 1;
                }
                for y in first..self.h.min(y0 + 4) {
                    let i = (y + 1) * self.fw + x + 1;
                    let f = self.flags[i];
                    if f & (SIG | VISITED) == 0 && mq.decode(usize::from(self.zc[usize::from(f & NEIGHBOURS)])) != 0 {
                        let negative = mq.negative(f);
                        self.set(i, y * self.w + x, plane, negative, y == y0);
                    }
                    self.flags[i] &= !VISITED;
                }
            }
        }
    }
}

/// Coeficientes de un bloque, multiplicados por dos, a partir de sus segmentos de código (D.4 y D.6).
fn decode_block(d: &[u8], cb: &Cblk, band: &Band, style: u8) -> Vec<i32> {
    let (w, h) = (cb.w as usize, cb.h as usize);
    let mut b = Block {
        w,
        h,
        fw: w + 2,
        flags: vec![0; (w + 2) * (h + 2)],
        data: vec![0; w * h],
        zc: &ZC[[0, 1, 0, 2][band.orient as usize]],
        causal: style & CAUSAL != 0,
    };
    // Plano del primer bit codificado. Por encima de 29 no cabe con su medio paso: el bloque queda a cero.
    let Some(mut plane) = band.numbps.checked_sub(u32::from(cb.zbp) + 1).filter(|&p| p <= 29) else { return b.data };
    let (mut cx, mut seg, mut k, mut chunks) = (CX_INIT, Vec::new(), 0u32, cb.chunks.iter().peekable());
    'segments: while chunks.peek().is_some() {
        // Un segmento: los trozos de los paquetes hasta la pasada que lo termina.
        seg.clear();
        let mut passes = 0;
        for c in chunks.by_ref() {
            seg.extend_from_slice(&d[c.at..c.at + c.len]);
            passes += c.passes;
            if terminates(k + passes - 1, style) {
                break;
            }
        }
        seg.extend_from_slice(&[0xFF, 0xFF]);
        let raw = style & BYPASS != 0 && k >= 10 && (k - 1) % 3 != 2;
        let mut mq = Mq::new(&seg, cx);
        let mut bits = Raw { d: &seg[..seg.len() - 2], pos: 0, cur: 0, left: 0 };
        for _ in 0..passes {
            match (if k == 0 { 2 } else { (k - 1) % 3 }, raw) {
                (0, false) => b.significance(&mut mq, plane),
                (0, true) => b.significance(&mut bits, plane),
                (1, false) => b.refinement(&mut mq, plane),
                (1, true) => b.refinement(&mut bits, plane),
                _ => {
                    b.cleanup(&mut mq, plane);
                    if style & SEGSYM != 0 {
                        (0..4).for_each(|_| _ = mq.decode(CX_UNI));
                    }
                    if plane == 0 {
                        break 'segments;
                    }
                    plane -= 1;
                }
            }
            if style & RESET != 0 {
                mq.cx = CX_INIT;
            }
            k += 1;
        }
        cx = mq.cx;
    }
    b.data
}

// ---------------------------------------------------------------- ondículas (anexo F)

enum Coef {
    Int(Vec<i32>),
    Real(Vec<f32>),
}

/// Lo que distingue al filtro 5-3 reversible del 9-7: los pasos de elevación sobre muestras alternas.
trait Sample: Copy + Default + Send + Sync {
    const STEPS: usize;
    /// Una señal de una sola muestra impar va a la mitad (F.3.8.2).
    fn half(self) -> Self;
    /// Escalado previo de las muestras pares (paso bajo) e impares.
    fn scale(self, odd: bool) -> Self;
    /// Paso `k` sobre una muestra y sus dos vecinas; los pasos pares tocan las muestras pares.
    fn lift(k: usize, cur: Self, a: Self, b: Self) -> Self;
}

impl Sample for i32 {
    const STEPS: usize = 2;

    fn half(self) -> i32 {
        self / 2
    }

    fn scale(self, _: bool) -> i32 {
        self
    }

    #[inline(always)]
    fn lift(k: usize, cur: i32, a: i32, b: i32) -> i32 {
        let s = a.wrapping_add(b);
        if k == 0 { cur.wrapping_sub(s.wrapping_add(2) >> 2) } else { cur.wrapping_add(s >> 1) }
    }
}

impl Sample for f32 {
    const STEPS: usize = 4;

    fn half(self) -> f32 {
        self * 0.5
    }

    #[inline(always)]
    fn scale(self, odd: bool) -> f32 {
        const K: f32 = 1.230_174_1;
        if odd { self * (1.0 / K) } else { self * K }
    }

    #[inline(always)]
    fn lift(k: usize, cur: f32, a: f32, b: f32) -> f32 {
        // δ, γ, β y α de la tabla F.4.
        const C: [f32; 4] = [0.443_506_85, 0.882_911_1, -0.052_980_12, -1.586_134_3];
        cur - C[k] * (a + b)
    }
}

/// Una fila: las `lw` muestras graves y las agudas de `src`, entrelazadas en `dst` y filtradas.
fn weave<T: Sample>(src: &[T], dst: &mut [T], lw: usize, px: usize) {
    let rw = src.len();
    if rw == 1 {
        dst[0] = if px == 1 { src[0].half() } else { src[0] };
        return;
    }
    for i in 0..lw {
        dst[2 * i + px] = src[i].scale(false);
    }
    for i in 0..rw - lw {
        dst[2 * i + 1 - px] = src[lw + i].scale(true);
    }
    for k in 0..T::STEPS {
        let first = (k + px) & 1;
        if first == 0 {
            dst[0] = T::lift(k, dst[0], dst[1], dst[1]);
        }
        for j in (2 - first..rw - 1).step_by(2) {
            dst[j] = T::lift(k, dst[j], dst[j - 1], dst[j + 1]);
        }
        if (rw - 1) & 1 == first {
            dst[rw - 1] = T::lift(k, dst[rw - 1], dst[rw - 2], dst[rw - 2]);
        }
    }
}

/// Transformada inversa en el sitio (F.3). `a` tiene las subbandas en pirámide: cada resolución ocupa la
/// esquina, con LL arriba a la izquierda. Los bordes se extienden por simetría, que con elevación es tomar el
/// vecino del otro lado.
fn idwt<T: Sample>(a: &mut Vec<T>, tc: &TComp) -> Result<()> {
    if tc.levels == 0 || a.is_empty() {
        return Ok(());
    }
    let s = tc.w;
    let mut b: Vec<T> = try_vec(a.len(), T::default())?;
    for r in 1..=tc.levels {
        let ([x0, y0, x1, y1], l) = (tc.res[r], tc.res[r - 1]);
        let (rw, rh, lw, lh) = ((x1 - x0) as usize, (y1 - y0) as usize, (l[2] - l[0]) as usize, (l[3] - l[1]) as usize);
        if rw == 0 || rh == 0 {
            continue;
        }
        let (px, py) = ((x0 & 1) as usize, (y0 & 1) as usize);
        // Lo pequeño no compensa repartirlo.
        let band = if rw * rh < 1 << 14 { rh } else { BAND };
        // Horizontal: cada fila de `a` se entrelaza y se filtra ya en su fila entrelazada de `b`.
        let bands: Vec<Mutex<&mut [T]>> = b[..rh * s].chunks_mut(band * s).map(Mutex::new).collect();
        pool::run(bands.len(), |i| {
            for (to, dst) in lock(&bands[i]).chunks_mut(s).enumerate() {
                let to = i * band + to;
                let y = if to & 1 == py { to / 2 } else { lh + to / 2 };
                weave(&a[y * s..][..rw], &mut dst[..rw], lw, px);
            }
        });
        drop(bands);
        // Vertical: los mismos pasos, fila contra filas, a franjas de columnas.
        let wide = if band == rh { rw } else { rw.div_ceil(pool::threads()).max(64) };
        let mut strips: Vec<Vec<&mut [T]>> = (0..rw.div_ceil(wide)).map(|_| Vec::with_capacity(rh)).collect();
        for row in b.chunks_mut(s).take(rh) {
            row[..rw].chunks_mut(wide).zip(&mut strips).for_each(|(part, strip)| strip.push(part));
        }
        let strips: Vec<_> = strips.into_iter().map(Mutex::new).collect();
        pool::run(strips.len(), |i| {
            let rows = &mut *lock(&strips[i]);
            if rh == 1 {
                if py == 1 {
                    rows[0].iter_mut().for_each(|v| *v = v.half());
                }
                return;
            }
            for (j, row) in rows.iter_mut().enumerate() {
                row.iter_mut().for_each(|v| *v = v.scale((j + py) & 1 == 1));
            }
            for k in 0..T::STEPS {
                for j in ((k + py) & 1..rh).step_by(2) {
                    let (up, down) = (if j > 0 { j - 1 } else { 1 }, if j + 1 < rh { j + 1 } else { j - 1 });
                    let cur = std::mem::take(&mut rows[j]);
                    for ((c, &x), &y) in cur.iter_mut().zip(&*rows[up]).zip(&*rows[down]) {
                        *c = T::lift(k, *c, x, y);
                    }
                    rows[j] = cur;
                }
            }
        });
        drop(strips);
        if r == tc.levels {
            std::mem::swap(a, &mut b);
        } else {
            for y in 0..rh {
                a[y * s..][..rw].copy_from_slice(&b[y * s..][..rw]);
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- canales y salida a 8 bits

fn scale8(v: u32, bits: u8) -> u8 {
    match bits {
        8 => v as u8,
        9.. => (v >> (bits - 8)) as u8,
        _ => (v * 255 / ((1 << bits) - 1)) as u8,
    }
}

fn assemble(siz: &Siz, planes: &[Plane], jp2: &Jp2, want: usize, indexed: bool, limits: &Limits) -> Result<Decoded> {
    let (x0, y0) = (up(siz.x0, siz.reduce) as usize, up(siz.y0, siz.reduce) as usize);
    let (w, h) = (up(siz.x1, siz.reduce) as usize - x0, up(siz.y1, siz.reduce) as usize - y0);
    // Canales: componentes, directos o a través de una columna de la paleta (I.5.3.4 y I.5.3.5).
    let mapped = !indexed && !jp2.palette.is_empty() && !jp2.cmap.is_empty();
    let channels: Vec<(usize, Option<&[u8]>)> = if mapped {
        jp2.cmap
            .iter()
            .filter(|c| c.0 < planes.len())
            .map(|&(c, pal, col)| (c, jp2.palette.get(col).filter(|_| pal).map(|p| &p[..])))
            .collect()
    } else {
        (0..planes.len()).map(|c| (c, None)).collect()
    };
    // Qué canal es cada color y cuál la opacidad (I.5.3.6).
    let n = channels.len();
    let mut colors: Vec<(u32, usize)> = jp2.cdef.iter().filter(|d| d.1 == 0 && d.0 < n).map(|d| (d.2, d.0)).collect();
    colors.sort();
    let mut alpha = jp2.cdef.iter().find(|d| matches!(d.1, 1 | 2) && d.0 < n).map(|d| d.0);
    let mut colors: Vec<usize> = colors.into_iter().map(|c| c.1).collect();
    if indexed {
        (colors, alpha) = (vec![0], None);
    } else if colors.is_empty() {
        // Sin `cdef`: los que pida el PDF; si no dice nada, gris u RGB con un canal de más llevan opacidad.
        let rgb = matches!(jp2.enum_cs, 16..=18);
        let take = if (1..n).contains(&want) {
            want
        } else if want == 0 && (n == 2 || (n == 4 && rgb)) {
            n - 1
        } else {
            n
        };
        (colors, alpha) = ((0..take).collect(), (take < n).then_some(take));
    }
    if colors.is_empty() || colors.len() > 32 || w == 0 || h == 0 {
        return Err(BAD);
    }
    limits.check_bytes(w as u64 * h as u64 * (colors.len() as u64 + 1))?;
    // Un canal a 8 bits y al tamaño de la imagen: el submuestreo se deshace repitiendo muestras.
    let render = |ch: usize, out: &mut [u8], step: usize, first: usize| {
        let (comp, palette) = channels[ch];
        let (p, sc) = (&planes[comp], &siz.comps[comp]);
        let value = |v: u16| match palette {
            Some(pal) => pal[usize::from(v).min(pal.len() - 1)],
            None if indexed => v.min(255) as u8,
            None => scale8(u32::from(v), p.bits),
        };
        for (y, out) in out.chunks_mut(w * step).enumerate() {
            let row = ((y0 + first + y) / sc.dy as usize).saturating_sub(p.y0 as usize).min(p.h - 1);
            let row = &p.d[row * p.w..][..p.w];
            let out = out.iter_mut().step_by(step).take(w);
            if sc.dx == 1 {
                out.zip(row).for_each(|(o, &v)| *o = value(v));
            } else {
                let at = |x: usize| ((x0 + x) / sc.dx as usize).saturating_sub(p.x0 as usize).min(p.w - 1);
                out.enumerate().for_each(|(x, o)| *o = value(row[at(x)]));
            }
        }
    };
    let nc = colors.len();
    let mut data = try_vec(w * h * nc, 0u8)?;
    // Por bandas de filas, que no se pisan.
    let fill = |chs: &[usize], data: &mut [u8]| {
        let step = chs.len();
        let bands: Vec<Mutex<&mut [u8]>> = data.chunks_mut(BAND * w * step).map(Mutex::new).collect();
        pool::run(bands.len(), |b| {
            chs.iter().enumerate().for_each(|(k, &ch)| render(ch, &mut lock(&bands[b])[k..], step, b * BAND))
        });
    };
    fill(&colors, &mut data);
    if jp2.enum_cs == 18 && nc == 3 {
        // sYCC: YCbCr de rango completo.
        for px in data.as_chunks_mut::<3>().0 {
            let (y, cb, cr) = (f32::from(px[0]), f32::from(px[1]) - 128.0, f32::from(px[2]) - 128.0);
            px[0] = (y + 1.402 * cr).round() as u8;
            px[1] = (y - 0.344_136 * cb - 0.714_136 * cr).round() as u8;
            px[2] = (y + 1.772 * cb).round() as u8;
        }
    }
    let alpha = match alpha {
        Some(ch) => {
            let mut a = try_vec(w * h, 0u8)?;
            fill(&[ch], &mut a);
            Some(a)
        }
        None => None,
    };
    Ok(Decoded { image: Image8 { width: w as u32, height: h as u32, components: nc as u8, data }, alpha })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cada cambio de progresión mira todos los precintos: los de sobra se ignoran, vengan en un segmento o en muchos.
    #[test]
    fn progression_changes_are_capped() {
        let mut p = Params::new(1);
        (0..3).for_each(|_| p.marker(0x5F, &[0, 0, 0, 1, 1, 1, 0].repeat(50)).unwrap());
        assert_eq!(p.poc.len(), MAX_POC);
    }

    /// Los pasos de cuantificación se copian en cada componente de cada tesela: solo los que hacen falta.
    #[test]
    fn only_useful_steps_are_kept() {
        assert!([0x20, 0x21, 0x22].iter().all(|&s| Quant::parse(&vec![s; 60_000]).unwrap().steps.len() == MAX_BANDS));
    }
}
