//! Sombreados: operador `sh` y patrones de tipo 2 (§8.7.4), de los objetos del fichero a `gr_paint`.
use crate::color::{Ink, Space, reading};
use crate::group::numbers;
use crate::interp::{Interp, upright};
use crate::tape::{Blend, Order, Shape};
use gr_base::{Error, FillRule, IRect, Matrix, Paint, Path, Rect, Result};
use gr_doc::{Dict, Obj};
use gr_paint::{Geometry, Look, Mesh, MeshKind, MeshSpec, Shading};
use std::collections::HashMap;
use std::sync::Arc;

/// Datos de una malla, descomprimidos.
const MAX_MESH: usize = 512 << 20;
/// Antepasados de un recorte que se miran para saber qué parte de la página se ve: con menos, la caja sale
/// mayor de lo justo, nunca menor.
const MAX_CLIPS: usize = 64;
/// Patrones recordados, y lo que ocupan sus mallas ya dibujadas.
const MAX_CACHED: usize = 256;
const MAX_BYTES: u64 = 64 << 20;
/// Dónde puede caer algo que no se dibuja sobre la página, sino en una celda.
const FAR: i32 = 1 << 14;

const BAD: Error = Error::Syntax("sombreado");

/// Patrón, como objeto, y espacio en el que se usa.
type Key = (u32, [u64; 6], [i32; 4]);

/// Lo que recuerdan sombreados e imágenes.
#[derive(Default)]
pub(crate) struct Shadings {
    /// Caja, tamaño en píxeles antes del redondeo y giro de la página.
    pub page: Option<(Rect, (f64, f64), u16)>,
    patterns: HashMap<Key, Arc<dyn Paint>>,
    /// Lo que se ha cobrado por ellos: siguen ahí al empezar otra época.
    bytes: u64,
}

pub(crate) fn matrix(v: &[f64]) -> Option<Matrix> {
    match *v {
        [a, b, c, d, e, f] if v.iter().all(|v| v.is_finite()) => Some(Matrix::new(a, b, c, d, e, f)),
        _ => None,
    }
}

