//! Cadenas densas con una sola tinta opaca. Reutilizamos cobertura sólo al
//! trasladar por píxeles enteros o dentro de una misma columna: sin hinting.
use super::super::SEGMENT;
use super::{Blend, Font, Order, Shape};
use gr_base::{Budget, FillRule, IRect, Matrix, Paint, Path, Rect, Result, Rgba, try_vec};
use gr_doc::{Bytes, Obj};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

/// Algo que se calcula al pintar la primera banda que lo necesita: hacerlo al interpretar iba en serie. Dos bandas a la
/// vez pueden repetirlo, pero ninguna espera a otra.
#[derive(Default)]
struct Lazy(OnceLock<Vec<f32>>);

impl Lazy {
    fn get(&self, make: impl FnOnce() -> Result<Vec<f32>>) -> &[f32] {
        if self.0.get().is_none() {
            // Sin memoria no hay tinta; quien lo lee cuenta con que falte.
            _ = self.0.set(make().unwrap_or_default());
        }
        self.0.get().map_or(&[], |v| v)
    }
}

/// Trabajo de sacar la cobertura de una letra en un solo hilo, por segmento. La de un sello se saca al pintar la primera
/// banda que lo usa, y en una línea le tocan todos a la misma.
pub(super) const OUTLINE: u64 = 10;

struct Stamp {
    bounds: Rect,
    area: IRect,
    path: Arc<Path>,
    m: Matrix,
    values: Lazy,
}

impl Stamp {
    fn new(path: Arc<Path>, m: Matrix) -> Option<Self> {
        let bounds = path.bounds().transform(&m);
        if !(bounds.x0 >= -64. && bounds.y0 >= -64. && bounds.x1 <= 64. && bounds.y1 <= 64.) {
            return None;
        }
        let area = bounds.pixels(IRect::new(-64, -64, 64, 64));
        Some(Self { bounds, area, path, m, values: Lazy::default() })
    }

    fn values(&self) -> &[f32] {
        self.values.get(|| self.draw())
    }

    fn draw(&self) -> Result<Vec<f32>> {
        let (bounds, area) = (&self.bounds, self.area);
        let mut values = try_vec(area.width() * area.height(), 0.)?;
        // En cuerpos diminutos la tolerancia de aplanado de la curva no debe
        // comerse la tinta. Integrar áreas, no decidir por muestras puntuales.
        let extent = (bounds.x1 - bounds.x0).max(bounds.y1 - bounds.y0);
        let k = if extent <= 1. { (16. / extent).min(65536.) as i32 } else { 1 };
        let scale = Matrix::new(k as f64, 0., 0., k as f64, 0., 0.);
        let p = self.path.transform(&self.m.then(&scale));
        let r = p.bounds().pixels(IRect::new(area.x0 * k, area.y0 * k, area.x1 * k, area.y1 * k));
        let cov = gr_raster::fill(&p, FillRule::NonZero, r)?;
        let factor = 1. / (k as f32 * k as f32);
        for y in r.y0..r.y1 {
            for span in cov.row(y) {
                let samples = cov.values(span);
                for j in 0..span.len as usize {
                    let row = ((y - area.y0 * k) / k) as usize;
                    let col = (span.x - area.x0 * k) as usize + j;
                    values[row * area.width() + col / k as usize] += samples.map_or(1., |v| v[j]) * factor;
                }
            }
        }
        gr_raster::recycle(cov);
        Ok(values)
    }
}

type Key = (u32, u64, u64);

#[derive(Default)]
pub(super) struct Stamps {
    face: Option<usize>,
    linear: [f64; 4],
    cache: HashMap<Key, Arc<Stamp>>,
    tiny: bool,
    widths: HashMap<u32, (f64, f64)>,
    pub(super) last: Option<(Line, f64, Strip)>,
    pixels: usize,
    pub(super) fonts: super::Fonts,
    /// Contornos ya cobrados, por fuente y letra, y cuántos segmentos suman.
    outlines: HashMap<(usize, u32), Option<Arc<Path>>>,
    segments: usize,
    /// Bytes de todos los que ha sacado la página.
    drawn: u64,
}

impl Stamps {
    /// El contorno de una letra de la fuente `owner` de `fonts`. La primera vez que sale en la página se cobra lo que
    /// cuesta sacarlo, aunque `Font` ya lo tenga: el tope no puede depender del orden de las páginas.
    pub(super) fn outline(
        &mut self,
        face: &Font,
        owner: usize,
        gid: u32,
        budget: &Budget,
    ) -> Result<Option<Arc<Path>>> {
        if let Some(path) = self.outlines.get(&(owner, gid)) {
            return Ok(path.clone());
        }
        let drawn = face.drawn(gid);
        budget.work(drawn.glyph)?;
        if drawn.font > 0 {
            self.fonts.decide(owner, drawn.font, budget)?;
        }
        let n = drawn.path.as_ref().map_or(0, |p| p.len());
        if self.outlines.len() >= 8192 || self.segments + n > 100_000 {
            self.outlines.clear();
            self.segments = 0;
        }
        self.segments += n;
        // Se lo quedan la fuente y las órdenes o los sellos que lo usan, que no cuentan lo que ocupa. Cobrarlo desde el
        // principio movería el corte de las épocas, y con él el dibujo: solo cuenta lo que ninguna página corriente llega
        // a sacar.
        let bytes = SEGMENT * n as u64;
        self.fonts.size += bytes as usize;
        self.drawn += bytes;
        if self.drawn > super::MAX_USED as u64 {
            budget.take(bytes)?;
        }
        self.outlines.insert((owner, gid), drawn.path.clone());
        Ok(drawn.path)
    }

