//! Trazos de muchísimos segmentos mucho más finos que un píxel. Su contorno serían millones de aristas para nada: lo que
//! se ve de cada segmento es su área, grosor por longitud, repartida entre los píxeles que cruza.
use crate::edges::{point, steps};
use crate::exact::Rows;
use crate::{Cap, StrokeStyle, TOL};
use gr_base::{Coverage, Error, IRect, Matrix, Path, Point, Result, Seg, try_vec};
use std::sync::{Mutex, PoisonError};

/// Grosor máximo, en píxeles.
const THIN: f64 = 1.0 / 16.0;
/// Segmentos a partir de los que compensa, y píxeles del área por segmento.
const MANY: usize = 4096;
const SPREAD: usize = 16;
/// Segmentos por tarea, y cuántas como mucho: cada una cuenta los puntos que tiene delante.
const TASK: usize = 1 << 15;
const TASKS: usize = 32;
/// Contadores que puede haber a la vez entre todas las tareas de un trazo: 256 MB.
const CELLS: usize = 1 << 26;
/// Filas que se juntan a la vez.
const TALL: usize = 32;
/// Un píxel entero en las unidades de un contador, y desde dónde ya no hace falta sumar más.
const ONE: f64 = 16777216.0;
const PLENTY: u32 = 1 << 30;
/// Trabajo ([`crate::spent`]) de cada segmento y de cada píxel que cruza.
const STEP: u64 = 5;

/// Tinta de un trazo por píxel de `area`. Se suma en enteros y a trozos: el resultado no depende del reparto. Cada tarea
/// tiene sus contadores: si los comparten, los hilos se quitan las líneas de caché y cada suma cuesta diez veces más.
///
/// ponytail: donde dos segmentos se pisan, su tinta se suma (hasta llenar el píxel) en vez de unirse. En cruces es un
/// error de segundo orden; si aparecen trazos con cada segmento repetido, habrá que quitar los repetidos antes.
pub struct Ink {
    area: IRect,
    /// Lo que llevan las tareas que han acabado. La siguiente que empieza sigue con uno: no hay más que hilos.
    drops: Mutex<Vec<Drops>>,
}

impl Ink {
    /// `None` si el trazo no es de esta clase: lo dibuja mejor el camino general.
    pub fn new(path: &Path, style: &StrokeStyle, m: &Matrix, area: IRect) -> Result<Option<Ink>> {
        let wide = style.width * m.a.hypot(m.b).hypot(m.c.hypot(m.d));
        let n = area.width().saturating_mul(area.height());
        if path.len() < MANY || !(wide > 0.0 && wide <= THIN) || !style.dash.is_empty() || n / SPREAD > path.len() {
            return Ok(None);
        }
        Ok(Some(Ink { area, drops: Mutex::default() }))
    }

    /// En cuántas partes repartir `n` segmentos. Cada una puede tocar todas las filas: entre todas, [`CELLS`] como mucho.
    pub fn tasks(&self, n: usize) -> usize {
        let cells = (self.area.width() * self.area.height()).max(1);
        n.div_ceil(TASK).min(CELLS / cells).clamp(1, TASKS)
    }

