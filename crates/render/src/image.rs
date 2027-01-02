//! Imágenes: `Do` y `BI` (§8.9), de los objetos del fichero a `gr_paint`.
//!
//! Los datos llegan de dos maneras. Lo que ocupa poco se descomprime de una vez y se recuerda, porque suele
//! repetirse. Lo grande que acabe en Flate pasa por filas hasta los píxeles que se ven, sin inflarse entero: en
//! paralelo y leyendo el fichero por trozos ([`flow_ahead`]) si además se reduce, y si no, en serie ([`flow`]).
//! Los códecs entregan la imagen completa. COSTURA códecs: [`codec`].
use crate::color::{INFLATE, Space, optional, price};
use crate::group::numbers;
use crate::interp::Interp;
use crate::state::SoftMask;
use crate::tape::{Blend, Order, Shape, Tape};
use crate::tile::same;
use gr_base::{Budget, Error, FillRule, Matrix, Paint, Path, Rect, Result, Rgba, Solid, pool};
use gr_codecs::{Limits, ccitt, dct, jbig2, jpx};
use gr_doc::{Bytes, Dict, Doc, Lexer, Obj, Stream, StreamData, Token, is_space};
use gr_filters::{
    InflateReader, MAX_COST, PredictorParams, UNPAYABLE, inflate_ahead, png_row, png_rows, predictor, tiff_rows,
};
use gr_paint::{ColorSpace, Image, ImageSpec, MaskKind, Place, Plane, Rows, Slab, Stencil};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

/// Una imagen con más bytes que estos pasa por filas si puede.
const WHOLE: u64 = 16 << 20;
/// Datos que se tienen de una vez, entre todos los filtros.
const MAX_DATA: usize = 512 << 20;
/// Lo que ocupan las imágenes recordadas.
const MAX_CACHED: usize = 128 << 20;
/// Imágenes pequeñas que se recuerdan convertidas: 32 KB cada una.
const MAX_READY: usize = 256;
/// Muestras por píxel a partir de las que una imagen no se estira a píxeles enteros ([`whole`]): cada píxel es la media de tantas
/// que moverlas un poco cambia más el dibujo que lo que arregla en el borde.
const DENSE: f64 = 256.0;
/// Con más de esto por leer, se lee ya ([`Interp::late_limit`]).
const MAX_LATE: u64 = 64 << 20;
/// Nanosegundos contados que se gastan como mucho en adelantar imágenes: aún no se han cobrado, y la página puede no poder
/// pagarlas. Las que queden se leen cuando les toque.
const MAX_EARLY: u64 = 1_000_000_000;
/// Trozo que se entrega de una vez: da trabajo a todos los hilos.
const CHUNK: usize = 4 << 20;

const BAD: Error = Error::Syntax("imagen");
/// No cabe en la parte de memoria que le toca cuando se lee una por hilo.
const ALONE: Error = Error::Limit("imagen que hay que leer sola");

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Imagen descomprimida: filas alineadas a byte.
struct Raster {
    width: usize,
    height: usize,
    bits: u8,
    comps: usize,
    data: Arc<Vec<u8>>,
    /// Opacidad que traía dentro un JPX (/SMaskInData), un byte por píxel.
    alpha: Option<Vec<u8>>,
    /// Si el códec la dio ya reducida: cuántas veces, y el ancho y el alto de la imagen entera.
    reduced: Option<(usize, [u32; 2])>,
}

impl Raster {
    /// Dónde va: reducida, sus muestras cubren el cuadrado de la imagen entera y lo que sobre del último
    /// cuadrado promediado, a la derecha y abajo.
    fn place(&self, place: &Place) -> Place {
        let Some((shrink, [w, h])) = self.reduced else { return *place };
        let (over_x, over_y) = ((self.width * shrink) as f64 / w as f64, (self.height * shrink) as f64 / h as f64);
        Place { ctm: Matrix::new(over_x, 0.0, 0.0, over_y, 0.0, 1.0 - over_y).then(&place.ctm), ..*place }
    }
}

/// Muestras de [`gr_paint::converted`].
type Ready = Option<Arc<Vec<u8>>>;

/// Una imagen descomprimida: objeto, reducción JPEG (0 para los demás filtros), componentes, bits y si es una paleta.
/// Lo que es imagen y además máscara de otra se lee de dos maneras.
type Key = (u32, usize, usize, u8, bool);

/// Lo que se sabe de una imagen que ya se ha intentado leer.
struct Known {
    /// Lo que costó, en nanosegundos contados.
    cost: u64,
    /// Bytes que ocupa descomprimida; `None` si no se puede leer, y no se vuelve a intentar.
    size: Option<usize>,
    /// Ya la ha pagado su primer uso.
    paid: bool,
}

/// Imágenes descomprimidas de esta página.
#[derive(Default)]
struct Rasters {
    done: HashMap<Key, Arc<Raster>>,
    bytes: usize,
    known: HashMap<Key, Known>,
    /// Lo que ocuparían a la vez todas las que se pueden recordar.
    seen: usize,
    /// Las pequeñas que se repiten, ya convertidas de este espacio de color, si compensa. Como mucho [`MAX_READY`] en
    /// toda la página, y ni se cambian ni se borran: así no hace falta cobrar su memoria, que dependería de qué hilo
    /// llega antes.
    ready: HashMap<u32, (ColorSpace, Ready)>,
    /// Las que se han mandado descomprimir por adelantado ([`Interp::start_image`]), por lo que se le pidió al códec.
    early: HashMap<Key, Early>,
}

/// Lo que dio [`Loader::decode`] por adelantado, con su coste y su reducción, si le dio tiempo.
type Early = Arc<Mutex<Option<(Result<Raster>, u64, usize)>>>;

impl Rasters {
    fn get(&self, id: u32, head: &Head) -> Option<&Arc<Raster>> {
        self.done.get(&head.key(id, head.shrink)).or_else(|| self.done.get(&head.key(id, 0)))
    }

    fn known(&mut self, id: u32, head: &Head) -> Option<&mut Known> {
        let key = head.find(id, &self.known)?;
        self.known.get_mut(&key)
    }
}

/// Las imágenes de la página: las descomprimidas y las que ya están en la cinta y faltan por leer. Leerlas según salen
/// iría en serie; se dejan para antes de dibujar y se leen todas a la vez ([`Interp::settle`]).
#[derive(Default)]
pub(crate) struct Images {
    rasters: Mutex<Rasters>,
    late: Vec<(Plan<'static>, Arc<Late>)>,
    /// Órdenes que había en la cinta antes de la primera de ellas.
    from: usize,
    /// Bytes que se espera que ocupen.
    waiting: u64,
    /// Bytes de las que se están descomprimiendo mientras se interpreta lo demás.
    early: u64,
    /// Nanosegundos que han costado.
    spent: Arc<AtomicU64>,
    /// Se leen según salen: en una anotación, un error solo puede llevársela a ella.
    pub(crate) at_once: bool,
}

/// La imagen de una orden que aún no se ha leído. Si no se puede, no pinta nada.
#[derive(Default)]
struct Late(OnceLock<Arc<dyn Paint>>);

impl Paint for Late {
    fn row(&self, x: i32, y: i32, out: &mut [Rgba]) {
        match self.0.get() {
            Some(p) => p.row(x, y, out),
            None => out.fill([0.0; 4]),
        }
    }

    fn shape(&self, x: i32, y: i32, out: &mut [Rgba]) -> bool {
        self.0.get().is_some_and(|p| p.shape(x, y, out))
    }

    fn solid(&self) -> Option<Rgba> {
        self.0.get()?.solid()
    }

    fn opaque(&self) -> bool {
        self.0.get().is_some_and(|p| p.opaque())
    }

    fn cost(&self) -> u64 {
        self.0.get().map_or(0, |p| p.cost())
    }
}

/// De dónde salen los datos: un flujo del fichero, o los de una imagen en línea.
#[derive(Clone)]
enum Data<'a> {
    File(Arc<Stream>),
    Inline(&'a [u8]),
}

/// Todo lo que hay que saber de una imagen para leerla sin el intérprete.
struct Plan<'a> {
    dict: Arc<Dict>,
    data: Data<'a>,
    place: Place,
    kind: Kind,
}

enum Kind {
    Stencil(MaskPlan, Arc<dyn Paint>),
    Color(Box<ColorPlan>),
}

struct ColorPlan {
    head: Head,
    space: Option<ColorSpace>,
    decode: Option<Vec<f64>>,
    interpolate: bool,
    /// /Mask de colores.
    key: Option<Vec<[u32; 2]>>,
    matte: Option<Vec<f64>>,
    alpha: Alpha,
}

enum Alpha {
    None,
    Mask(Arc<Stream>, MaskPlan),
    /// Dentro del propio JPX; `true` si el color viene premultiplicado.
    Inner(bool),
}

struct MaskPlan {
    head: Head,
    kind: MaskKind,
    decode: Option<Vec<f64>>,
    interpolate: bool,
}

/// Una imagen que ya se puede colocar: por filas (el flujo sin su Flate y el predictor de este) o descomprimida.
enum Source {
    Rows(Stream, Option<PredictorParams>),
    Whole(Arc<Raster>),
}

/// Lo que hace falta para leer imágenes, desde cualquier hilo.
struct Loader<'a> {
    doc: &'a Doc,
    budget: &'a Budget,
    rasters: &'a Mutex<Rasters>,
    /// Se lee una imagen en cada hilo. La que no quepa en su parte de la memoria da [`ALONE`], y sin haber cobrado nada:
    /// lo que se cobra no depende de los hilos.
    nested: bool,
    /// Con `nested`: se lee sin que los demás hilos tengan aún la suya.
    spare: bool,
    /// Las que había al crearlo no caben a la vez en la memoria de imágenes: volver a usar una es volver a leerla.
    full: bool,
}

/// Lo que dice el diccionario. `comps` es 0 si no se sabe hasta ver los datos.
#[derive(Clone, Copy)]
struct Head {
    width: usize,
    height: usize,
    bits: u8,
    comps: usize,
    /// El espacio de color es una paleta: las muestras son índices y no se escalan.
    indexed: bool,
    /// Reducción que se le puede pedir al códec (1, 2, 4 u 8): la imagen se va a dibujar así de encogida.
    shrink: usize,
}

impl Head {
    fn key(&self, id: u32, shrink: usize) -> Key {
        (id, shrink, self.comps, self.bits, self.indexed)
    }

    /// Con qué [`Key`] está `id`: con la reducción que se le pide o, si no viene de un JPEG, sin ninguna.
    fn find<T>(&self, id: u32, map: &HashMap<Key, T>) -> Option<Key> {
        [self.shrink, 0].map(|s| self.key(id, s)).into_iter().find(|k| map.contains_key(k))
    }

    fn stride(&self, comps: usize) -> u64 {
        (self.width as u64).saturating_mul((comps * self.bits as usize) as u64).div_ceil(8)
    }

    /// Bytes de la imagen descomprimida. Sin espacio de color conocido, como mucho CMYK.
    fn size(&self) -> u64 {
        self.stride(if self.comps == 0 { 4 } else { self.comps }).saturating_mul(self.height as u64)
    }

    /// La mayor reducción que aún deja muestra y media por píxel en el eje que menos se encoge: con menos, el
    /// remuestreo de después emborrona los bordes finos (texto escaneado). Girada o inclinada se deja el doble,
    /// que es lo que pide su remuestreo.
    fn reduction(&self, place: &Place) -> usize {
        let m = &place.ctm;
        let Some(inv) = m.invert() else { return 1 };
        let rate = (self.width as f64 * inv.a.hypot(inv.c)).min(self.height as f64 * inv.b.hypot(inv.d));
        let spare = if (m.b == 0.0 && m.c == 0.0) || (m.a == 0.0 && m.d == 0.0) { 1.5 } else { 3.0 };
        [8, 4, 2].into_iter().find(|&s| rate >= spare * s as f64).unwrap_or(1)
    }
}

/// Filtro que queda por deshacer tras los genéricos, y sus parámetros.
type Codec = (Bytes, Obj);

