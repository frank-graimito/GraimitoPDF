//! Color: de los objetos del fichero a `gr_paint::ColorSpace`, y operadores `g rg k cs sc scn` y sus parejas.
//!
//! Aquí vive también el único sitio que convierte una función PDF en `gr_psfn::FnSpec` ([`function`]).
use crate::group::{MAX_NUMBERS, first_numbers, numbers};
use crate::interp::{Interp, nums};
use gr_base::{Budget, Error, Paint, Result, Solid};
use gr_doc::{Bytes, Dict, Doc, Obj};
use gr_paint::{ColorSpace, ColorSpec, Defaults};
use gr_psfn::{FnSpec, Function};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;

/// Espacios unos dentro de otros, y funciones cosidas unas dentro de otras. También corta los ciclos.
const MAX_NESTING: usize = 8;
/// Piezas de una función cosida, contadas todas.
const MAX_PIECES: usize = 100_000;
/// Perfil ICC, paleta y muestras de una función: lo que se descomprime de cada uno, como mucho.
const MAX_PROFILE: usize = 16 << 20;
const MAX_TABLE: usize = 256 * 32;
const MAX_SAMPLES: usize = 64 << 20;
/// Entradas de cada caché; al llenarse se vacía entera.
const MAX_CACHED: usize = 1024;

const BAD: Error = Error::Syntax("espacio de color");

#[derive(Clone)]
pub enum Space {
    Color(ColorSpace),
    /// `/Pattern`, con el espacio del color que acompaña a un mosaico sin color propio.
    Pattern(Option<ColorSpace>),
    /// Roto o desconocido: se pinta por número de componentes, como si fuera de dispositivo.
    Unknown,
}

/// Color vigente de relleno o de trazo: el espacio y la pintura lista para la cinta. La opacidad (`ca`,
/// `CA`) no va aquí: viaja en el estado de fusión de cada orden.
#[derive(Clone)]
pub struct Ink {
    pub space: Space,
    pub paint: Arc<dyn Paint>,
    /// Tintas originales antes de pasar a RGB, solo de DeviceGray o DeviceCMYK.
    pub(crate) tints: Option<[f32; 4]>,
    /// Estado de `sh` dentro de un patrón de sombreado.
    pub(crate) shading: Option<crate::Blend>,
}

/// Pintura que no deja marca: tinta `/None`, o `/Pattern` antes de elegir uno.
const NOTHING: Solid = Solid([0.0; 4]);

fn solid([r, g, b]: [f32; 3]) -> Arc<dyn Paint> {
    Arc::new(Solid([r, g, b, 1.0]))
}

impl Default for Ink {
    fn default() -> Self {
        Ink { space: Space::Unknown, paint: solid([0.0; 3]), shading: None, tints: Some([0., 0., 0., 1.]) }
    }
}

/// Últimos `n` operandos como color; `None` si faltan o alguno no es un número.
fn last(c: &[f64], n: usize) -> Option<&[f64]> {
    c.len().checked_sub(n).map(|i| &c[i..]).filter(|c| c.iter().all(|x| !x.is_nan()))
}

impl Space {
    pub(crate) fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Color(a), Self::Color(b)) | (Self::Pattern(Some(a)), Self::Pattern(Some(b))) => a.same(b),
            (Self::Pattern(None), Self::Pattern(None)) | (Self::Unknown, Self::Unknown) => true,
            _ => false,
        }
    }

    /// Color en RGB. `None` si los operandos no cuadran o el espacio no deja marca.
    pub fn rgb(&self, c: &[f64]) -> Option<[f32; 3]> {
        match self {
            Space::Color(cs) | Space::Pattern(Some(cs)) => {
                let c = last(c, cs.comps())?;
                if c.len() > 4 {
                    return Some(cs.to_rgb(c));
                }
                // Lo corriente, sin pedir memoria: son los mismos bits.
                let (one, mut out) = (c.as_chunks::<1>().0, [[0.0; 3]]);
                let cols: [&[f64]; 4] = std::array::from_fn(|i| one.get(i).map_or(&[][..], |v| v));
                cs.convert(&cols[..c.len()], &mut out);
                Some(out[0])
            }
            _ => Some(ColorSpace::device(c.len()).ok()?.to_rgb(last(c, c.len())?)),
        }
    }
}