    /// Deposita los segmentos `from..to` de `path`.
    pub fn stroke(&self, path: &Path, style: &StrokeStyle, m: &Matrix, from: usize, to: usize) -> Result<()> {
        let zero = Point::default();
        // Área por unidad de longitud, y la de cada extremo: medio remate.
        let line = style.width * m.det().abs();
        let end = match style.cap {
            Cap::Butt => 0.0,
            Cap::Round => std::f64::consts::FRAC_PI_8 * style.width * line,
            Cap::Square => 0.5 * style.width * line,
        };
        // Cada punto, con su sitio en la página: es final de un segmento y principio del siguiente.
        let put = |p: Point| (p, m.apply(p));
        let (mut start, mut cur, mut drawn) = (put(zero), put(zero), false);
        let lock = || self.drops.lock().unwrap_or_else(PoisonError::into_inner);
        let free = lock().pop();
        let mut drops = match free {
            Some(drops) => drops,
            None => Drops { area: self.area, cells: try_vec(self.area.height(), Vec::new())?, work: 0, lost: false },
        };
        let seg = |drops: &mut Drops, a: (Point, Point), b: (Point, Point)| {
            let (dx, dy) = (b.0.x - a.0.x, b.0.y - a.0.y);
            drops.line(a.1, b.1, (dx * dx + dy * dy).sqrt() * line)
        };
        // El cierre de una recta y la vuelta de un rectángulo sin alto pisan exactamente la ida.
        let mut last = None;
        let straight = |drops: &mut Drops, last: &mut Option<Point>, a: (Point, Point), b: (Point, Point), on: bool| {
            if a.0 != b.0 {
                if on && *last != Some(b.0) {
                    seg(drops, a, b);
                }
                *last = Some(a.0);
            }
        };
        // Lo que cuenta de lo anterior es dónde empezó el contorno y dónde está: basta con ir desde su `Move`.
        let mut back = from.min(64);
        while back < from && !path.segs_from(from - back).take(back).any(|s| matches!(s, Seg::Move(_))) {
            back = (8 * back).min(from);
        }
        for (i, s) in (from - back..to).zip(path.segs_from(from - back)) {
            let on = i >= from;
            match s {
                Seg::Move(p) => {
                    if on && drawn {
                        drops.line(start.1, start.1, end);
                        drops.line(cur.1, cur.1, end);
                    }
                    last = None;
                    start = put(p);
                    (cur, drawn) = (start, false);
                }
                Seg::Line(p) => {
                    let p = put(p);
                    straight(&mut drops, &mut last, cur, p, on);
                    (cur, drawn) = (p, true);
                }
                Seg::Curve(a, b, p) => {
                    last = None;
                    let p = put(p);
                    if on {
                        let c = [cur.0, a, b, p.0];
                        let n = steps(&c.map(|p| m.apply(p)), TOL).min(1024.0) as u32;
                        let mut from = cur;
                        for i in 1..=n {
                            let to = if i == n { p } else { put(point(&c, i as f64 / n as f64)) };
                            seg(&mut drops, from, to);
                            from = to;
                        }
                    }
                    (cur, drawn) = (p, true);
                }
                Seg::Close => {
                    straight(&mut drops, &mut last, cur, start, on);
                    (cur, drawn) = (start, false);
                }
            }
        }
        if drawn && to >= path.len() {
            drops.line(start.1, start.1, end);
            drops.line(cur.1, cur.1, end);
        }
        crate::fill::spend(std::mem::take(&mut drops.work));
        if drops.lost {
            return Err(Error::Limit("memoria de la tinta"));
        }
        lock().push(drops);
        Ok(())
    }

    /// Junta lo de todas las tareas: hasta que se dibuje, una rejilla y no una por hilo.
    pub fn finish(&mut self) {
        let drops = self.drops.get_mut().unwrap_or_else(PoisonError::into_inner);
        if drops.len() < 2 {
            return;
        }
        let height = self.area.height();
        let mut rows: Vec<Vec<Vec<u32>>> = vec![Vec::new(); height];
        for d in drops.drain(1..) {
            rows.iter_mut().zip(d.cells).filter(|r| !r.1.is_empty()).for_each(|(all, r)| all.push(r));
        }
        let cells = &mut drops[0].cells;
        let jobs: Vec<_> = cells.chunks_mut(TALL).zip(rows.chunks_mut(TALL)).map(Mutex::new).collect();
        gr_base::pool::run(jobs.len(), |i| {
            let (cells, rows) = &mut *jobs[i].lock().unwrap_or_else(PoisonError::into_inner);
            for (sum, rows) in cells.iter_mut().zip(rows.iter_mut()) {
                for row in rows.drain(..) {
                    if sum.is_empty() {
                        *sum = row;
                    } else {
                        sum.iter_mut().zip(&row).for_each(|(a, b)| *a = a.saturating_add(*b));
                    }
                }
            }
        });
    }

