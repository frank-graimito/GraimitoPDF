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
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use xref::{Entry, Finder, Scan, Section};

/// Secciones encadenadas por /Prev. Con más, la xref no se sigue: se reconstruye en una pasada.
const MAX_SECTIONS: usize = 1024;
/// Referencias encadenadas (`1 0 obj 2 0 R`) y cargas anidadas.
const MAX_CHAIN: usize = 64;
/// Objetos en caché y lo que ocupan, en valores (`Lexer::weight`); al llenarse se vacía entera.
const MAX_CACHED: (usize, usize) = (1 << 16, 1 << 24);
/// Lo que se materializa de una vez (object streams, flujos /XRef).
const MAX_OBJSTM: usize = 256 << 20;
/// Parejas de la cabecera de un object stream. Con más, no caben en `MAX_OBJSTM` ni objetos de 60 bytes.
const MAX_INDEX: usize = 1 << 22;
/// Trabajo de leer la cadena de xref (ver `Doc::spent`), que se queda en memoria. Con más, se reconstruye.
const MAX_XREF: u64 = 512 << 20;
/// Trabajo de cargar objetos para una página.
const MAX_LOADS: u64 = 4 << 30;
/// Lo que cuesta en ese trabajo un valor leído: interpretarlo y, sobre todo, la memoria que retiene.
const VALUE: u64 = 64;
/// Parte de lo que cuesta un objeto que se paga si solo se mira y se suelta (`peek`): lo que se tarda.
const GLANCE: u64 = 4;
/// Y además, por valor, si el documento va cifrado: cada cadena lleva su propia clave.
const CIPHER: u64 = 512;
/// Objetos que se apuntan al mirar qué hay en los object streams de un fichero sin xref.
const MAX_INNER: usize = 1 << 24;

thread_local! {
    /// Objetos a medio cargar en este hilo: quien se pide a sí mismo recibe `null`.
    static LOADING: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
    /// Se está indexando el contenido de los object streams tras una reparación.
    static INDEXING: Cell<bool> = const { Cell::new(false) };
    /// Este hilo tiene `Doc::inflating`: para inflar uno puede hacer falta mirar en otro.
    static INFLATING: Cell<bool> = const { Cell::new(false) };
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

struct ObjStm {
    data: Vec<u8>,
    first: usize,
    /// Número de objeto y desplazamiento desde `first`.
    index: Vec<(u32, u32)>,
    /// Puestos de `index` por número de objeto: para cuando la xref no acierta con el puesto.
    order: OnceLock<Vec<u32>>,
}

impl ObjStm {
    fn size(&self) -> usize {
        self.data.len() + 12 * self.index.len()
    }

    /// Dónde empieza el objeto `num`, que debería estar en el puesto `i`. Si se repite, vale el primero.
    fn find(&self, i: usize, num: u32) -> Option<usize> {
        let hit = self.index.get(i).filter(|e| e.0 == num).or_else(|| {
            let order = self.order.get_or_init(|| {
                let mut order: Vec<u32> = (0..self.index.len() as u32).collect();
                order.sort_unstable_by_key(|&k| (self.index[k as usize].0, k));
                order
            });
            let at = order.partition_point(|&k| self.index[k as usize].0 < num);
            order.get(at).map(|&k| &self.index[k as usize]).filter(|e| e.0 == num)
        });
        hit.map(|e| self.first.saturating_add(e.1 as usize))
    }
}

/// Un objeto ya leído. Cada página paga por él la primera vez que lo pide, lo haya leído ella u otra: si no, lo que se
/// puede dibujar dependería del orden en que se piden las páginas.
struct Cached {
    obj: Obj,
    /// En valores (`Lexer::weight`).
    weight: usize,
    /// Lo que costó leerlo, sin contar su object stream, que es `stm` (0 si va suelto).
    work: u64,
    stm: u32,
    /// La última página que lo ha pagado.
    page: u32,
    /// Si es una referencia a otra referencia, lo que hay al final. Vale para `page`, que ha pagado toda la cadena.
    end: Option<Obj>,
}

#[derive(Default)]
struct ObjStms {
    open: HashMap<u32, Arc<ObjStm>>,
    size: usize,
    /// De cada uno que se ha inflado, lo que costó y la última página que lo ha pagado.
    bills: HashMap<u32, (u64, u32)>,
}

struct Turn<'a>(#[allow(dead_code)] MutexGuard<'a, ()>);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        INFLATING.set(false);
    }
}