/// COSTURA códecs: del filtro de imagen a muestras. Un error omite la imagen, no la página. Suma a `cost` los
/// nanosegundos que cuesta, salga o no.
fn codec(loader: &Loader, (name, parms): &Codec, data: &[u8], head: &Head, cost: &mut u64) -> Result<Raster> {
    let &Loader { doc, nested, spare, .. } = loader;
    let empty = Dict::default();
    let p = parms.as_dict().unwrap_or(&empty);
    let int = |key: &[u8], default: i64| doc.at(p, key).map(|v| v.as_f64().map_or(default, |v| v as i64));
    let flag = |key: &[u8], default: bool| doc.at(p, key).map(|v| v.as_bool().unwrap_or(default));
    let limits = Limits { nested, spare, ..Limits::default() };
    let image = |i: gr_codecs::Image8| Raster {
        width: i.width as usize,
        height: i.height as usize,
        bits: 8,
        comps: i.components as usize,
        data: Arc::new(i.data),
        alpha: None,
        reduced: None,
    };
    let bitmap = |b: gr_codecs::Bitmap| Raster {
        width: b.width as usize,
        height: b.height as usize,
        bits: 1,
        comps: 1,
        data: Arc::new(b.data),
        alpha: None,
        reduced: None,
    };
    let mut count = |ns: u64| *cost = cost.saturating_add(ns);
    match &name[..] {
        b"DCTDecode" | b"DCT" => {
            let color_transform = u8::try_from(int(b"ColorTransform", -1)?).ok();
            let limits = Limits { color_transform, ..limits };
            let mut read = |shrink: usize| {
                let (done, ns) = dct::decode_scaled_counted(data, limits, shrink);
                count(ns);
                done
            };
            let (i, full) = read(head.shrink)?;
            // La reducción se eligió con las medidas del diccionario: si el JPEG es menor, no vale.
            if head.shrink > 1 && ((full[0] as usize) < head.width || (full[1] as usize) < head.height) {
                return read(1).map(|(i, _)| image(i));
            }
            Ok(Raster { reduced: (head.shrink > 1).then_some((head.shrink, full)), ..image(i) })
        }
        b"CCITTFaxDecode" | b"CCF" => {
            let params = fax(head, int, flag, limits)?;
            // Columns y Rows gobiernan el filtro. Los bytes se leen con el paso y alto de la imagen.
            let (decoded, ns) = ccitt::decode_counted(data, &params);
            count(ns);
            Ok(Raster { width: head.width, height: head.height, ..bitmap(decoded?) })
        }
        b"JBIG2Decode" => {
            let globals = match doc.at(p, b"JBIG2Globals")? {
                Obj::Stream(s) => {
                    let d = doc.stream(&s, MAX_DATA / limits.share())?;
                    if nested && !d.complete {
                        return Err(ALONE);
                    }
                    count(INFLATE * d.inflated);
                    Some(d.data)
                }
                _ => None,
            };
            let (b, ns) = jbig2::decode_counted(data, globals.as_deref(), limits);
            count(ns);
            let mut b = b?;
            b.data.iter_mut().for_each(|v| *v = !*v); // en JBIG2 el 1 es negro; en el PDF, el 0
            Ok(bitmap(b))
        }
        // El JPX trae su propio espacio de color y, a veces, paleta y opacidad: el del PDF manda (§7.4.9).
        b"JPXDecode" => {
            let (d, ns) = jpx::decode_counted(data, head.comps, head.indexed, limits);
            count(ns);
            d.map(|d| Raster { alpha: d.alpha, ..image(d.image) })
        }
        _ => Err(Error::Unsupported("filtro de imagen")),
    }
}

/// Los /DecodeParms de CCITTFaxDecode, que se leen con `int` y `flag` (§7.4.6).
fn fax(
    head: &Head,
    int: impl Fn(&[u8], i64) -> Result<i64>,
    flag: impl Fn(&[u8], bool) -> Result<bool>,
    limits: Limits,
) -> Result<ccitt::Params> {
    let size = |v: i64| u32::try_from(v).unwrap_or(0);
    let rows = size(int(b"Rows", 0)?);
    let height = size(head.height as i64);
    let end_of_block = flag(b"EndOfBlock", true)?;
    Ok(ccitt::Params {
        k: int(b"K", 0)?.clamp(-1, 1 << 20) as i32,
        columns: size(int(b"Columns", 1728)?),
        rows: if rows == 0 || end_of_block { height } else { rows.min(height) },
        end_of_line: flag(b"EndOfLine", false)?,
        encoded_byte_align: flag(b"EncodedByteAlign", false)?,
        end_of_block,
        black_is_1: flag(b"BlackIs1", false)?,
        limits,
    })
}

/// Filtros genéricos de una imagen en línea. Suma a `cost` lo que ha costado deshacerlos, salga o no. ponytail: repite el
/// bucle de `Doc::stream`, que solo sabe leer del fichero; sobra en cuanto gr-doc acepte bytes sueltos.
fn unfilter<'a>(doc: &Doc, d: &Dict, data: &'a [u8], max: usize, cost: &mut u64) -> Result<StreamData<'a>> {
    let many = |key: &[u8]| {
        Ok::<_, Error>(match doc.at(d, key)? {
            Obj::Null => Vec::new(),
            Obj::Array(a) => a.iter().take(8).cloned().collect(),
            o => vec![o],
        })
    };
    let (filters, parms) = (many(b"Filter")?, many(b"DecodeParms")?);
    let mut out = StreamData { data: Cow::Borrowed(data), complete: true, codec: None, inflated: 0 };
    for (i, f) in filters.iter().enumerate() {
        let f = doc.resolve(f)?;
        let p = doc.resolve(parms.get(i).unwrap_or(&Obj::Null))?;
        // Como en `Doc::stream`: el tope de cada filtro no basta.
        if *cost > MAX_COST / 2 {
            *cost = UNPAYABLE;
            return Err(BAD);
        }
        let mut v = match f.as_name().ok_or(BAD)? {
            b"FlateDecode" | b"Fl" => gr_filters::inflate(&out.data, max),
            b"LZWDecode" | b"LZW" => {
                let early = p.as_dict().and_then(|p| p.int(b"EarlyChange")).unwrap_or(1);
                gr_filters::lzw(&out.data, early.clamp(0, 1) as u8, max)
            }
            b"ASCII85Decode" | b"A85" => gr_filters::ascii85(&out.data, max),
            b"ASCIIHexDecode" | b"AHx" => gr_filters::ascii_hex(&out.data, max),
            b"RunLengthDecode" | b"RL" => gr_filters::run_length(&out.data, max),
            name => {
                out.codec = Some((name.into(), p));
                return Ok(out);
            }
        };
        *cost += INFLATE * (v.data.len() as u64 + v.cost);
        if let Some(p) = predictor_params(doc, &p)? {
            v = predictor(&v.data, p);
            *cost += INFLATE * v.cost;
        }
        out.data = Cow::Owned(v.data);
    }
    Ok(out)
}

/// Predictor de unos /DecodeParms, si lo hay.
fn predictor_params(doc: &Doc, p: &Obj) -> Result<Option<PredictorParams>> {
    let Some(d) = p.as_dict() else { return Ok(None) };
    let int = |key: &[u8], default: usize| {
        doc.at(d, key).map(|v| v.as_int().map_or(default, |n| usize::try_from(n).unwrap_or(0)))
    };
    let p = PredictorParams {
        predictor: u8::try_from(int(b"Predictor", 1)?).unwrap_or(0),
        colors: int(b"Colors", 1)?,
        bits_per_component: int(b"BitsPerComponent", 8)?,
        columns: int(b"Columns", 1)?,
    };
    Ok((p.predictor > 1).then_some(p))
}

/// Flujo sin su último filtro, si es Flate, y el predictor de este. De su diccionario queda lo que hace falta para leerlo.
fn before_flate(doc: &Doc, s: &Arc<Stream>) -> Result<Option<(Stream, Option<PredictorParams>)>> {
    // Las listas pueden tener millones de cosas, y esto se hace en cada uso de la imagen: de ellas se copia solo lo que va
    // a mirar `Doc::stream`, que no admite más de 32 filtros.
    let list = |key: &[u8]| {
        Ok::<_, Error>(match doc.at(&s.dict, key)? {
            Obj::Null => Vec::new().into(),
            Obj::Array(a) => a,
            o => vec![o].into(),
        })
    };
    let (filters, parms) = (list(b"Filter")?, list(b"DecodeParms")?);
    let Some((last, before)) = filters.split_last() else { return Ok(None) };
    if !matches!(doc.resolve(last)?.as_name(), Some(b"FlateDecode" | b"Fl")) {
        return Ok(None);
    }
    let predictor = predictor_params(doc, &doc.resolve(parms.get(before.len()).unwrap_or(&Obj::Null))?)?;
    let some = |list: &[Obj]| Obj::Array(list[..before.len().min(33).min(list.len())].into());
    let kept = s.dict.get(b"Type").map(|t| (b"Type"[..].into(), t.clone()));
    let changed = [(b"Filter"[..].into(), some(before)), (b"DecodeParms"[..].into(), some(&parms))];
    let mut out = (**s).clone();
    out.dict = Arc::new(Dict::from_pairs(kept.into_iter().chain(changed).collect()));
    Ok(Some((out, predictor)))
}

/// Infla `data` a trozos y los pasa a `rows`, hasta que no haga falta más. Devuelve lo que han costado sus bloques.
fn flow<const C: usize>(data: &[u8], max: u64, p: Option<PredictorParams>, rows: &mut Rows<C>) -> Result<u64> {
    let mut reader = InflateReader::open(data, usize::try_from(max).unwrap_or(usize::MAX), MAX_COST);
    let stop = (rows.needed().end as u64).saturating_mul(rows.stride() as u64);
    // Fila del predictor: sus bytes, y si lleva delante el del tipo.
    let (line, png, step) = match p {
        Some(p) => {
            let bits = p.colors.checked_mul(p.bits_per_component).ok_or(BAD)?;
            let line = bits.checked_mul(p.columns).ok_or(BAD)?.div_ceil(8);
            if line == 0 || line > MAX_DATA {
                return Err(BAD);
            }
            (line, p.predictor >= 10, bits.div_ceil(8))
        }
        None => (1, false, 1),
    };
    let (mut pending, mut prev, mut pushed) = (Vec::with_capacity(CHUNK + (256 << 10)), Vec::new(), 0u64);
    loop {
        let more = reader.next_chunk();
        let ended = more.is_none();
        if let Some(bytes) = more {
            pending.try_reserve(bytes.len()).map_err(|_| Error::Limit("memoria"))?;
            pending.extend_from_slice(bytes);
        }
        if pending.len() < CHUNK && !ended {
            continue;
        }
        let whole = pending.len() / (line + png as usize) * (line + png as usize);
        match p {
            Some(_) if png => {
                // Se deshace en el sitio y se junta sin los bytes de tipo.
                let mut out = 0;
                for at in (0..whole).step_by(line + 1) {
                    let kind = pending[at];
                    pending.copy_within(at + 1..at + 1 + line, out);
                    let (done, row) = pending.split_at_mut(out);
                    let above = if out > 0 { &done[out - line..] } else { &prev[..] };
                    png_row(kind, &mut row[..line], above, step);
                    out += line;
                }
                if out > 0 {
                    prev.clear();
                    prev.extend_from_slice(&pending[out - line..out]);
                }
                rows.push(&pending[..out])?;
                pushed += out as u64;
            }
            Some(p) => {
                let out = predictor(&pending[..whole], p).data;
                rows.push(&out)?;
                pushed += out.len() as u64;
            }
            None => {
                rows.push(&pending[..whole])?;
                pushed += whole as u64;
            }
        }
        pending.drain(..whole);
        if ended || pushed >= stop {
            return Ok(reader.cost());
        }
    }
}

/// Entre un trozo y el siguiente: la fila que queda a medias y la de encima, ya deshecha.
#[derive(Default)]
struct Seam {
    above: Vec<u8>,
    partial: Vec<u8>,
}

/// Como [`flow`], con `read` en vez de los datos: cada trozo inflado se deshace y se reduce en el hilo que lo infló,
/// desde su primera fila que no dependa de la de encima. Las de antes esperan al trozo anterior. `None`, sin haber
/// tocado `rows`, si no se puede ir por aquí.
fn flow_ahead<const C: usize>(
    len: usize,
    read: impl Fn(usize, &mut [u8]) + Sync,
    max: u64,
    p: Option<PredictorParams>,
    rows: &Rows<C>,
) -> Result<Option<u64>> {
    let line = rows.stride();
    // Sin predictor, TIFF (cada fila va por libre) o PNG, con filas iguales que las de la imagen.
    let (png, step) = match p {
        None => (false, 1),
        Some(p) => {
            let bits = p.colors.checked_mul(p.bits_per_component).ok_or(BAD)?;
            if bits.checked_mul(p.columns).ok_or(BAD)?.div_ceil(8) != line {
                return Ok(None);
            }
            match p.predictor {
                2 if tiff_rows(&mut [], p) => (false, 1),
                10.. => (true, bits.div_ceil(8)),
                _ => return Ok(None),
            }
        }
    };
    if line == 0 || line > MAX_DATA {
        return Ok(None);
    }
    let pitch = line + png as usize;
    // Lo que falta del trozo que empieza en `offset` hasta la primera fila que empieza en él, y cuál es.
    let first = |offset: u64| {
        let y = offset.div_ceil(pitch as u64);
        ((y * pitch as u64 - offset) as usize, y as usize)
    };
    // Deshace unas filas seguidas y las reduce, a partir de la fila `y`.
    let reduce = |data: &mut [u8], above: &[u8], y: usize| {
        match p {
            Some(_) if png => _ = png_rows(data, line, step, above),
            Some(p) => _ = tiff_rows(data, p),
            None => {}
        }
        rows.slab(y, data.get(pitch - line..).unwrap_or(&[]), pitch)
    };
    let work = |offset: u64, data: &mut [u8]| {
        let (from, y) = first(offset);
        let Some(data) = data.get_mut(from..) else { return (0, None) };
        // Los tipos None y Sub no miran arriba; en la primera fila, ninguno.
        let alone = |r: &[u8]| !png || r[0] <= 1;
        let skip = if y == 0 { 0 } else { data.chunks_exact(pitch).take_while(|r| !alone(r)).count() };
        (skip, Some(reduce(&mut data[skip * pitch..], &[], y + skip)))
    };
    let mut seam = Seam::default();
    let join = |offset: u64, data: &mut [u8], (skip, slab): (usize, Option<Slab>)| {
        let (from, y) = first(offset);
        let (head, data) = data.split_at_mut(from.min(data.len()));
        seam.partial.extend_from_slice(head);
        if seam.partial.len() == pitch {
            rows.merge(reduce(&mut seam.partial, &seam.above, y - 1));
            seam.above.clear();
            seam.above.extend_from_slice(&seam.partial[pitch - line..]);
            seam.partial.clear();
        }
        if skip > 0 {
            rows.merge(reduce(&mut data[..skip * pitch], &seam.above, y));
        }
        slab.into_iter().for_each(|s| rows.merge(s));
        let (whole, rest) = data.split_at(data.len() / pitch * pitch);
        if !whole.is_empty() {
            seam.above.clear();
            seam.above.extend_from_slice(&whole[whole.len() - line..]);
        }
        seam.partial.extend_from_slice(rest);
        true
    };
    let stop = (rows.needed().end as u64).saturating_mul(pitch as u64);
    inflate_ahead(len, read, max.min(stop), work, join).map(|done| done.map(|d| d.1))
}

