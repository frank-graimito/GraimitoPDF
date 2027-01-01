//! Recortes unos dentro de otros, por millares, cada uno relleno entero de un color. Con la cobertura de cada
//! recorte multiplicada por la del anterior, el borde se queda en nada; y volver a componer toda el área cada vez es
//! carísimo. Aquí el recorte son muestras (8 × 8 por píxel) que solo menguan, y un relleno opaco que tapa todo lo que
//! queda vivo es solo el color pendiente: lo recibe cada muestra al morir.
use crate::tape::{How, NOWHERE, Prepared, Tape};
use gr_base::{Budget, Coverage, Error, FillRule, IRect, Path, Point, Result, Rgba, Seg, Solid};
use gr_comp::Layer;
use gr_raster::{GRID, Samples};
use std::sync::Arc;

/// Rellenos seguidos desde los que se hace así: con pocos, el área exacta de cada recorte es mejor.
const DEEP: usize = 8;

/// Muestras vivas de una banda y lo que han recibido las muertas.
pub(crate) struct Onion {
    /// Recorte del último relleno.
    id: Option<u32>,
    /// Los primeros de la cadena, cada uno con su orden en la cinta mientras esta no se reinicie. Si no llegan
    /// a [`DEEP`] se pintan con su cobertura, que es exacta.
    few: Vec<(u32, Rgba, Arc<Coverage>, Option<u32>)>,
    /// Ya son muchos: vale todo lo que sigue.
    sampling: bool,
    area: IRect,
    /// Tramos vivos por fila de muestras.
    live: Vec<Vec<(i32, i32)>>,
    /// Extremos de cada fila de `live`.
    left: Vec<f32>,
    right: Vec<f32>,
    /// Caja en píxeles de lo vivo, y de lo que tiene color por componer.
    bounds: IRect,
    dirty: IRect,
    color: Option<Rgba>,
    /// Por píxel, suma de los colores de sus muestras muertas.
    sum: Vec<Rgba>,
    shape: Samples,
    spans: Vec<(i32, i32)>,
    next: Vec<(i32, i32)>,
}

/// ¿Está toda la caja `b` dentro de la figura? Un «no» puede ser prudencia.
pub(crate) fn contains(path: &Path, rule: FillRule, b: IRect) -> bool {
    let (x0, y0, x1, y1) = (b.x0 as f64, b.y0 as f64, b.x1 as f64, b.y1 as f64);
    let (cx, cy) = (0.5 * (x0 + x1), 0.5 * (y0 + y1));
    let mut turns = 0;
    // Con todos los tramos fuera de la caja, basta contar las vueltas alrededor de su centro.
    let mut line = |p: Point, q: Point| {
        let (mut t0, mut t1) = (0.0f64, 1.0f64);
        for (o, d, lo, hi) in [(p.x, q.x - p.x, x0, x1), (p.y, q.y - p.y, y0, y1)] {
            if d == 0.0 {
                if o <= lo || o >= hi {
                    (t0, t1) = (1.0, 0.0);
                }
            } else {
                let (u, v) = ((lo - o) / d, (hi - o) / d);
                (t0, t1) = (t0.max(u.min(v)), t1.min(u.max(v)));
            }
        }
        if (p.y <= cy) != (q.y <= cy) && p.x + (cy - p.y) / (q.y - p.y) * (q.x - p.x) > cx {
            turns += if p.y <= cy { 1 } else { -1 };
        }
        t0 >= t1
    };
    let (mut start, mut cur) = (Point::default(), Point::default());
    let out = path.segs().all(|s| match s {
        Seg::Move(p) => {
            let ok = line(cur, start);
            (start, cur) = (p, p);
            ok
        }
        Seg::Line(p) => line(std::mem::replace(&mut cur, p), p),
        Seg::Curve(a, c, p) => {
            // La curva no sale de la caja de sus puntos de control.
            let from = std::mem::replace(&mut cur, p);
            let all = [from, a, c, p];
            let apart = |f: fn(&Point) -> f64, lo: f64, hi: f64| {
                all.iter().all(|p| f(p) <= lo) || all.iter().all(|p| f(p) >= hi)
            };
            (apart(|p| p.x, x0, x1) || apart(|p| p.y, y0, y1)) && line(from, p)
        }
        Seg::Close => line(std::mem::replace(&mut cur, start), start),
    });
    let inside = |turns: i32| if rule == FillRule::EvenOdd { turns & 1 != 0 } else { turns != 0 };
    out && line(cur, start) && inside(turns)
}

/// Da `color` a las muestras `a..b` de una fila cuyos píxeles empiezan en `sum[0]`.
fn give(sum: &mut [Rgba], a: i32, b: i32, color: Rgba) {
    let mut x = a;
    while x < b {
        let px = x / GRID;
        let end = ((px + 1) * GRID).min(b);
        let n = (end - x) as f32;
        for (s, c) in sum[px as usize].iter_mut().zip(color) {
            *s += c * n;
        }
        x = end;
    }
}

