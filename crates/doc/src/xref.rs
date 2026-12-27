//! Referencias cruzadas: tabla clásica, flujo, híbrida y reconstrucción por barrido.
use crate::lex::{Lexer, Token, is_delim, is_space};
use crate::obj::{Dict, Obj, Ref};
use gr_base::{Error, Result};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

const BAD: Error = Error::Syntax("xref");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Entry {
    Free,
    /// Posición de `N G obj` en el fichero.
    At(usize),
    /// Dentro del object stream `.0`, en el puesto `.1`.
    In(u32, u32),
}

/// `count` objetos consecutivos desde `first`; `at` es dónde empieza la entrada del primero.
#[derive(Debug)]
pub(crate) struct Sub {
    first: u32,
    count: u32,
    at: usize,
}

/// Tramo que contiene `num`: su `at` y el puesto de `num` dentro de él.
fn find(subs: &[Sub], num: u32) -> Option<(usize, usize)> {
    let s = &subs[subs.partition_point(|s| s.first <= num).checked_sub(1)?];
    (num - s.first < s.count).then_some((s.at, (num - s.first) as usize))
}

/// Una sección no se expande: las entradas se leen cuando se piden. Abrir un fichero de un millón de
/// objetos cuesta lo mismo que abrir uno de diez.
#[derive(Debug)]
pub(crate) enum Section {
    /// Entradas de 20 bytes en el propio fichero (`at` = byte). `stream` es el /XRefStm de un híbrido.
    Table { subs: Vec<Sub>, stream: Option<Box<Section>> },
    /// Registros de `w[0] + w[1] + w[2]` bytes en `data` (`at` = número de registro).
    Stream { subs: Vec<Sub>, w: [usize; 3], data: Vec<u8> },
}

impl Section {
    pub(crate) fn lookup(&self, file: &[u8], num: u32) -> Option<Entry> {
        match self {
            Section::Table { subs, stream } => {
                let hit = find(subs, num).and_then(|(at, k)| {
                    let e = file.get(at + k * 20..)?.get(..20)?;
                    if e[17] != b'n' {
                        return Some(Entry::Free);
                    }
                    let off = e[..10]
                        .iter()
                        .try_fold(0usize, |v, c| c.is_ascii_digit().then(|| v * 10 + (c - b'0') as usize));
                    Some(off.map_or(Entry::Free, Entry::At))
                });
                // En un híbrido la tabla da por libres los objetos que solo declara el flujo.
                match hit {
                    Some(Entry::Free) | None => stream.as_ref().and_then(|s| s.lookup(file, num)).or(hit),
                    hit => hit,
                }
            }
            Section::Stream { subs, w, data } => {
                let size = w[0] + w[1] + w[2];
                let (at, k) = find(subs, num)?;
                let rec = data.get((at + k).checked_mul(size)?..)?.get(..size)?;
                let field = |a: usize, n: usize| rec[a..a + n].iter().fold(0u64, |v, &b| v << 8 | b as u64);
                let (f1, f2) = (field(w[0], w[1]), field(w[0] + w[1], w[2]));
                Some(match if w[0] == 0 { 1 } else { field(0, w[0]) } {
                    1 => usize::try_from(f1).map_or(Entry::Free, Entry::At),
                    2 => {
                        u32::try_from(f1).ok().zip(u32::try_from(f2).ok()).map_or(Entry::Free, |(s, i)| Entry::In(s, i))
                    }
                    _ => Entry::Free,
                })
            }
        }
    }
}

impl Section {
    /// Lo que cuesta un `lookup`, en nanosegundos: seis, y lo que se va en traer de la memoria los tramos si son miles.
    pub(crate) fn seek(&self) -> u64 {
        let (Section::Table { subs, .. } | Section::Stream { subs, .. }) = self;
        let stream = if let Section::Table { stream: Some(s), .. } = self { s.seek() } else { 0 };
        6 + (subs.len() as u64 / 20).min(128) + stream
    }

    /// Uno más que el mayor número de objeto.
    pub(crate) fn end(&self) -> usize {
        let (Section::Table { subs, .. } | Section::Stream { subs, .. }) = self;
        subs.last().map_or(0, |s| s.first as usize + s.count as usize)
    }