/// Claves y valores abreviados de una imagen en línea (tablas 91 y 92). Los nombres de filtros y espacios se
/// entienden abreviados allí donde se leen.
fn full_key(key: &[u8]) -> &[u8] {
    match key {
        b"BPC" => b"BitsPerComponent",
        b"CS" => b"ColorSpace",
        b"D" => b"Decode",
        b"DP" => b"DecodeParms",
        b"F" => b"Filter",
        b"H" => b"Height",
        b"L" => b"Length",
        b"IM" => b"ImageMask",
        b"I" => b"Interpolate",
        b"W" => b"Width",
        k => k,
    }
}

/// Fin preciso (longitud declarada o flujo completo) o, en su defecto, búsqueda acotada.
fn inline_end(
    d: &[u8],
    dict: &Dict,
    head: &Head,
    budget: &gr_base::Budget,
    last: bool,
) -> Result<Option<(usize, usize)>> {
    let ends = |i: usize| d[i..].starts_with(b"EI") && d.get(i + 2).is_none_or(|&b| is_space(b));
    let check = |n: usize| -> Result<Option<(usize, usize)>> {
        let Some(tail) = d.get(n..) else { return Ok(None) };
        let blanks = tail.iter().take_while(|&&b| is_space(b)).count();
        budget.work(blanks as u64)?;
        let rest = &tail[blanks..];
        if !last && (rest.is_empty() || rest == b"E") {
            return Ok(Some((n, d.len())));
        }
        Ok(ends(n + blanks).then_some((n, n + blanks + 2)))
    };
    if let Some(n) = dict.int(b"Length").and_then(|n| usize::try_from(n).ok())
        && let Some(end) = check(n)?
    {
        return Ok((last || end.1 < d.len()).then_some(end));
    }

    fn first(o: &Obj) -> &Obj {
        o.as_array().and_then(|a| a.first()).unwrap_or(o)
    }
    let params = dict.get(b"DecodeParms").map(first).and_then(Obj::as_dict);
    let png = params.and_then(|p| p.int(b"Predictor")).is_some_and(|p| p >= 10);
    let size = head.stride(head.comps.max(1)).saturating_mul(head.height as u64);
    let size = if png { size.saturating_mul(2) } else { size };
    let limit = size.min(MAX_DATA as u64) as usize;
    let filter = dict.get(b"Filter").map(first).and_then(Obj::as_name);
    let mut exhausted = false;
    let exact = match filter {
        None => usize::try_from(size).ok(),
        Some(b"DCTDecode" | b"DCT") => {
            let mut used = 0;
            let end = jpeg_end(d, &mut used);
            budget.work(used as u64)?;
            exhausted = used >= d.len();
            end
        }
        Some(b"FlateDecode" | b"Fl") => {
            let (complete, used, produced) = gr_filters::inflate_counted(d, limit);
            budget.work((used + produced) as u64)?;
            exhausted = used + 4 >= d.len();
            complete.then_some(used)
        }
        Some(b"CCITTFaxDecode" | b"CCF") => {
            let int = |k: &[u8], v: i64| Ok(params.and_then(|p| p.int(k)).unwrap_or(v));
            let flag = |k: &[u8], v: bool| Ok(params.and_then(|p| p.get(k)?.as_bool()).unwrap_or(v));
            let (whole, [bare, closed], ns) = ccitt::end(d, &fax(head, int, flag, Limits::default())?);
            budget.work(price(ns))?;
            exhausted = closed >= d.len();
            whole.then_some(if check(bare)?.is_some() { bare } else { closed })
        }
        Some(f) => {
            let decoded = match f {
                b"ASCIIHexDecode" | b"AHx" => Some(gr_filters::ascii_hex_counted(d, limit)),
                b"ASCII85Decode" | b"A85" => Some(gr_filters::ascii85_counted(d, limit)),
                b"RunLengthDecode" | b"RL" => Some(gr_filters::run_length_counted(d, limit)),
                b"LZWDecode" | b"LZW" => {
                    let early = params.and_then(|p| p.int(b"EarlyChange")).unwrap_or(1).clamp(0, 1);
                    Some(gr_filters::lzw_counted(d, early as u8, limit))
                }
                _ => None,
            };
            if let Some((v, used)) = decoded {
                budget.work((used + v.data.len()) as u64)?;
                exhausted = used >= d.len();
                v.complete.then_some(used)
            } else {
                None
            }
        }
    };
    if let Some(n) = exact
        && let Some(end) = check(n)?
    {
        return Ok((last || end.1 < d.len()).then_some(end));
    }
    // Si se acabó la entrada, un EI incrustado no debe cerrar la imagen.
    if !last
        && (exhausted
            || exact.is_some_and(|n| n >= d.len())
            || dict.int(b"Length").is_some_and(|n| n >= d.len() as i64))
    {
        return Ok(None);
    }
    // No volver a recorrer el resto de la página por cada imagen truncada. Tras
    // el primer candidato dudoso solo se mira un pequeño prefijo del contenido.
    let mut found = None;
    let mut scanned = 0;
    for i in 0..d.len().saturating_sub(1) {
        scanned += 1;
        if found.is_some_and(|j| i - j > 256) {
            break;
        }
        if ends(i) && (i == 0 || is_space(d[i - 1])) {
            found.get_or_insert(i);
            let tail = &d[i + 2..];
            scanned += tail.len().min(12);
            if tail.iter().take(12).all(|&b| is_space(b) || (32..127).contains(&b)) {
                found = Some(i);
                break;
            }
        }
    }
    budget.work(scanned as u64)?;
    if !last && found.is_none_or(|i| i + 270 >= d.len()) {
        return Ok(None);
    }
    Ok(Some(found.map_or((d.len(), d.len()), |i| (i, i + 2))))
}

/// En JPEG los segmentos tienen longitud propia. Solo en los datos de
/// entropía se escapa FF con un cero y pueden aparecer reinicios.
fn jpeg_end(d: &[u8], pos: &mut usize) -> Option<usize> {
    if !d.starts_with(&[255, 216]) {
        return None;
    }
    *pos = 2;
    let mut scan = false;
    loop {
        if scan {
            while *d.get(*pos)? != 255 {
                *pos += 1;
            }
        }
        if *d.get(*pos)? != 255 {
            return None;
        }
        while *d.get(*pos)? == 255 {
            *pos += 1;
        }
        let marker = *d.get(*pos)?;
        *pos += 1;
        match marker {
            217 if scan => return Some(*pos),
            0 | 208..=215 if scan => continue,
            1 => continue,
            0 | 208..=217 => return None,
            _ => {
                let len = u16::from_be_bytes(d.get(*pos..*pos + 2)?.try_into().ok()?) as usize;
                if len < 2 {
                    return None;
                }
                *pos += len;
                scan = marker == 218;
            }
        }
    }
}

