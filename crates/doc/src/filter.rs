//! Datos de un flujo: descifrado (`gr-crypt`) y filtros genéricos (`gr-filters`).
use crate::obj::{Bytes, Dict, Obj, Ref, Stream};
use crate::{Doc, MAX_DEPTH};
use gr_base::{Error, Result};
use gr_crypt::{Decryptor, EncryptParams, Method};
use gr_filters::{Decoded, MAX_COST, PredictorParams, UNPAYABLE};
use std::borrow::Cow;

/// Filtros encadenados en un flujo. Con más, es un ataque.
const MAX_FILTERS: usize = 32;

/// Datos de un flujo tras descifrar y deshacer los filtros genéricos.
pub struct StreamData<'a> {
    /// Sin filtros ni cifrado son los bytes del fichero, sin copiar.
    pub data: Cow<'a, [u8]>,
    /// `false` si un filtro acabó antes de tiempo (datos rotos o `max_out` alcanzado): `data` es lo recuperado.
    pub complete: bool,
    /// Primer filtro que no es genérico (DCTDecode, CCITTFaxDecode, JBIG2Decode, JPXDecode) con sus
    /// parámetros ya resueltos: `data` es su entrada, y decodificarlo es cosa de quien pinta la imagen.
    pub codec: Option<(Bytes, Obj)>,
    /// Lo que ha costado, en bytes inflados, que son un nanosegundo: los que ha leído y dado cada filtro genérico de la
    /// cadena, aunque acabara antes de tiempo, las tablas de sus bloques, los predictores y descifrar. `data` puede ser
    /// mucho menos.
    pub inflated: u64,
}

/// Un filtro genérico, listo para deshacerlo.
struct Step<'a> {
    name: &'a [u8],
    early: u8,
    predictor: Option<PredictorParams>,
}

impl Step<'_> {
    /// Deshace el filtro y su predictor, y suma a `cost` lo que ha costado.
    fn apply(&self, data: &[u8], max_out: usize, cost: &mut u64) -> Decoded {
        let mut out = match self.name {
            b"FlateDecode" | b"Fl" => gr_filters::inflate(data, max_out),
            b"LZWDecode" | b"LZW" => gr_filters::lzw(data, self.early, max_out),
            b"BrotliDecode" => gr_filters::brotli(data, max_out),
            b"ASCII85Decode" | b"A85" => gr_filters::ascii85(data, max_out),
            b"ASCIIHexDecode" | b"AHx" => gr_filters::ascii_hex(data, max_out),
            _ => gr_filters::run_length(data, max_out),
        };
        *cost += (data.len() + out.data.len()) as u64 + out.cost;
        if let Some(p) = self.predictor {
            let complete = out.complete;
            out = gr_filters::predictor(&out.data, p);
            out.complete &= complete;
            *cost += out.cost;
        }
        out
    }
}

impl Doc {
    /// Bytes de un flujo tal como están en el fichero.
    pub fn stream_raw(&self, s: &Stream) -> &[u8] {
        self.data.get(s.start..).and_then(|d| d.get(..s.len)).unwrap_or(&[])
    }

    /// Copia a `out` los bytes de un flujo desde `at`, tal como están en el fichero. Para recorrer flujos enormes:
    /// [`Self::stream_raw`] deja en memoria todo lo que se lee.
    pub fn stream_copy(&self, s: &Stream, at: usize, out: &mut [u8]) {
        let n = s.len.saturating_sub(at).min(out.len());
        self.data.copy(s.start.saturating_add(at), &mut out[..n]);
    }