impl Ink {
    /// `cs`/`CS`: cambia de espacio y pone su color inicial.
    pub fn set_space(&mut self, space: Space) {
        self.shading = None;
        self.tints = match &space {
            Space::Color(cs) if cs.is_device() && matches!(cs.comps(), 1 | 4) => Some([0., 0., 0., 1.]),
            _ => None,
        };
        self.paint = match &space {
            Space::Color(cs) if cs.marks() => solid(cs.to_rgb(&cs.initial())),
            Space::Unknown => solid([0.0; 3]),
            _ => Arc::new(NOTHING),
        };
        self.space = space;
    }

    /// `sc`/`scn` y compañía. Un número de componentes que no cuadra con nada deja el color como estaba.
    pub fn set(&mut self, c: &[f64]) {
        if matches!(&self.space, Space::Color(cs) if !cs.marks()) {
            return;
        }
        if let Some(rgb @ [r, g, b]) = self.space.rgb(c) {
            self.shading = None;
            self.tints = match &self.space {
                Space::Color(cs) if cs.is_device() && cs.comps() == 1 => Some([0., 0., 0., 1. - r]),
                Space::Color(cs) if cs.is_device() && cs.comps() == 4 => {
                    let v = &c[c.len() - 4..];
                    Some(std::array::from_fn(|i| v[i].clamp(0., 1.) as f32))
                }
                _ => None,
            };
            // Si nadie más la usa, vale la misma.
            if !Arc::get_mut(&mut self.paint).is_some_and(|p| p.recolor([r, g, b, 1.0])) {
                self.paint = solid(rgb);
            }
        }
    }
}

/// Espacios de un diccionario /ColorSpace de recursos.
struct Scope {
    /// Con quién se compara: la referencia o el diccionario directo (retenido, así que su dirección no se recicla).
    key: Obj,
    dict: Arc<Dict>,
    defaults: Arc<Defaults>,
    plain: bool,
    device: [Option<Space>; 3],
    named: HashMap<Bytes, Space>,
}

/// Espacios ya construidos en esta página.
#[derive(Default)]
pub(crate) struct Colors {
    scopes: Vec<Scope>,
    /// Por número de objeto; solo los que no dependen de ningún /Default*.
    objects: HashMap<u32, ColorSpace>,
    profiles: HashMap<u32, (usize, Option<ColorSpace>)>,
    functions: HashMap<u32, Function>,
}

/// Diccionarios de recursos distintos que se recuerdan.
const MAX_SCOPES: usize = 32;

fn same(a: &Obj, b: &Obj) -> bool {
    match (a, b) {
        (Obj::Dict(a), Obj::Dict(b)) => Arc::ptr_eq(a, b),
        (Obj::Ref(a), Obj::Ref(b)) => a == b,
        (Obj::Null, Obj::Null) => true,
        _ => false,
    }
}

