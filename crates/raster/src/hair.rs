//! Trazos de muchísimos segmentos mucho más finos que un píxel. Su contorno serían millones de aristas para nada: lo que
//! se ve de cada segmento es su área, grosor por longitud, repartida entre los píxeles que cruza.
use crate::edges::{point, steps};
use crate::exact::Rows;
use crate::{Cap, StrokeStyle, TOL};
use gr_base::{Coverage, IRect, Matrix, Path, Point, Result, Seg, try_vec};
use std::cell::Cell;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// Grosor máximo, en píxeles.
const THIN: f64 = 1.0 / 16.0;
/// Segmentos a partir de los que compensa, y píxeles del área por segmento.
const MANY: usize = 4096;
const SPREAD: usize = 16;
/// Un píxel entero en las unidades de un contador, y desde dónde ya no hace falta sumar más.
const ONE: f64 = 16777216.0;
const PLENTY: u32 = 1 << 30;
/// Trabajo ([`crate::spent`]) de cada segmento y de cada píxel que cruza.
const STEP: u64 = 5;

/// Tinta de un trazo por píxel de `area`. Se suma en enteros y desde varios hilos: el resultado no depende del reparto.
///
/// ponytail: donde dos segmentos se pisan, su tinta se suma (hasta llenar el píxel) en vez de unirse. En cruces es un
/// error de segundo orden; si aparecen trazos con cada segmento repetido, habrá que quitar los repetidos antes.
pub struct Ink {
    area: IRect,
    cells: Vec<AtomicU32>,
}

impl Ink {
    /// `None` si el trazo no es de esta clase: lo dibuja mejor el camino general.
    pub fn new(path: &Path, style: &StrokeStyle, m: &Matrix, area: IRect) -> Result<Option<Ink>> {
        let wide = style.width * m.a.hypot(m.b).hypot(m.c.hypot(m.d));
        let n = area.width().saturating_mul(area.height());
        if path.len() < MANY || !(wide > 0.0 && wide <= THIN) || !style.dash.is_empty() || n / SPREAD > path.len() {
            return Ok(None);
        }
        let cells = try_vec(n, 0u32)?.into_iter().map(AtomicU32::new).collect();
        Ok(Some(Ink { area, cells }))
    }

    /// Deposita los segmentos `from..to` de `path`.
    pub fn stroke(&self, path: &Path, style: &StrokeStyle, m: &Matrix, from: usize, to: usize) {
        let zero = Point::default();
        // Área por unidad de longitud, y la de cada extremo: medio remate.
        let line = style.width * m.det().abs();
        let end = match style.cap {
            Cap::Butt => 0.0,
            Cap::Round => std::f64::consts::FRAC_PI_8 * style.width * line,
            Cap::Square => 0.5 * style.width * line,
        };
        let (mut start, mut cur, mut drawn) = (zero, zero, false);
        let work = Cell::new(0);
        let lay = |p: Point, q: Point, ink: f64| work.set(work.get() + STEP * (1 + self.line(p, q, ink)));
        let seg = |a: Point, b: Point| {
            let (dx, dy) = (b.x - a.x, b.y - a.y);
            lay(m.apply(a), m.apply(b), (dx * dx + dy * dy).sqrt() * line)
        };
        // El cierre de una recta y la vuelta de un rectángulo sin alto pisan exactamente la ida.
        let mut last = None;
        let straight = |last: &mut Option<Point>, a, b, on: bool| {
            if a != b {
                if on && *last != Some(b) {
                    seg(a, b);
                }
                *last = Some(a);
            }
        };
        let cap = |p: Point| lay(m.apply(p), m.apply(p), end);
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
                        cap(start);
                        cap(cur);
                    }
                    last = None;
                    (start, cur, drawn) = (p, p, false);
                }
                Seg::Line(p) => {
                    straight(&mut last, cur, p, on);
                    (cur, drawn) = (p, true);
                }
                Seg::Curve(a, b, p) => {
                    last = None;
                    if on {
                        let c = [cur, a, b, p];
                        let n = steps(&c.map(|p| m.apply(p)), TOL).min(1024.0) as u32;
                        let mut from = cur;
                        for i in 1..=n {
                            let to = if i == n { p } else { point(&c, i as f64 / n as f64) };
                            seg(from, to);
                            from = to;
                        }
                    }
                    (cur, drawn) = (p, true);
                }
                Seg::Close => {
                    straight(&mut last, cur, start, on);
                    (cur, drawn) = (start, false);
                }
            }
        }
        if drawn && to >= path.len() {
            cap(start);
            cap(cur);
        }
        crate::fill::spend(work.get());
    }

    fn put(&self, x: i64, y: i64, ink: f64) {
        let (x, y) = (x - self.area.x0 as i64, y - self.area.y0 as i64);
        if x >= 0 && y >= 0 && (x as usize) < self.area.width() && (y as usize) < self.area.height() {
            let c = &self.cells[y as usize * self.area.width() + x as usize];
            // Cada sumando es menor que un píxel: aun con todos los hilos a la vez, no desborda.
            if c.load(Relaxed) < PLENTY {
                c.fetch_add((ink.min(1.0) * ONE + 0.5) as u32, Relaxed);
            }
        }
    }

    /// Reparte `ink` por igual a lo largo de `p`-`q`. Devuelve los píxeles que toca.
    fn line(&self, p: Point, q: Point, ink: f64) -> u64 {
        if p.x.floor() == q.x.floor() && p.y.floor() == q.y.floor() {
            self.put(p.x.floor() as i64, p.y.floor() as i64, ink);
            return 1;
        }
        let (dx, dy) = (q.x - p.x, q.y - p.y);
        // Lo que cae dentro del área.
        let (mut t0, mut t1) = (0.0f64, 1.0f64);
        let a = self.area;
        for (o, d, lo, hi) in [(p.x, dx, a.x0, a.x1), (p.y, dy, a.y0, a.y1)] {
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

    /// La cobertura que resulta en `part`, que tiene que estar dentro del área.
    pub fn coverage(&self, part: IRect) -> Result<Coverage> {
        let mut rows = Rows::default();
        for y in part.y0..part.y1 {
            let at = (y - self.area.y0) as usize * self.area.width() + (part.x0 - self.area.x0) as usize;
            for (x, c) in self.cells[at..at + part.width()].iter().enumerate() {
                rows.run(x, 1, (c.load(Relaxed) as f64 / ONE).min(1.0));
            }
            rows.end()?;
        }
        let mut out = Coverage { area: part, rows: vec![0], spans: rows.spans, values: rows.values };
        out.rows.extend(rows.ends);
        out.spans.iter_mut().for_each(|s| s.x += part.x0);
        Ok(out)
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
            let ink = Ink { area, cells: vec![AtomicU32::new(0), AtomicU32::new(0)] };
            ink.stroke(&p, &style, &Matrix::IDENTITY, 0, split);
            ink.stroke(&p, &style, &Matrix::IDENTITY, split, p.len());
            assert!((ink.cells[0].load(Relaxed) as f64 / ONE - 0.02).abs() < 1e-6);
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
        for i in 0..7 {
            ink.stroke(&p, &style, &m, i * 700, (i + 1) * 700);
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
