//! Grupos de transparencia vistos desde el intérprete (§11.4 y §11.6.6): cuándo se abren, con qué estado y
//! cuándo se pueden ahorrar. En la cinta son marcas alrededor de sus órdenes (`tape::Mark`).
use crate::color::reading;
use crate::interp::Interp;
use crate::state::GState;
use crate::tape::{Blend, Group, Mark, Tape};
use gr_base::{Budget, Error, FillRule, IRect, Matrix, Path, Point, Rect, Result, Seg};
use gr_comp::Mode;
use gr_doc::{Dict, Doc, Obj, Ref, Stream};
use std::collections::HashMap;
use std::sync::Arc;

/// Números que se leen de una lista: ninguna de las que pasan por aquí puede tener más de 128 (un intervalo por cada una
/// de las 64 entradas de una función), y la que se pase sigue teniendo un largo que no vale.
pub(crate) const MAX_NUMBERS: usize = 256;

/// Lista de números de un diccionario, con sus piezas indirectas resueltas; lo que no lo sea, NaN.
pub(crate) fn numbers(doc: &Doc, d: &Dict, key: &[u8]) -> Result<Vec<f64>> {
    first_numbers(doc, d, key, MAX_NUMBERS)
}

/// Como [`numbers`], con otro tope.
pub(crate) fn first_numbers(doc: &Doc, d: &Dict, key: &[u8], max: usize) -> Result<Vec<f64>> {
    let a = doc.at(d, key)?;
    a.as_array().unwrap_or(&[]).iter().take(max).map(|o| Ok(doc.resolve(o)?.as_f64().unwrap_or(f64::NAN))).collect()
}

/// ¿Es `path` un rectángulo de lados paralelos a los ejes?
pub(crate) fn rectangle(path: &Path, b: &Rect) -> bool {
    let n = path.len();
    let corner = |p: Point| (p.x == b.x0 || p.x == b.x1) && (p.y == b.y0 || p.y == b.y1);
    // Cuatro lados: cada uno cambia una sola coordenada, y no la misma que el anterior, que sería volver atrás.
    let (mut last, mut side) = (None, None);
    n >= 4
        && path.segs().enumerate().all(|(i, s)| match s {
            Seg::Move(p) => i == 0 && last.replace(p).is_none() && corner(p),
            Seg::Line(p) => {
                let q = last.replace(p).unwrap_or(p);
                (p.x == q.x) != (p.y == q.y) && side.replace(p.x == q.x) != Some(p.x == q.x) && corner(p) && i < 5
            }
            Seg::Curve(..) => false,
            Seg::Close => i + 1 == n && i >= 4,
        })
}

/// ¿Es `path` un rectángulo que tapa `area` entera? Recortar con él no cambia nada, y cincuenta celdas
/// enormes una dentro de otra son cien recortes así.
pub(crate) fn covers(path: &Path, ctm: &Matrix, area: IRect) -> bool {
    let b = path.bounds();
    let Some(inv) = ctm.invert().filter(|_| rectangle(path, &b)) else { return false };
    let r = Rect { x0: area.x0 as f64, y0: area.y0 as f64, x1: area.x1 as f64, y1: area.y1 as f64 }.transform(&inv);
    r.x0 >= b.x0 && r.y0 >= b.y0 && r.x1 <= b.x1 && r.y1 <= b.y1
}

/// Flujo del mosaico, espacio en que se instala y, sin color propio, el que le toca.
type TilingKey = (u32, [u64; 6], Option<[u32; 3]>);
/// Textura de un periodo: flujo, lados, color y si es la de su forma.
pub(crate) type PeriodKey = (u32, usize, usize, Option<[u32; 3]>, bool);
/// Las texturas de una celda y el modo con que se funde cada una.
pub(crate) type Layers = Vec<(Arc<crate::texture::Texture>, Blend)>;
/// Dentro de cuántas máscaras suaves puede estar la de una máscara: dibujarlas es recursivo.
pub(crate) const MAX_MASKS: usize = 32;
/// Hasta dónde se mira alrededor de una textura.
const FAR: f64 = 65536.0;