impl Interp<'_> {
    /// Los espacios con nombre de `res`; al volver, el último de la lista.
    fn scope(&mut self, res: &Dict) -> Result<&mut Scope> {
        let key = res.get(b"ColorSpace").unwrap_or(&Obj::Null);
        let scopes = &self.colors.scopes;
        if let Some(i) = scopes.iter().rposition(|s| same(&s.key, key)) {
            let end = scopes.len() - 1;
            if i != end {
                self.colors.scopes.swap(i, end);
            }
        } else {
            let inherited = key.is_null() && res.get(b"ColorSpace").is_none();
            let before = self.budget.used().0;
            let category = self.resource_category(res, b"ColorSpace");
            let dict = match self.doc.at(category, b"ColorSpace")? {
                Obj::Dict(d) => d,
                _ => Arc::default(),
            };
            let mut default = |name: &[u8]| -> Result<Option<ColorSpec>> {
                // Los Default* solo sustituyen a los dispositivos locales.
                if inherited {
                    return Ok(None);
                }
                let Some(o) = dict.get(name) else { return Ok(None) };
                let spec = read(self.doc, self.budget, &mut self.colors, o, &dict, 0)
                    .and_then(|spec| ColorSpace::budgeted(&spec, &Defaults::default(), self.budget));
                Ok(optional(spec)?.map(ColorSpec::Ready))
            };
            let defaults = Defaults {
                gray: default(b"DefaultGray")?,
                rgb: default(b"DefaultRGB")?,
                cmyk: default(b"DefaultCMYK")?,
            };
            let plain = defaults.gray.is_none() && defaults.rgb.is_none() && defaults.cmyk.is_none();
            if self.colors.scopes.len() >= MAX_SCOPES {
                self.colors.scopes.clear();
            }
            let scope = Scope {
                key: key.clone(),
                dict,
                defaults: Arc::new(defaults),
                plain,
                device: Default::default(),
                named: HashMap::new(),
            };
            self.colors.scopes.push(scope);
            self.kept += self.budget.used().0.saturating_sub(before);
        }
        self.colors.scopes.last_mut().ok_or(BAD)
    }

    /// ¿Se quedan los colores de dispositivo como están en `res`, sin /Default* que los sustituya?
    pub(crate) fn plain_colors(&mut self, res: &Dict) -> Result<bool> {
        Ok(self.scope(res)?.plain)
    }

    /// Espacio de dispositivo de `n` componentes, o el /Default* que lo sustituye en `res`.
    pub(crate) fn device_space(&mut self, n: usize, res: &Dict) -> Result<Space> {
        let scope = self.scope(res)?;
        let (slot, spec) = match n {
            1 => (0, ColorSpec::Gray),
            3 => (1, ColorSpec::Rgb),
            _ => (2, ColorSpec::Cmyk),
        };
        if let Some(s) = &scope.device[slot] {
            return Ok(s.clone());
        }
        let space = Space::Color(ColorSpace::new(&spec, &scope.defaults)?);
        scope.device[slot] = Some(space.clone());
        Ok(space)
    }

    /// Espacio descrito por `o`: un nombre, de dispositivo o de `res`, o una lista. Uno que no se entiende es
    /// `Space::Unknown`; solo es error pasarse de un límite de la página.
    pub(crate) fn space(&mut self, o: &Obj, res: &Dict) -> Result<Space> {
        self.lookup_space(o, res, true)
    }

    fn lookup_space(&mut self, o: &Obj, res: &Dict, short: bool) -> Result<Space> {
        let name = match o {
            Obj::Name(n) => match &n[..] {
                b"DeviceGray" => return self.device_space(1, res),
                b"G" if short => return self.device_space(1, res),
                b"DeviceRGB" => return self.device_space(3, res),
                b"RGB" if short => return self.device_space(3, res),
                b"DeviceCMYK" => return self.device_space(4, res),
                b"CMYK" if short => return self.device_space(4, res),
                b"Pattern" => return Ok(Space::Pattern(None)),
                _ => Some(n.clone()),
            },
            _ => None,
        };
        let (doc, budget) = (self.doc, self.budget);
        let scope = self.scope(res)?;
        if let Some(s) = name.as_ref().and_then(|n| scope.named.get(n)) {
            return Ok(s.clone());
        }
        // El objeto indirecto en el que acaba, si lo hay: el nombre, la entrada de recursos o el propio `o`.
        let o = match &name {
            Some(n) => scope.dict.get(n).unwrap_or(&Obj::Null).clone(),
            None => o.clone(),
        };
        let (id, plain, dict, defaults) =
            (o.as_ref().map(|r| r.num), scope.plain, scope.dict.clone(), scope.defaults.clone());
        let known = id.filter(|_| plain).and_then(|id| self.colors.objects.get(&id));
        let space = match known {
            Some(cs) => Space::Color(cs.clone()),
            None => {
                budget.work(1000)?;
                let mut build = || -> Result<Space> {
                    let o = doc.resolve(&o)?;
                    let mut make = |o: &Obj| {
                        ColorSpace::budgeted(&read(doc, budget, &mut self.colors, o, &dict, 0)?, &defaults, budget)
                    };
                    Ok(match o.as_array() {
                        _ if o.as_name() == Some(b"Pattern") => Space::Pattern(None),
                        Some([first, rest @ ..]) if doc.resolve(first)?.as_name() == Some(b"Pattern") => {
                            Space::Pattern(rest.first().map(make).transpose()?)
                        }
                        _ => Space::Color(make(&o)?),
                    })
                };
                // Lo que ocupan sus funciones y tablas se queda en `colors`: no se va con la cinta.
                let before = budget.used().0;
                let space = optional(build())?.unwrap_or(Space::Unknown);
                self.kept += budget.used().0.saturating_sub(before);
                space
            }
        };
        if let (Some(id), true, Space::Color(cs)) = (id, plain, &space) {
            if self.colors.objects.len() >= MAX_CACHED {
                self.colors.objects.clear();
            }
            self.colors.objects.insert(id, cs.clone());
        }
        if let Some(n) = name {
            let named = &mut self.scope(res)?.named;
            if named.len() >= MAX_CACHED {
                named.clear();
            }
            named.insert(n, space.clone());
        }
        Ok(space)
    }

    /// `g rg k`, `cs` y `sc scn`, y sus versiones de trazo.
    pub(crate) fn color_op(&mut self, op: &[u8], ops: &[Obj], res: &Dict) -> Result<()> {
        let (one, three, four): ([f64; 1], [f64; 3], [f64; 4]);
        let many: Vec<f64>;
        let (space, color): (_, Option<&[f64]>) = match op {
            b"cs" | b"CS" => match ops.last() {
                Some(o @ Obj::Name(_)) => (Some(self.lookup_space(o, res, false)?), None),
                _ => return Ok(()),
            },
            b"g" | b"G" => {
                let Some(c) = nums(ops) else { return Ok(()) };
                one = c;
                (Some(self.device_space(1, res)?), Some(&one))
            }
            b"rg" | b"RG" => {
                let Some(c) = nums(ops) else { return Ok(()) };
                three = c;
                (Some(self.device_space(3, res)?), Some(&three))
            }
            b"k" | b"K" => {
                let Some(c) = nums(ops) else { return Ok(()) };
                four = c;
                (Some(self.device_space(4, res)?), Some(&four))
            }
            _ => {
                many = ops.iter().filter_map(Obj::as_f64).collect();
                (None, Some(&many))
            }
        };
        let ink = if op[0].is_ascii_lowercase() { &mut self.gs.fill } else { &mut self.gs.stroke };
        if let Space::Color(cs) | Space::Pattern(Some(cs)) = space.as_ref().unwrap_or(&ink.space) {
            self.budget.work(cs.cost())?;
        }
        match (space, color) {
            // Con color detrás, el inicial no llega a verse: no se calcula.
            (Some(space), Some(c)) => {
                ink.space = space;
                ink.set(c);
            }
            (Some(space), None) => ink.set_space(space),
            (None, Some(c)) => ink.set(c),
            (None, None) => {}
        }
        Ok(())
    }
}