impl Interp<'_> {
    /// `Do` de un /Image. Si no se puede leer se omite; solo agotar los límites de la página es un error.
    pub(crate) fn image_op(&mut self, s: &Arc<Stream>, res: &Dict) -> Result<()> {
        self.draw_image(&s.dict, Data::File(s.clone()), res)
    }

    /// `BI ... ID datos EI`.
    pub(crate) fn inline_image(&mut self, lx: &mut Lexer, res: &Dict, last: bool) -> Result<bool> {
        let mut pairs: Vec<(Bytes, Obj)> = Vec::new();
        let mut key: Option<Bytes> = None;
        loop {
            let value = match lx.token() {
                Token::Keyword(b"ID") => break,
                Token::Eof => return Ok(last),
                Token::Keyword(b"true") => Obj::Bool(true),
                Token::Keyword(b"false") => Obj::Bool(false),
                Token::Keyword(_) => Obj::Null,
                first => lx.object_from(first, false).unwrap_or_default(),
            };
            match (key.take(), value) {
                (None, Obj::Name(k)) => key = Some(full_key(&k).into()),
                (None, _) => {}
                (Some(k), v) => pairs.push((k, v)),
            }
        }
        let dict = Dict::from_pairs(pairs);
        // Tras `ID` va un solo blanco (o CR LF).
        let d = lx.data;
        let blank = if d[lx.pos.min(d.len())..].starts_with(b"\r\n") { 2 } else { 1 };
        let from = (lx.pos + blank).min(d.len());
        let (head, _) = self.image_head(&dict, res)?;
        let Some((end, next)) = inline_end(&d[from..], &dict, &head, self.budget, last)? else { return Ok(false) };
        lx.pos = from + next;
        self.draw_image(&Arc::new(dict), Data::Inline(&d[from..from + end]), res)?;
        Ok(true)
    }

    fn draw_image(&mut self, dict: &Arc<Dict>, data: Data, res: &Dict) -> Result<()> {
        self.budget.work(100)?;
        // Una letra Type 3 no: un guion saldría más gordo que el resto de la línea.
        let mut ctm = self.gs.ctm;
        if self.tape.direct && !self.in_glyph() {
            let side = |key: &[u8]| Ok::<_, Error>(self.doc.at(dict, key)?.as_f64().unwrap_or(0.0));
            let dense = side(b"Width")? * side(b"Height")? > DENSE * (ctm.a * ctm.d - ctm.b * ctm.c).abs();
            ctm = whole(ctm, if dense { 1.0 } else { f64::INFINITY });
        }
        let unit = Rect { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 };
        let place = Place { ctm, area: self.visible() };
        if self.layers_hidden() || unit.transform(&ctm).pixels(place.area).is_empty() {
            return Ok(());
        }
        self.no_dots()?;
        // Planearla, ponerla en la cinta y componerla, por pequeña que sea. Leerla, en `charge`.
        self.budget.work(700)?;
        let mut square = Path::new();
        square.rect(0.0, 0.0, 1.0, 1.0);
        let stencil = self.doc.at(dict, b"ImageMask")?.as_bool() == Some(true);
        if stencil {
            if self.tile_stencil(dict, data.clone(), res, &place, &square)? {
                return Ok(());
            }
            self.ready()?;
        }
        let Some(plan) = optional(self.plan_image(dict, data, res, &place))? else { return Ok(()) };
        let paint = match plan {
            // Solo en la cinta de la página: las demás se dibujan cuando les parece. Con un hilo, igual: el sitio en que
            // se cobra cada una decide dónde se corta la época.
            Plan { dict, data: Data::File(s), place, kind } if self.tape.direct && !self.images.at_once => {
                let plan = Plan { dict, data: Data::File(s), place, kind };
                let late = Arc::new(Late::default());
                // Lo que ocupa apuntarla también cuenta: puede haber millones que no se vean.
                self.images.waiting = self.images.waiting.saturating_add(plan.size(self.doc)).saturating_add(4096);
                if self.images.late.is_empty() {
                    self.images.from = self.tape.orders.len();
                }
                if let Data::File(s) = &plan.data {
                    self.start_image(s, plan.head());
                }
                if let Kind::Color(c) = &plan.kind
                    && let Alpha::Mask(m, mask) = &c.alpha
                {
                    self.start_image(m, &mask.head);
                }
                self.images.late.push((plan, late.clone()));
                late
            }
            plan => match optional(self.loader().image(&plan))? {
                Some(paint) => paint,
                None => return Ok(()),
            },
        };
        // La máscara suave de la imagen sustituye a la del estado gráfico (§11.6.5.3); no se multiplican.
        let outer = self.gs.smask.take_if(|_| matches!(self.doc.at(dict, b"SMask"), Ok(Obj::Stream(_))));
        let done = self.fill_with(square, ctm, paint, stencil);
        self.gs.smask = outer.or(self.gs.smask.take());
        done?;
        if self.images.waiting > self.late_limit() { self.settle() } else { Ok(()) }
    }

    /// Manda descomprimir una imagen mientras se interpreta lo que sigue, si hay quien lo haga. Es solo un adelanto: se
    /// cobra y se recuerda cuando le toque leerla, y si no ha salido se hace entonces.
    fn start_image(&mut self, s: &Arc<Stream>, head: &Head) {
        let Some(beside) = self.beside else { return };
        let size = head.size();
        // Lo muy pequeño no paga el aviso, y lo grande va por filas o necesita toda la memoria.
        if !(4096..=WHOLE).contains(&size) || self.images.early + size > MAX_LATE {
            return;
        }
        let mut kept = lock(&self.images.rasters);
        if kept.known(s.id.num, head).is_some() || head.find(s.id.num, &kept.early).is_some() {
            return;
        }
        let jpeg = last_filter(self.doc, &s.dict).is_some_and(|f| matches!(f.as_name(), Some(b"DCTDecode" | b"DCT")));
        let key = head.key(s.id.num, if jpeg { head.shrink } else { 0 });
        let out = Early::default();
        kept.early.insert(key, out.clone());
        // Mientras pese más que todas las anteriores es la que hará esperar, y no habrá otras para todos los hilos.
        let spare = self.images.early <= size;
        self.images.early += size;
        let (s, head, spent) = (s.clone(), *head, self.images.spent.clone());
        beside.push(Box::new(move |doc| {
            if spent.load(Relaxed) > MAX_EARLY {
                return;
            }
            let (budget, rasters) = (Budget::new(0, 0), Mutex::default());
            let loader = Loader { doc, budget: &budget, rasters: &rasters, nested: true, spare, full: false };
            let (mut cost, mut scale) = (0, 0);
            let done = loader.decode(&s.dict, &Data::File(s.clone()), &head, size, (&mut cost, &mut scale));
            spent.fetch_add(cost, Relaxed);
            // Un códec puede dar mucho más de lo que dice el diccionario, que es lo que se ha contado: entonces, a su turno.
            let held = |r: &Raster| (r.data.len() + r.alpha.as_ref().map_or(0, Vec::len)) as u64;
            if done.as_ref().map_or(0, held) <= 2 * size {
                *lock(&out) = Some((done, cost, scale));
            }
        }));
    }

    /// Lo que pueden ocupar las imágenes sin leer: leerlas puede cerrar la época, y una época cerrada pide una página
    /// entera en coma flotante. Hasta lo que mide esa página no compensa.
    fn late_limit(&self) -> u64 {
        let page = self.target.map_or(0, |(w, h, k)| (w * h * k.unwrap_or(1).pow(2) * size_of::<Rgba>()) as u64);
        page.clamp(MAX_LATE, crate::MAX_MEM / 4)
    }

    /// Estarcido con un mosaico de pocas casillas como tinta: se repiten bajo una máscara con su forma, y `true`.
    /// Como `Paint`, el mosaico pediría la textura de un periodo entero, que puede ser mucho mayor que la celda.
    /// Donde cuenta la forma no: una máscara es opacidad, y los huecos borrarían lo de debajo.
    fn tile_stencil(&mut self, dict: &Arc<Dict>, data: Data, res: &Dict, place: &Place, square: &Path) -> Result<bool> {
        let gs = &self.gs;
        if self.shaped() || gs.smask.is_some() || !gs.fill_tiling.as_ref().is_some_and(|t| same(&gs.fill.paint, t)) {
            return Ok(false);
        }
        let ink = std::mem::replace(&mut self.gs.fill.paint, Arc::new(Solid([0.0, 0.0, 0.0, 1.0])));
        let shape = self.plan_image(dict, data, res, place).and_then(|p| self.loader().image(&p));
        self.gs.fill.paint = ink;
        let Some(paint) = optional(shape)? else { return Ok(false) };
        let square = Arc::new(square.clone());
        let order = Order {
            tints: None,
            path: square.clone(),
            shape: Shape::Fill(FillRule::NonZero),
            ctm: place.ctm,
            paint,
            blend: Blend::NORMAL,
            clip: None,
        };
        self.gs.smask = Some(Arc::new(SoftMask {
            depth: 1,
            orders: 64,
            dict: dict.clone(),
            ctm: place.ctm,
            tape: Tape { orders: vec![order], ..Tape::default() },
            luminosity: false,
            backdrop: [0.0; 3],
            transfer: Vec::new(),
        }));
        let done = self.tile_fill(&square, FillRule::NonZero);
        self.gs.smask = None;
        done
    }

    fn loader(&self) -> Loader<'_> {
        let full = lock(&self.images.rasters).seen > MAX_CACHED;
        Loader { doc: self.doc, budget: self.budget, rasters: &self.images.rasters, nested: false, spare: false, full }
    }

    /// Lee las imágenes que ya están en la cinta, por tandas en las que ninguna que aún no se conozca sale dos veces: las
    /// repetidas esperan a que la primera la deje descomprimida. Así, y sin mirar en qué orden acaban los hilos, se sabe
    /// cuántas veces se lee cada una, que es lo que se cobra.
    pub(crate) fn settle(&mut self) -> Result<()> {
        self.images.waiting = 0;
        let late = std::mem::take(&mut self.images.late);
        if let Some(beside) = self.beside.filter(|_| std::mem::take(&mut self.images.early) > 0) {
            beside.finish();
        }
        let early = |plan: &Plan| {
            let kept = lock(&self.images.rasters);
            plan.sources().all(|(id, head)| head.find(id, &kept.early).is_some_and(|k| lock(&kept.early[&k]).is_some()))
        };
        // Las tandas, como si no se hubiera adelantado ninguna: de ellas depende lo que se cobra.
        let mut jobs: Vec<_> = late.iter().map(|(plan, late)| (plan.cost(self.doc, false), plan, late)).collect();
        jobs.sort_by_key(|l| std::cmp::Reverse(l.0));
        while !jobs.is_empty() {
            let mut kept = lock(&self.images.rasters);
            let (mut now, later) = batch(jobs, |(_, plan, _)| {
                plan.sources().filter(|(id, head)| kept.known(*id, head).is_none()).map(|s| s.0).collect()
            });
            drop(kept);
            now.iter_mut().filter(|l| early(l.1)).for_each(|l| l.0 = l.1.cost(self.doc, true));
            now.sort_by_key(|l| std::cmp::Reverse(l.0));
            self.read_late(&now)?;
            jobs = later;
        }
        lock(&self.images.rasters).early.clear();
        // Una que no se puede leer no es una figura: sin trazado, sus bordes no cuentan para las de al lado.
        let address = |p: *const Late| p as usize;
        let failed: HashSet<_> =
            late.iter().filter(|l| l.1.0.get().is_none()).map(|l| address(Arc::as_ptr(&l.1))).collect();
        if !failed.is_empty() {
            let failed = |o: &&mut Order| failed.contains(&address(Arc::as_ptr(&o.paint).cast()));
            self.tape
                .orders
                .iter_mut()
                .skip(self.images.from)
                .filter(failed)
                .for_each(|o| o.path = Arc::new(Path::new()));
        }
        Ok(())
    }

    /// Una tanda: las más costosas, de una en una y con toda la memoria; las demás, una por hilo, y los que acaban ayudan a
    /// los otros. Se aparta el número de ellas con el que se acaba antes, según lo que se espera que cueste cada una.
    fn read_late(&self, jobs: &[([u64; 3], &Plan<'static>, &Arc<Late>)]) -> Result<()> {
        let (mut rest, mut before) = (jobs.iter().map(|l| l.0[0]).sum::<u64>(), 0);
        let (mut best, mut first) = (u64::MAX, 0);
        for i in 0..=jobs.len() {
            let [cost, alone, helped] = jobs.get(i).map_or([0; 3], |l| l.0);
            let time = before + helped.max(rest / pool::threads() as u64);
            // Colocarlas de una en una también deja a los hilos esperándose: solo si se nota.
            if time + time / 8 < best {
                (best, first) = (time, i);
            }
            (rest, before) = (rest - cost, before + alone);
        }
        let loader = self.loader();
        let nested = Loader { nested: true, ..loader };
        // Agotado el presupuesto la página ya es un error: no se lee ninguna más.
        let over = AtomicBool::new(false);
        let read = |loader: &Loader, (_, plan, late): &([u64; 3], &Plan<'static>, &Arc<Late>)| {
            if over.load(Relaxed) {
                return Err(Error::Limit("trabajo de la página"));
            }
            let paint = optional(loader.image(plan));
            over.fetch_or(paint.as_ref().is_err_and(|e| *e != ALONE), Relaxed);
            if let Some(paint) = paint? {
                _ = late.0.set(paint);
            }
            Ok(())
        };
        let (alone, shared) = jobs.split_at(first);
        alone.iter().try_for_each(|l| read(&loader, l))?;
        for (job, done) in shared.iter().zip(pool::map_open(shared.len(), |i| read(&nested, &shared[i]))) {
            match done {
                Err(ALONE) => read(&loader, job)?,
                done => done?,
            }
        }
        Ok(())
    }

    /// Lo que dice el diccionario de una imagen y el de su máscara, sin leer sus datos.
    fn plan_image<'d>(&mut self, dict: &Arc<Dict>, data: Data<'d>, res: &Dict, place: &Place) -> Result<Plan<'d>> {
        let plan = |kind| Plan { dict: dict.clone(), data, place: *place, kind };
        if self.doc.at(dict, b"ImageMask")?.as_bool() == Some(true) {
            let mask = self.plan_mask(dict, res, MaskKind::Stencil, place)?;
            return Ok(plan(Kind::Stencil(mask, self.gs.fill.paint.clone())));
        }
        let (mut head, space) = self.image_head(dict, res)?;
        if space.as_ref().is_some_and(|c| !c.marks()) {
            return Err(BAD);
        }
        // Una máscara que no se puede leer no se lleva la imagen por delante.
        let (mut matte, mut key) = (None, None);
        let mut mask = None;
        let mut alpha = Alpha::None;
        match (self.doc.at(dict, b"SMask")?, self.doc.at(dict, b"Mask")?) {
            (Obj::Stream(m), _) => {
                matte = Some(numbers(self.doc, &m.dict, b"Matte")?).filter(|m| !m.is_empty());
                mask = Some((m, MaskKind::Soft));
            }
            (_, Obj::Stream(m)) => {
                // Sin /ImageMask no es un estarcido sino un gris, y los jueces de D lo leen como opacidad.
                let stencil = self.doc.at(&m.dict, b"ImageMask")?.as_bool() == Some(true);
                mask = Some((m, if stencil { MaskKind::Stencil } else { MaskKind::Soft }));
            }
            (_, Obj::Array(_)) => {
                let v: Vec<u32> = numbers(self.doc, dict, b"Mask")?.into_iter().map(|n| n as u32).collect();
                key = Some(v.as_chunks::<2>().0.to_vec());
            }
            // Opacidad dentro del propio JPX; con 2 el color viene premultiplicado, que es un mate negro.
            _ => {
                if let Some(n @ (1 | 2)) = self.doc.at(dict, b"SMaskInData")?.as_int() {
                    alpha = Alpha::Inner(n == 2);
                }
            }
        }
        if let Some((m, kind)) = mask
            && let Some(plan) = optional(self.plan_mask(&m.dict, res, kind, place))?
        {
            alpha = Alpha::Mask(m, plan);
        }
        // §7.4.9: JPX fija la decodificación del color. Las máscaras pasan por plan_mask.
        let decode = if last_filter(self.doc, dict).as_ref().and_then(Obj::as_name) == Some(b"JPXDecode") {
            None
        } else {
            Some(numbers(self.doc, dict, b"Decode")?).filter(|d| !d.is_empty())
        };
        let interpolate = self.doc.at(dict, b"Interpolate")?.as_bool().unwrap_or(false);
        // Con /Mask de colores o con paleta cuentan las muestras tal cual: promediadas serían otras.
        if key.is_none() && !head.indexed {
            head.shrink = head.reduction(place);
        }
        Ok(plan(Kind::Color(Box::new(ColorPlan { head, space, decode, interpolate, key, matte, alpha }))))
    }

    fn plan_mask(&mut self, dict: &Dict, res: &Dict, kind: MaskKind, place: &Place) -> Result<MaskPlan> {
        let (mut head, _) = self.image_head(dict, res)?;
        head.comps = 1;
        if kind == MaskKind::Stencil {
            head.bits = 1;
        }
        head.shrink = head.reduction(place);
        let decode = Some(numbers(self.doc, dict, b"Decode")?).filter(|d| !d.is_empty());
        let interpolate = self.doc.at(dict, b"Interpolate")?.as_bool().unwrap_or(false);
        Ok(MaskPlan { head, kind, decode, interpolate })
    }

    /// Medidas y espacio de color que declara el diccionario.
    fn image_head(&mut self, dict: &Dict, res: &Dict) -> Result<(Head, Option<ColorSpace>)> {
        let size = |key: &[u8]| self.doc.at(dict, key).map(|v| v.as_f64().map_or(0, |v| v.max(0.0) as usize));
        let (width, height) = (size(b"Width")?, size(b"Height")?);
        let stencil = self.doc.at(dict, b"ImageMask")?.as_bool() == Some(true);
        let bits = match size(b"BitsPerComponent")? {
            _ if stencil => 1,
            b @ (1 | 2 | 4 | 8 | 16) => b as u8,
            _ => 8,
        };
        let space = match dict.get(b"ColorSpace") {
            Some(o) if !stencil => match self.space(o, res)? {
                Space::Color(cs) => Some(cs),
                _ => None,
            },
            _ => None,
        };
        let comps = if stencil { 1 } else { space.as_ref().map_or(0, ColorSpace::comps) };
        // Solo una paleta tiene por /Decode de 8 bits el intervalo [0, 255].
        let indexed = space.as_ref().is_some_and(|cs| cs.decode(8) == [[0.0, 255.0]]);
        Ok((Head { width, height, bits, comps, indexed, shrink: 1 }, space))
    }
}