impl Default for Onion {
    fn default() -> Onion {
        Onion {
            id: None,
            few: Vec::new(),
            sampling: false,
            area: NOWHERE,
            live: Vec::new(),
            left: Vec::new(),
            right: Vec::new(),
            bounds: NOWHERE,
            dirty: NOWHERE,
            color: None,
            sum: Vec::new(),
            shape: Samples::default(),
            spans: Vec::new(),
            next: Vec::new(),
        }
    }
}

impl Onion {
    /// Los recortes tienen números nuevos (ver `Tape::restart`).
    pub(crate) fn renumber(&mut self, moved: &[Option<u32>]) {
        // Si ya no existe, tampoco tendrá descendientes: el siguiente empezará de nuevo.
        let new = |id: u32| moved.get(id as usize).copied().flatten().unwrap_or(u32::MAX);
        self.id = self.id.map(new);
        // Y las órdenes: el número que tenían los rellenos pendientes ya no dice nada.
        self.few.iter_mut().for_each(|f| (f.0, f.3) = (new(f.0), None));
    }

    /// Rellena de `color` todo el recorte `clip`, de cobertura `cov`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn fill(
        &mut self,
        tape: &Tape,
        pre: &Prepared,
        (order, clip): (u32, u32),
        color: Rgba,
        layer: &mut Layer,
        budget: &Budget,
        cov: impl FnOnce() -> Result<Arc<Coverage>>,
    ) -> Result<()> {
        if self.area != layer.area() {
            // La capa de otro grupo. Lo pendiente de la anterior ya se soltó en la marca.
            self.id = None;
        }
        let mut at = Some(clip);
        while at.is_some() && at != self.id {
            at = at.and_then(|i| tape.clips[i as usize].parent);
        }
        if at.is_none() {
            // No viene del que había.
            self.flush(layer)?;
            (self.sampling, self.area) = (false, layer.area());
        }
        if self.sampling {
            self.descend(tape, pre, clip, budget)?;
            self.color = Some(color);
            return Ok(());
        }
        let cov = cov()?;
        if cov.is_empty() {
            return Ok(());
        }
        // Si el recorte hijo conserva toda la cobertura, el opaco nuevo sustituye al anterior.
        // Evita muestrear una trama fina solo por haberla rellenado varias veces.
        if let Some(last) = self.few.last_mut()
            && (last.0 == clip || *last.2 == *cov)
        {
            *last = (clip, color, cov, Some(order));
            self.id = Some(clip);
            return Ok(());
        }
        self.few.push((clip, color, cov, Some(order)));
        self.id = Some(clip);
        if self.few.len() < DEEP {
            return Ok(());
        }
        let area = self.area;
        (self.sampling, self.id, self.bounds, self.dirty) = (true, None, area, area);
        self.live.resize_with(area.height() * GRID as usize, Vec::new);
        for r in &mut self.live {
            r.clear();
            r.push((0, area.width() as i32 * GRID));
        }
        self.left.clear();
        self.left.resize(self.live.len(), 0.0);
        self.right.clear();
        self.right.resize(self.live.len(), (area.width() as i32 * GRID) as f32);
        self.sum.clear();
        self.sum.try_reserve(area.width() * area.height()).map_err(|_| Error::Limit("memoria"))?;
        self.sum.resize(area.width() * area.height(), [0.0; 4]);
        for (clip, color, ..) in std::mem::take(&mut self.few) {
            self.descend(tape, pre, clip, budget)?;
            self.color = Some(color);
        }
        Ok(())
    }

    /// Mengua lo vivo hasta el recorte `clip`, que desciende del actual.
    fn descend(&mut self, tape: &Tape, pre: &Prepared, clip: u32, budget: &Budget) -> Result<()> {
        let mut chain = Vec::new();
        let mut at = Some(clip);
        while let Some(i) = at.filter(|_| at != self.id) {
            chain.push(i);
            at = tape.clips[i as usize].parent;
        }
        for &i in chain.iter().rev() {
            let (path, rule, bounds, _) = pre.clips[i as usize].as_ref().map_err(Clone::clone)?;
            budget.work(path.len() as u64)?;
            self.shrink(path, *rule, *bounds);
        }
        self.id = Some(clip);
        Ok(())
    }

    /// Interseca lo vivo con una figura.
    fn shrink(&mut self, path: &Path, rule: FillRule, bounds: IRect) {
        let part = bounds.intersect(self.bounds);
        let row = |y: i32| (y - self.area.y0) as usize * GRID as usize;
        let old = if self.bounds.is_empty() { 0..0 } else { row(self.bounds.y0)..row(self.bounds.y1) };
        let new = if part.is_empty() { old.end..old.end } else { row(part.y0)..row(part.y1) };
        self.bounds = part;
        self.spans.clear();
        (old.start..new.start).chain(new.end..old.end).for_each(|j| self.keep(j));
        if new.is_empty() {
            return;
        }
        // Las columnas, las de la banda: fuera de `part` la figura no tiene nada.
        self.shape.set(path, IRect { y0: part.y0, y1: part.y1, ..self.area });
        for j in self.shape.cut(rule, &self.left[new.clone()], &self.right[new.clone()]) {
            if self.shape.spans(j, rule, &mut self.spans) {
                self.keep(new.start + j);
            }
        }
    }

    /// Deja vivos en la fila `j` solo los tramos de `spans`; el resto recibe el color pendiente.
    fn keep(&mut self, j: usize) {
        let w = self.area.width();
        let sum = &mut self.sum[j / GRID as usize * w..][..w];
        let mut kill = |a: i32, b: i32| {
            if let Some(c) = self.color {
                give(sum, a, b, c);
            }
        };
        let live = &mut self.live[j];
        if let ([l], [s]) = (&mut live[..], &self.spans[..])
            && s.0 < l.1
            && s.1 > l.0
        {
            // Un tramo que se queda en otro.
            let (from, to) = (l.0.max(s.0), l.1.min(s.1));
            kill(l.0, from);
            kill(to, l.1);
            *l = (from, to);
            (self.left[j], self.right[j]) = (from as f32, to as f32);
            return;
        }
        self.next.clear();
        let mut spans = self.spans.iter().copied().peekable();
        for &(mut a, b) in live.iter() {
            while a < b {
                match spans.peek() {
                    Some(&(_, e)) if e <= a => _ = spans.next(),
                    Some(&(s, e)) if s < b => {
                        if a < s {
                            kill(a, s);
                        }
                        self.next.push((a.max(s), e.min(b)));
                        a = e.min(b);
                    }
                    _ => {
                        kill(a, b);
                        a = b;
                    }
                }
            }
        }
        std::mem::swap(live, &mut self.next);
        self.left[j] = live.first().map_or(f32::MAX, |s| s.0 as f32);
        self.right[j] = live.last().map_or(f32::MIN, |s| s.1 as f32);
    }

    /// Compone lo que haya recibido color. Lo vivo sigue vivo, ya sin nada pendiente.
    pub(crate) fn flush(&mut self, layer: &mut Layer) -> Result<()> {
        for (_, color, cov, order) in std::mem::take(&mut self.few) {
            self.id = None;
            if let Some(order) = order {
                layer.label(order as usize, false);
            }
            gr_comp::paint(layer, &Coverage::full(cov.area), Some(&cov), &Solid(color), &gr_comp::Blend::default())?;
        }
        let Some(color) = self.color.take() else { return Ok(()) };
        let w = self.area.width();
        for (j, live) in self.live.iter().enumerate() {
            let sum = &mut self.sum[j / GRID as usize * w..][..w];
            live.iter().for_each(|&(a, b)| give(sum, a, b, color));
        }
        for y in self.dirty.y0..self.dirty.y1 {
            for x in self.dirty.x0..self.dirty.x1 {
                let s = &mut self.sum[(y - self.area.y0) as usize * w + (x - self.area.x0) as usize];
                if s[3] > 0.0 {
                    layer.dab(x, y, s.map(|v| v / s[3]), s[3] / (GRID * GRID) as f32);
                    *s = [0.0; 4];
                }
            }
        }
        self.dirty = self.bounds;
        Ok(())
    }
}