fn array<const N: usize>(v: &[f64]) -> Option<[f64; N]> {
    v.get(..N)?.try_into().ok()
}

/// Un objeto roto puede omitirse, el agotamiento del presupuesto no.
pub(crate) fn optional<T>(value: Result<T>) -> Result<Option<T>> {
    match value {
        Ok(v) => Ok(Some(v)),
        Err(e @ Error::Limit(_)) => Err(e),
        Err(_) => Ok(None),
    }
}

/// Unidades de `Budget` de un trabajo que tarda `ns` de reloj en un M1, a nanosegundo y medio cada una.
pub(crate) fn price(ns: u64) -> u64 {
    ns.saturating_mul(2) / 3
}

/// Lo que tarda en salir un byte de un filtro genérico, en nanosegundos: 0,3 si es todo ceros y uno o dos si se comprime
/// poco, pero entonces el fichero tiene que traerlos.
pub(crate) const INFLATE: u64 = 1;

/// Trabajo de leer `s` y deshacer sus filtros, que han dado `inflated` bytes: los de en medio no se ven en lo que sale.
pub(crate) fn reading(doc: &Doc, s: &gr_doc::Stream, inflated: u64) -> u64 {
    price(INFLATE * (doc.stream_raw(s).len() as u64 + inflated))
}

