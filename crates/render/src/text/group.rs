//! Grupo de texto con TK: cada forma sustituye a la anterior en el solape,
//! pero la cadena entera se funde una sola vez con el fondo de la página.
//! Entre las cadenas de un mismo `BT` … `ET` pasa lo mismo (§9.3.8): si una translúcida pisa a otra de antes, las órdenes
//! de todas quedan dentro de un grupo knockout.
use super::{Interp, Shape, run};
use gr_base::{FillRule, IRect, Matrix, Paint, Path, Point, Rect, Result, Rgba};
use gr_comp::{Blend, Group, Layer};
use std::sync::Arc;

struct TextPaint(Layer);

impl Paint for TextPaint {
    fn row(&self, x: i32, y: i32, out: &mut [Rgba]) {
        for (i, pixel) in out.iter_mut().enumerate() {
            *pixel = self.0.rgba(x + i as i32, y);
        }
    }

    fn shape(&self, x: i32, y: i32, out: &mut [Rgba]) -> bool {
        let Some(shape) = self.0.shape() else { return false };
        let a = self.0.area();
        for (x, pixel) in (x..).zip(out) {
            let inside = x >= a.x0 && x < a.x1 && y >= a.y0 && y < a.y1;
            *pixel = [if inside { shape[(y - a.y0) as usize * a.width() + (x - a.x0) as usize] } else { 0. }; 4];
        }
        true
    }
}

/// Las órdenes seguidas de un objeto de texto que son letras: dónde empiezan (marcas, órdenes y época de la cinta), hasta
/// cuál llegan y cuáles están ya en `area`.
pub(super) struct Object {
    from: Option<(usize, usize, u32)>,
    end: usize,
    marks: usize,
    measured: usize,
    area: Rect,
    /// Una cadena translúcida pisa a otra de antes.
    crossed: bool,
}

impl Default for Object {
    fn default() -> Self {
        Object { from: None, end: 0, marks: 0, measured: 0, area: Rect::EMPTY, crossed: false }
    }
}