/// Órdenes y marcas de un grupo no aislado que se miran para saber si depende de lo que tiene debajo.
const MAX_LOOK: usize = 4096;
/// Contenido de un formulario que se guarda decodificado desde su segundo uso, y cuánto en total.
const CACHED_CONTENT: usize = 1 << 20;
const MAX_CACHED: usize = 64 << 20;

/// Lo que un formulario dice de sí mismo, leído una vez: lo comparten todos sus `Do`.
#[derive(Default)]
pub(crate) struct Head {
    /// Sus /Resources, o nulo si usa los de quien lo invoca.
    pub(crate) res: Obj,
    pub(crate) matrix: Option<Matrix>,
    /// /BBox como trazado de recorte.
    pub(crate) bbox: Option<Arc<Path>>,
    /// El contenido decodificado, si se usa más de una vez y cabe.
    pub(crate) content: Option<Arc<[u8]>>,
}

/// Lo que este carril necesita recordar mientras se interpreta.
#[derive(Default)]
pub(crate) struct Fx {
    /// La capa en la que se está pintando es de un grupo knockout: ahí cada orden es un elemento, así
    /// que ningún grupo hijo puede deshacerse en sus órdenes.
    pub(crate) knockout: bool,
    /// Y la de alguno de los de fuera: véase [`Interp::shaped`].
    pub(crate) shaped: bool,
    /// Máscaras suaves ya interpretadas, por diccionario (que retiene cada una) y CTM, y lo que se cobró por la cinta de
    /// cada una.
    pub(crate) masks: HashMap<(usize, [u64; 6]), (Arc<crate::state::SoftMask>, u64)>,
    /// Lo que ocupan todas, y las que han pasado de una época a otra, que va en `Interp::kept`.
    pub(crate) masked: u64,
    pub(crate) held: u64,
    /// Máscaras que se están interpretando, una dentro de otra.
    pub(crate) masking: usize,
    /// Mosaicos ya vistos, por flujo, espacio en el que se usan y color (los que no traen el suyo).
    pub(crate) tilings: HashMap<TilingKey, Arc<crate::tile::Tiling>>,
    /// `None`: la forma es la alfa de la pintura, o no cabe.
    pub(crate) periods: HashMap<PeriodKey, Option<Arc<crate::texture::Texture>>>,
    /// Las de celdas con modos de fusión, por figuras.
    pub(crate) layers: HashMap<PeriodKey, Option<Arc<Layers>>>,
    /// Lo que llevan gastado las que pasan de una.
    pub(crate) extra: u64,
    pub(crate) dots: crate::tile::dots::State,
    /// Se está ejecutando la celda de un mosaico en su casilla, y cuántas van dentro de otra.
    pub(crate) tiled: bool,
    pub(crate) nested: usize,
    /// Se está interpretando una textura: un píxel de aquí es una muestra de ella.
    pub(crate) inside: bool,
    /// Lo que se sabe del árbol de formularios que se está ejecutando (nested.rs).
    pub(crate) plan: Option<Arc<crate::nested::Plan>>,
    /// Una muestra de esta textura es un punto, que se funde sin promediar nada antes: el trabajo del que se paga.
    pub(crate) points: Option<Arc<Budget>>,
    pub(crate) nest: crate::nested::Cache,
    pub(crate) shared: Arc<crate::tile::Shared>,
    /// Mosaicos de la página que se dibujan por franjas.
    pub(crate) strips: usize,
    /// Se está interpretando la celda de un mosaico sin color propio: los operadores de color no cuentan.
    pub(crate) uncolored: bool,
    /// La página en píxeles, para no contar lo que no se va a ver.
    pub(crate) page: Option<Rect>,
    /// Formularios ya vistos y si ya se intentó guardar su contenido.
    pub(crate) forms: HashMap<Ref, (Arc<Head>, bool)>,
    cached: usize,
}

/// Un grupo abierto: dónde está su marca y qué había antes.
pub(crate) struct Open {
    mark: usize,
    pub(crate) orders: usize,
    /// Época de la cinta en la que está la marca.
    epoch: u32,
    /// Necesita capa pase lo que pase dentro.
    forced: bool,
    cmyk: bool,
    isolated: bool,
    /// `Fx::knockout` y `Fx::shaped` de fuera.
    outer: (bool, bool),
}