/// Muestras que se convierten de una imagen de `pixels`. Con un solo componente, una tabla con todos sus valores, por pocos
/// que tenga la imagen; de 16 bits, solo si tiene más.
fn converted(space: &ColorSpace, pixels: u64, bits: u8) -> u64 {
    let table = 1 << bits.min(16);
    if space.comps() == 1 && (bits <= 8 || pixels > table) { table } else { pixels }
}

/// Las que se pueden leer ya, sin repetir ninguna de las que `new` dice que no se conocen, y las que esperan. La que espera
/// no reserva las suyas: si no, en una cadena en la que la máscara de cada imagen es la anterior saldría una por tanda. Así,
/// tras cada tanda se conoce algo más de todas las que quedan, y como mucho hay tres.
fn batch<T>(jobs: Vec<T>, mut new: impl FnMut(&T) -> Vec<u32>) -> (Vec<T>, Vec<T>) {
    let mut claimed = HashSet::new();
    jobs.into_iter().partition(|job| {
        let new = new(job);
        let free = new.iter().all(|id| !claimed.contains(id));
        if free {
            claimed.extend(new);
        }
        free
    })
}

/// El último filtro de un flujo.
fn last_filter(doc: &Doc, dict: &Dict) -> Option<Obj> {
    match doc.at(dict, b"Filter") {
        Ok(Obj::Array(a)) => a.last().and_then(|f| doc.resolve(f).ok()),
        f => f.ok(),
    }
}

impl Plan<'_> {
    fn head(&self) -> &Head {
        match &self.kind {
            Kind::Stencil(m, _) => &m.head,
            Kind::Color(c) => &c.head,
        }
    }

    /// Los objetos de los que salen sus datos y los de su máscara.
    fn sources(&self) -> impl Iterator<Item = (u32, &Head)> {
        let own = if let Data::File(s) = &self.data { Some((s.id.num, self.head())) } else { None };
        let mask = match &self.kind {
            Kind::Color(c) => match &c.alpha {
                Alpha::Mask(m, plan) => Some((m.id.num, &plan.head)),
                _ => None,
            },
            _ => None,
        };
        own.into_iter().chain(mask)
    }

    /// Bytes de la imagen y de su máscara, descomprimidas: lo que cuesta leerla.
    fn work(&self) -> u64 {
        let mask = match &self.kind {
            Kind::Color(c) => {
                if let Alpha::Mask(_, m) = &c.alpha {
                    m.head.size()
                } else {
                    0
                }
            }
            _ => 0,
        };
        self.head().size().saturating_add(mask)
    }

    /// Lo que se espera que cueste leerla, en nanosegundos más o menos: en un hilo, sola y repartida entre todos, y con otras
    /// pero ayudada por todos, que solo cambia en JPEG: su barrido se lee entonces de una vez. `early`: ya descomprimida.
    fn cost(&self, doc: &Doc, early: bool) -> [u64; 3] {
        // Varias como estas no caben a la vez en la memoria: siempre solas. Tampoco las que pasan por filas si antes de su Flate
        // hay otro filtro del que pueda salir mucho más de lo que entra, que lo da de una vez.
        let is = |f: &Obj, names: &[&[u8]]| {
            doc.resolve(f).is_ok_and(|f| f.as_name().is_some_and(|name| names.contains(&name)))
        };
        let bulky = |dict: &Dict, head: &Head| {
            let Ok(Obj::Array(a)) = doc.at(dict, b"Filter") else { return false };
            let grows = |f: &Obj| !is(f, &[b"ASCII85Decode", b"A85", b"ASCIIHexDecode", b"AHx", b"Crypt"]);
            head.size() > WHOLE
                && a.split_last().is_some_and(|(last, before)| {
                    is(last, &[b"FlateDecode", b"Fl"]) && before.iter().take(32).any(grows)
                })
        };
        let mask = match &self.kind {
            Kind::Color(c) if let Alpha::Mask(m, plan) = &c.alpha => bulky(&m.dict, &plan.head),
            _ => false,
        };
        if mask || bulky(&self.dict, self.head()) || self.work() > MAX_LATE / 2 {
            return [1 << 36, 0, 1 << 36];
        }
        let coded = if let Data::File(s) = &self.data { doc.stream_raw(s).len() as u64 } else { 0 };
        let [read, alone, helped] = match last_filter(doc, &self.dict).as_ref().and_then(|f| f.as_name()) {
            _ if early => [0; 3],
            Some(b"JPXDecode") => [300 * coded, 75 * coded, 75 * coded],
            Some(b"DCTDecode" | b"DCT") => {
                let cost = 26 * coded + self.work() / 2;
                [cost, cost / 3, 20 * coded + cost / 8]
            }
            _ => [self.work(), self.work() / 2, self.work() / 2],
        };
        // Convertir el color y sumar cada celda sí se reparte del todo; una tabla, no.
        let (head, area) = (self.head(), self.area());
        let pixels = (head.width as u64).saturating_mul(head.height as u64) / (head.shrink * head.shrink) as u64;
        let (mut place, mut table) = (if area < pixels { 4 * area } else { 0 }, 0);
        if let Kind::Color(c) = &self.kind
            && let Some(cs) = &c.space
        {
            let convert = cs.pixel_time().saturating_mul(converted(cs, pixels, head.bits)).min(1 << 36);
            *(if cs.comps() == 1 { &mut table } else { &mut place }) += convert;
        }
        let shared = place / pool::threads() as u64 + table;
        [read + place + table, alone + shared, helped + shared]
    }

    /// Celdas de lo que se ve, como mucho. Si está girada, en cada eje de la imagen cuenta el tramo que tocan las
    /// esquinas de lo que se ve, a dos por píxel: de una tira en diagonal, mucho más que sus píxeles.
    fn area(&self) -> u64 {
        let m = &self.place.ctm;
        let seen = Rect { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 }.transform(m).pixels(self.place.area);
        let (w, h) = (seen.width(), seen.height());
        if (m.b == 0.0 && m.c == 0.0) || (m.a == 0.0 && m.d == 0.0) {
            return (w * h) as u64;
        }
        let Some(m) = m.invert() else { return 0 };
        let axis = |a: f64, c: f64| {
            let rate = a.hypot(c);
            (2.0 * (a.abs() * w as f64 + c.abs() * h as f64) / rate + 5.0).min(2.0 / rate + 1.0)
        };
        (axis(m.a, m.c) * axis(m.b, m.d)) as u64
    }

    /// Lo que cobrará [`Loader::charge`], como mucho: las celdas de lo que se ve o las muestras de la imagen si son
    /// menos. Un JPEG o un JPX puede tener más de las que dice el diccionario.
    fn size(&self, doc: &Doc) -> u64 {
        let area = self.area();
        let head = self.head();
        let cells = match last_filter(doc, &self.dict).as_ref().and_then(|f| f.as_name()) {
            Some(b"JPXDecode" | b"DCTDecode" | b"DCT") => area,
            _ => area.min((head.width as u64).saturating_mul(head.height as u64)),
        };
        match &self.kind {
            Kind::Stencil(..) => 2 * cells,
            Kind::Color(c) => 8 * cells + if matches!(c.alpha, Alpha::None) { 0 } else { 2 * area },
        }
    }
}