    /// Datos de un flujo. Ningún filtro produce más de `max_out` bytes.
    pub fn stream(&self, s: &Stream, max_out: usize) -> Result<StreamData<'_>> {
        self.unfilter(s, max_out, false).map(|(data, _)| data)
    }

    /// Como `stream`, pero si lo último que hay que deshacer es un Flate sin predictor lo deja sin inflar y
    /// devuelve `true`: quien lee contenido gigante lo infla por trozos.
    pub fn stream_deflated(&self, s: &Stream, max_out: usize) -> Result<(StreamData<'_>, bool)> {
        self.unfilter(s, max_out, true)
    }

    fn unfilter(&self, s: &Stream, max_out: usize, lazy: bool) -> Result<(StreamData<'_>, bool)> {
        // /Filter y /DecodeParms: un valor o una lista, con cualquier pieza indirecta.
        let list = |key: &[u8]| -> Result<Vec<Obj>> {
            match self.at(&s.dict, key)? {
                Obj::Null => Ok(Vec::new()),
                Obj::Array(a) => a.iter().take(MAX_FILTERS + 1).map(|o| self.resolve(o)).collect(),
                o => Ok(vec![o]),
            }
        };
        let (filters, parms) = (list(b"Filter")?, list(b"DecodeParms")?);
        if filters.len() > MAX_FILTERS {
            return Err(Error::Limit("filtros encadenados"));
        }
        // Lo que puede fallar o hacer cargar otros objetos va antes que el trabajo: ni se inflan megas para acabar en un
        // nombre que no vale, ni se retienen mientras se infla el object stream que trae un /Predictor.
        let (mut steps, mut codec, mut deflated) = (Vec::new(), None, false);
        for (i, f) in filters.iter().enumerate() {
            let name = f.as_name().ok_or(Error::Syntax("filtro"))?;
            let p = parms.get(i).unwrap_or(&Obj::Null);
            match self.step(name, p.as_dict())? {
                _ if name == b"Crypt" => {}
                Some(Step { name: b"FlateDecode" | b"Fl", predictor: None, .. }) if lazy && i + 1 == filters.len() => {
                    deflated = true;
                }
                Some(step) => steps.push(step),
                None => {
                    codec = Some((name.into(), p.clone()));
                    break;
                }
            }
        }
        let mut out = StreamData { data: Cow::Borrowed(self.stream_raw(s)), complete: true, codec, inflated: 0 };
        if let Some(c) = &self.crypt {
            // Un filtro /Crypt elige el método de este flujo; sin /Name es Identity.
            let named = filters
                .first()
                .filter(|f| f.as_name() == Some(b"Crypt"))
                .map(|_| parms.first().and_then(Obj::as_dict).and_then(|p| p.name(b"Name")).unwrap_or(b"Identity"));
            let kind = s.dict.name(b"Type");
            if kind != Some(b"XRef") && (c.encrypt_metadata || kind != Some(b"Metadata")) {
                out.data = Cow::Owned(c.decrypt_stream(s.id.num, s.id.r#gen, named, &out.data)?);
                out.inflated += c.stream_cost(named) * s.len as u64;
            }
        }
        let mut cost = 0;
        for step in steps {
            // El tope de cada filtro no basta: con treinta y dos sale treinta y dos veces, y nadie ha cobrado nada aún.
            if cost > MAX_COST / 2 {
                (out.data, out.complete, cost) = (Cow::default(), false, UNPAYABLE);
                break;
            }
            let d = step.apply(&out.data, max_out, &mut cost);
            out.data = Cow::Owned(d.data);
            out.complete &= d.complete;
        }
        out.inflated += cost;
        if deflated {
            // Quien lo infle solo ve lo que sale: por byte de entrada, un bloque fijo de una letra cuesta cuatro nanosegundos.
            out.inflated += 2 * out.data.len() as u64;
        }
        Ok((out, deflated))
    }

    /// Un filtro genérico y sus parámetros. `None` si no lo es.
    fn step<'a>(&self, name: &'a [u8], parms: Option<&Dict>) -> Result<Option<Step<'a>>> {
        let int = |key: &[u8], default: usize| -> Result<usize> {
            let v = parms.map_or(Ok(Obj::Null), |p| self.at(p, key))?;
            Ok(v.as_int().map_or(default, |n| usize::try_from(n).unwrap_or(0)))
        };
        let mut step = Step { name, early: 1, predictor: None };
        match name {
            b"LZWDecode" | b"LZW" => step.early = int(b"EarlyChange", 1)?.min(1) as u8,
            b"FlateDecode" | b"Fl" | b"BrotliDecode" => {}
            b"ASCII85Decode" | b"A85" | b"ASCIIHexDecode" | b"AHx" | b"RunLengthDecode" | b"RL" => {
                return Ok(Some(step));
            }
            _ => return Ok(None),
        }
        let predictor = int(b"Predictor", 1)?;
        if predictor > 1 {
            step.predictor = Some(PredictorParams {
                predictor: u8::try_from(predictor).unwrap_or(0),
                colors: int(b"Colors", 1)?,
                bits_per_component: int(b"BitsPerComponent", 8)?,
                columns: int(b"Columns", 1)?,
            });
        }
        Ok(Some(step))
    }

    /// Prepara el descifrado a partir de /Encrypt. Solo el manejador Standard, con contraseña vacía.
    pub(crate) fn decryptor(&self, e: &Dict, id0: &[u8]) -> Result<Decryptor> {
        if e.name(b"Filter").is_some_and(|f| f != b"Standard") {
            return Err(Error::Unsupported("manejador de cifrado"));
        }
        let int = |d: &Dict, key: &[u8]| self.at(d, key).map(|o| o.as_int());
        let bytes = |d: &Dict, key: &[u8]| -> Result<Vec<u8>> {
            Ok(match self.at(d, key)? {
                Obj::Str(s) | Obj::Name(s) => s.to_vec(),
                _ => Vec::new(),
            })
        };
        let mut p = EncryptParams {
            v: int(e, b"V")?.unwrap_or(0).clamp(0, 255) as u8,
            r: int(e, b"R")?.unwrap_or(0).clamp(0, 255) as u8,
            length: int(e, b"Length")?.map_or(0, |n| usize::try_from(n).unwrap_or(0)),
            p: int(e, b"P")?.unwrap_or(-4) as i32, // a veces escrito sin signo: se queda con los 32 bits bajos
            o: bytes(e, b"O")?,
            u: bytes(e, b"U")?,
            oe: bytes(e, b"OE")?,
            ue: bytes(e, b"UE")?,
            encrypt_metadata: self.at(e, b"EncryptMetadata")?.as_bool().unwrap_or(true),
            stm_f: bytes(e, b"StmF")?,
            str_f: bytes(e, b"StrF")?,
            cf: Vec::new(),
        };
        if let Obj::Dict(cf) = self.at(e, b"CF")? {
            for (name, f) in cf.iter().take(64) {
                let Obj::Dict(f) = self.resolve(f)? else { continue };
                let method = match self.at(&f, b"CFM")?.as_name() {
                    Some(b"V2") => Method::Rc4,
                    Some(b"AESV2") => Method::AesV2,
                    Some(b"AESV3") => Method::AesV3,
                    _ => Method::Identity,
                };
                // Con V4 la longitud de la clave suele venir solo en el filtro, en bytes (o en bits, mal escrita).
                if p.v == 4 && p.length == 0 && name == &p.stm_f[..] {
                    p.length = match int(&f, b"Length")? {
                        Some(n @ 5..=16) => n as usize * 8,
                        Some(n @ 40..=128) => n as usize,
                        _ => 128,
                    };
                }
                p.cf.push((name.to_vec(), method));
            }
        }
        Decryptor::new(&p, id0)
    }

    /// Copia de `o`, objeto indirecto `id`, con las cadenas descifradas. Las de un object stream no pasan
    /// por aquí: ya se descifraron con el flujo.
    pub(crate) fn decrypt_strings(&self, c: &Decryptor, id: Ref, o: &Obj, depth: usize) -> Result<Obj> {
        if depth > MAX_DEPTH {
            return Err(Error::Limit("anidamiento de objetos"));
        }
        let dict = |d: &Dict| -> Result<Dict> {
            let pairs = d.iter().map(|(k, v)| Ok((k.into(), self.decrypt_strings(c, id, v, depth + 1)?)));
            Ok(Dict::from_pairs(pairs.collect::<Result<_>>()?))
        };
        Ok(match o {
            Obj::Str(s) => Obj::Str(c.decrypt_string(id.num, id.r#gen, s)?.into()),
            Obj::Array(a) => {
                Obj::Array(a.iter().map(|o| self.decrypt_strings(c, id, o, depth + 1)).collect::<Result<_>>()?)
            }
            Obj::Dict(d) => Obj::Dict(dict(d)?.into()),
            Obj::Stream(s) => Obj::Stream(Stream { dict: dict(&s.dict)?.into(), ..(**s).clone() }.into()),
            o => o.clone(),
        })
    }
}