impl Blend {
    /// Devolver un grupo con este estado es pintar encima sin más.
    pub(crate) fn plain(&self) -> bool {
        self.mode == Mode::Normal && self.alpha >= 1.0 && self.smask.is_none()
    }

    pub(crate) const NORMAL: Blend = Blend { mode: Mode::Normal, alpha: 1.0, shape_alpha: false, smask: None };
}

impl Interp<'_> {
    /// La cabecera de un formulario. La primera vez se lee su diccionario; la segunda, además, se guarda
    /// su contenido decodificado: 25.000 `Do` del mismo no lo inflan 25.000 veces.
    pub(crate) fn head(&mut self, s: &Stream) -> Result<Arc<Head>> {
        match self.fx.forms.get_mut(&s.id) {
            Some((head, true)) => Ok(head.clone()),
            Some((head, tried)) => {
                *tried = true;
                let data = self.doc.stream(s, CACHED_CONTENT + 1)?;
                self.budget.work(reading(self.doc, s, data.inflated))?;
                let n = data.data.len();
                if data.codec.is_none() && data.complete && n <= CACHED_CONTENT && self.fx.cached + n <= MAX_CACHED {
                    self.budget.take(n as u64)?;
                    self.kept += n as u64;
                    self.fx.cached += n;
                    let content = Some(Arc::from(&*data.data));
                    *head =
                        Arc::new(Head { res: head.res.clone(), matrix: head.matrix, bbox: head.bbox.clone(), content });
                }
                Ok(head.clone())
            }
            None => {
                self.keep(size_of::<Head>() as u64 + 256)?;
                let finite =
                    |key: &[u8]| numbers(self.doc, &s.dict, key).map(|v| v.iter().all(|n| n.is_finite()).then_some(v));
                let matrix =
                    finite(b"Matrix")?.and_then(|v| <[f64; 6]>::try_from(v.get(v.len().wrapping_sub(6)..)?).ok());
                let bbox = finite(b"BBox")?.and_then(|v| <[f64; 4]>::try_from(v.get(v.len().wrapping_sub(4)..)?).ok());
                let head = Arc::new(Head {
                    res: self.doc.at(&s.dict, b"Resources")?,
                    matrix: matrix.map(|[a, b, c, d, e, f]| Matrix::new(a, b, c, d, e, f)),
                    bbox: bbox.map(|[x0, y0, x1, y1]| {
                        let mut p = Path::new();
                        p.rect(x0, y0, x1 - x0, y1 - y0);
                        Arc::new(p)
                    }),
                    content: None,
                });
                self.fx.forms.insert(s.id, (head.clone(), false));
                Ok(head)
            }
        }
    }

    /// Recorta a la /BBox del formulario: el mismo trazado para todos sus usos.
    pub(crate) fn clip_to(&mut self, head: &Head) -> Result<()> {
        match &head.bbox {
            Some(p) if !covers(p, &self.gs.ctm, self.visible()) => self.push_clip(p.clone(), FillRule::NonZero),
            _ => Ok(()),
        }
    }

    /// Interpreta algo aparte (el grupo de una máscara, una textura): en una cinta propia, con el estado
    /// gráfico inicial sobre `ctm` y sin nada de lo que rodea a quien lo pide. `texture` es la parte que se
    /// ve de una textura, en sus muestras; sin ella se sigue en los píxeles de quien pide.
    pub(crate) fn aside(
        &mut self,
        ctm: Matrix,
        texture: Option<Rect>,
        run: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<Tape> {
        let outer = (std::mem::take(&mut self.tape), std::mem::replace(&mut self.gs, GState::new(ctm)));
        self.tape.pixel = outer.0.pixel;
        let fx = &mut self.fx;
        let flags = (
            std::mem::take(&mut fx.knockout),
            std::mem::take(&mut fx.shaped),
            std::mem::take(&mut fx.uncolored),
            std::mem::take(&mut fx.tiled),
            fx.plan.take(),
            std::mem::take(&mut fx.points),
            fx.inside,
            fx.page,
        );
        if let Some(r) = texture {
            fx.inside = true;
            let clamp = |v: f64| v.clamp(-FAR, FAR);
            fx.page = Some(Rect { x0: clamp(r.x0), y0: clamp(r.y0), x1: clamp(r.x1), y1: clamp(r.y1) });
        }
        let stamped = self.stamped();
        let r = self.apart(run);
        self.unwritten(stamped);
        let tape = std::mem::replace(&mut self.tape, outer.0);
        self.gs = outer.1;
        let fx = &mut self.fx;
        (fx.knockout, fx.shaped, fx.uncolored, fx.tiled, fx.plan, fx.points, fx.inside, fx.page) = flags;
        r.map(|_| tape)
    }

    /// Abre un grupo que se devolverá con `blend`. Lo que se pinte hasta `end_group` queda dentro.
    pub(crate) fn begin_group(&mut self, isolated: bool, knockout: bool, blend: Blend) -> Result<Open> {
        self.budget.take(size_of::<(u32, Mark)>() as u64 * 2)?;
        let at = u32::try_from(self.tape.orders.len()).map_err(|_| Error::Limit("órdenes"))?;
        let forced = knockout || self.fx.knockout || !blend.plain();
        let open = Open {
            mark: self.tape.marks.len(),
            orders: self.tape.orders.len(),
            epoch: self.tape.epoch,
            forced,
            cmyk: false,
            isolated,
            outer: (self.fx.knockout, self.fx.shaped),
        };
        let group = Group { isolated, knockout, blind: false, blend, cmyk: false };
        self.tape.marks.push((at, if forced || isolated { Mark::Begin(group) } else { Mark::Skip }));
        self.fx.shaped |= self.fx.knockout;
        self.fx.knockout = knockout;
        Ok(open)
    }

    /// Lo que se pinte ahora borra según su forma lo que haya debajo. Lo primero de un grupo knockout no tiene qué borrar.
    pub(crate) fn shaped(&self) -> bool {
        let tape = &self.tape;
        let first = || matches!(tape.marks.last(), Some((at, Mark::Begin(_))) if *at as usize == tape.orders.len());
        self.fx.shaped || self.fx.knockout && !first()
    }

    /// Cierra el grupo, o lo deshace si no hacía falta capa: devuelto con Normal, alfa 1 y sin máscara,
    /// un grupo no aislado es pintar sus órdenes una a una, y uno aislado también salvo que dentro haya
    /// algún modo de fusión, que es lo único que mira el fondo.
    pub(crate) fn end_group(&mut self, open: Option<Open>) {
        let Some(open) = open else { return };
        (self.fx.knockout, self.fx.shaped) = open.outer;
        let tape = &mut self.tape;
        if open.epoch != tape.epoch {
            // Empezó en una época ya dibujada, y se dibujó con capa si podía hacer falta.
            if !(open.forced || open.isolated) {
                return;
            }
            tape.marks.push((tape.orders.len() as u32, Mark::End));
            return;
        }
        // Solo una capa aislada completa, sin otros grupos ni colores de origen desconocido.
        // Si hubo un corte de época ya se empezó a dibujar en RGB.
        if open.cmyk && tape.marks.len() == open.mark + 1 {
            let orders = &tape.orders[open.orders..];
            if orders.iter().all(|o| o.tints.is_some() && crate::tape::separable(o.blend.mode))
                && orders.iter().any(|o| o.blend.mode != Mode::Normal)
            {
                let mark = &mut tape.marks[open.mark].1;
                if matches!(mark, Mark::Skip) {
                    // En la página solo habíamos reservado el sitio.
                    *mark = Mark::Begin(Group {
                        isolated: true,
                        knockout: false,
                        blind: false,
                        blend: Blend::NORMAL,
                        cmyk: true,
                    });
                } else if let Mark::Begin(group) = mark {
                    group.cmyk = true;
                }
            }
        }
        let Some((_, Mark::Begin(group))) = tape.marks.get(open.mark) else { return };
        let isolated = group.isolated;
        let blends = || {
            tape.orders[open.orders..].iter().any(|o| o.blend.mode != Mode::Normal)
                || tape.marks[open.mark + 1..]
                    .iter()
                    .any(|(_, m)| matches!(m, Mark::Begin(g) if g.blend.mode != Mode::Normal))
        };
        // De un grupo no aislado enorme no se averigua: anidados unos en otros, se miraría lo mismo muchas veces.
        let size = tape.orders.len() - open.orders + tape.marks.len() - open.mark;
        let blind = !isolated && open.forced && size <= MAX_LOOK && !blends();
        if open.forced || (isolated && blends()) {
            if let (true, (_, Mark::Begin(group))) = (blind, &mut tape.marks[open.mark]) {
                group.blind = true;
            }
            tape.marks.push((tape.orders.len() as u32, Mark::End));
        } else {
            tape.marks[open.mark].1 = Mark::Skip;
        }
    }

    /// /Group de un formulario: se abre con la opacidad, el modo y la máscara del momento del `Do`, que
    /// dentro vuelven a sus valores iniciales (§11.6.6). Sin /Group no hay grupo: cada orden del
    /// formulario se funde por su cuenta con lo que haya debajo.
    pub(crate) fn form_group(&mut self, dict: &Dict) -> Result<Option<Open>> {
        let Some((knockout, isolated)) = self.group_attributes(dict)? else { return Ok(None) };
        let gs = &mut self.gs;
        let blend = Blend {
            mode: std::mem::take(&mut gs.blend),
            alpha: std::mem::replace(&mut gs.alpha_fill, 1.0),
            shape_alpha: gs.alpha_is_shape,
            smask: gs.smask.take(),
        };
        gs.alpha_stroke = 1.0;
        let mut open = self.begin_group(isolated, knockout, blend)?;
        open.cmyk = isolated && self.cmyk_group(dict)?;
        Ok(Some(open))
    }

    /// La página ya está aislada. El knockout y la fusión en tintas pueden necesitar capa propia.
    pub(crate) fn page_group(&mut self, page: &Dict) -> Result<Option<Open>> {
        let Some((knockout, _)) = self.group_attributes(page)? else { return Ok(None) };
        let cmyk = self.cmyk_group(page)?;
        if !knockout && !cmyk {
            return Ok(None);
        }
        let mut open = self.begin_group(knockout, knockout, Blend::NORMAL)?;
        open.cmyk = cmyk;
        Ok(Some(open))
    }

    fn cmyk_group(&self, owner: &Dict) -> Result<bool> {
        let group = self.doc.at(owner, b"Group")?;
        let Some(g) = group.as_dict() else { return Ok(false) };
        Ok(self.doc.at(g, b"CS")?.as_name() == Some(b"DeviceCMYK"))
    }

    /// (/K, /I) de un /Group de transparencia. Solo se funden tintas si se conservaron las originales.
    pub(crate) fn group_attributes(&self, owner: &Dict) -> Result<Option<(bool, bool)>> {
        let group = self.doc.at(owner, b"Group")?;
        let Some(g) = group.as_dict() else { return Ok(None) };
        if self.doc.at(g, b"S")?.as_name() != Some(b"Transparency") {
            return Ok(None);
        }
        let flag = |key: &[u8]| Ok::<_, Error>(self.doc.at(g, key)?.as_bool().unwrap_or(false));
        Ok(Some((flag(b"K")?, flag(b"I")?)))
    }

    /// `B`, `B*`, `b` y `b*` con un trazo que deja ver lo de debajo: relleno y trazo son los dos elementos
    /// de un grupo knockout no aislado (§11.7.4.4), para que bajo el trazo no asome el relleno. Con el
    /// trazo opaco y Normal, pintarlo encima ya da eso mismo.
    pub(crate) fn stroke_group(&mut self, both: bool) -> Result<Option<Open>> {
        let gs = &self.gs;
        if !both || (gs.alpha_stroke >= 1.0 && gs.blend == Mode::Normal && gs.smask.is_none()) {
            return Ok(None);
        }
        self.begin_group(false, true, Blend::NORMAL).map(Some)
    }
}