    pub(super) fn select(&mut self, owner: usize, m: Matrix) {
        let linear = [m.a, m.b, m.c, m.d];
        if self.linear != linear || self.face != Some(owner) {
            self.cache.clear();
            self.widths.clear();
            self.last = None;
            self.tiny = m.a.abs() + m.c.abs() <= 1.;
            self.pixels = 0;
            self.face = Some(owner);
            self.linear = linear;
        }
    }
}

/// En escritura horizontal sin giro, cambiar de renglón por un número entero
/// de píxeles conserva exactamente las fases, incluso al acumular los avances.
#[derive(PartialEq)]
pub(super) struct Line {
    bytes: Bytes,
    tm: Matrix,
    ctm: Matrix,
    spacing: [f64; 5],
}

impl Line {
    pub(super) fn key(items: &[Obj], tm: Matrix, gs: &crate::GState, y: f64) -> Option<Self> {
        let [Obj::Str(bytes)] = items else { return None };
        if bytes.len() < 64 || tm.b != 0. || gs.ctm.b != 0. || gs.ctm.c != 0. || y.abs() >= 1e8 {
            return None;
        }
        let t = &gs.text;
        Some(Self {
            bytes: bytes.clone(),
            tm: Matrix { f: y - y.floor(), ..tm },
            ctm: gs.ctm,
            spacing: [t.size, t.scale, t.rise, t.char_space, t.word_space],
        })
    }
}

#[derive(Clone)]
pub(super) struct Strip {
    area: IRect,
    ink: Arc<Ink>,
    baseline: i32,
}

/// Las letras de una cadena y, al pintarla, su cobertura en `area`.
struct Ink {
    placements: Vec<(i32, i32, f64, Arc<Stamp>)>,
    area: IRect,
    values: Lazy,
}

struct Mask {
    strip: Strip,
    ink: Arc<dyn Paint>,
}