fn stream(doc: &Doc, budget: &Budget, o: &Obj, max: usize) -> Result<Vec<u8>> {
    let data = match o {
        Obj::Str(s) => std::borrow::Cow::Borrowed(&s[..]),
        Obj::Stream(s) => {
            let d = doc.stream(s, max)?;
            budget.work(reading(doc, s, d.inflated))?;
            d.data
        }
        _ => return Err(BAD),
    };
    budget.work(data.len() as u64)?;
    if data.len() > max {
        return Err(BAD);
    }
    Ok(data.into_owned())
}

/// Descripción de un espacio, con lo que lleve dentro. `named`: /ColorSpace de los recursos.
fn read(doc: &Doc, budget: &Budget, cache: &mut Colors, o: &Obj, named: &Dict, depth: usize) -> Result<ColorSpec> {
    if depth > MAX_NESTING {
        return Err(BAD);
    }
    let o = doc.resolve(o)?;
    if let Some(name) = o.as_name() {
        return Ok(match name {
            b"DeviceGray" | b"G" | b"CalGray" => ColorSpec::Gray,
            b"DeviceRGB" | b"RGB" | b"CalRGB" => ColorSpec::Rgb,
            b"DeviceCMYK" | b"CMYK" | b"CalCMYK" => ColorSpec::Cmyk,
            _ => return read(doc, budget, cache, named.get(name).ok_or(BAD)?, named, depth + 1),
        });
    }
    let a = o.as_array().ok_or(BAD)?;
    let at = |i: usize| doc.resolve(a.get(i).unwrap_or(&Obj::Null));
    let mut inner =
        |i: usize| Ok::<_, Error>(Box::new(read(doc, budget, cache, a.get(i).ok_or(BAD)?, named, depth + 1)?));
    let kind = at(0)?;
    let params = at(1)?;
    let numbers = |key: &[u8]| numbers(doc, params.as_dict().ok_or(BAD)?, key);
    let white = || array(&numbers(b"WhitePoint")?).ok_or(BAD);
    Ok(match kind.as_name().ok_or(BAD)? {
        b"CalGray" => {
            let gamma = doc.at(params.as_dict().ok_or(BAD)?, b"Gamma")?.as_f64().unwrap_or(1.0);
            ColorSpec::CalGray { white: white()?, gamma }
        }
        b"CalRGB" => ColorSpec::CalRgb {
            white: white()?,
            gamma: array(&numbers(b"Gamma")?).unwrap_or([1.0; 3]),
            matrix: array(&numbers(b"Matrix")?).unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
        },
        b"Lab" => ColorSpec::Lab {
            white: white()?,
            range: array(&numbers(b"Range")?).unwrap_or([-100.0, 100.0, -100.0, 100.0]),
        },
        b"ICCBased" => {
            let s = params.as_stream().ok_or(BAD)?;
            let id = s.id.num;
            let (n, cs) = if let Some(v) = cache.profiles.get(&id) {
                v.clone()
            } else {
                let profile = optional(stream(doc, budget, &params, MAX_PROFILE))?.unwrap_or_default();
                let n = match doc.at(&s.dict, b"N")?.as_int() {
                    Some(n @ (1 | 3 | 4)) => n as usize,
                    _ => match profile.get(16..20) {
                        Some(b"GRAY") => 1,
                        Some(b"RGB " | b"Lab ") => 3,
                        Some(b"CMYK") => 4,
                        _ => return Err(BAD),
                    },
                };
                let range = numbers(b"Range")?;
                budget.work(65536)?;
                let cs = optional(ColorSpace::icc(&profile, n, Some(&range), budget))?;
                budget.take(512)?;
                cache.profiles.insert(id, (n, cs.clone()));
                (n, cs)
            };
            if let Some(cs) = cs {
                return Ok(ColorSpec::Ready(cs));
            }
            let alternate = match s.dict.get(b"Alternate") {
                Some(o) => optional(read(doc, budget, cache, o, named, depth + 1))?.map(Box::new),
                None => None,
            };
            let range = Some(numbers(b"Range")?).filter(|r| !r.is_empty());
            ColorSpec::Icc { n, profile: Vec::new(), range, alternate }
        }
        b"Indexed" | b"I" => ColorSpec::Indexed {
            base: inner(1)?,
            hival: at(2)?.as_f64().ok_or(BAD)? as i64,
            table: stream(doc, budget, &at(3)?, MAX_TABLE)?,
        },
        b"Separation" => ColorSpec::Separation {
            name: params.as_name().ok_or(BAD)?.to_vec(),
            alternate: inner(2)?,
            tint: cache.function(doc, budget, a.get(3).ok_or(BAD)?)?,
        },
        b"DeviceN" => {
            let names = params.as_array().filter(|a| a.len() <= MAX_NUMBERS).ok_or(BAD)?.iter();
            ColorSpec::DeviceN {
                names: names.map(|n| Ok(doc.resolve(n)?.as_name().ok_or(BAD)?.to_vec())).collect::<Result<_>>()?,
                alternate: inner(2)?,
                tint: cache.function(doc, budget, a.get(3).ok_or(BAD)?)?,
            }
        }
        // Un nombre dentro de una lista de uno: `[/DeviceRGB]`.
        _ => *inner(0)?,
    })
}