/// Marca los rellenos opacos que tapan enteros su recorte. `boxes` son las cajas de los recortes.
pub(crate) fn covers(tape: &Tape, shapes: &mut [crate::tape::Ready], boxes: &[IRect], m: &gr_base::Matrix) {
    // La cebolla solo conserva el RGB. Las dos pasadas de tintas necesitan el contorno.
    let mut marks = tape.marks.iter().peekable();
    let mut inks = false;
    for (i, (o, r)) in tape.orders.iter().zip(shapes).enumerate() {
        while let Some((_, mark)) = marks.next_if(|(at, _)| *at as usize <= i) {
            inks = matches!(mark,crate::Mark::Begin(g) if g.cmyk);
        }
        if inks {
            continue;
        }
        if let (Some(c), Ok((path, rule, bounds, how @ (How::Fill | How::Split(_) | How::Flat(..) | How::Later(_))))) = (o.clip, r)
            && matches!(o.shape, crate::tape::Shape::Fill(_))
            && o.blend.plain()
            && let Some(color) = o.paint.solid().filter(|c| c[3] >= 1.0)
            && let b = boxes[c as usize]
            // De una figura aplanada no se guarda el contorno: solo se calcula si su caja da para tapar el recorte.
            && match how {
                How::Flat(..) | How::Later(_) => {
                    bounds.intersect(b) == b && contains(&o.path.transform(&o.ctm.then(m)), *rule, b)
                }
                _ => contains(path, *rule, b),
            }
        {
            *how = How::Cover(color);
        }
    }
}