pub struct Doc {
    data: Data,
    sections: Vec<Section>,
    /// Lo que cuesta buscar un objeto en `sections`, en nanosegundos: hay que preguntarles una a una.
    seek: u64,
    /// Si existe, sustituye a `sections`.
    scan: OnceLock<Scan>,
    /// Objetos que viven dentro de object streams, cuando hubo que reconstruir.
    inner: OnceLock<HashMap<u32, Entry>>,
    trailer: Arc<Dict>,
    crypt: Option<gr_crypt::Decryptor>,
    pages: Ref,
    count: usize,
    /// Objetos ya leídos y cuánto pesan entre todos.
    cache: Mutex<(HashMap<u32, Cached>, usize)>,
    objstms: Mutex<ObjStms>,
    /// Lo tiene quien infla un object stream: de uno en uno no se infla dos veces el mismo ni se juntan ocho enormes.
    /// Se coge antes que `inner`, nunca al revés.
    inflating: Mutex<()>,
    /// Trabajo de cargar objetos desde la última `page`: bytes leídos e inflados y valores. Lo que no cabe en las
    /// cachés se vuelve a leer cada vez que se pide, y nadie más lo cobra.
    spent: AtomicU64,
    /// Lo mismo, de llenar `inner`: es de todo el documento y no puede depender de la página que lo necesitó.
    indexed: AtomicU64,
    /// Cuántas veces se ha llamado a `page`, más uno.
    turn: AtomicU32,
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
            seek: 0,
            scan: OnceLock::new(),
            inner: OnceLock::new(),
            trailer: Arc::default(),
            crypt: None,
            pages: Ref { num: 0, r#gen: 0 },
            count: 0,
            cache: Mutex::default(),
            objstms: Mutex::default(),
            inflating: Mutex::default(),
            spent: AtomicU64::new(0),
            indexed: AtomicU64::new(0),
            turn: AtomicU32::new(1),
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
        self.seek = 0;
        *lock(&self.cache) = Default::default();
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
        let (mut seen, mut work) = (Vec::new(), 0);
        while let Some(pos) = next {
            // Los blancos de delante no hacen de una sección otra distinta.
            let mut lx = Lexer::new(file, usize::try_from(pos).map_err(|_| BAD)?);
            lx.skip_space();
            let pos = Some(lx.pos).filter(|&p| p < file.len() && !seen.contains(&p)).ok_or(BAD)?;
            if seen.len() >= MAX_SECTIONS || work > MAX_XREF {
                return Err(Error::Limit("secciones de xref"));
            }
            seen.push(pos);
            let (section, dict) = self.read_section(pos, &mut work)?;
            if self.sections.is_empty() {
                self.trailer = dict.clone();
            }
            self.seek += section.seek();
            self.sections.push(section);
            next = dict.int(b"Prev");
        }
        Ok(())
    }

    fn read_section(&self, pos: usize, work: &mut u64) -> Result<(Section, Arc<Dict>)> {
        let file: &[u8] = &self.data;
        if file[pos..].starts_with(b"xref") {
            let (subs, dict) = xref::table(file, pos)?;
            // Híbrido: los objetos comprimidos están en un flujo aparte, que se consulta tras la tabla.
            let stream = match dict.int(b"XRefStm").map(usize::try_from) {
                Some(Ok(p)) => Some(Box::new(self.read_xref_stream(p, work)?.0)),
                _ => None,
            };
            return Ok((Section::Table { subs, stream }, dict));
        }
        self.read_xref_stream(pos, work)
    }

    fn read_xref_stream(&self, pos: usize, work: &mut u64) -> Result<(Section, Arc<Dict>)> {
        let (_, obj, _) = self.parse_at(pos, work)?;
        let s = obj.as_stream().ok_or(Error::Syntax("xref"))?;
        let data = self.inflate(s, MAX_OBJSTM, work)?;
        Ok((xref::stream(&s.dict, data)?, s.dict.clone()))
    }

    /// Los datos de `s`, sumando a `work` lo que ha costado sacarlos.
    fn inflate(&self, s: &Stream, max_out: usize, work: &mut u64) -> Result<Vec<u8>> {
        *work += s.len as u64;
        let d = self.stream(s, max_out)?;
        *work += d.inflated;
        Ok(d.data.into_owned())
    }

