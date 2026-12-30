//! Grupo de texto con TK: cada forma sustituye a la anterior en el solape,
//! pero la cadena entera se funde una sola vez con el fondo de la página.
use super::{Interp, Shape, run};
use gr_base::{FillRule, IRect, Matrix, Paint, Path, Result, Rgba};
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

impl Interp<'_> {
    pub(super) fn text_group(&mut self, first: usize) -> Result<()> {
        if self.tape.orders.len() < first + 2 {
            return Ok(());
        }
        let side = crate::MAX_SIDE as i32;
        // Lo que se sale de la página o del recorte no se ve, y a 4000 px podría no caber en una capa.
        let page = self.visible().intersect(IRect::new(0, 0, side, side));
        let mut area = IRect::new(side, side, 0, 0);
        let shaped = self.shaped();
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
        o.paint = Arc::new(TextPaint(layer));
        o.blend.alpha = if common { alpha } else { 1. };
        self.tape.orders.truncate(first + 1);
        Ok(())
    }
}