impl Loader<'_> {
    /// La imagen de un plan. Cobra lo que ha costado leerla, salga o no.
    fn image(&self, plan: &Plan) -> Result<Arc<dyn Paint>> {
        let done = self.build(plan);
        if !matches!(done, Err(ALONE)) {
            self.pay(plan)?;
        }
        done
    }

    /// Cobra las descompresiones de un plan. La primera vez que sale una imagen, lo que costó. Las demás, nada si se
    /// recuerda, o lo mismo otra vez si es demasiado grande o ya no caben todas. No mira si estaba: dependería de los hilos.
    fn pay(&self, plan: &Plan) -> Result<()> {
        let mut kept = lock(self.rasters);
        let cost = plan.sources().fold(0u64, |sum, (id, head)| {
            let Some(k) = kept.known(id, head) else { return sum };
            let again = k.size.is_some_and(|n| self.full || n > MAX_CACHED / 2);
            if !std::mem::replace(&mut k.paid, true) || again { sum.saturating_add(k.cost) } else { sum }
        });
        drop(kept);
        self.budget.work(price(cost))
    }

    fn build(&self, Plan { dict, data, place, kind }: &Plan) -> Result<Arc<dyn Paint>> {
        let c = match kind {
            Kind::Stencil(mask, ink) => {
                let source = self.open(dict, data, &mask.head)?;
                return Ok(Arc::new(Stencil::new(self.mask(source, mask, place)?, ink.clone())));
            }
            Kind::Color(c) => c,
        };
        // Primero se abre todo, que es donde puede salir [`ALONE`], y después se cobra.
        let mask = match &c.alpha {
            Alpha::Mask(m, plan) => optional(self.open(&m.dict, &Data::File(m.clone()), &plan.head))?.zip(Some(plan)),
            _ => None,
        };
        let ready = match &c.space {
            Some(cs) if c.key.is_none() && !matches!(c.alpha, Alpha::Inner(true)) => {
                self.ready(data, &c.head, cs, &c.decode)?.zip(Some(cs))
            }
            _ => None,
        };
        let source = if ready.is_none() { Some(self.open(dict, data, &c.head)?) } else { None };
        let (mut matte, mut premultiplied) = (c.matte.clone(), false);
        let alpha = match (mask, &c.alpha) {
            (Some((source, plan)), _) => optional(self.mask(source, plan, place))?,
            (None, Alpha::Inner(times)) => {
                let a = optional(self.inner_alpha(source.as_ref(), (dict, data, &c.head), place))?.flatten();
                premultiplied = *times && a.is_some();
                a
            }
            _ => None,
        };
        let convert = |space: &ColorSpace, w: usize, h: usize, bits: u8| {
            let pixels = converted(space, (w as u64).saturating_mul(h as u64), bits);
            let batch = space.batch_cost();
            // Sin función de tinta puede haber igual una cuenta larga por muestra; entre todos los hilos, la cuarta parte.
            let own = if batch == 0 { price(space.pixel_time().saturating_mul(pixels) / 4) } else { 0 };
            self.budget.work(batch.saturating_mul(pixels).div_ceil(8).saturating_add(own))
        };
        let Some(source) = source else {
            let Some((data, cs)) = ready else { return Err(BAD) };
            // Se cobra lo mismo que leyéndola del original: que ya esté convertida depende de los hilos.
            let (width, height, bits, interpolate) = (c.head.width, c.head.height, c.head.bits, c.interpolate);
            convert(cs, width, height, bits)?;
            let rows = Rows::done(&ImageSpec { width, height, bits, decode: None, interpolate }, place)?;
            self.charge(&rows, c.head.size(), data.len())?;
            let matte = matte.filter(|m| m.len() == cs.comps()).map(|m| cs.to_rgb(&m));
            return Ok(Arc::new(Image::new(rows.whole(&data)?, alpha, matte)));
        };
        let mut used = None;
        let color = self.feed(source, &c.head, place, |h, place| {
            let space = match &c.space {
                Some(cs) if cs.comps() == h.comps => cs.clone(),
                _ => ColorSpace::device(h.comps)?,
            };
            let (decode, interpolate) = (c.decode.clone(), c.interpolate);
            let spec = ImageSpec { width: h.width, height: h.height, bits: h.bits, decode, interpolate };
            convert(&space, h.width, h.height, h.bits)?;
            let rows = Rows::color(&spec, &space, c.key.as_deref(), place);
            used = Some(space);
            rows
        })?;
        if premultiplied {
            matte = used.as_ref().filter(|cs| cs.comps() != 4).map(|cs| vec![0.0; cs.comps()]);
        }
        let matte = matte.zip(used).filter(|(m, cs)| m.len() == cs.comps()).map(|(m, cs)| cs.to_rgb(&m));
        Ok(Arc::new(Image::new(color, alpha, matte)))
    }

    /// Las muestras ya convertidas de una imagen pequeña del fichero que se repite, desde su segundo uso.
    fn ready(&self, data: &Data, head: &Head, space: &ColorSpace, decode: &Option<Vec<f64>>) -> Result<Ready> {
        // Un JPEG que aquí se lee reducido promedia antes de convertir: daría otros tonos.
        let Data::File(s) = data else { return Ok(None) };
        if head.shrink > 1 {
            return Ok(None);
        }
        let id = s.id.num;
        let raster = {
            let kept = lock(self.rasters);
            if let Some((known, px)) = kept.ready.get(&id) {
                return Ok(px.clone().filter(|_| known.same(space)));
            }
            let Some(raster) = kept.get(id, head) else { return Ok(None) };
            // Con otras medidas costaría otra cosa que la original.
            let same = (raster.width, raster.height, raster.bits, raster.comps)
                == (head.width, head.height, head.bits, space.comps());
            if !same || kept.ready.len() >= MAX_READY {
                return Ok(None);
            }
            raster.clone()
        };
        let (width, height, bits) = (raster.width, raster.height, raster.bits);
        let spec = ImageSpec { width, height, bits, decode: decode.clone(), interpolate: false };
        let px = gr_paint::converted(&spec, space, &raster.data)?.map(Arc::new);
        let mut kept = lock(self.rasters);
        if kept.ready.len() < MAX_READY {
            // Si otro hilo la ha convertido a la vez, con las suyas: solo se retienen unas.
            let (known, first) = kept.ready.entry(id).or_insert_with(|| (space.clone(), px));
            return Ok(first.clone().filter(|_| known.same(space)));
        }
        Ok(None)
    }

    /// La opacidad de un JPX sale de la misma decodificación que su color.
    fn inner_alpha(
        &self,
        source: Option<&Source>,
        (dict, data, head): (&Dict, &Data, &Head),
        place: &Place,
    ) -> Result<Option<Plane<1>>> {
        let raster = match source {
            Some(Source::Whole(raster)) => raster.clone(),
            _ => {
                let expected = head.stride(head.comps.max(1)).saturating_mul(head.height as u64);
                self.raster(dict, data, head, expected)?
            }
        };
        let Some(alpha) = &raster.alpha else { return Ok(None) };
        let spec = ImageSpec { width: raster.width, height: raster.height, bits: 8, decode: None, interpolate: false };
        let mut rows = Rows::mask(&spec, MaskKind::Soft, place)?;
        self.charge(&rows, alpha.len() as u64, 0)?;
        rows.push(alpha)?;
        Ok(Some(rows.finish()))
    }

    fn mask(&self, source: Source, plan: &MaskPlan, place: &Place) -> Result<Plane<1>> {
        self.feed(source, &plan.head, place, |h, place| {
            if h.comps != 1 {
                return Err(BAD);
            }
            let (decode, interpolate) = (plan.decode.clone(), plan.interpolate);
            let spec = ImageSpec { width: h.width, height: h.height, bits: h.bits, decode, interpolate };
            Rows::mask(&spec, plan.kind, place)
        })
    }

    /// Elige cómo leer una imagen y, si no es por filas, la descomprime. No cobra nada.
    fn open(&self, dict: &Dict, data: &Data, head: &Head) -> Result<Source> {
        let expected = head.size();
        if let Data::File(s) = data
            && head.comps > 0
            && expected > WHOLE
            && let Some((before, predictor)) = before_flate(self.doc, s)?
        {
            let key = head.key(s.id.num, 0);
            self.learn(key, 0, Some(0));
            if lock(self.rasters).known.get(&key).is_some_and(|k| k.size.is_none()) {
                return Err(BAD);
            }
            return Ok(Source::Rows(before, predictor));
        }
        self.raster(dict, data, head, expected).map(Source::Whole)
    }

    /// Reparte la imagen sobre lo que pida `make`, que recibe las medidas definitivas y dónde va.
    fn feed<const C: usize>(
        &self,
        source: Source,
        head: &Head,
        place: &Place,
        make: impl FnOnce(&Head, &Place) -> Result<Rows<C>>,
    ) -> Result<Plane<C>> {
        let raster = match source {
            Source::Whole(raster) => raster,
            Source::Rows(before, predictor) => {
                let expected = head.size();
                let start = || {
                    let d = self.doc.stream(&before, MAX_DATA)?;
                    // Lo inflado se cobra por filas en `charge`; aquí, los filtros de antes y leer lo comprimido.
                    self.budget.work(price(INFLATE * d.inflated + d.data.len() as u64))?;
                    if d.codec.is_some() { Err(BAD) } else { Ok((d, make(head, place)?)) }
                };
                // La que no se puede leer no se vuelve a intentar: los filtros de antes pueden dar 500 MB cada vez.
                let (d, mut rows) = start().inspect_err(|e| {
                    if !matches!(e, Error::Limit(_)) {
                        let mut kept = lock(self.rasters);
                        kept.known.insert(head.key(before.id.num, 0), Known { cost: 0, size: None, paid: true });
                    }
                })?;
                self.charge(&rows, expected, 0)?;
                rows.reserve()?;
                // En PNG cada fila del predictor (que puede ser de un solo byte) trae además el tipo.
                let max = expected.saturating_mul(2).saturating_add(CHUNK as u64);
                // Si se guarda menos de lo que se lee. Sin otros filtros ni cifrado, los datos no se tocan aquí: leerlos
                // de la proyección dejaría en memoria el fichero entero.
                let ahead = match &d.data {
                    _ if rows.bytes(0) as u64 >= expected => None,
                    Cow::Borrowed(b) => {
                        flow_ahead(b.len(), |at, out| self.doc.stream_copy(&before, at, out), max, predictor, &rows)?
                    }
                    Cow::Owned(v) => {
                        let read = |at: usize, out: &mut [u8]| out.copy_from_slice(&v[at..at + out.len()]);
                        flow_ahead(v.len(), read, max, predictor, &rows)?
                    }
                };
                let blocks = match ahead {
                    Some(cost) => cost,
                    None => flow(&d.data, max, predictor, &mut rows)?,
                };
                self.budget.work(price(INFLATE * blocks))?;
                return Ok(rows.finish());
            }
        };
        let h = Head { width: raster.width, height: raster.height, bits: raster.bits, comps: raster.comps, ..*head };
        let rows = make(&h, &raster.place(place))?;
        self.charge(&rows, raster.data.len() as u64, raster.data.len())?;
        rows.whole(&raster.data)
    }

    /// Cobra lo que retiene una imagen ya colocada y lo que cuesta leerla. `whole`: lo que ocupa, si llega de una vez.
    fn charge<const C: usize>(&self, rows: &Rows<C>, input: u64, whole: usize) -> Result<()> {
        self.budget.work(rows.work(input))?;
        self.budget.take(rows.bytes(whole) as u64)
    }

    /// Apunta lo que se ha sabido de una imagen al leerla.
    fn learn(&self, key: Key, cost: u64, size: Option<usize>) {
        let mut kept = lock(self.rasters);
        if let Entry::Vacant(e) = kept.known.entry(key) {
            e.insert(Known { cost, size, paid: false });
            kept.seen += size.filter(|&n| n <= MAX_CACHED / 2).unwrap_or(0);
        }
    }

    /// La imagen descomprimida, de las recordadas o leyéndola. No la cobra, salvo que esté en línea y no la vaya a cobrar
    /// nadie: de eso se encarga [`Loader::pay`].
    fn raster(&self, dict: &Dict, data: &Data, head: &Head, expected: u64) -> Result<Arc<Raster>> {
        let id = match data {
            Data::File(s) => Some(s.id.num),
            Data::Inline(_) => None,
        };
        // Promediar antes o después de convertir el color da tonos distintos: una copia mayor no sustituye
        // a la pedida. Los demás filtros siempre devuelven las mismas muestras.
        let mut early = None;
        if let Some(id) = id {
            let mut kept = lock(self.rasters);
            if let Some(r) = kept.get(id, head) {
                return Ok(r.clone());
            }
            if kept.known(id, head).is_some_and(|k| k.size.is_none()) {
                return Err(BAD);
            }
            early = head.find(id, &kept.early).and_then(|k| kept.early.remove(&k));
        }
        let (mut cost, mut scale) = (0, 0);
        let raster = match early.and_then(|e| lock(&e).take()) {
            // El tope de la que se adelanta es el de una por hilo: sola puede caber. Y si la clave no decía que era un JPEG
            // reducido (lleva otro filtro detrás), puede ser la reducción de otro uso.
            Some((done, c, s))
                if (s == 0 || s == head.shrink) && (self.nested || !matches!(done, Err(Error::Limit(_)))) =>
            {
                (cost, scale) = (c, s);
                done
            }
            _ => self.decode(dict, data, head, expected, (&mut cost, &mut scale)),
        };
        let raster = match raster {
            // El tope local del decodificador solo invalida esta imagen.
            Err(Error::Limit(_)) if self.nested => return Err(ALONE),
            Err(Error::Limit(_)) => Err(BAD),
            r => r.map(Arc::new),
        };
        let Some(id) = id else {
            self.budget.work(price(cost))?;
            return raster;
        };
        let key = head.key(id, scale);
        self.learn(key, cost, raster.as_ref().ok().map(|r| r.data.len()));
        let raster = raster?;
        if raster.data.len() <= MAX_CACHED / 2 {
            let mut kept = lock(self.rasters);
            if kept.bytes + raster.data.len() > MAX_CACHED {
                // Las que ya se han pagado no se olvidan hasta que volver a leerlas se cobre.
                if !self.full {
                    return Ok(raster);
                }
                (kept.done, kept.bytes) = Default::default();
            }
            kept.bytes += raster.data.len();
            kept.done.insert(key, raster.clone());
        }
        Ok(raster)
    }

    /// Deshace todos los filtros de una imagen. Suma a `cost` los nanosegundos contados, y deja en `scale` la reducción de
    /// su [`Key`].
    fn decode(
        &self,
        dict: &Dict,
        data: &Data,
        head: &Head,
        expected: u64,
        (cost, scale): (&mut u64, &mut usize),
    ) -> Result<Raster> {
        let max = usize::try_from(expected).unwrap_or(usize::MAX).min(MAX_DATA);
        // El límite del filtro se aplica antes de quitar los bytes de tipo del predictor PNG.
        let limit = if dict.get(b"DecodeParms").is_some() { max.saturating_mul(2) } else { max }.max(CHUNK);
        // Con una imagen en cada hilo, lo que no quepa en su parte se lee después, sola.
        let room = if self.nested { MAX_DATA / pool::threads() } else { usize::MAX };
        let d = match data {
            Data::File(s) => {
                let d = self.doc.stream(s, limit.min(room))?;
                *cost += INFLATE * d.inflated;
                // Con un códec, `max` no dice nada de lo que ocupan sus datos.
                if d.complete || (d.codec.is_none() && limit <= room) {
                    d
                } else if self.nested {
                    return Err(ALONE);
                } else {
                    let d = self.doc.stream(s, MAX_DATA)?;
                    *cost += INFLATE * d.inflated;
                    d
                }
            }
            Data::Inline(b) => unfilter(self.doc, dict, b, limit, cost)?,
        };
        if let Some(c) = &d.codec {
            if matches!(&c.0[..], b"DCTDecode" | b"DCT") {
                *scale = head.shrink;
            }
            return codec(self, c, &d.data, head, cost);
        }
        let comps = match head.comps {
            // Sin espacio de color, se deduce de cuántos bytes hay.
            0 => [4, 3, 1]
                .into_iter()
                .find(|&n| head.stride(n).saturating_mul(head.height as u64) <= d.data.len() as u64)
                .unwrap_or(1),
            n => n,
        };
        let mut data = d.data.into_owned();
        data.truncate(max);
        Ok(Raster {
            width: head.width,
            height: head.height,
            bits: head.bits,
            comps,
            data: Arc::new(data),
            alpha: None,
            reduced: None,
        })
    }
}

/// El sitio de una imagen derecha, estirada a los píxeles que toca (§10.7.4) en los ejes en que mide menos de `below`, como hacen
/// los motores maduros: con la parte exacta, una foto pegada a una línea dejaba entre las dos una raya del fondo, y las
/// tiras de menos de un píxel salían a medio tono.
fn whole(m: Matrix, below: f64) -> Matrix {
    let axis = |size: f64, at: f64| {
        if !(size.abs() > 0.0 && size.abs() < below) {
            return (size, at);
        }
        let (lo, hi) = (at.min(at + size), at.max(at + size));
        let (lo, hi) = ((lo + 1e-3).floor().min(lo), (hi - 1e-3).ceil().max(hi));
        if size > 0.0 { (hi - lo, lo) } else { (lo - hi, hi) }
    };
    if m.b == 0.0 && m.c == 0.0 {
        let ((a, e), (d, f)) = (axis(m.a, m.e), axis(m.d, m.f));
        Matrix { a, d, e, f, ..m }
    } else if m.a == 0.0 && m.d == 0.0 {
        let ((c, e), (b, f)) = (axis(m.c, m.e), axis(m.b, m.f));
        Matrix { b, c, e, f, ..m }
    } else {
        m
    }
}

#[test]
fn inline_boundaries() {
    let budget = gr_base::Budget::new(0, 2000);
    let head = Head { width: 24, height: 1, bits: 8, comps: 1, indexed: false, shrink: 1 };
    let check = |filter: &[u8], data: &[u8], len: i64| {
        let d =
            Dict::from_pairs(vec![(b"Filter"[..].into(), Obj::name(filter)), (full_key(b"L").into(), Obj::Int(len))]);
        inline_end(data, &d, &head, &budget, true).unwrap().unwrap()
    };
    assert_eq!(check(b"AHx", b"ff>EI BT(\xff)Tj ET EI ", 4000), (3, 5));
    assert_eq!(check(b"A85", b"!!~>EI Q EI ", 1), (4, 6));
    assert_eq!(check(b"RL", b"\x0f EI Q q 12345678\x80EI Q", -1), (18, 20));
    assert_eq!(check(b"Fl", b"\x01\x10\0\xef\xff EI Q q 12345678EI Q", -1), (21, 23));
    assert_eq!(check(b"CCF", b" EI Q q 12345678EI Q", 16), (16, 18));
    assert_eq!(check(b"DCT", b"\xff\xd8\xff\xe0\0\x04\xff\xd9\xff\xda\0\x02\xff\xd9EI Q", -1), (14, 16));
    let partial = Dict::from_pairs(vec![(b"Filter"[..].into(), Obj::name(b"RL"))]);
    assert!(inline_end(b"\x0f EI Q q 12345678", &partial, &head, &budget, false).unwrap().is_none());
    let bad = b"ff EI \x80 ".repeat(10000);
    assert_eq!(check(b"AHx", &bad, -1), (3, 5));
    assert!(matches!(
        inline_end(&bad, &Dict::default(), &head, &gr_base::Budget::new(0, 10), true),
        Err(Error::Limit(_))
    ));
}