impl Paint for Mask {
    fn row(&self, x: i32, y: i32, out: &mut [Rgba]) {
        self.ink.row(x, y, out);
        let a = self.strip.area;
        let values = self.strip.ink.values();
        for (i, px) in out.iter_mut().enumerate() {
            let x = x + i as i32;
            if x < a.x0 || y < a.y0 || x >= a.x1 || y >= a.y1 {
                *px = [0.; 4];
            } else {
                let v = values.get((y - a.y0) as usize * a.width() + (x - a.x0) as usize).copied().unwrap_or(0.);
                for channel in px {
                    *channel *= v;
                }
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Run {
    placements: Vec<(i32, i32, f64, Arc<Stamp>)>,
    area: Option<IRect>,
    samples: usize,
}

impl Run {
    /// Devuelve false para continuar por la ruta vectorial ordinaria.
    pub(super) fn add(
        &mut self,
        stamps: &mut Stamps,
        (face, owner): (&Font, usize),
        gid: u32,
        mut m: Matrix,
        budget: &Budget,
    ) -> Result<bool> {
        if !(m.e.abs() < 1e8 && m.f.abs() < 1e8) || self.placements.len() >= 65536 || self.samples >= 1 << 22 {
            return Ok(false);
        }
        let (x, y) = (m.e.floor() as i32, m.f.floor() as i32);
        m.e -= x as f64;
        m.f -= y as f64;
        // Mover dentro de la columna no altera el área de ninguna fila.
        // Guardar la posición real para comprobar después el solape.
        let mut offset = 0.;
        if stamps.tiny {
            if stamps.widths.len() >= 4096 {
                stamps.widths.clear();
            }
            let (lo, hi) = if let Some(&v) = stamps.widths.get(&gid) {
                v
            } else {
                let v = stamps.outline(face, owner, gid, budget)?.map_or((0., 0.), |p| {
                    let b = p.bounds().transform(&Matrix { e: 0., f: 0., ..m });
                    (b.x0, b.x1)
                });
                stamps.widths.insert(gid, v);
                v
            };
            if lo + m.e >= 0. && hi + m.e <= 1. {
                let center = (1. - hi - lo) / 2.;
                offset = m.e - center;
                m.e = center;
            }
        }
        let key = (gid, m.e.to_bits(), m.f.to_bits());
        let stamp = if let Some(s) = stamps.cache.get(&key) {
            s.clone()
        } else {
            let Some(path) = stamps.outline(face, owner, gid, budget)? else { return Ok(true) };
            if path.is_empty() {
                return Ok(true);
            }
            let segments = path.len() as u64;
            let Some(s) = Stamp::new(path, m) else { return Ok(false) };
            budget.work(OUTLINE * segments)?;
            if stamps.cache.len() >= 4096 || stamps.pixels >= 1 << 20 {
                stamps.cache.clear();
                stamps.pixels = 0;
            }
            stamps.pixels += s.area.width() * s.area.height();
            let s = Arc::new(s);
            stamps.cache.insert(key, s.clone());
            s
        };
        let a = stamp.area;
        if a.is_empty() {
            return Ok(true);
        }
        let mut r = IRect::new(a.x0 + x, a.y0 + y, a.x1 + x, a.y1 + y);
        if let Some(b) = self.area {
            r = IRect::new(r.x0.min(b.x0), r.y0.min(b.y0), r.x1.max(b.x1), r.y1.max(b.y1));
        }
        if r.width() * r.height() > 1 << 20 {
            return Ok(false);
        }
        self.area = Some(r);
        self.samples += a.width() * a.height();
        self.placements.push((x, y, offset, stamp));
        Ok(true)
    }

    pub(super) fn finish(self, budget: &Budget, baseline: i32) -> Result<Option<Strip>> {
        let Some(area) = self.area else { return Ok(None) };
        let n = area.width() * area.height();
        budget.work((n + self.samples) as u64)?;
        budget.take((4 * n + size_of_val(&self.placements[..])) as u64)?;
        let ink = Ink { placements: self.placements, area, values: Lazy::default() };
        Ok(Some(Strip { area, ink: Arc::new(ink), baseline }))
    }
}

impl Ink {
    fn values(&self) -> &[f32] {
        self.values.get(|| self.draw())
    }

    fn draw(&self) -> Result<Vec<f32>> {
        let area = self.area;
        let mut values = try_vec(area.width() * area.height(), 0f32)?;
        let mut right = f64::NEG_INFINITY;
        for (x, y, offset, s) in &self.placements {
            let (a, drawn) = (s.area, s.values());
            // Si las cajas son disjuntas la tinta se suma incluso si comparten
            // píxel. Con solape se conserva el pintado independiente de §9.4.
            let separate = *x as f64 + offset + s.bounds.x0 >= right;
            right = right.max(*x as f64 + offset + s.bounds.x1);
            for (row, drawn) in drawn.chunks_exact(a.width()).enumerate() {
                let pos = ((y + a.y0 - area.y0) as usize + row) * area.width() + (x + a.x0 - area.x0) as usize;
                let dst = &mut values[pos..pos + a.width()];
                for (v, &c) in dst.iter_mut().zip(drawn) {
                    *v = if separate { (*v + c).min(1.) } else { *v + (1. - *v) * c };
                }
            }
        }
        Ok(values)
    }
}

impl Strip {
    pub(super) fn emit(
        &self,
        orders: &mut Vec<Order>,
        gs: &crate::GState,
        budget: &Budget,
        baseline: i32,
    ) -> Result<()> {
        budget.take(size_of::<Order>() as u64)?;
        let mut strip = self.clone();
        let area = &mut strip.area;
        area.y0 += baseline - self.baseline;
        area.y1 += baseline - self.baseline;
        let mut path = Path::new();
        path.rect(area.x0.into(), area.y0.into(), area.width() as f64, area.height() as f64);
        orders.push(Order {
            path: Arc::new(path),
            shape: Shape::Fill(FillRule::NonZero),
            ctm: Matrix::IDENTITY,
            paint: Arc::new(Mask { strip, ink: gs.fill.paint.clone() }),
            blend: Blend {
                mode: gs.blend,
                alpha: gs.alpha_fill,
                shape_alpha: gs.alpha_is_shape,
                smask: gs.smask.clone(),
            },
            clip: gs.clip,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_subpixel_ink_and_translation() {
        let mut p = Path::new();
        p.rect(0., 0., 1., 1.);
        let stamp = Stamp::new(Arc::new(p), Matrix::new(0.5, 0., 0., 0.25, 0.875, 0.5)).unwrap();
        assert_eq!(stamp.values(), [0.03125, 0.09375]);
        let mut orders = vec![];
        let run =
            Run { placements: vec![(10, 20, 0., Arc::new(stamp))], area: Some(IRect::new(10, 20, 12, 21)), samples: 2 };
        let budget = Budget::new(1 << 20, 10000);
        run.finish(&budget, 0)
            .unwrap()
            .unwrap()
            .emit(&mut orders, &crate::GState::new(Matrix::IDENTITY), &budget, 0)
            .unwrap();
        let mut out = [[0.; 4]; 2];
        orders[0].paint.row(10, 20, &mut out);
        assert_eq!([out[0][3], out[1][3]], [0.03125, 0.09375]);
    }
}
