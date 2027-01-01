//! Fuentes PDF. El intérprete resuelve referencias y filtros antes de construir `FontSpec`.
//! Las distancias son milésimas de em, sin tamaño, matriz de texto ni espaciado.
mod cmap;
mod hint;
mod names;
mod postscript;
mod sfnt;
mod substitute;
#[cfg(test)]
mod tests;

use cmap::CMap;
use gr_base::{Error, Matrix, Path, Result, try_vec};
use postscript::Program;
use sfnt::{Face, Layout};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};
use substitute::Choice;

/// Número de flujos padre que se siguen en una codificación.
pub const MAX_CMAP_PARENTS: usize = 32;

#[derive(Clone, Debug, Default)]
pub struct FontDescriptor {
    pub flags: u32,
    pub weight: u16,
    pub italic_angle: f64,
    pub missing_width: Option<f64>,
    pub ascent: f64,
    pub descent: f64,
    pub bbox: [f64; 4],
}

/// Nombres sin `/`. W y W2 son rangos inclusivos; para listas, una tupla por CID.
/// `encoding` es BaseEncoding en simples o el nombre del CMap en Type0.
#[derive(Clone, Default)]
pub struct FontSpec {
    pub subtype: String,
    pub base_font: String,
    pub program: Option<Arc<[u8]>>,
    pub encoding: String,
    pub differences: Vec<(u8, String)>,
    pub descriptor: FontDescriptor,
    pub first_char: u16,
    pub widths: Vec<f64>,
    pub w: Vec<(u16, u16, f64)>,
    pub dw: Option<f64>,
    /// [w1y, v1x, v1y].
    pub w2: Vec<(u16, u16, [f64; 3])>,
    /// [v1y, w1y].
    pub dw2: Option<[f64; 2]>,
    pub cmap: Option<Arc<[u8]>>,
    /// Flujos base de /UseCMap, desde el más antiguo. Para un nombre, usar `encoding`.
    pub use_cmap: Vec<Arc<[u8]>>,
    /// Ordering de CIDSystemInfo: dice a qué carácter corresponde un CID sin programa ni ToUnicode.
    pub ordering: String,
    /// None equivale a Identity; si existe, son enteros de 16 bits big endian.
    pub cid_to_gid_map: Option<Arc<[u8]>>,
    pub to_unicode: Option<Arc<[u8]>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vertical {
    pub w1y: f64,
    pub v1x: f64,
    pub v1y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glyph {
    pub code: u32,
    pub code_len: u8,
    /// Identificador para `outline`. En las sustitutas incluye el ajuste horizontal.
    pub gid: u32,
    /// Avance horizontal w0 incluso en escritura vertical.
    pub width: f64,
    /// Restar (v1x,v1y) al origen de dibujo y avanzar w1y en vez de w0.
    pub vertical: Option<Vertical>,
}

enum Source {
    Type3,
    TrueType(Arc<[u8]>, Layout),
    /// Una de las nuestras o del sistema.
    Substitute(&'static [u8], Layout),
    PostScript(Box<Program>),
}

impl Source {
    fn load(spec: &FontSpec, choice: &Choice, work: &mut u64) -> Result<Self> {
        if spec.subtype == "Type3" {
            return Ok(Self::Type3);
        }
        let Some(data) = &spec.program else {
            if let Some((data, i)) = choice.system()
                && let Some(layout) = Face::nth(data, i).map(|f| f.layout)
            {
                return Ok(Self::Substitute(data, layout));
            }
            let data = choice.bundled();
            return Ok(Self::Substitute(data, Face::parse(data).ok_or(Error::Syntax("programa de fuente"))?.layout));
        };
        if data.len() > 64 << 20 {
            return Err(Error::Limit("programa de fuente"));
        }
        let ps = if let Some(face) = Face::parse(data) {
            let cff = face.table(b"CFF ");
            if cff.is_empty() {
                // Dos cabeceras incoherentes indican un directorio desplazado:
                // no seguir los offsets de loca/glyf ni dibujar .notdef en serie.
                let cmap = face.table(b"cmap");
                if face.truncated()
                    || sfnt::long(face.table(b"head"), 12).is_some_and(|n| n != 0x5f0f3cf5)
                        && sfnt::word(cmap, 2).is_some_and(|n| 4 + 8 * usize::from(n) > cmap.len())
                {
                    return Err(Error::Syntax("directorio TrueType"));
                }
                return Ok(Self::TrueType(data.clone(), face.layout));
            }
            Program::cff(Arc::from(cff))
        } else if data.first() == Some(&1) {
            Program::cff(data.clone())
        } else {
            *work += TYPE1 * data.len() as u64;
            Program::type1(data)
        };
        ps.map(|p| Self::PostScript(Box::new(p))).ok_or(Error::Syntax("programa de fuente"))
    }
    fn face(&self) -> Option<Face<'_>> {
        Some(match self {
            Self::TrueType(data, layout) => Face::at(data, *layout),
            Self::Substitute(data, layout) => Face::at(data, *layout),
            _ => return None,
        })
    }
}

#[derive(Default)]
struct Cache {
    paths: HashMap<u32, Drawn>,
    cost: usize,
}

/// Un contorno y el trabajo que da: el suyo y, si ha hecho falta, el de decidir si la fuente se instruye, que hay que
/// contar una vez por fuente. En unidades de `Budget`.
#[derive(Clone)]
pub struct Drawn {
    pub path: Option<Arc<Path>>,
    pub glyph: u64,
    pub font: u64,
}

/// El programa de la fuente, si es de las que recolocan piezas, y el trabajo de averiguarlo.
type Hints = Option<(Option<hint::Engine>, u32)>;

/// Unidades de `Budget` por paso de instrucción o punto leído: el peor cuesta unos 10 ns, y `gr_render` da
/// 4.000 millones por página, unos 2 s. Una letra corriente son unos 100 pasos: caben dos millones.
const STEP: u64 = 20;
/// Por byte de un programa Type 1, además del que ya se cobra por su tamaño: se trocea en palabras dos veces.
const TYPE1: u64 = 7;

struct Composite {
    map: CMap,
    unicode: CMap,
    gids: Option<Arc<[u8]>>,
    widths: Vec<f64>,
    dw: f64,
    vertical: Vec<Option<[f64; 3]>>,
    dw2: [f64; 2],
}

pub struct Font {
    source: Source,
    composite: Option<Composite>,
    simple: Vec<(u16, f64)>,
    alternate: HashMap<u8, &'static [u8]>,
    names: Vec<String>,
    substitute: bool,
    /// Bytes que ocupa abierta, aparte de sus flujos: una línea de /W hace tablas de 65.536 anchos, y otra de /Subrs, un
    /// índice igual de largo.
    pub tables: usize,
    /// Trabajo por byte de texto de buscar sus letras en los CMap, en unidades de `Budget`.
    pub search: u64,
    cache: Mutex<Cache>,
    hints: Mutex<Hints>,
}

/// Construye una tabla de como máximo 65536 entradas sin coste cuadrático por rangos solapados.
fn expand<T: Copy, U: Copy>(
    ranges: &[(u16, u16, T)],
    default: U,
    convert: impl Fn(T) -> U,
    cost: &mut u64,
) -> Result<Vec<U>> {
    let Some(end) = ranges.iter().map(|r| usize::from(r.1)).max() else { return Ok(vec![]) };
    let mut out = try_vec(end + 1, default)?;
    let mut work = 4_000_000usize;
    for &(a, b, v) in ranges {
        if let Some(slice) = out.get_mut(usize::from(a)..=usize::from(b)) {
            work = work.checked_sub(slice.len()).ok_or(Error::Limit("rangos de anchos"))?;
            *cost += size_of_val(slice) as u64 / 64;
            slice.fill(convert(v));
        }
    }
    Ok(out)
}

impl Font {
    /// Suma a `work` el trabajo de abrirla que el tamaño de sus flujos no dice, en unidades de `Budget`, **se pueda abrir o
    /// no**: trocear programas y CMaps, llenar tablas y medir letras.
    pub fn load(spec: &FontSpec, work: &mut u64) -> Result<Self> {
        if spec.base_font.len() > 4096
            || spec.differences.len() > 65536
            || spec.use_cmap.len() > MAX_CMAP_PARENTS
            || spec.w.len() > 1_000_000
            || spec.w2.len() > 1_000_000
        {
            return Err(Error::Limit("diccionario de fuente"));
        }
        let choice = Choice::new(spec);
        let source = Source::load(spec, &choice, work)?;
        let substitute = spec.program.is_none() && spec.subtype != "Type3";
        let mut font = Self {
            source,
            composite: None,
            simple: vec![],
            alternate: HashMap::new(),
            names: vec![],
            substitute,
            tables: 0,
            search: 0,
            cache: Mutex::default(),
            hints: Mutex::default(),
        };
        let mut unicode = CMap::default();
        if substitute && let Some(bytes) = &spec.to_unicode {
            unicode.parse(bytes, work)?;
        }
        // Un /Encoding que es un flujo no convierte en compuesta a una fuente simple.
        if matches!(spec.subtype.as_str(), "Type0" | "CIDFontType0" | "CIDFontType2")
            || spec.cmap.is_some() && !matches!(spec.subtype.as_str(), "Type1" | "MMType1" | "TrueType")
        {
            let mut map = CMap::named(if spec.encoding.is_empty() && spec.cmap.is_none() {
                "Identity-H"
            } else {
                &spec.encoding
            });
            for stream in &spec.use_cmap {
                map.parse(stream, work)?;
            }
            if let Some(stream) = &spec.cmap {
                map.parse(stream, work)?;
            }
            map.collection(&spec.ordering);
            let dw = spec.dw.unwrap_or(1000.);
            font.composite = Some(Composite {
                map,
                unicode,
                gids: spec.cid_to_gid_map.clone(),
                widths: expand(&spec.w, dw, |v| v, work)?,
                dw,
                vertical: expand(&spec.w2, None, Some, work)?,
                dw2: spec.dw2.unwrap_or([880., -1000.]),
            });
        } else {
            font.simple(spec, &choice, &unicode, work)?;
        }
        font.tables = font.names.iter().map(|s| size_of::<String>() + s.len()).sum();
        if let Source::PostScript(p) = &font.source {
            font.tables += p.tables();
        }
        if let Some(c) = &font.composite {
            font.tables +=
                size_of_val(&c.widths[..]) + size_of_val(&c.vertical[..]) + c.map.tables() + c.unicode.tables();
            let (split, find) = c.map.search();
            font.search = split + find + c.unicode.search().1;
        }
        *work += font.tables as u64 / 16; // rellenarlas es lo más rápido que hay
        Ok(font)
    }

    fn simple(&mut self, spec: &FontSpec, choice: &Choice, unicode: &CMap, work: &mut u64) -> Result<()> {
        let enc = match (spec.encoding.as_str(), choice.style) {
            ("", 12) => "SymbolEncoding",
            ("", 13) => "ZapfDingbatsEncoding",
            // Sin /Encoding, una no simbólica usa la estándar (tabla 112). Si no dice lo que es, la de Windows.
            ("", _) if self.substitute && !choice.standard && spec.descriptor.flags & 32 == 0 => "WinAnsiEncoding",
            (s, _) => s,
        };
        let mut diff = [None; 256];
        for (code, s) in &spec.differences {
            if s.len() > 4096 {
                return Err(Error::Limit("nombre de glifo"));
            }
            diff[usize::from(*code)] = Some(s.as_str());
        }
        let face = self.source.face();
        let maps = face.as_ref().map(Face::cmaps).unwrap_or_default();
        // §9.6.6.4: WinAnsi y MacRoman seleccionan por nombre incluso con Flags contradictorio,
        // salvo que la única cmap de Microsoft sea la simbólica: ahí un nombre no dice nada.
        let symbolic = !self.substitute
            && (!matches!(enc, "WinAnsiEncoding" | "MacRomanEncoding") || maps.only_symbol())
            && (spec.descriptor.flags & 4 != 0
                || spec.descriptor.flags & 32 == 0 && enc.is_empty() && spec.differences.is_empty());
        let mut post = None;
        let mut advances = HashMap::new();
        for c in 0..=255u8 {
            let code = usize::from(c);
            let name = match diff[code] {
                // Sin programa no hay .notdef que dibujar en lugar del espacio.
                // Conservar también el avance AFM de la fuente estándar.
                Some(".notdef") if self.substitute && c == b' ' => "space",
                Some(name) => name,
                None => names::encoded(enc, c),
            };
            let (gid, natural) = match &self.source {
                Source::Type3 => {
                    self.names.push(name.to_owned());
                    (u16::from(c), None)
                }
                Source::PostScript(p) => {
                    // La codificación de una incrustada es la suya, se llame como se llame (§9.6.5.2).
                    let built_in = diff[code].is_none()
                        && !matches!(
                            if self.substitute { enc } else { &spec.encoding },
                            "WinAnsiEncoding"
                                | "MacRomanEncoding"
                                | "MacExpertEncoding"
                                | "StandardEncoding"
                                | "SymbolEncoding"
                                | "ZapfDingbatsEncoding"
                                | "PDFDocEncoding"
                        );
                    let gid = built_in
                        .then(|| p.encoding.get(&c))
                        .flatten()
                        .or_else(|| p.names.get(name))
                        .or_else(|| p.names.get(".notdef"))
                        .copied()
                        .unwrap_or(0);
                    (gid, None)
                }
                _ => {
                    let by_name = || {
                        names::unicode(name)
                            .and_then(|u| maps.unicode(u))
                            .or_else(|| names::mac_code(name).and_then(|m| maps.mac(m)))
                    };
                    let gid = symbolic
                        .then(|| maps.symbol(c))
                        .flatten()
                        .or_else(by_name)
                        .or_else(|| {
                            if name == ".notdef" {
                                return None;
                            }
                            post.get_or_insert_with(|| face.as_ref().map(Face::post).unwrap_or_default())
                                .get(name)
                                .copied()
                        })
                        .or_else(|| {
                            self.substitute.then(|| unicode.get(1, c.into()).and_then(|u| maps.unicode(u))).flatten()
                        })
                        // Los subconjuntos pueden conservar sólo cmap simbólica o Mac,
                        // aunque anuncien WinAnsi y usen nombres de glifo privados.
                        .or_else(|| {
                            if !self.substitute && !symbolic && spec.descriptor.flags & 4 == 0 {
                                let gid = name.strip_prefix('g')?.parse::<u16>().ok()?;
                                return (gid < sfnt::word(face.as_ref()?.table(b"maxp"), 4)?).then_some(gid);
                            }
                            None
                        })
                        .or_else(|| {
                            (!self.substitute && name != ".notdef" || enc.is_empty() && diff[code].is_none())
                                .then(|| maps.symbol(c))
                                .flatten()
                        })
                        .unwrap_or(0);
                    let other = if gid == 0 && self.substitute {
                        names::unicode(name).and_then(|u| {
                            let u = substitute::symbol_alias(u);
                            [0, 12, 13, 14].into_iter().find_map(|i| {
                                let data = substitute::FACES[i];
                                let f = Face::parse(data)?;
                                let gid = f.cmaps().unicode(u)?;
                                self.alternate.insert(c, data);
                                Some((gid, f.advance(gid)))
                            })
                        })
                    } else {
                        None
                    };
                    other.unwrap_or_else(|| (gid, face.as_ref().and_then(|f| f.advance(gid))))
                }
            };
            let width = code
                .checked_sub(usize::from(spec.first_char))
                .and_then(|i| spec.widths.get(i))
                .copied()
                .or_else(|| {
                    if spec.widths.is_empty() && self.substitute && choice.standard {
                        names::width(choice.style, name)
                    } else {
                        None
                    }
                })
                .or(spec.descriptor.missing_width)
                .or_else(|| (!spec.widths.is_empty()).then_some(0.))
                .or(natural)
                .or_else(|| {
                    if let Source::PostScript(p) = &self.source {
                        *advances.entry(gid).or_insert_with(|| {
                            let (advance, steps) = p.advance(gid);
                            *work += STEP * u64::from(steps);
                            advance
                        })
                    } else {
                        None
                    }
                })
                .unwrap_or(0.);
            self.simple.push((gid, width));
        }
        Ok(())
    }

    pub fn is_vertical(&self) -> bool {
        self.composite.as_ref().is_some_and(|c| c.map.vertical)
    }
    /// Para Tw hay que comprobar además `glyph.code_len == 1` (ISO 32000, 9.3.3).
    pub fn is_space(&self, code: u32) -> bool {
        code == 32 && self.composite.as_ref().is_none_or(|c| c.map.single_space())
    }
    /// Nombre de CharProc para Type 3.
    pub fn glyph_name(&self, code: u32) -> Option<&str> {
        self.names.get(code as usize).map(String::as_str)
    }

    pub fn decode<'a>(&'a self, mut bytes: &'a [u8]) -> impl Iterator<Item = Glyph> + 'a {
        let cmaps = (self.substitute && self.composite.is_some()).then(|| Some(self.source.face()?.cmaps())).flatten();
        std::iter::from_fn(move || {
            let &first = bytes.first()?;
            let (code, len, cid, gid, width, vertical) = if let Some(c) = &self.composite {
                let (code, len, cid) = c.map.next(bytes);
                let gid = if self.substitute {
                    let u = c.unicode.get(len, code).or_else(|| c.map.cid_unicode(cid)).unwrap_or(code);
                    cmaps.as_ref()?.unicode(u).unwrap_or(0)
                } else if let Some(map) = &c.gids {
                    sfnt::word(map, 2 * usize::from(cid)).unwrap_or(0)
                } else if let Source::PostScript(p) = &self.source {
                    // Una fuente de CIDs a la que le falta uno pinta el 0 (§9.7.6.3); una que no lo es no tiene lista.
                    p.cids.get(&cid).copied().unwrap_or(if p.cids.is_empty() { cid } else { 0 })
                } else {
                    cid
                };
                let width = c.widths.get(usize::from(cid)).copied().unwrap_or(c.dw);
                let vertical = c.map.vertical.then(|| {
                    let [w1y, v1x, v1y] =
                        c.vertical.get(usize::from(cid)).copied().flatten().unwrap_or([c.dw2[1], width / 2., c.dw2[0]]);
                    Vertical { w1y, v1x, v1y }
                });
                (code, len, cid, gid, width, vertical)
            } else {
                let (gid, width) = self.simple[usize::from(first)];
                (u32::from(first), 1, first.into(), gid, width, None)
            };
            bytes = &bytes[len..];
            let gid = u32::from(gid) | if self.substitute { u32::from(cid) << 16 } else { 0 };
            Some(Glyph { code, code_len: len as u8, gid, width, vertical })
        })
    }

    pub fn outline(&self, gid: u32) -> Option<Arc<Path>> {
        self.drawn(gid).path
    }

    /// El trabajo es el mismo lo haya hecho esta llamada o una anterior: quien dibuja debe cobrarlo siempre.
    pub fn drawn(&self, gid: u32) -> Drawn {
        // Si otro hilo reventó a media letra, lo guardado sigue siendo válido: cada glifo parte de cero.
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(drawn) = cache.paths.get(&gid) {
            return drawn.clone();
        }
        let drawn = self.build(gid);
        let cost = drawn.path.as_ref().map_or(1, |p| p.len() + 1);
        if cache.cost + cost > 100_000 || cache.paths.len() >= 8192 {
            cache.paths.clear();
            cache.cost = 0;
        }
        cache.cost += cost;
        cache.paths.insert(gid, drawn.clone());
        drawn
    }

    fn build(&self, key: u32) -> Drawn {
        let (mut glyph, mut font) = (0, 0);
        let path = self.trace(key, &mut glyph, &mut font).map(Arc::new);
        Drawn { path, glyph: STEP * u64::from(glyph), font: STEP * u64::from(font) }
    }

    fn trace(&self, key: u32, glyph: &mut u32, font: &mut u32) -> Option<Path> {
        if !self.substitute && key > 65535 {
            return None;
        }
        let gid = key as u16;
        if let Source::PostScript(p) = &self.source {
            let (path, work) = p.outline(gid);
            *glyph = work;
            return path;
        }
        let cid = (key >> 16) as usize;
        let alternate = self.alternate.get(&(cid as u8));
        let face = if let Some(data) = alternate { Face::parse(data)? } else { self.source.face()? };
        let mut path = None;
        // Lo que se monta con programa son los compuestos: los demás ni lo miran.
        if alternate.is_none() && face.is_composite(gid) {
            let mut hints = self.hints.lock().unwrap_or_else(PoisonError::into_inner);
            let (engine, work) = hints.get_or_insert_with(|| hint::Engine::detect(&face));
            *font = *work;
            if let Some(engine) = engine {
                let (shape, work) = engine.hint(&face, gid);
                *glyph = work;
                path = shape.and_then(|s| face.path_of(&s));
            }
        }
        let mut path = match path {
            Some(path) => path,
            None => {
                let (path, work) = face.outline(gid);
                *glyph += work;
                path?
            }
        };
        if self.substitute {
            let width = if let Some(c) = &self.composite {
                c.widths.get(cid).copied().unwrap_or(c.dw)
            } else {
                self.simple.get(cid)?.1
            };
            // Estrechar evita que las letras se pisen; ensanchar deformaría el trazo sin ganar nada.
            if let Some(advance) = face.advance(gid).filter(|&v| v > width && width > 0.) {
                path = path.transform(&Matrix::new(width / advance, 0., 0., 1., 0., 0.));
            }
        }
        Some(path)
    }
}