/// Las dos vías dan lo mismo: cada formato y predictor, derecha, del revés, tumbada y recortada; con el flujo
/// entero, cortado y con menos filas de las que dice. Los bytes son ruido: cualquiera vale como fila filtrada.
#[test]
fn ahead_matches_flow() {
    use gr_base::{IRect, Matrix};
    use gr_paint::ColorSpec;
    // Bytes por fila, filas, tipos que se sortean y nivel de compresión.
    let deflate = |pitch: usize, rows: usize, kinds: &str, level: u8| {
        let code = format!(
            "import random,sys,zlib\nr=random.Random({pitch})\nk={kinds}\nb=bytearray(r.randbytes({pitch}*{rows}).translate(\
             bytes(i%7 for i in range(256))))\nif k:\n  b[::{pitch}]=bytes(r.choice(k) for _ in range({rows}))\n\
             sys.stdout.buffer.write(zlib.compress(b,{level}))"
        );
        let out = std::process::Command::new("python3").arg("-c").arg(code).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        out.stdout
    };
    let (upright, tumbled) =
        (Matrix::new(61.3, 0.0, 0.0, -47.9, 3.2, 52.6), Matrix::new(0.0, 47.7, 61.1, 0.0, 2.9, 1.3));
    let flipped = Matrix::new(-61.3, 0.0, 0.0, 47.9, 66.1, 1.4);
    let gray = || ColorSpec::Gray;
    let palette = || ColorSpec::Indexed {
        base: Box::new(ColorSpec::Rgb),
        hival: 255,
        table: (0..768).map(|i| (i * 37 % 256) as u8).collect(),
    };
    let cases = [
        (ColorSpec::Rgb, 8, 2001, 15, "[0,1,2,3,4]", upright, None),
        (ColorSpec::Rgb, 8, 2001, 15, "[4]", flipped, None),
        (ColorSpec::Rgb, 8, 2001, 12, "[2,3,4,9]", tumbled, None),
        (ColorSpec::Cmyk, 8, 1500, 15, "[0,1,2,3,4]", upright, Some(vec![1.0, 0.0, 0.0, 1.0, 0.2, 0.8, 0.0, 1.0])),
        (ColorSpec::Rgb, 16, 1001, 15, "[0,1,2,3,4]", tumbled, None),
        (gray(), 1, 40_003, 15, "[0,1,2,3,4]", upright, Some(vec![1.0, 0.0])),
        (gray(), 2, 16_001, 1, "[]", upright, None),
        (gray(), 4, 9_001, 2, "[]", flipped, None),
        (gray(), 16, 3_001, 2, "[]", upright, None),
        (palette(), 8, 6_001, 15, "[0,1,2,3,4]", upright, None),
        (ColorSpec::Rgb, 8, 2001, 2, "[]", tumbled, None),
        (gray(), 8, 5_000_000, 15, "[0,3,4]", upright, None),
    ];
    for (n, (cs, bits, width, predictor, kinds, ctm, decode)) in cases.into_iter().enumerate() {
        let space = ColorSpace::new(&cs, &Default::default()).unwrap();
        let line = (width * space.comps() * bits as usize).div_ceil(8);
        let pitch = line + (predictor > 9) as usize;
        let height = 12_000_000 / pitch + 1;
        let z = deflate(pitch, height, kinds, if n % 4 == 3 { 0 } else { 1 });
        let p = (predictor > 1).then_some(PredictorParams {
            predictor,
            colors: space.comps(),
            bits_per_component: bits as usize,
            columns: width,
        });
        let spec = ImageSpec { width, height, bits, decode, interpolate: false };
        for (data, area) in [
            (&z[..], IRect { x0: 0, y0: 0, x1: 70, y1: 60 }),
            (&z[..z.len() * 2 / 3], IRect { x0: 0, y0: 0, x1: 70, y1: 60 }),
            (&z[..], IRect { x0: 11, y0: 20, x1: 40, y1: 33 }),
        ] {
            let place = Place { ctm, area };
            let mut slow = Rows::color(&spec, &space, None, &place).unwrap();
            let mut fast = Rows::color(&spec, &space, None, &place).unwrap();
            fast.reserve().unwrap();
            flow(data, u64::MAX, p, &mut slow).unwrap();
            let read = |at: usize, out: &mut [u8]| out.copy_from_slice(&data[at..at + out.len()]);
            assert!(flow_ahead(data.len(), read, u64::MAX, p, &fast).unwrap().is_some());
            let [slow, fast] = [slow, fast].map(|r| Image::new(r.finish(), None, None));
            assert_eq!(slow.opaque(), fast.opaque(), "caso {n}");
            for y in area.y0..area.y1 {
                let [mut a, mut b] = [[[0.0; 4]; 70]; 2];
                slow.row(0, y, &mut a);
                fast.row(0, y, &mut b);
                assert_eq!(a, b, "caso {n}, fila {y}");
            }
        }
    }
}

#[test]
fn reduced_raster_keeps_its_place() {
    // Una imagen de 611×453 leída a 1/8 mide 77×57 y cubre 616×456: su esquina de arriba a la izquierda y el
    // píxel (611, 453) de la entera tienen que caer donde caían.
    let raster = Raster {
        width: 77,
        height: 57,
        bits: 8,
        comps: 3,
        data: Arc::new(Vec::new()),
        alpha: None,
        reduced: Some((8, [611, 453])),
    };
    let ctm = Matrix::new(300.0, 20.0, -15.0, 220.0, 40.0, 60.0);
    let placed = raster.place(&Place { ctm, area: gr_base::IRect::new(0, 0, 500, 500) }).ctm;
    let near = |a: gr_base::Point, b: gr_base::Point| (a.x - b.x).abs() < 1e-9 && (a.y - b.y).abs() < 1e-9;
    let point = |x: f64, y: f64| gr_base::Point { x, y };
    assert!(near(placed.apply(point(0.0, 1.0)), ctm.apply(point(0.0, 1.0))));
    assert!(near(placed.apply(point(611.0 / 616.0, 1.0 - 453.0 / 456.0)), ctm.apply(point(1.0, 0.0))));
    // Se reduce solo si aún queda muestra y media por píxel en el eje que menos se encoge (aquí, el alto).
    let head = Head { width: 611, height: 453, bits: 8, comps: 3, indexed: false, shrink: 1 };
    let straight = |w: f64| Place { ctm: Matrix::new(w, 0.0, 0.0, w, 0.0, 0.0), area: gr_base::IRect::new(0, 0, 9, 9) };
    assert_eq!([300.0, 150.0, 50.0, 30.0].map(|w| head.reduction(&straight(w))), [1, 2, 4, 8]);
}