impl Interp<'_> {
    /// La cadena que empieza en la orden `first` ya está en la cinta. `clear`: deja ver lo que tapa.
    pub(super) fn shown(&mut self, first: usize, clear: bool) -> Result<()> {
        self.letters(first, clear, None)
    }

    /// En una letra programada sus órdenes se componen entre sí. Solo el resultado
    /// sustituye a otra letra del objeto, incluso si hay grupos dentro de ella.
    pub(super) fn compound_glyph<T>(&mut self, draw: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if !self.gs.text_knockout {
            self.knock_out()?;
            return draw(self);
        }
        let (first, marks, epoch) = (self.tape.orders.len(), self.tape.marks.len(), self.tape.epoch);
        let outer = std::mem::replace(&mut self.fx.knockout, true);
        let open = self.begin_group(false, false, crate::Blend::NORMAL)?;
        let result = draw(self);
        self.end_group(Some(open));
        self.fx.knockout = outer;
        let result = result?;
        if self.tape.epoch != epoch {
            self.text.object = Object::default();
            return Ok(result);
        }
        let single = self.tape.orders.len() <= first + 1 && self.tape.marks.len() == marks + 2;
        if single {
            self.tape.marks.truncate(marks);
            self.budget.give(2 * size_of::<(u32, crate::Mark)>() as u64);
        }
        if let Some(o) = self.tape.orders.get(first) {
            let clear = !single || !o.blend.plain() || !o.paint.opaque();
            self.letters(first, clear, Some(marks))?;
        }
        Ok(result)
    }

    fn letters(&mut self, first: usize, clear: bool, glyph: Option<usize>) -> Result<()> {
        let mark = glyph.unwrap_or(self.tape.marks.len());
        let o = &self.text.object;
        if o.end != first || o.marks != mark || o.from.is_none_or(|f| f.2 != self.tape.epoch) {
            // Lo que se haya colado entre medias no es una letra: el grupo no lo puede abarcar.
            self.knock_out()?;
            let from = Some((mark, first, self.tape.epoch));
            self.text.object = Object { from, measured: first, ..Object::default() };
        }
        let o = &mut self.text.object;
        o.marks = self.tape.marks.len();
        if clear {
            let before = o.from.is_some_and(|f| f.1 < first);
            if glyph.is_none() {
                self.text_group(first, before)?;
            }
            let o = &mut self.text.object;
            if before && !o.crossed {
                let bounds = |orders: &[crate::Order], mut all: Rect| {
                    for o in orders {
                        self.budget.work(o.path.len() as u64)?;
                        let (r, m) = (o.path.bounds().transform(&o.ctm), &o.ctm);
                        // De una letra suelta de contorno, el trazo y sus picos se salen de la caja.
                        let grow = match &o.shape {
                            Shape::Stroke(s) => {
                                s.width * s.miter.max(1.) * (m.a.abs() + m.b.abs() + m.c.abs() + m.d.abs())
                            }
                            _ => 0.,
                        };
                        all.add(Point { x: r.x0 - grow, y: r.y0 - grow });
                        all.add(Point { x: r.x1 + grow, y: r.y1 + grow });
                    }
                    Result::Ok(all)
                };
                let old = bounds(&self.tape.orders[o.measured..first], o.area)?;
                let new = bounds(&self.tape.orders[first..], Rect::EMPTY)?;
                o.crossed = old.x0 < new.x1 && new.x0 < old.x1 && old.y0 < new.y1 && new.y0 < old.y1;
                o.area = bounds(&self.tape.orders[first..], old)?;
                o.measured = self.tape.orders.len();
            }
        }
        self.text.object.end = self.tape.orders.len();
        Ok(())
    }

    /// Acaba el objeto de texto: mete sus letras, y nada de lo que venga detrás, en un grupo knockout no aislado, si alguna
    /// deja ver otra. Dentro de otro grupo knockout ya se tapan.
    pub(crate) fn knock_out(&mut self) -> Result<()> {
        let Object { from: Some((mark, first, epoch)), end, marks, crossed: true, .. } =
            std::mem::take(&mut self.text.object)
        else {
            return Ok(());
        };
        if self.fx.knockout || (marks, epoch) != (self.tape.marks.len(), self.tape.epoch) {
            return Ok(());
        }
        let mut open = self.begin_group(false, true, crate::Blend::NORMAL)?;
        open.orders = first;
        self.end_group(Some(open));
        // El inicio debe preceder a las marcas de las letras que ya estaban en la cinta.
        if mark < marks {
            self.budget.work(8 * (marks - mark) as u64)?;
            self.tape.marks[mark..=marks].rotate_right(1);
            if let crate::Mark::Begin(group) = &mut self.tape.marks[mark].1 {
                group.blind = false;
            }
        }
        self.tape.marks[mark].0 = first as u32;
        self.tape.marks[marks + 1].0 = end as u32;
        Ok(())
    }

    /// `before`: hay más letras del mismo objeto debajo, y puede hacer falta la forma.
    pub(super) fn text_group(&mut self, first: usize, before: bool) -> Result<()> {
        if self.tape.orders.len() < first + 2 {
            return Ok(());
        }
        let side = crate::MAX_SIDE as i32;
        // Lo que se sale de la página o del recorte no se ve, y a 4000 px podría no caber en una capa.
        let page = self.visible().intersect(IRect::new(0, 0, side, side));
        let mut area = IRect::new(side, side, 0, 0);
        let shaped = before || self.shaped();
        let orders = &mut self.tape.orders[first..];
        for o in &mut *orders {
            let bounds = match &mut o.shape {
                Shape::Fill(_) => o.path.bounds().transform(&o.ctm),
                Shape::Stroke(style) => {
                    // El contorno del trazo se saca aquí y al pintarlo: dos lados, las uniones y otra vez.
                    self.budget.work(run::price(&o.path, &o.ctm, 6.))?;
                    if style.width == 0. {
                        style.width = self.tape.pixel.unwrap_or(1.) / o.ctm.det().abs().sqrt();
                    }
                    let dash = std::mem::take(&mut style.dash);
                    let outline = gr_raster::stroke_outline(&o.path, style, &o.ctm, page)?;
                    style.dash = dash;
                    outline.bounds()
                }
                Shape::Specks(_) => continue, // no son de este texto
            }
            .pixels(page);
            if !bounds.is_empty() {
                area.x0 = area.x0.min(bounds.x0);
                area.y0 = area.y0.min(bounds.y0);
                area.x1 = area.x1.max(bounds.x1);
                area.y1 = area.y1.max(bounds.y1);
            }
        }
        if area.is_empty() {
            self.tape.orders.truncate(first);
            return Ok(());
        }
        let pixels = (area.width() * area.height()) as u64;
        let size = if shaped { 20 } else { 16 };
        self.budget.take(2 * size * pixels)?;
        let (mut under, mut layer) = (Layer::default(), Layer::default());
        if shaped {
            under.reset_with_shape(area)?
        } else {
            under.reset(area)?
        }
        layer.begin_group(&under, area, Group { isolated: true, knockout: true, ..Group::default() })?;
        drop(under);
        self.budget.give(size * pixels);
        // La forma del texto viaja en la alfa de TextPaint, y aparte si hace falta. La opacidad común se aplica al devolverlo.
        let alpha = orders[0].blend.alpha;
        let common = orders.iter().all(|o| o.blend.alpha == alpha);
        for o in &*orders {
            gr_raster::spent(); // lo de otros no es de esta letra
            let cov = match &o.shape {
                Shape::Fill(rule) => {
                    self.budget.work(run::price(&o.path, &o.ctm, 1.))?;
                    let p = o.path.transform(&o.ctm);
                    gr_raster::fill(&p, *rule, p.bounds().pixels(area))?
                }
                Shape::Stroke(style) => {
                    self.budget.work(style.dash.len() as u64)?;
                    gr_raster::stroke(&o.path, style, &o.ctm, area)?
                }
                Shape::Specks(_) => continue,
            };
            self.budget.work(gr_raster::spent() + (cov.area.width() * cov.area.height()) as u64)?;
            let alpha = if common { 1. } else { o.blend.alpha };
            let blend = Blend { alpha, shape_alpha: o.blend.shape_alpha, ..Blend::default() };
            gr_comp::paint(&mut layer, &cov, None, &*o.paint, &blend)?;
        }
        let mut path = Path::new();
        path.rect(area.x0.into(), area.y0.into(), area.width() as f64, area.height() as f64);
        let o = &mut orders[0];
        o.path = Arc::new(path);
        o.ctm = Matrix::IDENTITY;
        o.shape = Shape::Fill(FillRule::NonZero);
        o.tints = None;
        o.paint = Arc::new(TextPaint(layer));
        o.blend.alpha = if common { alpha } else { 1. };
        self.tape.orders.truncate(first + 1);
        Ok(())
    }
}