    /// La cobertura que resulta en `part`, que tiene que estar dentro del área.
    pub fn coverage(&self, part: IRect) -> Result<Coverage> {
        let mut rows = Rows::default();
        let drops = self.drops.lock().unwrap_or_else(PoisonError::into_inner);
        let mut sum: Vec<u32> = try_vec(part.width(), 0)?;
        for y in part.y0..part.y1 {
            sum.fill(0);
            for row in drops.iter().map(|d| &d.cells[(y - self.area.y0) as usize]).filter(|r| !r.is_empty()) {
                let row = &row[(part.x0 - self.area.x0) as usize..];
                sum.iter_mut().zip(row).for_each(|(a, b)| *a = a.saturating_add(*b));
            }
            for (x, &c) in sum.iter().enumerate() {
                rows.run(x, 1, (c as f64 / ONE).min(1.0));
            }
            rows.end()?;
        }
        let mut out = Coverage { area: part, rows: vec![0], spans: rows.spans, values: rows.values };
        out.rows.extend(rows.ends);
        out.spans.iter_mut().for_each(|s| s.x += part.x0);
        Ok(out)
    }
}

/// Lo que deja caer una tarea.
struct Drops {
    area: IRect,
    /// Por filas, y cada una se pide al tocarla: lo normal es que un trozo del trazado caiga en unas pocas.
    cells: Vec<Vec<u32>>,
    work: u64,
    /// No hubo memoria para alguna fila.
    lost: bool,
}

impl Drops {
    #[inline(always)]
    fn put(&mut self, x: i64, y: i64, ink: f64) {
        // Lo de antes del área da un número enorme: tampoco está.
        let (x, y) = (x.wrapping_sub(self.area.x0 as i64) as usize, y.wrapping_sub(self.area.y0 as i64) as usize);
        let Some(row) = self.cells.get_mut(y) else { return };
        if row.is_empty() {
            match try_vec(self.area.width(), 0) {
                Ok(new) => *row = new,
                Err(_) => self.lost = true,
            }
        }
        if let Some(c) = row.get_mut(x) {
            *c += if *c < PLENTY { (ink.min(1.0) * ONE + 0.5) as u32 } else { 0 };
        }
    }

    /// Reparte `ink` por igual a lo largo de `p`-`q`.
    fn line(&mut self, p: Point, q: Point, ink: f64) {
        let n = self.spread(p, q, ink);
        self.work += STEP * (1 + n);
    }

    fn holds(&self, p: Point) -> bool {
        let a = self.area;
        (p.x >= a.x0 as f64) & (p.x < a.x1 as f64) & (p.y >= a.y0 as f64) & (p.y < a.y1 as f64)
    }