    fn read_catalog(&mut self) -> Result<()> {
        if self.crypt.is_none()
            && let Obj::Dict(e) = self.at(&self.trailer, b"Encrypt")?
        {
            let id = self.at(&self.trailer, b"ID")?;
            let id0 = id.as_array().and_then(|a| a.first()).and_then(Obj::as_str).unwrap_or(&[]);
            self.crypt = Some(self.decryptor(&e, id0)?);
            *lock(&self.cache) = Default::default(); // lo cargado hasta aquí llevaba las cadenas cifradas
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
        if let Some(inner) = self.inner.get() {
            return inner.get(&num).copied();
        }
        let _one = self.one_at_a_time();
        let inner = self.inner.get_or_init(|| {
            INDEXING.set(true);
            let mut inner = HashMap::new();
            for &(stm, at) in &scan.objstms {
                if self.check().is_err() || inner.len() > MAX_INNER {
                    break;
                }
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

    /// Espera a que ningún otro hilo esté inflando object streams.
    fn one_at_a_time(&self) -> Option<Turn<'_>> {
        (!INFLATING.get()).then(|| {
            let turn = Turn(lock(&self.inflating));
            INFLATING.set(true);
            turn
        })
    }

    fn account(&self) -> &AtomicU64 {
        if INDEXING.get() { &self.indexed } else { &self.spent }
    }

    /// Error si la página ha agotado lo que puede costar cargar objetos. Desde entonces falla todo lo que no esté en
    /// caché, y a quién le toca depende de los hilos: quien dibuja debe mirarlo al acabar y dar la página por perdida.
    pub fn check(&self) -> Result<()> {
        if self.account().load(Relaxed) > MAX_LOADS { Err(Error::Limit("trabajo de cargar objetos")) } else { Ok(()) }
    }

    fn charge(&self, work: u64) -> Result<()> {
        self.account().fetch_add(work, Relaxed);
        self.check()
    }

    /// Quien paga lo que se lee: la página en curso o, al llenar `inner`, nadie todavía.
    fn payer(&self) -> u32 {
        if INDEXING.get() { 0 } else { self.turn.load(Relaxed) }
    }

    /// Lo que se paga por mirar un objeto que costó `work`. Buscarlo cuesta lo mismo que si se guarda.
    fn glance(&self, work: u64) -> u64 {
        self.seek + work.saturating_sub(self.seek) / GLANCE
    }

    /// El objeto, si está en caché, pagado: entero si esta página se lo queda (`keep`). Con `follow`, el final de su
    /// cadena de referencias si ya se conoce.
    fn cached(&self, num: u32, keep: bool, follow: bool) -> Option<Result<Obj>> {
        let (obj, work, stm) = {
            let mut cache = lock(&self.cache);
            let (c, page) = (cache.0.get_mut(&num)?, self.payer());
            if c.page == page || page == 0 {
                let end = c.end.as_ref().filter(|_| follow && page != 0);
                return Some(Ok(end.unwrap_or(&c.obj).clone()));
            }
            if keep {
                (c.page, c.end) = (page, None);
            }
            (c.obj.clone(), if keep { c.work } else { self.glance(c.work) }, c.stm)
        };
        Some(self.charge(work).and_then(|()| self.settle(stm)).map(|()| obj))
    }

    /// Paga el object stream `num`, si esta página no lo ha hecho ya.
    fn settle(&self, num: u32) -> Result<()> {
        let page = self.payer();
        let due = match lock(&self.objstms).bills.get_mut(&num) {
            Some((work, payer)) if *payer != page && page != 0 => {
                *payer = page;
                *work
            }
            _ => 0,
        };
        self.charge(due)
    }

    /// El objeto `r`, o `null` si no existe. No sigue referencias: para eso está `resolve`.
    pub fn get(&self, r: Ref) -> Result<Obj> {
        self.fetch(r, false)
    }

    fn fetch(&self, r: Ref, follow: bool) -> Result<Obj> {
        if let Some(o) = self.cached(r.num, true, follow) {
            return o;
        }
        if INDEXING.get() {
            return self.peek(r);
        }
        let mut work = 0;
        let read = self.load(r.num, &mut work);
        if let Ok(c) = &read {
            let mut cache = lock(&self.cache);
            let full =
                |c: &(HashMap<u32, Cached>, usize), w: usize| c.0.len() >= MAX_CACHED.0 || c.1 + w > MAX_CACHED.1;
            if full(&cache, c.weight) {
                // Primero sobra lo de otras páginas: así se llena cuando se llenaría de haber empezado vacía.
                cache.0.retain(|_, k| k.page == c.page);
                cache.1 = cache.0.values().map(|k| k.weight).sum();
                if full(&cache, c.weight) {
                    *cache = Default::default();
                }
            }
            let new = Cached { obj: c.obj.clone(), work, end: None, ..*c };
            match cache.0.insert(r.num, new) {
                // Otro hilo lo ha leído a la vez, y ya está pagado.
                Some(old) if old.page == c.page => work = 0,
                _ => cache.1 += c.weight,
            }
        }
        self.charge(work)?;
        read.map(|c| c.obj)
    }

    /// Como `get`, sin guardar en caché: para recorridos que tocan cada objeto una vez.
    pub(crate) fn peek(&self, r: Ref) -> Result<Obj> {
        self.cached(r.num, false, false).unwrap_or_else(|| {
            let mut work = 0;
            let read = self.load(r.num, &mut work);
            self.charge(self.glance(work))?;
            read.map(|c| c.obj)
        })
    }

    /// Sigue referencias hasta dar con algo que no lo sea. Un ciclo o una cadena desmedida valen `null`.
    pub fn resolve(&self, o: &Obj) -> Result<Obj> {
        let Obj::Ref(first) = *o else { return Ok(o.clone()) };
        let mut o = self.fetch(first, true)?;
        if !matches!(o, Obj::Ref(_)) {
            return Ok(o);
        }
        let mut end = Obj::Null;
        for _ in 1..MAX_CHAIN {
            let Obj::Ref(r) = o else {
                end = o;
                break;
            };
            o = self.get(r)?;
        }
        // Un operador puede citar la cadena millones de veces: se recorre una por página. Lo que está a medio cargar vale
        // `null` solo hasta que se carga: eso no se recuerda.
        if LOADING.with_borrow(|l| l.is_empty())
            && let Some(c) = lock(&self.cache).0.get_mut(&first.num).filter(|c| c.page == self.payer())
        {
            c.end = Some(end.clone());
        }
        Ok(end)
    }

    /// `d[key]` ya resuelto; `null` si falta.
    pub fn at(&self, d: &Dict, key: &[u8]) -> Result<Obj> {
        d.get(key).map_or(Ok(Obj::Null), |o| self.resolve(o))
    }

    /// Lee el objeto, sumando a `work` lo que cuesta. Su object stream se cobra aparte.
    fn load(&self, num: u32, work: &mut u64) -> Result<Cached> {
        self.check()?;
        *work += VALUE + self.seek;
        let mut stm = 0;
        let (obj, weight) = self.read(num, &mut stm, work)?;
        Ok(Cached { obj, weight, work: 0, stm, page: self.payer(), end: None })
    }

    fn read(&self, num: u32, from: &mut u32, work: &mut u64) -> Result<(Obj, usize)> {
        const NULL: (Obj, usize) = (Obj::Null, 1);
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
            return Ok(NULL);
        }
        for _ in 0..2 {
            let parsed = match self.lookup(num) {
                None | Some(Entry::Free) => return Ok(NULL),
                Some(Entry::In(stm, i)) => {
                    *from = stm;
                    return self.compressed(stm, i as usize, num, work);
                }
                Some(Entry::At(pos)) => self.parse_at(pos, work),
            };
            match parsed {
                Ok((id, obj, weight)) if id.num == num => return Ok((obj, weight)),
                Err(e) if !matches!(e, Error::Syntax(_)) => return Err(e),
                // La xref apunta a otra cosa: se reconstruye por barrido, una vez, y se mira de nuevo.
                _ if self.scan.get().is_none() => _ = self.scan(),
                _ => break,
            }
        }
        Ok(NULL)
    }

    /// Lee `N G obj ... endobj` en `pos`: su número, el objeto y lo que pesa.
    fn parse_at(&self, pos: usize, work: &mut u64) -> Result<(Ref, Obj, usize)> {
        let mut lx = Lexer::new(&self.data, pos);
        let id = lx.header();
        let parsed = lx.object(true).map(|o| (o, lx.token()));
        *work += read_work(&lx, pos);
        let id = id.ok_or(Error::Syntax("cabecera de objeto"))?;
        let obj = match parsed? {
            (Obj::Dict(dict), Token::Keyword(b"stream")) => {
                Obj::Stream(Arc::new(self.stream_at(&dict, id, lx.pos, work)))
            }
            (obj, _) => obj,
        };
        let Some(c) = &self.crypt else { return Ok((id, obj, lx.weight)) };
        *work += CIPHER * lx.weight as u64;
        Ok((id, self.decrypt_strings(c, id, &obj, 0)?, lx.weight))
    }

    /// Delimita los datos de un flujo cuya palabra `stream` acaba en `pos`. /Length se cree solo si
    /// detrás está `endstream`; si no, se busca.
    fn stream_at(&self, dict: &Arc<Dict>, id: Ref, pos: usize, work: &mut u64) -> Stream {
        let file: &[u8] = &self.data;
        let start = xref::stream_start(file, pos);
        let declared = match dict.get(b"Length") {
            Some(Obj::Int(n)) => usize::try_from(*n).ok(),
            Some(Obj::Ref(r)) => self.direct_int(*r, work),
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
        if declared != Some(len) {
            *work += len as u64; // lo que ha habido que recorrer para dar con el final
        }
        Stream { dict: dict.clone(), id, start, len }
    }

    /// Valor de `N G obj ENTERO`, sin pasar por `get`: una /Length indirecta no puede arrastrar más cargas.
    fn direct_int(&self, r: Ref, work: &mut u64) -> Option<usize> {
        *work += self.seek;
        let Some(Entry::At(pos)) = self.lookup(r.num) else { return None };
        let mut lx = Lexer::new(&self.data, pos);
        let id = lx.header();
        let value = lx.token();
        *work += read_work(&lx, pos);
        id.filter(|id| id.num == r.num)?;
        match value {
            Token::Value(Obj::Int(n)) => usize::try_from(n).ok(),
            _ => None,
        }
    }

    fn objstm(&self, num: u32) -> Result<Option<Arc<ObjStm>>> {
        let hit = || lock(&self.objstms).open.get(&num).cloned();
        let mut found = hit();
        let _one = if found.is_none() { self.one_at_a_time() } else { None };
        if found.is_none() {
            found = hit(); // puede haberlo inflado otro mientras se esperaba
        }
        if let Some(os) = found {
            return self.settle(num).map(|()| Some(os));
        }
        let mut work = 0;
        let read = self.read_objstm(num, MAX_OBJSTM, &mut work);
        self.charge(work)?;
        let Some(os) = read?.map(Arc::new) else { return Ok(None) };
        let (page, size) = (self.payer(), os.size());
        let mut all = lock(&self.objstms);
        if all.size + size > MAX_OBJSTM {
            let ObjStms { open, size: held, bills } = &mut *all;
            open.retain(|n, _| bills.get(n).is_some_and(|b| b.1 == page));
            *held = open.values().map(|o| o.size()).sum();
            if *held + size > MAX_OBJSTM {
                open.clear();
                *held = 0;
            }
        }
        all.size += size;
        all.open.insert(num, os.clone());
        all.bills.insert(num, (work, page));
        Ok(Some(os))
    }

    fn read_objstm(&self, num: u32, max_out: usize, work: &mut u64) -> Result<Option<ObjStm>> {
        *work += self.seek;
        // Un object stream no puede estar dentro de otro: así no hay cadena que seguir.
        if !matches!(self.lookup(num), Some(Entry::At(_))) {
            return Ok(None);
        }
        let obj = self.get(Ref { num, r#gen: 0 })?;
        let Some(s) = obj.as_stream() else { return Ok(None) };
        let data = self.inflate(s, max_out, work)?;
        let first = s.dict.int(b"First").and_then(|n| usize::try_from(n).ok()).unwrap_or(0).min(data.len());
        let n = s.dict.int(b"N").and_then(|n| usize::try_from(n).ok()).unwrap_or(0).min(MAX_INDEX);
        // /N no manda: hay las parejas que quepan en la cabecera.
        let mut lx = Lexer::new(&data[..first], 0);
        let mut index = Vec::new();
        while index.len() < n
            && let (Token::Value(Obj::Int(num)), Token::Value(Obj::Int(off))) = (lx.token(), lx.token())
            && let (Ok(num), Ok(off)) = (u32::try_from(num), usize::try_from(off))
        {
            index.push((num, u32::try_from(off).unwrap_or(u32::MAX)));
        }
        *work += read_work(&lx, 0) + VALUE * index.len() as u64;
        Ok(Some(ObjStm { data, first, index, order: OnceLock::new() }))
    }

    fn compressed(&self, stm: u32, i: usize, num: u32, work: &mut u64) -> Result<(Obj, usize)> {
        let Some(os) = self.objstm(stm)? else { return Ok((Obj::Null, 1)) };
        let Some(pos) = os.find(i, num) else { return Ok((Obj::Null, 1)) };
        let mut lx = Lexer::new(&os.data, pos);
        let from = lx.pos;
        let r = lx.object(true);
        *work += read_work(&lx, from);
        match r {
            Err(Error::Syntax(_)) => Ok((Obj::Null, 1)),
            r => Ok((r?, lx.weight)),
        }
    }
}

/// Trabajo de lo que ha leído `lx` desde `from`.
fn read_work(lx: &Lexer, from: usize) -> u64 {
    2 * (lx.pos.saturating_sub(from) + lx.again) as u64 + VALUE * lx.weight as u64
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Un documento con esos object streams (/N, cabecera y lo que va detrás), numerados desde el 10.
    pub(crate) fn packed(streams: &[(usize, String, Vec<u8>)], members: &[(u32, u32, u16)]) -> Doc {
        let mut out =
            b"%PDF-1.7\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj 2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj \
            3 0 obj<</Type/Page>>endobj "
                .to_vec();
        let mut recs = vec![0u8; 7 * 200];
        let mut put = |num: usize, kind: u8, a: usize, b: u16| {
            recs[7 * num] = kind;
            recs[7 * num + 1..][..4].copy_from_slice(&(a as u32).to_be_bytes());
            recs[7 * num + 5..][..2].copy_from_slice(&b.to_be_bytes());
        };
        for n in 1..4usize {
            let head = format!("{n} 0 obj");
            put(n, 1, out.windows(head.len()).position(|w| w == head.as_bytes()).unwrap(), 0);
        }
        for (i, (n, head, body)) in streams.iter().enumerate() {
            put(10 + i, 1, out.len(), 0);
            let (first, len) = (head.len(), head.len() + body.len());
            out.extend(format!("{} 0 obj<</N {n}/First {first}/Length {len}>>stream\n{head}", 10 + i).bytes());
            out.extend_from_slice(body);
            out.extend(b"\nendstream endobj ");
        }
        members.iter().for_each(|&(num, stm, i)| put(num as usize, 2, stm as usize, i));
        let at = out.len();
        out.extend(b"9 0 obj<</Type/XRef/W[1 4 2]/Size 200/Root 1 0 R/Length 1400>>stream\n");
        out.extend(recs);
        out.extend(format!("\nendstream endobj\nstartxref\n{at}\n%%EOF").bytes());
        Doc::from_bytes(out).unwrap()
    }

    fn get(d: &Doc, num: u32) -> Result<Obj> {
        d.get(Ref { num, r#gen: 0 })
    }

    /// Un kilobyte de PDF puede citar mil veces la misma lista enorme: lo que se guarda va por peso.
    #[test]
    fn cached_objects_are_weighed() {
        let head: String = (100..116).map(|n| format!("{n} 0 ")).collect();
        let body = [b"[".to_vec(), b"<<>>".repeat(250_000), b"]".to_vec()].concat();
        let d = packed(&[(16, head, body)], &(0..16).map(|i| (100 + i as u32, 10, i)).collect::<Vec<_>>());
        let mut most = 0;
        for num in 100..116 {
            assert_eq!(get(&d, num).unwrap().as_array().unwrap().len(), 250_000);
            let cache = lock(&d.cache);
            let held: usize = cache.0.values().filter_map(|c| c.obj.as_array()).map(|a| 7 * a.len()).sum();
            assert!(held <= MAX_CACHED.1 && held <= cache.1, "{held}");
            most = most.max(held);
        }
        assert!(most > MAX_CACHED.1 / 2);
    }

    /// Con el puesto equivocado vale el primero de la cabecera que lleve ese número, y buscarlo no la recorre entera.
    #[test]
    fn misplaced_objects_are_found_by_number() {
        let head = "7 0 ".repeat(1_000_000) + "150 3 150 5 120 9 ";
        let d = packed(&[(1_000_003, head, b"0  11 22 33 ".to_vec())], &[(150, 10, 9), (120, 10, 0), (130, 10, 0)]);
        assert_eq!((get(&d, 150), get(&d, 120)), (Ok(Obj::Int(11)), Ok(Obj::Int(33))));
        assert_eq!(get(&d, 130), Ok(Obj::Null));
        let os = d.objstm(10).unwrap().unwrap();
        assert!((0..100_000).all(|_| os.find(0, 130).is_none())); // recorriéndola: cien mil millones de pasos
    }

    /// Lo que falla no infla nada antes, ni lo cobra; y lo que se mira detrás de un entero, sí.
    #[test]
    fn work_that_shows_nowhere_is_counted() {
        let big = [b"5 (".to_vec(), vec![b'a'; 1 << 20], b")".to_vec()].concat();
        let d = packed(&[(1, "100 0 ".into(), big)], &[(100, 10, 0)]);
        assert_eq!(get(&d, 100), Ok(Obj::Int(5)));
        assert!(d.spent.load(Relaxed) > 3 << 20);
        let s = |filter: &str| {
            let dict = Lexer::new(filter.as_bytes(), 0).object(true).unwrap().as_dict().unwrap().clone();
            Stream { dict: dict.into(), id: Ref { num: 90, r#gen: 0 }, start: 0, len: d.len() }
        };
        let mut work = 0;
        assert!(d.inflate(&s("<</Filter[/ASCIIHexDecode 5]>>"), MAX_OBJSTM, &mut work).is_err());
        assert_eq!(work, d.len() as u64);
        assert!(d.stream(&s("<</Filter[/DCTDecode 5]>>"), 9).unwrap().codec.is_some());
    }

    /// Con una cadena de filtros que cuesta demasiado no se llega al final, y no hay quien la pague.
    #[test]
    fn chains_of_filters_have_a_limit() {
        // Un bloque sin comprimir de 65.535 ceros, comprimido con RunLength. Su predictor va bit a bit.
        let block = [&[4, 0, 255, 255, 0, 0], &[129, 0].repeat(511)[..], &[130, 0]].concat();
        let d = Doc { data: Data::Owned(block.repeat(1300)), ..packed(&[], &[]) };
        let run = |last: &str| {
            let dict = format!("<</Filter[/RL/Fl{last}]/DecodeParms[null<</Predictor 2/BitsPerComponent 1>>]>>");
            let dict = Lexer::new(dict.as_bytes(), 0).object(true).unwrap().as_dict().unwrap().clone();
            let s = Stream { dict: dict.into(), id: Ref { num: 90, r#gen: 0 }, start: 0, len: d.len() };
            let out = d.stream(&s, MAX_OBJSTM).unwrap();
            (out.data.len(), out.inflated > MAX_LOADS)
        };
        assert_eq!((run(""), run("/RL")), ((1300 * 65535, false), (0, true)));
    }

    /// Descifrar con AES cuesta mucho más que inflar lo mismo, y se cobra.
    #[test]
    fn decrypting_is_paid() {
        use gr_crypt::{Decryptor, EncryptParams, Method};
        let vectors = include_str!("../../crypt/tests/qpdf.txt").lines();
        for f in vectors.map(|l| l.split_ascii_whitespace().collect::<Vec<_>>()).filter(|f| f[0] == "5") {
            let hex =
                |s: &str| (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect();
            let p = EncryptParams {
                v: 5,
                r: f[1].parse().unwrap(),
                u: hex(f[7]),
                ue: hex(f[8]),
                stm_f: b"StdCF".to_vec(),
                cf: vec![(b"StdCF".to_vec(), Method::AesV3)],
                ..Default::default()
            };
            let mut d = packed(&[], &[]);
            let s = Stream { dict: Dict::default().into(), id: Ref { num: 9, r#gen: 0 }, start: 0, len: 160 };
            assert_eq!(d.stream(&s, 999).unwrap().inflated, 0);
            d.crypt = Some(Decryptor::new(&p, &[]).unwrap());
            assert_eq!(d.stream(&s, 999).unwrap().inflated, 16 * 160);
            // Un nombre que no vale se ve antes de descifrar, que aquí también fallaría.
            let bad = Lexer::new(b"<</Filter[/Crypt 5]/DecodeParms<</Name/No>>>>", 0).object(true).unwrap();
            let s = Stream { dict: bad.as_dict().unwrap().clone().into(), ..s };
            assert_eq!(d.stream(&s, 999).err(), Some(Error::Syntax("filtro")));
        }
    }

    /// Una cadena de referencias se recorre una vez por página, y cada página la paga entera.
    #[test]
    fn chains_are_followed_once() {
        let chain = |n: u32| (0..n).map(|i| format!("{} 0 R ", 101 + i)).collect::<String>() + "7 ";
        let head = |n: u32| {
            let at = |i: u32| 8 * i;
            (0..=n).map(|i| format!("{} {} ", 100 + i, at(i))).collect::<String>()
        };
        let build = |n: u32| {
            let members: Vec<_> = (0..=n).map(|i| (100 + i, 10, i as u16)).collect();
            packed(&[(n as usize + 1, head(n), chain(n).into_bytes())], &members)
        };
        let d = build(62);
        let first = Obj::Ref(Ref { num: 100, r#gen: 0 });
        let page = || {
            assert!(d.page(0).is_ok());
            assert_eq!(d.resolve(&first), Ok(Obj::Int(7)));
            let paid = d.spent.load(Relaxed);
            assert!((0..1000).all(|_| d.resolve(&first) == Ok(Obj::Int(7))));
            assert_eq!(d.spent.load(Relaxed), paid);
            assert_eq!(lock(&d.cache).0[&100].end, Some(Obj::Int(7)));
            paid
        };
        page(); // la primera abre además el object stream
        assert_eq!(page(), page());
        assert_eq!(get(&d, 100), Ok(Obj::Ref(Ref { num: 101, r#gen: 0 }))); // `get` no la sigue
        assert_eq!(build(64).resolve(&first), Ok(Obj::Null));
    }

    /// Mirar un objeto cuesta preguntar a todas las secciones, se guarde o no, y su /Length otro tanto. Una sección
    /// corriente cuesta seis nanosegundos; con miles de tramos no cabe en la caché del procesador.
    #[test]
    fn every_section_is_paid() {
        let build = |subs: &str| {
            let mut pdf = b"1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj 2 0 obj<</Type/Pages/Kids[]/Count 1>>endobj \
                3 0 obj<</Length 4 0 R>>stream\n\nendstream endobj 4 0 obj 0 endobj "
                .to_vec();
            let at = |n: usize| pdf.windows(7).position(|w| w == format!("{n} 0 obj").as_bytes()).unwrap();
            let all: String = (1..5).map(|n| format!("{:010} 00000 n \n", at(n))).collect();
            let mut prev = pdf.len();
            pdf.extend(format!("xref\n1 4\n{all}trailer<</Root 1 0 R>>\n").bytes());
            for _ in 0..500 {
                let next = pdf.len();
                pdf.extend(format!("xref\n{subs}trailer<</Root 1 0 R/Prev {prev}>>\n").bytes());
                prev = next;
            }
            pdf.extend(format!("startxref\n{prev}\n%%EOF").bytes());
            Doc::from_bytes(pdf).unwrap()
        };
        let cost = |d: &Doc, num: u32| {
            d.spent.store(0, Relaxed);
            assert!(d.peek(Ref { num, r#gen: 0 }).is_ok());
            d.spent.load(Relaxed)
        };
        let (few, many) = (build("9 0\n"), build(&"9 0\n".repeat(2600)));
        assert!((500 * 6..500 * 7).contains(&cost(&few, 77)));
        assert!(cost(&many, 77) > 500 * 128);
        assert!(cost(&many, 3) - cost(&few, 3) > 500 * 128);
    }

    /// Un árbol sin /Count cuyos nodos comparten una lista enorme de lo que no son hijos.
    #[test]
    fn walking_counts_what_is_not_a_child() {
        let kids: String = (3..3003).map(|n| format!("{n} 0 R ")).collect();
        let mut pdf = format!("1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj 2 0 obj<</Type/Pages/Kids[{kids}]>>endobj ");
        (3..3003).for_each(|n| pdf += &format!("{n} 0 obj<</Type/Pages/Kids 9000 0 R>>endobj "));
        pdf += &format!("9000 0 obj[{}]endobj trailer<</Root 1 0 R>>", "0 ".repeat(1 << 20));
        assert!(matches!(Doc::from_bytes(pdf.into_bytes()), Err(Error::Limit(_))));
    }

    /// Dos object streams que no caben juntos en su caché, pedidos por turnos: cada vez se paga entero.
    #[test]
    fn reloading_is_charged_and_ends() {
        let big = |n: u32| (1, format!("{n} 0 "), [b"5".to_vec(), vec![b' '; MAX_OBJSTM / 2]].concat());
        let d = packed(&[big(100), big(101)], &[(100, 10, 0), (101, 11, 0)]);
        for _ in 0..2 {
            for num in [100, 101] {
                assert_eq!(get(&d, num), Ok(Obj::Int(5)));
                *lock(&d.cache) = Default::default();
            }
        }
        assert!(d.spent.load(Relaxed) > 2 * MAX_OBJSTM as u64);
        d.spent.store(MAX_LOADS, Relaxed);
        assert!(matches!(get(&d, 100), Err(Error::Limit(_))));
        assert!(matches!((get(&d, 1), d.check()), (Err(Error::Limit(_)), Err(Error::Limit(_)))));
        // La página siguiente empieza de cero, y paga lo mismo encuentre lo que encuentre ya leído.
        let page = || {
            assert!(d.page(0).is_ok() && d.check().is_ok());
            assert_eq!(get(&d, 101), Ok(Obj::Int(5)));
            d.spent.load(Relaxed)
        };
        let first = page();
        assert!(first > MAX_OBJSTM as u64 / 2);
        assert_eq!((page(), page()), (first, first));
        lock(&d.cache).0.remove(&101); // el object stream sigue abierto
        assert_eq!(page(), first);
    }
}
