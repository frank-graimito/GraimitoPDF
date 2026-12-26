//! Objetos, xref, object streams y árbol de páginas.
//!
//! `Doc::open` solo lee el final del fichero; cada objeto se interpreta la primera vez que se pide. Una
//! referencia a algo que no existe, que está roto o que se contiene a sí mismo vale `null`, como manda la
//! norma: los errores quedan para lo que impide seguir (límites, catálogo ausente).
mod data;
mod filter;
mod lex;
mod obj;
mod pages;
mod xref;

pub use filter::StreamData;
pub use lex::{Lexer, MAX_DEPTH, Token, is_space};
pub use obj::{Bytes, Dict, Obj, Ref, Stream};
pub use pages::Page;

use data::Data;
use gr_base::{Error, Result};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use xref::{Entry, Finder, Scan, Section};

/// Secciones encadenadas por /Prev. Con más, la xref no se sigue: se reconstruye en una pasada.
const MAX_SECTIONS: usize = 1024;
/// Referencias encadenadas (`1 0 obj 2 0 R`) y cargas anidadas.
const MAX_CHAIN: usize = 64;
/// Objetos en caché; al llenarse se vacía entera.
const MAX_CACHED: usize = 1 << 16;
/// Lo que se materializa de una vez (object streams, flujos /XRef).
const MAX_OBJSTM: usize = 256 << 20;