impl Interp<'_> {
    /// §11.6.7: el sombreado ve el fondo. Al grupo no aislado se le aplican
    /// después la opacidad, la máscara y el modo de la figura.
    pub(crate) fn put_ink(&mut self, mut order: Order) -> Result<()> {
        let ink = if matches!(order.shape, Shape::Stroke(_)) { &self.gs.stroke } else { &self.gs.fill };
        let mut group = None;
        order.tints = ink.tints;
        if let Some(inner) = &ink.shading {
            let outer = std::mem::replace(&mut order.blend, inner.clone());
            if !outer.plain() || self.fx.knockout {
                group = Some(self.begin_group(false, false, outer)?);
            }
        }
        self.tape.orders.push(order);
        self.end_group(group);
        Ok(())
    }

    /// Píxeles que deja ver el recorte vigente.
    pub(crate) fn visible(&self) -> IRect {
        let mut seen = self.fx.page.map_or(IRect::new(-FAR, -FAR, FAR, FAR), |p| {
            IRect::new(p.x0.floor() as i32, p.y0.floor() as i32, p.x1.ceil() as i32, p.y1.ceil() as i32)
        });
        let mut at = self.gs.clip;
        for _ in 0..MAX_CLIPS {
            let Some(c) = at.and_then(|i| self.tape.clips.get(i as usize)) else { break };
            seen = c.bounds.pixels(seen);
            at = c.parent;
        }
        seen
    }

    /// Pinta `path` con `paint` y la opacidad y el modo de los rellenos. `inked`: `paint` lleva la tinta vigente.
    pub(crate) fn fill_with(
        &mut self,
        mut path: Path,
        mut ctm: Matrix,
        paint: Arc<dyn Paint>,
        inked: bool,
    ) -> Result<()> {
        if self.layers_hidden() {
            return Ok(());
        }
        // Con su trazado y su pintura, que son de cada orden.
        self.budget.take(size_of::<Order>() as u64 + 256)?;
        let mut clip = self.gs.clip;
        if clip.is_some() {
            let area = path.bounds().transform(&ctm);
            let left;
            (left, clip) = self.cutting(area, upright(&path, &ctm));
            self.open_clips(area, clip);
            if left != area {
                (path, ctm) = (Path::new(), Matrix::IDENTITY);
                path.rect(left.x0, left.y0, left.x1 - left.x0, left.y1 - left.y0);
            }
        }
        let gs = &self.gs;
        let order = Order {
            tints: None,
            path: Arc::new(path),
            shape: Shape::Fill(FillRule::NonZero),
            ctm,
            paint,
            blend: Blend {
                mode: gs.blend,
                alpha: gs.alpha_fill,
                shape_alpha: gs.alpha_is_shape,
                smask: gs.smask.clone(),
            },
            clip,
        };
        if inked && gs.fill.shading.is_some() {
            return self.put_ink(order);
        }
        self.tape.orders.push(order);
        Ok(())
    }

    /// `sh`: el sombreado en todo el recorte vigente. Uno roto no pinta nada.
    pub(crate) fn shade_op(&mut self, ops: &[Obj], res: &Dict) -> Result<()> {
        let Some(o) = self.resource(res, b"Shading", ops)? else { return Ok(()) };
        let area = self.visible();
        if area.is_empty() {
            return Ok(());
        }
        self.no_dots()?;
        let clip = self.gs.clip;
        // /BBox recorta con su cobertura, como cualquier trazado.
        if let Some(&[x0, y0, x1, y1]) = o.as_dict().map(|d| numbers(self.doc, d, b"BBox")).transpose()?.as_deref() {
            let mut p = Path::new();
            p.rect(x0, y0, x1 - x0, y1 - y0);
            self.push_clip(Arc::new(p), FillRule::NonZero)?;
        }
        if let Some(paint) = self.shading(&o, res, &self.gs.ctm.clone(), area, false)? {
            let mut p = Path::new();
            p.rect(area.x0 as f64, area.y0 as f64, area.width() as f64, area.height() as f64);
            self.fill_with(p, Matrix::IDENTITY, paint, false)?;
        }
        self.gs.clip = clip;
        Ok(())
    }

    /// `scn`/`SCN` con el nombre de un patrón de tipo 2: queda como tinta y devuelve `true`.
    pub(crate) fn shading_pattern(&mut self, op: &[u8], ops: &[Obj], res: &Dict) -> Result<bool> {
        let Some(Obj::Name(name)) = ops.last() else { return Ok(false) };
        let Obj::Dict(patterns) = self.doc.at(self.resource_category(res, b"Pattern"), b"Pattern")? else {
            return Ok(false);
        };
        let Some(entry) = patterns.get(name) else { return Ok(false) };
        let Obj::Dict(d) = self.doc.resolve(entry)? else { return Ok(false) };
        if self.doc.at(&d, b"PatternType")?.as_int() != Some(2) {
            return Ok(false);
        }
        self.no_dots()?;
        let home = self.gs.home;
        // La textura trae su propia caja en fx.page. Al repetir la celda
        // directamente, su /BBox viaja en el recorte de cada copia.
        let clip = self.gs.clip;
        if !self.fx.tiled {
            self.gs.clip = None;
        }
        let area = self.visible();
        self.gs.clip = clip;
        let key = entry.as_ref().map(|r| {
            (
                r.num,
                [home.a, home.b, home.c, home.d, home.e, home.f].map(f64::to_bits),
                [area.x0, area.y0, area.x1, area.y1],
            )
        });
        let m = matrix(&numbers(self.doc, &d, b"Matrix")?).unwrap_or(Matrix::IDENTITY).then(&home);
        let paint = match key.and_then(|k| self.shadings.patterns.get(&k)) {
            Some(p) => p.clone(),
            None => {
                let o = self.doc.at(&d, b"Shading")?;
                let before = self.on_tape();
                let Some(paint) = self.shading(&o, res, &m, area, true)? else { return Ok(false) };
                if let Some(k) = key {
                    let bytes = self.on_tape().saturating_sub(before);
                    if self.shadings.patterns.len() >= MAX_CACHED || self.shadings.bytes + bytes > MAX_BYTES {
                        self.shadings.patterns.clear();
                        // Los que use la cinta se van con ella.
                        self.kept -= std::mem::take(&mut self.shadings.bytes);
                    }
                    self.kept += bytes;
                    self.shadings.bytes += bytes;
                    self.shadings.patterns.insert(k, paint.clone());
                }
                paint
            }
        };
        let mut inner = Blend::NORMAL;
        if let Some(g) = self.doc.at(&d, b"ExtGState")?.as_dict() {
            let at = |k: &[u8]| self.doc.at(g, k);
            inner.alpha = at(b"ca")?.as_f64().unwrap_or(1.).clamp(0., 1.) as f32;
            inner.shape_alpha = at(b"AIS")?.as_bool().unwrap_or(false);
            inner.mode = self.blend_modes(&at(b"BM")?)?;
            let mask = at(b"SMask")?;
            let saved = std::mem::replace(&mut self.gs.ctm, m);
            let soft = self.soft_mask(&mask);
            self.gs.ctm = saved;
            inner.smask = soft?;
        }
        let shading = (!inner.plain()).then_some(inner);
        let ink = if op[0] == b's' { &mut self.gs.fill } else { &mut self.gs.stroke };
        *ink = Ink { paint, shading, tints: None, ..ink.clone() };
        Ok(true)
    }

    /// Pintura de un diccionario de sombreado, con `m` de su espacio a píxeles. `None` si está roto.
    fn shading(
        &mut self,
        o: &Obj,
        res: &Dict,
        m: &Matrix,
        area: IRect,
        pattern: bool,
    ) -> Result<Option<Arc<dyn Paint>>> {
        self.budget.work(100)?;
        let Some(d) = o.as_dict() else { return Ok(None) };
        let Space::Color(space) = self.space(d.get(b"ColorSpace").unwrap_or(&Obj::Null), res)? else {
            return Ok(None);
        };
        if !space.marks() {
            return Ok(None);
        }
        match self.build_shading(o, d, space, m, area, pattern) {
            Ok(p) => Ok(Some(p)),
            Err(e @ Error::Limit(_)) => Err(e),
            Err(_) => Ok(None),
        }
    }

    fn build_shading(
        &mut self,
        o: &Obj,
        d: &Dict,
        space: gr_paint::ColorSpace,
        m: &Matrix,
        area: IRect,
        pattern: bool,
    ) -> Result<Arc<dyn Paint>> {
        let doc = self.doc;
        let numbers = |key: &[u8]| numbers(doc, d, key);
        let int = |key: &[u8]| doc.at(d, key).map(|v| v.as_f64().unwrap_or(0.0) as i64);
        let shading_type = int(b"ShadingType")?;
        let inputs = if shading_type == 1 { 2 } else { 1 };
        let raw = d.get(b"Function").unwrap_or(&Obj::Null);
        // Rechazar dominios incompatibles antes de reservar las muestras.
        let mut function = |o: &Obj| {
            let f = doc.resolve(o)?;
            let domain = doc.at(f.as_dict().ok_or(BAD)?, b"Domain")?;
            if !domain.as_array().is_some_and(|a| a.len() == 2 * inputs) {
                return Err(BAD);
            }
            self.colors.function(doc, self.budget, o)
        };
        let before = self.budget.used().0;
        let functions = match doc.resolve(raw)? {
            Obj::Null => Vec::new(),
            Obj::Array(a) if a.len() <= 32 => a.iter().map(function).collect::<Result<_>>()?,
            _ => vec![function(raw)?],
        };
        // Se quedan en `colors`: no se van con la cinta.
        self.kept += self.budget.used().0.saturating_sub(before);
        let background = Some(numbers(b"Background")?).filter(|b| pattern && b.len() == space.comps());
        // Con `sh` la caja ya va en el recorte.
        let bbox = match numbers(b"BBox")?[..] {
            [a, b, c, d] if pattern => Some(Rect { x0: a.min(c), y0: b.min(d), x1: a.max(c), y1: b.max(d) }),
            _ => None,
        };
        let look = Look { space, functions, background, bbox };
        let domain = || Ok::<_, Error>(numbers(b"Domain")?.try_into().unwrap_or([0.0, 1.0]));
        let extend = || -> Result<[bool; 2]> {
            let e = doc.at(d, b"Extend")?;
            let at = |i: usize| -> Result<bool> {
                let o = e.as_array().and_then(|a| a.get(i)).unwrap_or(&Obj::Null);
                Ok(doc.resolve(o)?.as_bool().unwrap_or(false))
            };
            Ok([at(0)?, at(1)?])
        };
        let geometry = match shading_type {
            1 => Geometry::Function {
                domain: numbers(b"Domain")?.try_into().unwrap_or([0.0, 1.0, 0.0, 1.0]),
                matrix: matrix(&numbers(b"Matrix")?).unwrap_or(Matrix::IDENTITY),
            },
            2 => Geometry::Axial {
                coords: numbers(b"Coords")?.try_into().map_err(|_| BAD)?,
                domain: domain()?,
                extend: extend()?,
            },
            3 => Geometry::Radial {
                coords: numbers(b"Coords")?.try_into().map_err(|_| BAD)?,
                domain: domain()?,
                extend: extend()?,
            },
            kind @ 4..=7 => {
                let bits = |key: &[u8]| Ok::<_, Error>(u8::try_from(int(key)?).unwrap_or(0));
                let kind = match kind {
                    4 => MeshKind::Free { flag_bits: bits(b"BitsPerFlag")? },
                    5 => MeshKind::Lattice { columns: usize::try_from(int(b"VerticesPerRow")?).unwrap_or(0) },
                    6 => MeshKind::Coons { flag_bits: bits(b"BitsPerFlag")? },
                    _ => MeshKind::Tensor { flag_bits: bits(b"BitsPerFlag")? },
                };
                let s = o.as_stream().ok_or(BAD)?;
                let data = doc.stream(s, MAX_MESH)?;
                self.budget.work(reading(doc, s, data.inflated))?;
                let data = data.data.into_owned();
                let len = data.len() as u64;
                self.budget.work(len)?;
                let spec = MeshSpec {
                    kind,
                    coord_bits: bits(b"BitsPerCoordinate")?,
                    comp_bits: bits(b"BitsPerComponent")?,
                    decode: numbers(b"Decode")?,
                    data,
                };
                // Los datos y el índice se van al acabar de dibujarla.
                self.budget.take(len)?;
                let mesh =
                    Mesh::new(&look, spec, &Matrix::IDENTITY, m, self.budget).inspect_err(|_| self.budget.give(len))?;
                let area = mesh.bounds().intersect(area);
                let pixels = (area.width() as u64).saturating_mul(area.height() as u64);
                // Un solo punto de la función cuesta como 32 repartidos entre los hilos.
                self.budget.work(mesh.cost().saturating_mul(pixels.max(32)).div_ceil(8).saturating_add(pixels))?;
                let size = pixels.saturating_mul(8);
                self.budget.take(size)?;
                let paint = mesh.raster(area, self.budget);
                self.budget.give(len + mesh.held() + if paint.is_err() { size } else { 0 });
                return Ok(Arc::new(paint?));
            }
            _ => return Err(BAD),
        };
        let mut shading = Shading::new(&look, &geometry, &Matrix::IDENTITY, m)?;
        if *m == self.base
            && let Some((bbox, pixels, rotate)) = self.shadings.page
        {
            shading.on_page(bbox, pixels, rotate);
        }
        self.budget.take(shading.bytes())?;
        // Un solo punto de la función cuesta como 32 repartidos entre los hilos.
        self.budget.work(shading.cost().saturating_mul(8))?;
        Ok(Arc::new(shading))
    }
}