/// Lo que se espera que ocupe una imagen sin leer no puede ser menos de lo que luego se cobra: si no, se juntan todas al
/// final de la página y pasan de su tope. Y hasta leerlas no se cobra nada, haya los hilos que haya.
#[test]
fn late_images_expect_what_they_cost() {
    use gr_base::Matrix;
    // 500 × 500 de 1 bit: 63 bytes por fila, en tiras de 128 iguales.
    let data = "817F".repeat(63 * 500 / 128 + 1);
    let image = |id: usize, d: &str| {
        let head = "/Subtype /Image /Width 500 /Height 500 /BitsPerComponent 1 /Filter [/AHx /RL]";
        format!("{id} 0 obj << {head} {d} /Length {} >> stream\n{data}>\nendstream endobj\n", data.len() + 1)
    };
    let pdf = [
        "%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj 2 0 obj << /Type /Pages /Kids [] /Count 0 >> endobj\n",
        &image(3, "/ColorSpace [/Indexed /DeviceRGB 1 <FF00000A141E>]"),
        &image(4, "/ImageMask true"),
        &image(5, "/ColorSpace /DeviceGray"),
        &image(6, "/ColorSpace [/Indexed /DeviceRGB 1 <FF00000A141E>] /SMask 5 0 R"),
        "7 0 obj << /XObject << /A 3 0 R /B 4 0 R /C 5 0 R /D 6 0 R >> >> endobj trailer << /Root 1 0 R >>",
    ]
    .concat();
    let doc = Doc::from_bytes(pdf.into_bytes()).unwrap();
    let res = doc.resolve(&Obj::Ref(gr_doc::Ref { num: 7, r#gen: 0 })).unwrap();
    for name in ["A", "B", "C", "D"] {
        for place in [
            "400 0 0 400 0 0",
            "900 0 0 900 50 50",
            "0 300 -300 0 400 100",
            "350 200 -200 350 300 90",
            "9 200 m 991 200 l 991 206 l 9 206 l h W n 700 700 -700 700 500 -490",
        ] {
            let budget = Budget::new(1 << 30, 1 << 30);
            let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
            it.fx.page = Some(Rect { x0: 0.0, y0: 0.0, x1: 1000.0, y1: 1000.0 });
            (it.target, it.tape.direct) = (Some((1000, 1000, None)), true);
            it.raw(format!("{place} cm /{name} Do").as_bytes(), res.as_dict().unwrap()).unwrap();
            let (before, waiting) = (budget.used().0, it.images.waiting);
            it.settle().unwrap();
            let cost = budget.used().0 - before;
            assert!(cost > 100_000 && cost <= waiting && waiting <= 8 * cost, "{name} {place}: {cost}, {waiting}");
        }
    }
}

/// Lo que cuesta convertir el color se reparte entero: una imagen con tintas compensa leerla sola.
#[test]
fn conversion_counts_when_sharing_images() {
    let doc = Doc::from_bytes(
        b"%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj 2 0 obj << /Type /Pages /Kids [] /Count 0 >> endobj \
          trailer << /Root 1 0 R >>"
            .to_vec(),
    )
    .unwrap();
    let cost = |space: &gr_paint::ColorSpec| {
        let head = Head { width: 1000, height: 1000, bits: 8, comps: 3, indexed: false, shrink: 1 };
        let area = gr_base::IRect::new(0, 0, 500, 500);
        let color = ColorPlan {
            head,
            space: Some(ColorSpace::new(space, &Default::default()).unwrap()),
            decode: None,
            interpolate: false,
            key: None,
            matte: None,
            alpha: Alpha::None,
        };
        let place = Place { ctm: Matrix::new(500.0, 0.0, 0.0, 500.0, 0.0, 0.0), area };
        let kind = Kind::Color(Box::new(color));
        Plan { dict: Default::default(), data: Data::Inline(b""), place, kind }.cost(&doc, false)
    };
    let rgb = cost(&gr_paint::ColorSpec::Rgb);
    let lab = cost(&gr_paint::ColorSpec::Lab { white: [0.95, 1.0, 1.09], range: [-100.0, 100.0, -100.0, 100.0] });
    let extra = [lab[0] - rgb[0], lab[1] - rgb[1]];
    assert!(extra[0] > rgb[0] && extra[1].abs_diff(extra[0] / pool::threads() as u64) <= 1, "{rgb:?} {lab:?}");
}

/// Un documento con un solo flujo, el 1, y lo que hace falta para leerlo como imagen.
#[cfg(test)]
fn single(filter: &str, data: &str, side: usize) -> (Doc, Arc<Stream>, Head) {
    let pdf = format!(
        "%PDF-1.4\n1 0 obj<</Filter[{filter}]/Length {}>>stream\n{data}\nendstream endobj \
         2 0 obj<</Type/Catalog/Pages 3 0 R>>endobj 3 0 obj<</Type/Pages/Kids[]/Count 0>>endobj trailer<</Root 2 0 R>>",
        data.len()
    );
    let doc = Doc::from_bytes(pdf.into_bytes()).unwrap();
    let stream = doc.get(gr_doc::Ref { num: 1, r#gen: 0 }).unwrap().as_stream().unwrap().clone();
    (doc, stream, Head { width: side, height: side, bits: 8, comps: 1, indexed: false, shrink: 1 })
}

#[test]
fn jpx_decode_only_for_masks() {
    for filter in ["/JPXDecode", "/AHx /JPXDecode", "/Fl"] {
        let (doc, s, _) = single(&format!("{filter}]/Width 1/Height 1/Decode[1 0"), "", 1);
        let budget = Budget::new(1 << 20, 1 << 20);
        let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
        let place = Place { ctm: Matrix::IDENTITY, area: gr_base::IRect::new(0, 0, 1, 1) };
        let res = Dict::default();
        let plan = it.plan_image(&s.dict, Data::File(s.clone()), &res, &place).unwrap();
        let Kind::Color(c) = plan.kind else { panic!() };
        assert_eq!(c.decode.is_some(), filter == "/Fl");
        for kind in [MaskKind::Soft, MaskKind::Stencil] {
            let mask = it.plan_mask(&s.dict, &res, kind, &place).unwrap();
            assert_eq!(mask.decode, Some(vec![1., 0.]));
        }
    }
}

/// Lo que no cabe en la parte de un hilo no es un fallo: se lee después, sola, y nadie lo ha cobrado ni apuntado antes.
#[test]
fn big_images_are_read_alone() {
    let side = ((MAX_DATA / 8) as f64).sqrt() as usize + 200;
    // Cada pareja de bytes da 128 iguales, que son otras 64 parejas.
    let (doc, stream, head) = single("/AHx/RL/RL", &"8181".repeat(side * side / 8192 + 1), side);
    let (budget, rasters) = (gr_base::Budget::new(u64::MAX, u64::MAX), Mutex::default());
    let read = |nested| {
        let loader = Loader { doc: &doc, budget: &budget, rasters: &rasters, nested, spare: false, full: false };
        loader.raster(&stream.dict, &Data::File(stream.clone()), &head, head.size())
    };
    if pool::threads() >= 8 {
        assert!(matches!(read(true), Err(ALONE)) && lock(&rasters).known.is_empty());
    }
    assert_eq!(read(false).unwrap().data.len(), side * side);
}

/// Una imagen rota se paga una vez, con lo que costó llegar al error, y no se vuelve a intentar. Tampoco la que pasaría
/// por filas, que inflaría cada vez lo que haya antes de su Flate.
#[test]
fn failures_are_paid_and_remembered() {
    let good = single("/AHx", &"00".repeat(100 * 100), 100);
    for (filter, side) in [("/AHx/RL/DCT", 100), ("/AHx/RL/DCT/Fl", 4097)] {
        failure(&single(filter, &"8100".repeat(10_000), side), &good);
    }
}

#[cfg(test)]
fn failure(bad: &(Doc, Arc<Stream>, Head), good: &(Doc, Arc<Stream>, Head)) {
    let (budget, rasters) = (gr_base::Budget::new(u64::MAX, u64::MAX), Mutex::default());
    let read = |(doc, stream, head): &(Doc, Arc<Stream>, Head)| {
        let loader = Loader { doc, budget: &budget, rasters: &rasters, nested: false, spare: false, full: false };
        let color = ColorPlan {
            head: Head { ..*head },
            space: Some(ColorSpace::device(1).unwrap()),
            decode: None,
            interpolate: false,
            key: None,
            matte: None,
            alpha: Alpha::None,
        };
        let place = Place { ctm: Matrix::new(9.0, 0.0, 0.0, 9.0, 0.0, 0.0), area: gr_base::IRect::new(0, 0, 9, 9) };
        let (dict, data) = (stream.dict.clone(), Data::File(stream.clone()));
        loader.image(&Plan { dict, data, place, kind: Kind::Color(Box::new(color)) }).is_ok()
    };
    assert!(!read(bad));
    let spent = budget.used().1;
    assert!(spent >= price(1_280_000), "{spent}");
    // Con el mismo número y datos que sí valen: ni los mira.
    assert!(!read(good) && !read(bad));
    assert_eq!(budget.used().1, spent);
}

/// Una cadena en la que cada imagen es la máscara de la siguiente se lee en tres tandas, y no en una por imagen.
#[test]
fn mask_chains_take_few_batches() {
    let (mut jobs, mut known, mut rounds): (Vec<u32>, HashSet<u32>, _) = ((1..5000).collect(), HashSet::new(), 0);
    while !jobs.is_empty() {
        let (now, later) = batch(jobs, |&i| [i, i - 1].into_iter().filter(|id| !known.contains(id)).collect());
        let read: Vec<u32> = now.iter().flat_map(|&i| [i, i - 1]).filter(|id| !known.contains(id)).collect();
        known.extend(&read);
        assert_eq!(read.len(), read.iter().collect::<HashSet<_>>().len());
        (jobs, rounds) = (later, rounds + 1);
    }
    assert!(rounds <= 3, "{rounds}");
}

/// Del diccionario de una imagen que pasa por filas no se copia nada que no haga falta: puede tener millones de cosas.
#[test]
fn rows_do_not_copy_the_dictionary() {
    let keys: String = (0..1000).map(|i| format!("/K{i} 0")).collect();
    let filter = format!("{}/Fl]{keys}/DecodeParms[{}", "/AHx".repeat(500), "null ".repeat(1000));
    let (doc, stream, _) = single(&filter, "", 1);
    let before = before_flate(&doc, &stream).unwrap().unwrap().0.dict;
    assert_eq!(before.iter().count(), 2);
    assert!(before.iter().all(|(_, v)| v.as_array().unwrap().len() == 33));
}

/// Un punto que se dibuja mil veces retiene, y cobra, poco más que lo que mide.
#[test]
fn small_images_hold_little() {
    let pdf = b"%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj 2 0 obj << /Type /Pages /Kids [] /Count 0 >> endobj \
        3 0 obj << /Subtype /Image /Width 1 /Height 1 /BitsPerComponent 16 /ColorSpace /DeviceGray /Length 2 >> stream\nAA\nendstream endobj \
        4 0 obj << /Subtype /Image /Width 1 /Height 1 /BitsPerComponent 8 /ColorSpace /DeviceGray /SMask 3 0 R /Length 1 >> stream\nA\nendstream endobj \
        5 0 obj << /XObject << /A 4 0 R >> >> endobj trailer << /Root 1 0 R >>";
    let doc = Doc::from_bytes(pdf.to_vec()).unwrap();
    let res = doc.resolve(&Obj::Ref(gr_doc::Ref { num: 5, r#gen: 0 })).unwrap();
    let budget = Budget::new(1 << 30, 1 << 30);
    let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
    it.fx.page = Some(Rect { x0: 0.0, y0: 0.0, x1: 100.0, y1: 100.0 });
    (it.target, it.tape.direct) = (Some((100, 100, None)), true);
    it.raw(format!("9 0 0 9 9 9 cm {}", "/A Do ".repeat(1000)).as_bytes(), res.as_dict().unwrap()).unwrap();
    it.settle().unwrap();
    let (memory, work) = budget.used();
    // Dos planos de 9 × 9, su orden y el trazado; y ni rastro de la tabla de 65.536 opacidades.
    assert!((500_000..2_000_000).contains(&memory) && (1_500_000..5_000_000).contains(&work), "{memory} {work}");
}

/// Que una imagen pequeña ya esté convertida depende de qué hilo llegue antes: se paga lo mismo que si no lo estuviera.
#[test]
fn ready_images_cost_the_same() {
    let image = |head: &str, data: &str| {
        let n = data.len();
        format!("<</Subtype/Image/Filter/AHx/Length {n}{head}>>stream\n{data}\nendstream")
    };
    let code = format!("{{ {} 0 1 }}", "sin 2 mul ".repeat(200));
    let objs = [
        format!("<</FunctionType 4/Domain[0 1]/Range[0 1 0 1 0 1]/Length {}>>stream\n{code}\nendstream", code.len()),
        image(
            "/Width 5/Height 5/BitsPerComponent 8/ColorSpace[/Indexed/DeviceRGB 1<010203F0E0D0>]",
            &"0001".repeat(13),
        ),
        image("/Width 9/Height 9/BitsPerComponent 1/ColorSpace[/Indexed/DeviceRGB 1<010203F0E0D0>]", &"A580".repeat(9)),
        image("/Width 3/Height 4/BitsPerComponent 8/ColorSpace/DeviceCMYK", &"0055AAFF".repeat(12)),
        image("/Width 1/Height 1/BitsPerComponent 8/ColorSpace[/Separation/X/DeviceRGB 3 0 R]", "77"),
        "<</XObject<</A 4 0 R/B 5 0 R/C 6 0 R/D 7 0 R>>>>".into(),
    ];
    let mut pdf = String::from(
        "%PDF-1.7\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj 2 0 obj<</Type/Pages/Kids[]/Count 0>>endobj ",
    );
    for (i, o) in objs.iter().enumerate() {
        pdf += &format!("{} 0 obj{o} endobj ", i + 3);
    }
    let doc = Doc::from_bytes((pdf + "trailer<</Root 1 0 R>>").into_bytes()).unwrap();
    let res = doc.resolve(&Obj::Ref(gr_doc::Ref { num: 8, r#gen: 0 })).unwrap();
    for name in ["A", "B", "C", "D"] {
        for size in ["2 0 0 2", "70 0 0 70", "40 30 -30 40"] {
            let used = |full: bool| {
                let budget = Budget::new(1 << 30, 1 << 30);
                let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
                it.fx.page = Some(Rect { x0: 0.0, y0: 0.0, x1: 100.0, y1: 100.0 });
                (it.target, it.tape.direct) = (Some((100, 100, None)), true);
                if full {
                    let none = |i| (1000 + i, (ColorSpace::device(1).unwrap(), None));
                    lock(&it.images.rasters).ready = (0..MAX_READY as u32).map(none).collect();
                }
                it.raw(format!("{size} 30 5 cm /{name} Do").as_bytes(), res.as_dict().unwrap()).unwrap();
                it.settle().unwrap();
                it.raw(format!("/{name} Do").repeat(3).as_bytes(), res.as_dict().unwrap()).unwrap();
                it.settle().unwrap();
                let ready = lock(&it.images.rasters).ready.values().filter(|r| r.1.is_some()).count();
                assert_eq!(ready, 1 - full as usize, "{name}");
                budget.used()
            };
            let (first, again) = (used(false), used(true));
            assert_eq!(first, again, "{name} {size}");
            // Un píxel de una tinta paga la tabla entera: la función en 256 puntos, 2.400 unidades cada uno entre ocho hilos.
            assert!(name != "D" || first.1 > 256 * 200, "{first:?}");
        }
    }
}

/// Una imagen con un Flate detrás de otro se lee sola: el primero da de una vez hasta medio giga. Si lo de antes no crece,
/// o si lo que queda es un códec, se reparte como cualquiera.
#[test]
fn inflating_twice_is_done_alone() {
    let alone = |filter: &str, mask: bool| {
        let (doc, stream, head) = single(filter, "", 4200);
        let place = Place { ctm: Matrix::IDENTITY, area: gr_base::IRect::new(0, 0, 1, 1) };
        let own = |head| MaskPlan { head, kind: MaskKind::Soft, decode: None, interpolate: false };
        let (space, decode, matte, interpolate) = (None, None, None, false);
        let (dict, data) = (stream.dict.clone(), Data::File(stream.clone()));
        let plan = if mask {
            let alpha = Alpha::Mask(stream, own(head));
            let head = Head { width: 1, height: 1, bits: 8, comps: 1, indexed: false, shrink: 1 };
            let color = ColorPlan { head, space, decode, interpolate, key: None, matte, alpha };
            Plan { dict: Arc::new(Dict::default()), data: Data::Inline(b""), place, kind: Kind::Color(Box::new(color)) }
        } else {
            Plan { dict, data, place, kind: Kind::Stencil(own(head), Arc::new(Solid([0.0; 4]))) }
        };
        plan.cost(&doc, false) == [1 << 36, 0, 1 << 36]
    };
    for mask in [false, true] {
        assert!(
            ["/Fl/Fl", "/A85/LZW/FlateDecode", "/RL/Fl", "/BrotliDecode/Fl", "5/Fl"].iter().all(|f| alone(f, mask))
        );
        assert!(!["/Fl", "/A85/Fl", "/ASCIIHexDecode/A85/FlateDecode", "/Fl/DCT"].iter().any(|f| alone(f, mask)));
    }
}

/// Un JPEG puede medir mucho más de lo que dice su diccionario: descomprimido por adelantado no se guarda, y al acabar de
/// leerlas no queda ninguno.
#[test]
fn early_images_hold_what_they_declare() {
    // Una cabecera de 2000 × 2000 grises, y nada más.
    let jpeg = "FFD8FFC0000B0807D007D001011100FFD9>";
    let object = |i: usize| {
        format!(
            "{} 0 obj<</Subtype/Image/Width 64/Height 64/BitsPerComponent 8/ColorSpace/DeviceGray/Filter[/AHx/DCTDecode]\
             /Length {}>>stream\n{jpeg}\nendstream endobj ",
            i + 10,
            jpeg.len()
        )
    };
    let names: String = (0..20).map(|i| format!("/I{i} {} 0 R", i + 10)).collect();
    let pdf = format!(
        "%PDF-1.7\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj 2 0 obj<</Type/Pages/Kids[]/Count 0>>endobj \
         3 0 obj<</XObject<<{names}>>>>endobj {}trailer<</Root 1 0 R>>",
        (0..20).map(object).collect::<String>()
    );
    let doc = Doc::from_bytes(pdf.into_bytes()).unwrap();
    let res = doc.resolve(&Obj::Ref(gr_doc::Ref { num: 3, r#gen: 0 })).unwrap();
    let budget = Budget::new(1 << 30, 1 << 34);
    pool::beside(
        |job: crate::interp::Errand| job(&doc),
        |beside| {
            let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
            it.fx.page = Some(Rect { x0: 0.0, y0: 0.0, x1: 100.0, y1: 100.0 });
            (it.beside, it.target, it.tape.direct) = (Some(beside), Some((100, 100, None)), true);
            let content = (0..20).map(|i| format!("q 30 0 0 30 {i} {i} cm /I{i} Do Q ")).collect::<String>();
            it.raw(content.as_bytes(), res.as_dict().unwrap()).unwrap();
            beside.finish();
            let kept = lock(&it.images.rasters);
            let held = |e: &Early| lock(e).as_ref().map_or(0, |e| e.0.as_ref().map_or(0, |r| r.data.len()));
            let held = kept.early.values().map(held).sum::<usize>();
            assert!(held <= 2 * 20 * 64 * 64, "{held}");
            assert_eq!(kept.early.len(), if pool::threads() > 1 { 20 } else { 0 });
            drop(kept);
            it.settle().unwrap();
            let kept = lock(&it.images.rasters);
            // Y a su turno se leen enteros.
            assert!(kept.early.is_empty() && kept.done.values().any(|r| r.data.len() == 4_000_000));
        },
    );
}