    /// Marca en `seen` los object streams que nombra.
    pub(crate) fn object_streams(&self, seen: &mut [bool]) {
        match self {
            Section::Table { stream, .. } => _ = stream.as_ref().map(|s| s.object_streams(seen)),
            Section::Stream { w, data, .. } if w[0] > 0 => {
                for rec in data.chunks_exact(w[0] + w[1] + w[2]) {
                    if rec[..w[0]].iter().fold(0u64, |v, &b| v << 8 | b as u64) == 2 {
                        let n = rec[w[0]..w[0] + w[1]].iter().fold(0u64, |v, &b| v << 8 | b as u64);
                        if let Some(s) = usize::try_from(n).ok().and_then(|n| seen.get_mut(n)) {
                            *s = true;
                        }
                    }
                }
            }
            Section::Stream { .. } => {}
        }
    }
}

/// Lee `xref ... trailer << >>` en `pos`. Solo mira la forma de las entradas de los extremos de cada tramo.
pub(crate) fn table(file: &[u8], pos: usize) -> Result<(Vec<Sub>, Arc<Dict>)> {
    let mut lx = Lexer::new(file, pos);
    if lx.token() != Token::Keyword(b"xref") {
        return Err(BAD);
    }
    let mut subs = Vec::new();
    loop {
        match lx.token() {
            Token::Keyword(b"trailer") => break,
            Token::Value(Obj::Int(first)) => {
                let Token::Value(Obj::Int(count)) = lx.token() else { return Err(BAD) };
                lx.skip_space();
                let (mut first, count, at) =
                    (u32::try_from(first).or(Err(BAD))?, u32::try_from(count).or(Err(BAD))?, lx.pos);
                let end = (count as usize).checked_mul(20).and_then(|n| n.checked_add(at)).filter(|&e| e <= file.len());
                let end = end.ok_or(BAD)?;
                if count > 0 {
                    let shape = |e: &[u8]| e[10] == b' ' && e[16] == b' ' && matches!(e[17], b'n' | b'f');
                    if !shape(&file[at..at + 20]) || !shape(&file[end - 20..end]) {
                        return Err(BAD);
                    }
                    // Error corriente de generador: la tabla dice que empieza en 1 y su primera entrada es la del 0.
                    if first == 1 && file[at..].starts_with(b"0000000000 65535 f") {
                        first = 0;
                    }
                }
                subs.push(Sub { first, count, at });
                lx.pos = end;
            }
            _ => return Err(BAD),
        }
    }
    let Obj::Dict(trailer) = lx.object(true)? else { return Err(BAD) };
    subs.sort_by_key(|s| s.first);
    Ok((subs, trailer))
}

/// Sección a partir del diccionario y los datos ya decodificados de un flujo /XRef.
pub(crate) fn stream(dict: &Dict, data: Vec<u8>) -> Result<Section> {
    let mut w = [0usize; 3];
    let ws = dict.get(b"W").and_then(Obj::as_array).filter(|a| a.len() >= 3).ok_or(BAD)?;
    for (w, o) in w.iter_mut().zip(ws) {
        *w = o.as_int().and_then(|n| usize::try_from(n).ok()).filter(|&n| n <= 8).ok_or(BAD)?;
    }
    let size = w[0] + w[1] + w[2];
    if size == 0 {
        return Err(BAD);
    }
    let whole = [Obj::Int(0), Obj::Int(dict.int(b"Size").unwrap_or(0))];
    let index = dict.get(b"Index").and_then(Obj::as_array).unwrap_or(&whole);
    let (mut subs, mut at) = (Vec::new(), 0usize);
    for [first, count] in index.as_chunks().0 {
        let (Some(first), Some(count)) = (first.as_int(), count.as_int()) else { return Err(BAD) };
        let first = u32::try_from(first).or(Err(BAD))?;
        // Lo declarado no manda: hay los registros que caben en los datos.
        let count = u64::try_from(count).or(Err(BAD))?.min((data.len() / size - at) as u64).min(u32::MAX as u64) as u32;
        subs.push(Sub { first, count, at });
        at += count as usize;
    }
    subs.sort_by_key(|s| s.first);
    Ok(Section::Stream { subs, w, data })
}