thread_local! {
    /// Objetos a medio cargar en este hilo: quien se pide a sí mismo recibe `null`.
    static LOADING: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
    /// Se está indexando el contenido de los object streams tras una reparación.
    static INDEXING: Cell<bool> = const { Cell::new(false) };
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

struct ObjStm {
    data: Vec<u8>,
    first: usize,
    /// Número de objeto y desplazamiento desde `first`.
    index: Vec<(u32, usize)>,
}

pub struct Doc {
    data: Data,
    sections: Vec<Section>,
    /// Si existe, sustituye a `sections`.
    scan: OnceLock<Scan>,
    /// Objetos que viven dentro de object streams, cuando hubo que reconstruir.
    inner: OnceLock<HashMap<u32, Entry>>,
    trailer: Arc<Dict>,
    crypt: Option<gr_crypt::Decryptor>,
    pages: Ref,
    count: usize,
    cache: Mutex<HashMap<u32, Obj>>,
    objstms: Mutex<(HashMap<u32, Arc<ObjStm>>, usize)>,
    endstream: Finder,
    endobj: Finder,
}

impl Doc {
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Doc> {
        Self::new(Data::open(path.as_ref())?)
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Doc> {
        Self::new(Data::Owned(bytes))
    }

    fn new(data: Data) -> Result<Doc> {
        let mut doc = Doc {
            data,
            sections: Vec::new(),
            scan: OnceLock::new(),
            inner: OnceLock::new(),
            trailer: Arc::default(),
            crypt: None,
            pages: Ref { num: 0, r#gen: 0 },
            count: 0,
            cache: Mutex::default(),
            objstms: Mutex::default(),
            endstream: Finder::new(b"endstream"),
            endobj: Finder::new(b"endobj"),
        };
        if doc.read_xref().is_err() {
            doc.repair()?;
        }
        if let Err(e) = doc.read_catalog() {
            // La xref se leía, pero no lleva a un catálogo: última oportunidad, el trailer del barrido.
            if doc.sections.is_empty() || !matches!(e, Error::Syntax(_)) {
                return Err(e);
            }
            doc.repair()?;
            doc.read_catalog()?;
        }
        Ok(doc)
    }

    /// Abandona la xref y se queda con lo que encuentre el barrido.
    fn repair(&mut self) -> Result<()> {
        let trailer = self.scan().trailer.clone();
        self.trailer = trailer.ok_or(Error::Syntax("no es un PDF: ni xref ni catálogo"))?;
        self.sections.clear();
        lock(&self.cache).clear();
        Ok(())
    }

    fn scan(&self) -> &Scan {
        self.scan.get_or_init(|| xref::scan(&self.data))
    }

    fn read_xref(&mut self) -> Result<()> {
        const BAD: Error = Error::Syntax("startxref");
        let file: &[u8] = &self.data;
        // `startxref` está al final, quizá seguido de blancos o basura: se busca en los últimos bytes con algo.
        let end = file.iter().rposition(|&c| !is_space(c)).map_or(0, |i| i + 1);
        let tail = &file[end.saturating_sub(2048)..end];
        let at = tail.windows(9).rposition(|w| w == b"startxref").ok_or(BAD)?;
        let Token::Value(Obj::Int(pos)) = Lexer::new(tail, at + 9).token() else { return Err(BAD) };
        let mut next = Some(pos);
        let mut seen = Vec::new();
        while let Some(pos) = next {
            let pos = usize::try_from(pos).ok().filter(|&p| p < file.len() && !seen.contains(&p)).ok_or(BAD)?;
            if seen.len() >= MAX_SECTIONS {
                return Err(Error::Limit("secciones de xref"));
            }
            seen.push(pos);
            let (section, dict) = self.read_section(pos)?;
            if self.sections.is_empty() {
                self.trailer = dict.clone();
            }
            self.sections.push(section);
            next = dict.int(b"Prev");
        }
        Ok(())
    }

    fn read_section(&self, pos: usize) -> Result<(Section, Arc<Dict>)> {
        let file: &[u8] = &self.data;
        let mut lx = Lexer::new(file, pos);
        lx.skip_space();
        if file[lx.pos..].starts_with(b"xref") {
            let (subs, dict) = xref::table(file, pos)?;
            // Híbrido: los objetos comprimidos están en un flujo aparte, que se consulta tras la tabla.
            let stream = match dict.int(b"XRefStm").map(usize::try_from) {
                Some(Ok(p)) => Some(Box::new(self.read_xref_stream(p)?.0)),
                _ => None,
            };
            return Ok((Section::Table { subs, stream }, dict));
        }
        self.read_xref_stream(pos)
    }

    fn read_xref_stream(&self, pos: usize) -> Result<(Section, Arc<Dict>)> {
        let (_, obj) = self.parse_at(pos)?;
        let s = obj.as_stream().ok_or(Error::Syntax("xref"))?;
        let data = self.stream(s, MAX_OBJSTM)?.data.into_owned();
        Ok((xref::stream(&s.dict, data)?, s.dict.clone()))
    }

    fn read_catalog(&mut self) -> Result<()> {
        if self.crypt.is_none()
            && let Obj::Dict(e) = self.at(&self.trailer, b"Encrypt")?
        {
            let id = self.at(&self.trailer, b"ID")?;
            let id0 = id.as_array().and_then(|a| a.first()).and_then(Obj::as_str).unwrap_or(&[]);
            self.crypt = Some(self.decryptor(&e, id0)?);
            lock(&self.cache).clear(); // lo cargado hasta aquí llevaba las cadenas cifradas
        }
        let root = self.at(&self.trailer, b"Root")?;
        let root = root.as_dict().ok_or(Error::Syntax("sin catálogo"))?;
        self.pages = root.get(b"Pages").and_then(Obj::as_ref).ok_or(Error::Syntax("sin árbol de páginas"))?;
        self.count = self.count_pages()?;
        Ok(())
    }

    pub fn trailer(&self) -> &Dict {
        &self.trailer
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    fn lookup(&self, num: u32) -> Option<Entry> {
        let Some(scan) = self.scan.get() else {
            return self.sections.iter().find_map(|s| s.lookup(&self.data, num));
        };
        if let Some(e) = scan.map.get(&num) {
            return Some(*e);
        }
        if scan.objstms.is_empty() || INDEXING.get() {
            return None;
        }
        let inner = self.inner.get_or_init(|| {
            INDEXING.set(true);
            let mut inner = HashMap::new();
            for &(stm, at) in &scan.objstms {
                if scan.map.get(&stm) == Some(&Entry::At(at))
                    && let Ok(Some(os)) = self.objstm(stm)
                {
                    inner.extend(os.index.iter().enumerate().map(|(i, e)| (e.0, Entry::In(stm, i as u32))));
                }
            }
            INDEXING.set(false);
            inner
        });
        inner.get(&num).copied()
    }

    /// El objeto `r`, o `null` si no existe. No sigue referencias: para eso está `resolve`.
    pub fn get(&self, r: Ref) -> Result<Obj> {
        if let Some(o) = lock(&self.cache).get(&r.num) {
            return Ok(o.clone());
        }
        let o = self.load(r.num)?;
        if !INDEXING.get() {
            let mut cache = lock(&self.cache);
            if cache.len() >= MAX_CACHED {
                cache.clear();
            }
            cache.insert(r.num, o.clone());
        }
        Ok(o)
    }

    /// Como `get`, sin guardar en caché: para recorridos que tocan cada objeto una vez.
    pub(crate) fn peek(&self, r: Ref) -> Result<Obj> {
        let hit = lock(&self.cache).get(&r.num).cloned();
        hit.map_or_else(|| self.load(r.num), Ok)
    }

    /// Sigue referencias hasta dar con algo que no lo sea. Un ciclo o una cadena desmedida valen `null`.
    pub fn resolve(&self, o: &Obj) -> Result<Obj> {
        let mut o = o.clone();
        for _ in 0..MAX_CHAIN {
            match o {
                Obj::Ref(r) => o = self.get(r)?,
                o => return Ok(o),
            }
        }
        Ok(Obj::Null)
    }

    /// `d[key]` ya resuelto; `null` si falta.
    pub fn at(&self, d: &Dict, key: &[u8]) -> Result<Obj> {
        d.get(key).map_or(Ok(Obj::Null), |o| self.resolve(o))
    }

    fn load(&self, num: u32) -> Result<Obj> {
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                LOADING.with_borrow_mut(|l| l.pop());
            }
        }
        let busy = LOADING.with_borrow_mut(|l| {
            let busy = l.len() >= MAX_CHAIN || l.contains(&num);
            l.push(num);
            busy
        });
        let _guard = Guard;
        if busy {
            return Ok(Obj::Null);
        }
        for _ in 0..2 {
            let parsed = match self.lookup(num) {
                None | Some(Entry::Free) => return Ok(Obj::Null),
                Some(Entry::In(stm, i)) => return self.compressed(stm, i as usize, num),
                Some(Entry::At(pos)) => self.parse_at(pos),
            };
            match parsed {
                Ok((id, obj)) if id.num == num => return Ok(obj),
                Err(e) if !matches!(e, Error::Syntax(_)) => return Err(e),
                // La xref apunta a otra cosa: se reconstruye por barrido, una vez, y se mira de nuevo.
                _ if self.scan.get().is_none() => _ = self.scan(),
                _ => break,
            }
        }
        Ok(Obj::Null)
    }

    /// Lee `N G obj ... endobj` en `pos`.
    fn parse_at(&self, pos: usize) -> Result<(Ref, Obj)> {
        let mut lx = Lexer::new(&self.data, pos);
        let id = lx.header().ok_or(Error::Syntax("cabecera de objeto"))?;
        let obj = match (lx.object(true)?, lx.token()) {
            (Obj::Dict(dict), Token::Keyword(b"stream")) => Obj::Stream(Arc::new(self.stream_at(&dict, id, lx.pos))),
            (obj, _) => obj,
        };
        Ok((
            id,
            match &self.crypt {
                Some(c) => self.decrypt_strings(c, id, &obj, 0)?,
                None => obj,
            },
        ))
    }

    /// Delimita los datos de un flujo cuya palabra `stream` acaba en `pos`. /Length se cree solo si
    /// detrás está `endstream`; si no, se busca.
    fn stream_at(&self, dict: &Arc<Dict>, id: Ref, pos: usize) -> Stream {
        let file: &[u8] = &self.data;
        let start = xref::stream_start(file, pos);
        let declared = match dict.get(b"Length") {
            Some(Obj::Int(n)) => usize::try_from(*n).ok(),
            Some(Obj::Ref(r)) => self.direct_int(*r),
            _ => None,
        };
        let declared = declared.filter(|&n| start.checked_add(n).is_some_and(|e| e <= file.len()));
        let len = match declared {
            Some(n) if xref::stream_ends(file, start + n).is_some() => n,
            _ => match (self.endstream.find(file, start), declared) {
                (None, Some(n)) => n,
                (end, _) => {
                    // Hasta `endstream` o, si falta, `endobj`; el fin de línea que los precede no es dato.
                    let data = &file[start..end.or_else(|| self.endobj.find(file, start)).unwrap_or(file.len())];
                    let data = data.strip_suffix(b"\n").unwrap_or(data);
                    data.strip_suffix(b"\r").unwrap_or(data).len()
                }
            },
        };
        Stream { dict: dict.clone(), id, start, len }
    }

    /// Valor de `N G obj ENTERO`, sin pasar por `get`: una /Length indirecta no puede arrastrar más cargas.
    fn direct_int(&self, r: Ref) -> Option<usize> {
        let Some(Entry::At(pos)) = self.lookup(r.num) else { return None };
        let mut lx = Lexer::new(&self.data, pos);
        lx.header().filter(|id| id.num == r.num)?;
        match lx.token() {
            Token::Value(Obj::Int(n)) => usize::try_from(n).ok(),
            _ => None,
        }
    }

    fn objstm(&self, num: u32) -> Result<Option<Arc<ObjStm>>> {
        if let Some(os) = lock(&self.objstms).0.get(&num) {
            return Ok(Some(os.clone()));
        }
        let Some(os) = self.read_objstm(num)?.map(Arc::new) else { return Ok(None) };
        let mut cache = lock(&self.objstms);
        if cache.1 + os.data.len() > MAX_OBJSTM {
            *cache = Default::default();
        }
        cache.1 += os.data.len();
        cache.0.insert(num, os.clone());
        Ok(Some(os))
    }

    fn read_objstm(&self, num: u32) -> Result<Option<ObjStm>> {
        // Un object stream no puede estar dentro de otro: así no hay cadena que seguir.
        if !matches!(self.lookup(num), Some(Entry::At(_))) {
            return Ok(None);
        }
        let obj = self.get(Ref { num, r#gen: 0 })?;
        let Some(s) = obj.as_stream() else { return Ok(None) };
        let data = self.stream(s, MAX_OBJSTM)?.data.into_owned();
        let first = s.dict.int(b"First").and_then(|n| usize::try_from(n).ok()).unwrap_or(0).min(data.len());
        let n = s.dict.int(b"N").and_then(|n| usize::try_from(n).ok()).unwrap_or(0);
        // /N no manda: hay las parejas que quepan en la cabecera.
        let mut lx = Lexer::new(&data[..first], 0);
        let mut index = Vec::new();
        while index.len() < n
            && let (Token::Value(Obj::Int(num)), Token::Value(Obj::Int(off))) = (lx.token(), lx.token())
            && let (Ok(num), Ok(off)) = (u32::try_from(num), usize::try_from(off))
        {
            index.push((num, off));
        }
        Ok(Some(ObjStm { data, first, index }))
    }

    fn compressed(&self, stm: u32, i: usize, num: u32) -> Result<Obj> {
        let Some(os) = self.objstm(stm)? else { return Ok(Obj::Null) };
        let hit = os.index.get(i).filter(|e| e.0 == num).or_else(|| os.index.iter().find(|e| e.0 == num));
        let Some(&(_, off)) = hit else { return Ok(Obj::Null) };
        match Lexer::new(&os.data, os.first.saturating_add(off)).object(true) {
            Err(Error::Syntax(_)) => Ok(Obj::Null),
            r => r,
        }
    }
}