    /// Lo de `line`; devuelve los píxeles que toca.
    fn spread(&mut self, p: Point, q: Point, ink: f64) -> u64 {
        let (dx, dy) = (q.x - p.x, q.y - p.y);
        // Lo más repetido: de lado a lado o de arriba abajo, y corto. Son las cuentas de abajo sin preguntar cuántos
        // píxeles cruza, uno o dos, que no hay quien lo adivine.
        if (dx == 0.0) != (dy == 0.0) && dx.abs() + dy.abs() < 1.0 && self.holds(p) && self.holds(q) {
            let (o, d) = if dy == 0.0 { (p.x, dx) } else { (p.y, dy) };
            let edge = if d > 0.0 { o.floor() + 1.0 } else { o.ceil() - 1.0 };
            let t = ((edge - o) / d).min(1.0);
            for (t0, t1) in [(0.0, t), (t, 1.0)] {
                let mid = 0.5 * (t0 + t1);
                self.put((p.x + dx * mid).floor() as i64, (p.y + dy * mid).floor() as i64, ink * (t1 - t0));
            }
            return 1 + (t < 1.0) as u64;
        }
        if p.x.floor() == q.x.floor() && p.y.floor() == q.y.floor() {
            self.put(p.x.floor() as i64, p.y.floor() as i64, ink);
            return 1;
        }
        // Lo que cae dentro del área.
        let (mut t0, mut t1) = (0.0f64, 1.0f64);
        let a = self.area;
        for (o, e, d, lo, hi) in [(p.x, q.x, dx, a.x0, a.x1), (p.y, q.y, dy, a.y0, a.y1)] {
            // Entre dos puntos de dentro no hay nada que quitar: las divisiones darían 0 y 1.
            if o.min(e) >= lo as f64 && o.max(e) < hi as f64 {
                continue;
            }
            let (u, v) = ((lo as f64 - o) / d, (hi as f64 - o) / d);
            if d == 0.0 {
                if o < lo as f64 || o >= hi as f64 {
                    return 0;
                }
            } else {
                t0 = t0.max(u.min(v));
                t1 = t1.min(u.max(v));
            }
        }
        // También descarta lo que no sea finito.
        if t0.partial_cmp(&t1) != Some(std::cmp::Ordering::Less) {
            return 0;
        }
        // De una línea de la rejilla a la siguiente.
        let next = |o: f64, d: f64| {
            let at = o + d * t0;
            let edge = if d > 0.0 { at.floor() + 1.0 } else { at.ceil() - 1.0 };
            if d == 0.0 { (f64::INFINITY, 0.0) } else { ((edge - o) / d, 1.0 / d.abs()) }
        };
        let ((mut tx, sx), (mut ty, sy)) = (next(p.x, dx), next(p.y, dy));
        let most = (a.width() + a.height() + 2) as u64;
        for n in 0..most {
            if t0 >= t1 {
                return n;
            }
            let t = tx.min(ty).min(t1);
            let mid = 0.5 * (t0 + t);
            self.put((p.x + dx * mid).floor() as i64, (p.y + dy * mid).floor() as i64, ink * (t - t0));
            if tx <= t {
                tx += sx;
            }
            if ty <= t {
                ty += sy;
            }
            t0 = t;
        }
        most
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_a_line_does_not_double_its_ink() {
        let area = IRect::new(0, 0, 2, 1);
        let style = StrokeStyle { width: 0.02, ..StrokeStyle::default() };
        let mut p = Path::new();
        p.move_to(Point::default());
        p.line_to(Point { x: 2., y: 0. });
        p.close();
        for split in [0, 2] {
            let ink = Ink { area, drops: Mutex::default() };
            ink.stroke(&p, &style, &Matrix::IDENTITY, 0, split).unwrap();
            ink.stroke(&p, &style, &Matrix::IDENTITY, split, p.len()).unwrap();
            assert!((ink.coverage(area).unwrap().values[0] - 0.02).abs() < 1e-6);
        }
    }

    /// Una rejilla torcida de líneas finísimas da lo mismo que el camino general, en un hilo o a trozos.
    #[test]
    fn matches_the_outline() {
        let mut p = Path::new();
        for i in 0..2100 {
            let (x, y) = ((i % 60) as f64 * 1.37, (i / 60) as f64 * 2.3);
            p.move_to(Point { x, y });
            p.curve_to(Point { x: x + 0.3, y }, Point { x: x + 0.9, y: y + 0.4 }, Point { x: x + 1.1, y: y + 1.9 });
            if i % 3 == 0 {
                p.close();
            }
        }
        let style = StrokeStyle { width: 0.02, cap: Cap::Round, ..StrokeStyle::default() };
        let m = Matrix::new(0.8, 0.5, -0.4, 0.9, 30.0, -3.0);
        let area = IRect::new(0, 0, 100, 110);
        let ink = Ink::new(&p, &style, &m, area).unwrap().unwrap();
        assert_eq!((ink.tasks(p.len()), ink.tasks(1 << 20)), (1, 32));
        // En una página enorme no puede haber una rejilla por hilo.
        let huge = Ink { area: IRect::new(0, 0, 4000, 5656), drops: Mutex::default() };
        assert_eq!(huge.tasks(1 << 21), 2);
        for i in 0..7 {
            ink.stroke(&p, &style, &m, i * 700, (i + 1) * 700).unwrap();
        }
        let got = ink.coverage(area).unwrap();
        assert!(got.is_valid());
        let want = crate::stroke(&p, &style, &m, area).unwrap();
        let (mut a, mut b) = ([0.0; 100], [0.0; 100]);
        let (mut sum, mut total) = (0.0, 0.0);
        for y in 0..110 {
            got.dense_row(y, 0, &mut a);
            want.dense_row(y, 0, &mut b);
            for (g, w) in a.iter().zip(&b) {
                assert!((g - w).abs() < 0.02, "{y} {g} {w}");
                sum += g - w;
                total += w;
            }
        }
        assert!(total > 50.0 && (sum / total).abs() < 0.02, "{sum} {total}");
    }
}