/// Un sombreado de un píxel cuesta lo que un lote entero de su función, y retiene sus tramos; el de una malla cuesta además
/// la caja que ocupa.
#[test]
fn tiny_shadings_pay_for_their_function() {
    let mesh = |to: &str, function: &str| {
        let data = format!("00 0000 0000 00 00 {to} 0000 80 00 {to} {to} FF>");
        format!(
            "<</ShadingType 4/ColorSpace/DeviceGray/BitsPerCoordinate 16/BitsPerComponent 8/BitsPerFlag 8\
             /Decode[0 100 0 100 0 1]{function}/Filter/AHx/Length {}>>stream\n{data}\nendstream",
            data.len()
        )
    };
    let code = format!("{{ {} }}", "0.5 add 2 mul sin abs ".repeat(300));
    let objs = [
        format!("<</FunctionType 4/Domain[0 1]/Range[0 1]/Length {}>>stream\n{code}\nendstream", code.len()),
        "<</ShadingType 2/ColorSpace/DeviceGray/Coords[0 0 9 9]/BBox[0 0 .5 .5]/Function 3 0 R>>".into(),
        mesh("0200", "/Function 3 0 R"),
        mesh("0200", ""),
        mesh("FFFF", ""),
        "<</Shading<</A 4 0 R/B 5 0 R/C 6 0 R/D 7 0 R/E 9 0 R>>>>".into(),
        "<</ShadingType 2/ColorSpace/DeviceGray/Coords[0 0 9 9]/Domain[0 .5]/BBox[0 0 .5 .5]/Function 3 0 R>>".into(),
    ];
    let mut pdf = String::from(
        "%PDF-1.7\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj 2 0 obj<</Type/Pages/Kids[]/Count 0>>endobj ",
    );
    for (i, o) in objs.iter().enumerate() {
        pdf += &format!("{} 0 obj{o} endobj ", i + 3);
    }
    let doc = gr_doc::Doc::from_bytes((pdf + "trailer<</Root 1 0 R>>").into_bytes()).unwrap();
    let res = doc.resolve(&Obj::Ref(gr_doc::Ref { num: 8, r#gen: 0 })).unwrap();
    let cost = |name: &str| {
        let budget = gr_base::Budget::new(1 << 30, 1 << 40);
        let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
        it.fx.page = Some(Rect { x0: 0.0, y0: 0.0, x1: 100.0, y1: 100.0 });
        it.raw(format!("/{name} sh /A sh").as_bytes(), res.as_dict().unwrap()).unwrap();
        let first = budget.used();
        it.raw(format!("/{name} sh").as_bytes(), res.as_dict().unwrap()).unwrap();
        (budget.used().0 - first.0, budget.used().1 - first.1)
    };
    let [axial, mesh, plain, wide, other] = ["A", "B", "C", "D", "E"].map(cost);
    // 1.800 instrucciones, y las de `sin` valen por diez: unas 1.800 unidades por punto, y entre ocho hilos.
    assert!(axial.1 > 4 * 1500 && mesh.1 - plain.1 > 4 * 1500, "{axial:?} {mesh:?} {plain:?}");
    assert!(wide.1 - plain.1 > 10_000 * 3 / 2, "{plain:?} {wide:?}");
    // Los tramos se pagan si no son los del anterior.
    assert!(axial.0 < 4096 && other.0 > 1024 * 28, "{axial:?} {other:?}");
}