impl Colors {
    pub(crate) fn function(&mut self, doc: &Doc, budget: &Budget, o: &Obj) -> Result<Function> {
        let id = o.as_ref().map(|r| r.num).or_else(|| o.as_stream().map(|s| s.id.num));
        if let Some(f) = id.and_then(|id| self.functions.get(&id)) {
            return Ok(f.clone());
        }
        let f = function(doc, budget, o)?;
        if let Some(id) = id {
            self.functions.insert(id, f.clone());
        }
        Ok(f)
    }
}

/// Función PDF (§7.10) lista para evaluar.
pub(crate) fn function(doc: &Doc, budget: &Budget, o: &Obj) -> Result<Function> {
    let temporary = Cell::new(0);
    let f = fn_spec(doc, budget, o, 0, &mut 0, &temporary, &mut [None; MAX_NESTING + 1])
        // Un tope de la función, y no de la página, solo la invalida a ella.
        .and_then(|spec| Function::parse(&spec).map_err(|_| BAD));
    budget.give(temporary.get());
    let f = f?;
    budget.take(f.bytes())?;
    budget.work(f.cost())?;
    optional(f.weigh(budget))?;
    Ok(f)
}

/// El único sitio que conoce `FnSpec`.
fn fn_spec(
    doc: &Doc,
    budget: &Budget,
    o: &Obj,
    depth: usize,
    count: &mut usize,
    temporary: &Cell<u64>,
    parents: &mut [Option<u32>],
) -> Result<FnSpec> {
    const BAD: Error = Error::Syntax("función");
    *count += 1;
    if depth > MAX_NESTING || *count > MAX_PIECES {
        return Err(BAD);
    }
    // Una pieza que se contiene es una función rota. No se ha agotado
    // el presupuesto de la página ni hay que desplegar sus demás ramas.
    let id = o.as_ref().map(|r| r.num);
    if id.is_some() && parents[..depth].contains(&id) {
        return Err(BAD);
    }
    parents[depth] = id;
    budget.work(price(1000))?;
    let o = doc.resolve(o)?;
    let d = o.as_dict().ok_or(BAD)?;
    // El doble de lo que ocupa cada lista, que está aquí y en la función que se hace con ella: cien mil piezas pueden citar
    // la misma, y cada una guarda su copia.
    let list = |key: &[u8], max: usize| -> Result<Vec<f64>> {
        let v = first_numbers(doc, d, key, max)?;
        let n = v.len() as u64;
        budget.work(price(20 * n))?;
        budget.take(16 * n)?;
        temporary.set(temporary.get() + 16 * n);
        Ok(v)
    };
    let numbers = |key: &[u8]| list(key, MAX_NUMBERS);
    let pairs = |key: &[u8]| Ok::<_, Error>(numbers(key)?.as_chunks::<2>().0.to_vec());
    let data = || -> Result<Vec<u8>> {
        let v = stream(doc, budget, &o, MAX_SAMPLES)?;
        let bytes = v.capacity() as u64;
        budget.take(bytes)?;
        temporary.set(temporary.get() + bytes);
        Ok(v)
    };
    let (domain, range) = (pairs(b"Domain")?, pairs(b"Range")?);
    Ok(match doc.at(d, b"FunctionType")?.as_int().ok_or(BAD)? {
        0 => FnSpec::Sampled {
            domain,
            range,
            size: match doc.at(d, b"Size")? {
                Obj::Int(n) => vec![n as u32], // a veces sin lista
                _ => numbers(b"Size")?.iter().map(|&v| v as u32).collect(),
            },
            bits: doc.at(d, b"BitsPerSample")?.as_int().and_then(|v| u8::try_from(v).ok()).ok_or(BAD)?,
            encode: pairs(b"Encode")?,
            decode: pairs(b"Decode")?,
            samples: data()?,
        },
        2 => FnSpec::Exponential {
            domain,
            range,
            c0: numbers(b"C0")?,
            c1: numbers(b"C1")?,
            n: doc.at(d, b"N")?.as_f64().ok_or(BAD)?,
        },
        3 => {
            let parts = doc.at(d, b"Functions")?;
            let mut functions = Vec::new();
            for f in parts.as_array().ok_or(BAD)? {
                functions.push(fn_spec(doc, budget, f, depth + 1, count, temporary, parents)?);
            }
            // Un número por pieza y dos por pieza. Con más tampoco valen, así que basta con ver que sobran.
            let (bounds, encode) = (list(b"Bounds", functions.len())?, list(b"Encode", 2 * functions.len())?);
            FnSpec::Stitching { domain, range, functions, bounds, encode: encode.as_chunks::<2>().0.to_vec() }
        }
        4 => FnSpec::PostScript { domain, range, code: data()? },
        _ => return Err(BAD),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gr_base::Matrix;

    fn document(resources: &str, objects: &str) -> Doc {
        Doc::from_bytes(
            format!(
                "%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 10 10] /Resources << {resources} >> >> endobj
{objects}
trailer << /Root 1 0 R >>
%%EOF"
            )
            .into_bytes(),
        )
        .unwrap()
    }

    #[test]
    fn shares_samples_and_propagates_limits() {
        let doc = document(
            "/ColorSpace << /A [/Separation /A /DeviceGray 4 0 R] /B [/Separation /B /DeviceGray 4 0 R] >>",
            "4 0 obj << /FunctionType 0 /Domain [0 1] /Range [0 1] /Size [2] /BitsPerSample 8 /Length 2 >> stream\nAB\nendstream\nendobj",
        );
        let page = doc.page(0).unwrap();
        let res = page.resources.as_dict().unwrap();
        let budget = Budget::new(4096, 10000);
        let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
        it.color_op(b"cs", &[Obj::name(b"A")], res).unwrap();
        let bytes = budget.used().0;
        assert!(bytes > 0);
        // Se queda al empezar otra época: no es de la cinta.
        assert_eq!(it.on_tape(), 0);
        it.color_op(b"cs", &[Obj::name(b"B")], res).unwrap();
        assert_eq!(budget.used().0, bytes);
        budget.work(9999 - budget.used().1).unwrap();
        assert!(matches!(it.color_op(b"scn", &[Obj::Int(1)], res), Err(Error::Limit(_))));
        let tiny = Budget::new(1, 10000);
        let mut it = Interp::new(&doc, &tiny, Matrix::IDENTITY);
        assert!(matches!(it.space(&Obj::name(b"A"), res), Err(Error::Limit(_))));
    }

    /// Un tope de una función la invalida a ella, no a la página, y de una lista absurda no se lee más que lo que puede
    /// valer.
    #[test]
    fn absurd_functions_are_only_lost() {
        let nested = (4..70).map(|i| {
            let next =
                if i < 69 { format!("{} 0 R", i + 1) } else { "<< /FunctionType 2 /Domain [0 1] /N 1 >>".into() };
            format!(
                "{i} 0 obj << /FunctionType 3 /Domain [0 1] /Bounds [] /Encode [0 1] /Functions [{next}] >> endobj\n"
            )
        });
        let long = format!("70 0 obj << /FunctionType 2 /Domain [0 1] /N 1 /C0 [{}] >> endobj", "0 ".repeat(100_000));
        let doc = document("", &(nested.collect::<String>() + &long));
        for (n, room) in [(4, 1 << 20), (70, 100_000)] {
            let budget = Budget::new(room, 1 << 20);
            let lost = function(&doc, &budget, &Obj::Ref(gr_doc::Ref { num: n, r#gen: 0 }));
            assert!(matches!(lost, Err(Error::Syntax(_))), "{n}: {:?}", lost.err());
        }
    }

    #[test]
    fn short_names_are_resources_for_cs() {
        let doc = document("/ColorSpace << /G /DeviceRGB >>", "");
        let page = doc.page(0).unwrap();
        let res = page.resources.as_dict().unwrap();
        let budget = Budget::new(4096, 10000);
        let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
        it.color_op(b"cs", &[Obj::name(b"G")], res).unwrap();
        assert_eq!(it.gs.fill.space.rgb(&[1., 0., 0.]), Some([1., 0., 0.]));
        assert_eq!(it.space(&Obj::name(b"G"), res).unwrap().rgb(&[1.]), Some([1.; 3]));
    }

    #[test]
    fn only_missing_categories_fall_back() {
        let doc = document(
            "/ColorSpace << /Spot /DeviceRGB /DefaultGray [/CalGray << /WhitePoint [1 1 1] /Gamma 2 >>] >> /Font << /F 5 >>",
            "",
        );
        let page = doc.page(0).unwrap();
        let res = page.resources.as_dict().unwrap();
        let budget = Budget::new(10000, 10000);
        let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
        it.page(&Obj::Null, res).unwrap();
        let empty = Dict::default();
        let name = Obj::name(b"Spot");
        assert!(matches!(it.space(&name, &empty).unwrap(), Space::Color(_)));
        assert_eq!(it.resource(&empty, b"Font", &[Obj::name(b"F")]).unwrap(), Some(Obj::Int(5)));
        let local = Dict::from_pairs(vec![(b"ColorSpace"[..].into(), Obj::Dict(Arc::default()))]);
        assert!(matches!(it.space(&name, &local).unwrap(), Space::Unknown));
        assert_eq!(it.space(&Obj::name(b"DeviceGray"), &empty).unwrap().rgb(&[0.5]), Some([0.5; 3]));
    }
}