/// Resultado de barrer el fichero cuando la xref falta o miente.
#[derive(Debug, Default)]
pub(crate) struct Scan {
    pub map: HashMap<u32, Entry>,
    /// Object streams vistos (número y posición): lo que contienen se indexa la primera vez que haga falta.
    pub objstms: Vec<(u32, usize)>,
    pub trailer: Option<Arc<Dict>>,
}

/// Si `N G` precede a la palabra `obj` que empieza en `i`: el número y dónde empieza la cabecera.
fn header_before(file: &[u8], i: usize) -> Option<(u32, usize)> {
    let mut j = i;
    let mut back = |test: fn(u8) -> bool, max: usize| {
        let end = j;
        while j > 0 && end - j < max && test(file[j - 1]) {
            j -= 1;
        }
        (end > j).then(|| file[j..end].iter().fold(0u64, |v, c| v.wrapping_mul(10).wrapping_add((c & 15) as u64)))
    };
    back(is_space, usize::MAX);
    back(|c| c.is_ascii_digit(), 5)?;
    back(is_space, usize::MAX)?;
    let num = back(|c| c.is_ascii_digit(), 10)?;
    (j == 0 || is_space(file[j - 1]) || is_delim(file[j - 1])).then_some(())?;
    Some((u32::try_from(num).ok()?, j))
}

/// Una sola pasada, sin interpretar nada salvo el diccionario de los flujos, para saltarse sus datos.
/// El último objeto con cada número gana.
pub(crate) fn scan(file: &[u8]) -> Scan {
    let mut s = Scan::default();
    let (mut tails, mut cats) = (Vec::new(), Vec::new()); // candidatos a trailer (posición, ¿objeto?) y a catálogo
    let mut cur: Option<(u32, usize, usize)> = None; // objeto abierto: número, cabecera, y cuerpo si aún no se probó a saltar
    let mut i = 0;
    while i < file.len() {
        let rest = &file[i..];
        i += match file[i] {
            b'o' if rest.starts_with(b"obj") => {
                if let Some((num, at)) = header_before(file, i) {
                    s.map.insert(num, Entry::At(at));
                    cur = Some((num, at, i + 3));
                }
                3
            }
            b'/' => {
                if let Some((num, at, _)) = cur {
                    if rest.starts_with(b"/ObjStm") {
                        s.objstms.push((num, at));
                    } else if rest.starts_with(b"/XRef") {
                        tails.push((at, true));
                    } else if rest.starts_with(b"/Catalog") {
                        cats.push((num, at));
                    }
                }
                1
            }
            b'e' if rest.starts_with(b"endobj") => {
                cur = None;
                6
            }
            b't' if rest.starts_with(b"trailer") => {
                cur = None;
                tails.push((i + 7, false));
                7
            }
            b's' if rest.starts_with(b"stream") && !file[..i].ends_with(b"end") => {
                // Con /Length directa y veraz se saltan los datos: dentro puede haber de todo, hasta otro PDF.
                let body = cur.as_mut().map(|c| std::mem::replace(&mut c.2, usize::MAX)).filter(|&b| b < i);
                let skip = body.and_then(|body| {
                    let dict = Lexer::new(&file[..i], body).object(true).ok()?;
                    let len = usize::try_from(dict.as_dict()?.int(b"Length")?).ok()?;
                    let end = stream_start(file, i + 6).checked_add(len)?;
                    stream_ends(file, end).map(|e| e - i)
                });
                skip.unwrap_or(6)
            }
            _ => 1,
        };
    }
    // Manda el último candidato con /Root. Cada uno se lee acotado por el siguiente: el total sigue siendo lineal.
    let mut end = file.len();
    for &(at, is_obj) in tails.iter().rev() {
        let mut lx = Lexer::new(&file[..end], at);
        end = at;
        if (!is_obj || lx.header().is_some())
            && let Ok(Obj::Dict(d)) = lx.object(true)
            && d.get(b"Root").is_some()
        {
            s.trailer = Some(d);
            break;
        }
    }
    // Sin trailer (fichero cortado): vale un catálogo.
    for &(num, at) in cats.iter().rev().take(64) {
        if s.trailer.is_some() {
            break;
        }
        let mut lx = Lexer::new(&file[..file.len().min(at.saturating_add(1 << 16))], at);
        if s.map.get(&num) == Some(&Entry::At(at))
            && lx.header().is_some()
            && let Ok(Obj::Dict(d)) = lx.object(true)
            && d.name(b"Type") == Some(b"Catalog")
        {
            let root = Obj::Ref(Ref { num, r#gen: 0 });
            s.trailer = Some(Arc::new(Dict::from_pairs(vec![(b"Root"[..].into(), root)])));
        }
    }
    s
}

/// Primer byte de datos tras la palabra `stream` que acaba en `pos`: la sigue CRLF o LF.
pub(crate) fn stream_start(file: &[u8], mut pos: usize) -> usize {
    pos += (file.get(pos) == Some(&b'\r')) as usize;
    pos + (file.get(pos) == Some(&b'\n')) as usize
}

/// Si en `end` (salvo algún blanco) está `endstream`: la posición siguiente a la palabra.
pub(crate) fn stream_ends(file: &[u8], end: usize) -> Option<usize> {
    let tail = file.get(end..)?;
    let skip = tail.iter().take(16).take_while(|&&c| is_space(c)).count();
    tail[skip..].starts_with(b"endstream").then_some(end + skip + 9)
}

/// Busca una palabra hacia delante recordando lo recorrido: 60.000 flujos sin `endstream` no pueden
/// costar 60.000 barridos del fichero.
pub(crate) struct Finder {
    pat: &'static [u8],
    /// Desde cualquier punto de `from..=hit`, la primera aparición es `hit`; desde `none` ya no hay ninguna.
    memo: Mutex<(usize, usize, usize)>,
}

impl Finder {
    pub(crate) fn new(pat: &'static [u8]) -> Self {
        Finder { pat, memo: Mutex::new((usize::MAX, 0, usize::MAX)) }
    }

    pub(crate) fn find(&self, file: &[u8], p: usize) -> Option<usize> {
        let mut m = self.memo.lock().unwrap_or_else(PoisonError::into_inner);
        let (from, hit, none) = *m;
        if p >= none.min(file.len()) {
            return None;
        }
        if from <= p && p <= hit {
            return Some(hit);
        }
        // Justo antes de un tramo conocido basta con llegar hasta él.
        let known = p < from && from <= hit;
        let stop = if known { from } else { none.min(file.len()) };
        let window = &file[p..stop.saturating_add(self.pat.len() - 1).min(file.len())];
        match window.windows(self.pat.len()).position(|w| w == self.pat) {
            Some(k) => {
                *m = (p, p + k, none);
                Some(p + k)
            }
            None if known => {
                m.0 = p;
                Some(hit)
            }
            None => {
                m.2 = p;
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finder_remembers() {
        let f = Finder::new(b"endstream");
        let d = b"aaaa endstream bbbb endstream cccc";
        assert_eq!(f.find(d, 20), Some(20));
        assert_eq!(f.find(d, 16), Some(20));
        assert_eq!(f.find(d, 0), Some(5));
        assert_eq!(f.find(d, 3), Some(5));
        assert_eq!(f.find(d, 6), Some(20));
        assert_eq!(f.find(d, 21), None);
        assert_eq!(f.find(d, 30), None);
        assert_eq!(f.find(d, 0), Some(5));
        assert_eq!(f.find(d, 999), None);
    }

    #[test]
    fn scan_finds_objects_and_skips_stream_data() {
        let d = b"%PDF\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
            3 0 obj << /Length 22 >> stream\n9 0 obj trailer /XRef\nendstream endobj\n\
            12 5 obj (x) endobj garbage4 0 obj endobj";
        let s = scan(d);
        assert_eq!(s.map.len(), 3);
        assert_eq!(s.map[&1], Entry::At(5));
        assert!(s.map.contains_key(&3) && s.map.contains_key(&12) && !s.map.contains_key(&9));
        assert_eq!(s.trailer.unwrap().get(b"Root"), Some(&Obj::Ref(Ref { num: 1, r#gen: 0 })));
    }
}
