//! Trazos y guiones.
//!
//! Todo se calcula en el espacio de la pluma (el de usuario) y se transforma al final. El contorno es una unión de piezas
//! recorridas en el mismo sentido, así que la regla no nula da la unión exacta por mucho que se pisen. Cuando la unión
//! entre dos segmentos lo permite, las piezas se encadenan en un solo contorno para ahorrar aristas.
use crate::edges::{point, steps};
use crate::{TOL, fill};
use gr_base::{Coverage, Error, FillRule, IRect, Matrix, Path, Point, Result, Seg};
use std::cell::Cell;
use std::f64::consts::PI;
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Cap {
    #[default]
    Butt,
    Round,
    Square,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Join {
    #[default]
    Miter,
    Round,
    Bevel,
}

/// Parámetros de trazo del estado gráfico, en unidades de usuario.
#[derive(Debug, Clone, PartialEq)]
pub struct StrokeStyle {
    /// 0 es la línea más fina: 1 px de dispositivo.
    pub width: f64,
    pub cap: Cap,
    pub join: Join,
    pub miter: f64,
    /// Vacío, todo ceros o con valores no válidos: línea continua. Una lista impar se recorre dos veces.
    pub dash: Arc<[f64]>,
    pub phase: f64,
}

impl Default for StrokeStyle {
    fn default() -> Self {
        StrokeStyle { width: 1.0, cap: Cap::Butt, join: Join::Miter, miter: 10.0, dash: Arc::default(), phase: 0.0 }
    }
}

/// Un patrón de guiones cuyo periodo mide menos que esto en píxeles se integra en vez de dibujarse.
const FINE: f64 = 1.0 / 16.0;
/// Con menos periodos que estos en un segmento se dibujan todos: así cuentan la fase y los extremos.
const PERIODS: f64 = 32.0;
/// Operadores del contorno de los guiones de un trazo en un área, además de los que piden sus tramos; pasado de ahí, error. Con
/// sus aristas, cada uno ocupa unos 60 bytes, y cada hilo puede tener los suyos. Un guion son cinco; con remate redondo, decenas.
const DASHES: usize = 1 << 22;
/// Tramos (sin guiones, también operadores) desde los que un trazo se hace solo, sin otros así a la vez, y los que puede
/// tener. Los de una curva no se saben hasta que se parte.
const ALONE: usize = 1 << 20;
const MOST: usize = 1 << 25;
/// Trabajo ([`super::spent`]) de sacar cada tramo del eje, de cada operador del contorno, y de ordenar las aristas de uno de los
/// guiones, casi todas juntas. Lo que se hace solo cuesta por todos los hilos que esperan.
const PIECE: u64 = 48;
const EDGE: u64 = 12;
const DASH: u64 = 40;
const WAIT: u64 = 4;
/// Puntos de arco que se generan como mucho por trazo; pasado de ahí, error.
const ARCS: usize = 1 << 23;
/// Pasos de una curva que se miran juntos cuando son muchos: casi todos los de una enorme caen lejos de lo que se ve.
const ZONE: u32 = 64;
/// Giro mínimo de la pluma por cuerda, en radianes.
const LEAST: f64 = 1e-3;

/// Cobertura del trazo de `path` (en espacio de usuario) dentro de `area` (dispositivo).
///
/// Los guiones de periodo muy inferior al píxel se integran: la cobertura del trazo continuo por la parte pintada del
/// periodo, remates incluidos. Lo decide cada segmento comparando su periodo en dispositivo con el píxel.
pub fn stroke(path: &Path, style: &StrokeStyle, ctm: &Matrix, area: IRect) -> Result<Coverage> {
    stroke_with_tint(path, style, ctm, area).map(|(c, _)| c)
}

/// Como [`stroke`], con la cobertura de una pasada integrada en el interior del trazo, si la hay.
pub fn stroke_with_tint(
    path: &Path,
    style: &StrokeStyle,
    ctm: &Matrix,
    area: IRect,
) -> Result<(Coverage, Option<f32>)> {
    let o = outline(path, style, ctm, area, Some(area.y0..area.y1), true)?;
    let before = super::spent();
    let c = cover(&o, area);
    let wait = if o.turn.is_some() { WAIT } else { 1 };
    super::fill::spend(before + wait * (DASH * o.solid.len() as u64 + super::spent()));
    Ok((c?, (!o.faint.is_empty()).then_some(o.alpha as f32)))
}

/// La cobertura de los guiones sueltos más la de los integrados.
fn cover(o: &Outline, area: IRect) -> Result<Coverage> {
    let mut passes = o.faint.iter();
    let Some((_, first)) = passes.next() else {
        return fill(&o.solid, FillRule::NonZero, area);
    };
    let mut c = fill(first, FillRule::NonZero, area)?;
    scale(&mut c, o.alpha as f32)?;
    // Las paralelas en fase y el interior de los giros ya están unidos por la regla no nula.
    // En otra dirección se cubre en promedio la misma fracción de lo que quedó libre.
    for (_, pass) in passes {
        let next = fill(pass, FillRule::NonZero, area)?;
        c = join(&c, &next, |a, b| a + (1.0 - a) * o.alpha * b)?;
    }
    if o.solid.is_empty() {
        return Ok(c);
    }
    // Sin pasar de 1: las dos partes del trazo son contiguas, no se pisan salvo en cruces.
    join(&c, &fill(&o.solid, FillRule::NonZero, area)?, |p, q| (p + q).min(1.0))
}

/// Contorno del trazo en espacio de dispositivo, para rellenar con la regla no nula. `area` solo sirve para no
/// generar guiones que no se ven. Los guiones subpíxel salen uno a uno; si son demasiados, error.
pub fn stroke_outline(path: &Path, style: &StrokeStyle, ctm: &Matrix, area: IRect) -> Result<Path> {
    Ok(outline(path, style, ctm, area, None, false)?.solid)
}

/// Tramos en los que se parte el eje de `path`, más o menos. Con guiones se dan todos en cada área que se pida, aunque caigan
/// lejos: la fase sale de la longitud.
pub fn pieces(path: &Path, ctm: &Matrix) -> usize {
    let mut cur = Point::default();
    path.segs().fold(0, |n, s| match s {
        Seg::Move(p) | Seg::Line(p) => {
            cur = p;
            n + 1
        }
        Seg::Curve(a, b, p) => {
            let c = [std::mem::replace(&mut cur, p), a, b, p].map(|p| ctm.apply(p));
            n + steps(&c, TOL).clamp(1.0, 16384.0) as usize
        }
        Seg::Close => n + 1,
    })
}

/// Turno de un contorno enorme: mientras no se suelte no se hace otro.
pub type Turn = Option<MutexGuard<'static, ()>>;

/// Espera ese turno.
pub fn alone() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Como [`stroke_outline`], sin los subtrazados que no llegan a `rows` ni los lados que caen encima o debajo: rellenado dentro
/// de esas filas sale lo mismo.
pub fn stroke_rows(
    path: &Path,
    style: &StrokeStyle,
    ctm: &Matrix,
    area: IRect,
    rows: Range<i32>,
) -> Result<(Path, Turn)> {
    outline(path, style, ctm, area, Some(rows), false).map(|o| (o.solid, o.turn))
}

/// Bytes de más que puede ocupar el contorno con una pluma de más de 64 píxeles de radio: cada curva, y cada unión o
/// remate redondo, se parte en tantas cuerdas como pida su giro. Quien acumula contornos los cobra antes de hacerlos.
pub fn wide_outline(path: &Path, style: &StrokeStyle, ctm: &Matrix) -> u64 {
    // Cuerdas por radián, como en `curve` y en `Nib::turn`.
    let chords = (0.5 * style.width * stretch(ctm) / (8.0 * TOL)).sqrt().min(1.0 / LEAST);
    if chords.is_nan() || chords < 20.0 {
        return 0;
    }
    let curves = path.segs().filter(|s| matches!(s, Seg::Curve(..))).count();
    let round = if style.cap == Cap::Round || style.join == Join::Round { path.len() } else { 0 };
    (1000 * curves + 200 * round) as u64 * chords as u64
}

/// Las piezas de [`stroke`], para quien necesite saber dónde cae cada una: el contorno de lo que se pinta entero, el
/// de los tramos cuyos guiones se integran y la parte pintada de su periodo. Este factor corresponde a una pasada.
/// Donde se cruzan varias, la cobertura de [`stroke`] ya tiene en cuenta lo que tapa cada una.
pub fn stroke_parts(path: &Path, style: &StrokeStyle, ctm: &Matrix, area: IRect) -> Result<(Path, Path, f64)> {
    let o = outline(path, style, ctm, area, None, true)?;
    let mut passes = o.faint.into_iter().map(|(_, p)| p);
    let mut faint = passes.next().unwrap_or_default();
    for pass in passes {
        super::fill::spend(EDGE * pass.len() as u64);
        faint.append(&pass);
    }
    Ok((o.solid, faint, o.alpha))
}

fn scale(c: &mut Coverage, k: f32) -> Result<()> {
    if k >= 1.0 {
        return Ok(());
    }
    // Los valores pueden estar compartidos entre filas: se escalan una vez, y los tramos llenos comparten otros nuevos.
    c.values.iter_mut().for_each(|v| *v *= k);
    let most = c.spans.iter().filter(|s| s.at == gr_base::FULL).map(|s| s.len).max().unwrap_or(0);
    let at = c.values.len();
    c.values.try_reserve(most as usize).map_err(|_| Error::Limit("cobertura"))?;
    c.values.resize(at + most as usize, k);
    if c.values.len() >= u32::MAX as usize {
        return Err(Error::Limit("cobertura"));
    }
    c.spans.iter_mut().filter(|s| s.at == gr_base::FULL).for_each(|s| s.at = at as u32);
    Ok(())
}

/// `f` de lo que cubren las dos en cada píxel.
fn join(a: &Coverage, b: &Coverage, f: impl Fn(f64, f64) -> f64) -> Result<Coverage> {
    let w = a.area.width();
    let (mut p, mut q) = (gr_base::try_vec(w, 0.0f32)?, gr_base::try_vec(w, 0.0f32)?);
    let mut rows = crate::exact::Rows::default();
    let mut out = Coverage {
        area: a.area,
        rows: gr_base::try_vec(a.area.height() + 1, 0)?,
        spans: Vec::new(),
        values: Vec::new(),
    };
    for y in a.area.y0..a.area.y1 {
        if !(a.row(y).is_empty() && b.row(y).is_empty()) {
            super::fill::spend(8 * w as u64);
            a.dense_row(y, a.area.x0, &mut p);
            b.dense_row(y, a.area.x0, &mut q);
            for (x, (p, q)) in p.iter().zip(&q).enumerate() {
                rows.run(x, 1, f(*p as f64, *q as f64));
            }
        }
        rows.end()?;
    }
    out.rows[1..].copy_from_slice(&rows.ends);
    out.spans = rows.spans;
    out.spans.iter_mut().for_each(|s| s.x += a.area.x0);
    out.values = rows.values;
    Ok(out)
}

fn add(p: Point, d: Point, k: f64) -> Point {
    Point { x: p.x + d.x * k, y: p.y + d.y * k }
}
fn sub(a: Point, b: Point) -> Point {
    Point { x: a.x - b.x, y: a.y - b.y }
}
fn dot(a: Point, b: Point) -> f64 {
    a.x * b.x + a.y * b.y
}
fn cross(a: Point, b: Point) -> f64 {
    a.x * b.y - a.y * b.x
}
/// Normal izquierda.
fn left(t: Point) -> Point {
    Point { x: -t.y, y: t.x }
}
fn unit(d: Point) -> Option<Point> {
    let l = d.x.hypot(d.y);
    (l > 0.0 && l.is_finite()).then_some(Point { x: d.x / l, y: d.y / l })
}
fn finite(p: Point) -> bool {
    p.x.is_finite() && p.y.is_finite()
}

/// Mayor factor de escala de la parte lineal.
pub(crate) fn stretch(m: &Matrix) -> f64 {
    let (p, q) = ((m.a + m.d).hypot(m.b - m.c), (m.a - m.d).hypot(m.b + m.c));
    0.5 * (p + q)
}

/// Tramo del eje: de `a` a `b`, con las tangentes en los extremos (iguales si es recto).
#[derive(Clone, Copy, Debug)]
struct Piece {
    a: Point,
    b: Point,
    ta: Point,
    tb: Point,
    len: f64,
    /// Continúa una curva: con el anterior no hay unión que dibujar, solo el giro de la pluma.
    smooth: bool,
    /// Vale por una zona lejana de una curva con guiones, y `len` es lo que mide de verdad, en unidades de guion.
    zone: bool,
}

impl Piece {
    /// Lo que mide en unidades de guion.
    fn measure(&self, metric: &Matrix) -> f64 {
        let t = metric.apply_vec(sub(self.b, self.a));
        if self.zone { self.len } else { t.x.hypot(t.y) }
    }
}

struct Outline {
    solid: Path,
    faint: Vec<(Point, Path)>,
    alpha: f64,
    turn: Turn,
}

impl Outline {
    /// Una pasada por dirección, manteniendo juntos los dos lados de cada giro. La tangente
    /// inicial identifica al subtrazado completo, incluso si se repite con curvas o cerrado.
    /// Para acotar los barridos, a partir de ocho direcciones se usa la más cercana.
    fn pass(&mut self, t: Point) -> &mut Path {
        let mut best = (f64::INFINITY, 0);
        for (i, (other, _)) in self.faint.iter().enumerate() {
            let sin = cross(t, *other).abs();
            if sin < best.0 {
                best = (sin, i);
            }
        }
        super::fill::spend(8 * self.faint.len() as u64);
        let i = if best.0 > 1e-10 && self.faint.len() < 8 {
            self.faint.push((t, Path::new()));
            self.faint.len() - 1
        } else {
            best.1
        };
        &mut self.faint[i].1
    }

    fn faint_len(&self) -> usize {
        self.faint.iter().map(|(_, p)| p.len()).sum()
    }

    /// Con `n` tramos y operadores, ¿sigue cabiendo? Desde [`ALONE`] espera su turno.
    fn room(&mut self, n: usize) -> Result<()> {
        let n = n + self.faint_len();
        if n > MOST {
            return Err(Error::Limit("tamaño del trazo"));
        }
        if n > ALONE && self.turn.is_none() {
            self.turn = Some(alone());
        }
        Ok(())
    }
}

/// `rows`, si está, son las únicas filas que importan: un subtrazado continuo que no llega a ellas se deja en un punto.
fn outline(
    path: &Path,
    style: &StrokeStyle,
    ctm: &Matrix,
    area: IRect,
    rows: Option<Range<i32>>,
    fine: bool,
) -> Result<Outline> {
    if !style.width.is_finite() || ![ctm.a, ctm.b, ctm.c, ctm.d, ctm.e, ctm.f].iter().all(|v| v.is_finite()) {
        return Err(Error::Syntax("trazo no finito"));
    }
    // La línea más fina es una pluma de 1 px en dispositivo; los guiones siguen midiéndose en usuario.
    let thin = style.width == 0.0;
    let (pen, hw) = if thin { (Matrix::IDENTITY, 0.5) } else { (*ctm, 0.5 * style.width.abs()) };
    let mut o = Outline { solid: Path::new(), faint: Vec::new(), alpha: 0.0, turn: None };
    let Some(_) = pen.invert() else { return Ok(o) }; // CTM singular: el trazo no tiene área
    let moved;
    let path = if thin {
        moved = path.transform(ctm);
        &moved
    } else {
        path
    };
    let unit_of = if thin { ctm.invert() } else { Some(Matrix::IDENTITY) };
    let big = stretch(&pen);
    let tol = TOL / big;
    let dash = unit_of.and_then(|m| Dash::new(style, m, hw, if thin { stretch(ctm) } else { 1.0 }, big));
    o.alpha = dash.as_ref().map_or(0.0, |d| d.alpha);
    let turn = 2.0 * (1.0 - (tol / hw).min(1.0)).acos();
    let nib = Nib {
        hw,
        turn: turn.clamp(LEAST, PI / 4.0), /* 0,02 px hasta radios de 1,6e5 px */
        join: style.join,
        miter: style.miter,
        pen,
    };
    let far = 4.0 * hw * big; // de sobra para remates; los ingletes largos solo hacen conservador el recorte
    // El criterio usa el trazado completo, sin depender de la banda. Con cientos de miles de
    // periodos subpíxel integramos también los segmentos que por separado serían cortos.
    let integrate = fine
        && dash.as_ref().is_some_and(|d| {
            if d.joined.is_empty() || d.period * stretch(ctm) >= 1.0 {
                return false;
            }
            let (mut from, mut start, mut length) = (Point::default(), Point::default(), 0.0);
            for seg in path.segs() {
                let to = match seg {
                    Seg::Move(p) => {
                        (start, from) = (p, p);
                        continue;
                    }
                    Seg::Line(p) | Seg::Curve(_, _, p) => p,
                    Seg::Close => start,
                };
                let v = d.metric.apply_vec(sub(to, from));
                length += v.x.hypot(v.y);
                if length > (1 << 18) as f64 * d.period / d.joined.len() as f64 {
                    return true;
                }
                from = to;
            }
            false
        });

    // Por subtrazado, si se queda lejos de `rows`. Con guiones, los de lejos ya no se sacan.
    let mut lost = Vec::new();
    if let (Some(rows), None) = (&rows, &dash) {
        let reach = hw * big * if style.join == Join::Miter { style.miter.max(4.0) } else { 4.0 };
        let mut b = gr_base::Rect::EMPTY;
        let mut end = |b: &mut gr_base::Rect| {
            lost.push(b.y1 + reach <= rows.start as f64 || b.y0 - reach >= rows.end as f64);
            *b = gr_base::Rect::EMPTY;
        };
        for s in path.segs() {
            match s {
                Seg::Move(p) | Seg::Line(p) if !finite(p) => {}
                Seg::Move(p) => {
                    end(&mut b);
                    b.add(pen.apply(p));
                }
                Seg::Line(p) => b.add(pen.apply(p)),
                Seg::Curve(p, q, r) => [p, q, r].iter().for_each(|&p| b.add(pen.apply(p))),
                Seg::Close => {}
            }
        }
        end(&mut b);
    }
    let mut lost = lost.into_iter();
    let mut skip = lost.next().unwrap_or(false);

    // Con guiones, los del subtrazado entero, porque la fase va por longitud. Sin ellos, los de un operador.
    let dashed = dash.is_some() && !integrate;
    let mut pieces: Vec<Piece> = Vec::new();
    // Tramos que se han sacado, se guarden o no.
    let mut made = 0;
    let mut run = Run::new(nib);
    // Lo sacado hasta ahora: sin guiones se dibuja ya; con ellos espera al final del subtrazado.
    let flow = |pieces: &mut Vec<Piece>, run: &mut Run, o: &mut Outline| {
        if integrate && !pieces.is_empty() {
            pieces.drain(..).for_each(|p| run.lay(&p, o));
        } else if !dashed {
            pieces.drain(..).for_each(|p| run.push(&p, &mut o.solid));
        }
        run.trim(&rows, false);
        // Un tramo guardado ocupa lo que cuatro operadores.
        o.room((4 * pieces.len()).max(run.right.len() + run.left.len() + o.solid.len()))
    };
    let finish =
        |pieces: &mut Vec<Piece>, run: &mut Run, at: Option<Point>, drawn: bool, closed: bool, o: &mut Outline| {
            flow(pieces, run, o)?;
            run.trim(&rows, true);
            if let (Some(at), true) = (at, drawn) {
                match &dash {
                    Some(d) if dashed => d.apply(pieces, at, closed, run, area, &rows, fine, o)?,
                    _ => {
                        let out = if integrate {
                            o.pass(run.first.map_or(Point { x: 1., y: 0. }, |p| p.ta))
                        } else {
                            &mut o.solid
                        };
                        if run.first.is_none() && style.cap == Cap::Round {
                            run.dot(at, None, out);
                        }
                        run.end(closed, style.cap, out);
                    }
                }
            }
            pieces.clear();
            Ok::<(), Error>(())
        };
    let grow = |pieces: &mut Vec<Piece>, n: usize| pieces.try_reserve(n).map_err(|_| Error::Limit("memoria del trazo"));
    let (mut start, mut cur, mut drawn) = (None, Point::default(), false);
    for s in path.segs() {
        let (from, to) = match s {
            Seg::Move(p) | Seg::Line(p) | Seg::Curve(_, _, p) if !finite(p) => continue,
            Seg::Move(p) => {
                finish(&mut pieces, &mut run, start, drawn, false, &mut o)?;
                (start, cur, drawn) = (Some(p), p, false);
                skip = lost.next().unwrap_or(false);
                if skip {
                    o.solid.move_to(pen.apply(p));
                }
                continue;
            }
            _ if skip => continue,
            Seg::Close => {
                let Some(p) = start else { continue };
                made += 1;
                pieces.extend(straight(cur, p));
                finish(&mut pieces, &mut run, start, true, true, &mut o)?;
                (cur, drawn) = (p, false);
                continue;
            }
            Seg::Line(p) | Seg::Curve(_, _, p) => {
                if start.is_none() {
                    (start, cur) = (Some(p), p);
                }
                (cur, p)
            }
        };
        match s {
            Seg::Curve(a, b, _) if finite(a) && finite(b) => {
                let c = [from, a, b, to];
                let mut n = steps(&c, tol);
                if n > 1.0 {
                    // Lejos del área no hace falta detalle: solo cuenta la longitud.
                    let away = |c: &[Point; 4]| {
                        let mut r = gr_base::Rect::EMPTY;
                        c.iter().for_each(|&p| r.add(pen.apply(p)));
                        r.x1 + far < area.x0 as f64
                            || r.y1 + far < area.y0 as f64
                            || r.x0 - far > area.x1 as f64
                            || r.y0 - far > area.y1 as f64
                    };
                    let out = away(&c);
                    // ponytail: 16.384 pasos dan 0,02 px hasta curvas de ~7e6 px; más allá habría que afinar cada zona.
                    n = n.min(if out { 32.0 } else { 16384.0 });
                    // Con más radio la pluma ya gira al mínimo (`turn`): partir más la curva no afina nada.
                    let hw = hw.min(8.0 * tol / (LEAST * LEAST));
                    let tol = if out { f64::INFINITY } else { tol };
                    // La fase de los guiones sale de la longitud: con ellos se dan todos los pasos.
                    let metric = dash.as_ref().filter(|_| dashed).map(|d| &d.metric);
                    curve(&c, n as u32, tol, hw, away, metric, &mut pieces, &mut made)?;
                } else {
                    pieces.extend(straight(from, to));
                }
            }
            _ => {
                grow(&mut pieces, 1)?;
                pieces.extend(straight(from, to));
            }
        }
        made += 1;
        flow(&mut pieces, &mut run, &mut o)?;
        (cur, drawn) = (to, true);
    }
    finish(&mut pieces, &mut run, start, drawn, false, &mut o)?;
    let spent = PIECE * made as u64 + EDGE * (o.solid.len() + o.faint_len()) as u64;
    super::fill::spend(if o.turn.is_some() { WAIT * spent } else { spent });
    if run.arcs.get() > ARCS {
        return Err(Error::Limit("arcos del trazo"));
    }
    Ok(o)
}

fn straight(a: Point, b: Point) -> Option<Piece> {
    let d = sub(b, a);
    let t = unit(d)?;
    Some(Piece { a, b, ta: t, tb: t, len: d.x.hypot(d.y), smooth: false, zone: false })
}

fn tangent(c: &[Point; 4], t: f64) -> Option<Point> {
    let s = 1.0 - t;
    let (u, v, w) = (sub(c[1], c[0]), sub(c[2], c[1]), sub(c[3], c[2]));
    let d = add(add(Point { x: u.x * s * s, y: u.y * s * s }, v, 2.0 * s * t), w, t * t);
    let size = u.x.hypot(u.y) + v.x.hypot(v.y) + w.x.hypot(w.y);
    if d.x.hypot(d.y) > 1e-9 * size {
        return unit(d);
    }
    // Controles que coinciden con un extremo: manda el siguiente que no coincida.
    let ends = |p: Point, q: [Point; 3]| q.into_iter().find_map(|q| unit(sub(q, p)));
    if t == 0.0 {
        ends(c[0], [c[1], c[2], c[3]])
    } else if t == 1.0 {
        ends(c[3], [c[2], c[1], c[0]]).map(|d| Point { x: -d.x, y: -d.y })
    } else {
        None // cúspide: vale la cuerda
    }
}

/// El trozo de `c` entre los parámetros `t0` y `t1`.
fn section(c: &[Point; 4], t0: f64, t1: f64) -> [Point; 4] {
    let mix = |a: Point, b: Point, t: f64| add(a, sub(b, a), t);
    [[t0, t0, t0], [t0, t0, t1], [t0, t1, t1], [t1, t1, t1]].map(|[u, v, w]| {
        let [p, q, r] = [0, 1, 2].map(|i| mix(c[i], c[i + 1], u));
        mix(mix(p, q, v), mix(q, r, v), w)
    })
}

/// Curva en tramos que guardan la tangente de sus extremos. Cada uno se parte hasta que también los bordes del trazo, a
/// `hw` del eje, quedan dentro de la tolerancia. Si son muchos, las zonas que `skip` da por lejanas van en uno solo; con
/// `metric` (la de los guiones), midiendo lo que mide la zona. `made` cuenta los tramos sacados.
#[allow(clippy::too_many_arguments)]
fn curve(
    c: &[Point; 4],
    n: u32,
    tol: f64,
    hw: f64,
    skip: impl Fn(&[Point; 4]) -> bool,
    metric: Option<&Matrix>,
    out: &mut Vec<Piece>,
    made: &mut usize,
) -> Result<()> {
    fn part(c: &[Point; 4], (t0, a, ta): End, (t1, b, tb): End, k: (f64, f64), more: u32, out: &mut Vec<Piece>) {
        let d = sub(b, a);
        let Some(dir) = unit(d) else { return };
        let (ta1, tb1) = (ta.unwrap_or(dir), tb.unwrap_or(dir));
        let (len, turn) = (d.x.hypot(d.y), cross(ta1, tb1).abs().atan2(dot(ta1, tb1)));
        if more > 0 && ((len + k.1 * turn) * turn > 8.0 * k.0 || (turn > 0.5 && k.0.is_finite())) {
            let t = 0.5 * (t0 + t1);
            let m = (t, point(c, t), tangent(c, t));
            part(c, (t0, a, ta), m, k, more - 1, out);
            return part(c, m, (t1, b, tb), k, more - 1, out);
        }
        let ok = dot(ta1, dir).min(dot(tb1, dir)).min(dot(ta1, tb1)) > 0.5;
        // Un giro tan brusco es una cúspide: tramo recto, y la pluma gira en los extremos.
        let (ta, tb) = if ok { (ta1, tb1) } else { (dir, dir) };
        out.push(Piece { a, b, ta, tb, len, smooth: true, zone: false });
    }
    type End = (f64, Point, Option<Point>);
    let first = out.len();
    let more = (17 - n.ilog2()).min(10); // como mucho, 2^18 tramos por curva
    let at = |i: u32| -> End {
        let t = i as f64 / n as f64;
        (t, if i == n { c[3] } else { point(c, t) }, tangent(c, t))
    };
    let (mut a, mut i) = (at(0), 0);
    while i < n {
        let end = (i + ZONE).min(n);
        let (from, whole) = (out.len(), (a, at(end)));
        let far = n > 16 * ZONE && skip(&section(c, a.0, end as f64 / n as f64));
        if far && metric.is_none() {
            (a, i) = (whole.1, end);
        }
        out.try_reserve((end - i) as usize).map_err(|_| Error::Limit("memoria del trazo"))?;
        while i < end {
            i += 1;
            let b = at(i);
            part(c, a, b, (tol, hw), more, out);
            a = b;
        }
        // Con guiones, además, se miden.
        *made += (1 + out.len() - from) * if metric.is_some() { 2 } else { 1 };
        if far {
            let last = out.len();
            part(c, whole.0, whole.1, (f64::INFINITY, hw), 0, out);
            if let (Some(m), Some(p)) = (metric, out.get(last)) {
                let p = Piece { len: out[from..last].iter().map(|p| p.measure(m)).sum(), zone: true, ..*p };
                out.truncate(from);
                out.push(p);
            }
        }
        if *made > MOST {
            return Err(Error::Limit("tamaño del trazo"));
        }
    }
    if let Some(p) = out.get_mut(first) {
        p.smooth = false;
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Nib {
    hw: f64,
    /// Giro por cuerda en los arcos.
    turn: f64,
    join: Join,
    miter: f64,
    pen: Matrix,
}

/// Dibuja un tramo continuo de trazo (un subpath entero o un guion).
struct Run {
    nib: Nib,
    first: Option<Piece>,
    prev: Option<Piece>,
    /// Los dos bordes del contorno abierto; el izquierdo se recorre de vuelta.
    right: Vec<Point>,
    left: Vec<Point>,
    /// Los puntos que dejó en ellos el último [`Run::trim`].
    kept: usize,
    whole: bool,
    /// Racha de tramos en que la pluma retrocede por el lado `back`: su borde interior y los centros de giro.
    fan: Vec<Point>,
    hubs: Vec<Point>,
    back: f64,
    /// Puntos de arco gastados.
    arcs: Cell<usize>,
    /// Primer tramo de la línea, si [`Run::lay`] la ha cortado.
    start: Option<Piece>,
}

impl Run {
    fn new(nib: Nib) -> Self {
        Run {
            nib,
            first: None,
            prev: None,
            right: Vec::new(),
            left: Vec::new(),
            kept: 0,
            whole: true,
            fan: Vec::new(),
            hubs: Vec::new(),
            back: 0.0,
            arcs: Cell::new(0),
            start: None,
        }
    }

    fn afford(&self, points: u32) -> bool {
        self.arcs.set(self.arcs.get().saturating_add(points as usize));
        self.arcs.get() <= ARCS
    }

    fn polygon(&self, pts: &[Point], out: &mut Path) {
        out.move_to(self.nib.pen.apply(pts[0]));
        pts[1..].iter().for_each(|&p| out.line_to(self.nib.pen.apply(p)));
        out.close();
    }

    fn open(&mut self, p: Point, t: Point) {
        self.right.clear();
        self.left.clear();
        self.edge(p, t);
    }

    fn edge(&mut self, p: Point, t: Point) {
        let n = left(t);
        self.right.push(add(p, n, -self.nib.hw));
        self.left.push(add(p, n, self.nib.hw));
    }

    fn shut(&mut self, out: &mut Path) {
        let mut all = self.right.drain(..).chain(self.left.drain(..).rev()).map(|p| self.nib.pen.apply(p));
        if let Some(p) = all.next() {
            out.move_to(p);
            all.for_each(|p| out.line_to(p));
            out.close();
        }
    }

    /// De cada racha de puntos encima de `rows`, o debajo, deja los extremos: ningún lado de los que quita llega a esas filas.
    /// Los primeros y los últimos no se tocan: con ellos se cierran las uniones, y así tampoco queda un rectángulo suelto. Si no
    /// ha acabado (`done`), solo cuando se han juntado muchos.
    fn trim(&mut self, rows: &Option<Range<i32>>, done: bool) {
        let Some(rows) = rows else { return };
        if !done && self.right.len() + self.left.len() <= 2 * self.kept + (1 << 16) {
            return;
        }
        let (top, bottom) = (rows.start as f64 - 1.0, rows.end as f64 + 1.0);
        for v in [&mut self.right, &mut self.left] {
            let side = |p: Point| {
                let y = self.nib.pen.apply(p).y;
                (y > bottom) as i8 - (y < top) as i8
            };
            let mut n = 8;
            let mut last = (0, 0);
            for i in 8..v.len() {
                let now = if i + 8 < v.len() { side(v[i]) } else { 0 };
                if now != 0 && last == (now, now) {
                    n -= 1;
                }
                last = (last.1, now);
                v[n] = v[i];
                n += 1;
            }
            v.truncate(n);
        }
        self.kept = self.right.len() + self.left.len();
    }

    /// Borde de `p` en el lado `side`, si la pluma no retrocede al recorrerlo.
    fn rim(&self, p: &Piece, side: f64) -> Option<(Point, Point)> {
        let (na, nb, hw) = (left(p.ta), left(p.tb), self.nib.hw);
        let back = |s: f64| dot(sub(add(p.b, nb, s * hw), p.a), p.ta) < 0.0;
        (!back(1.0) && !back(-1.0)).then(|| (add(p.a, na, side * hw), add(p.b, nb, side * hw)))
    }

    /// Donde se cortan los bordes interiores (`side`) de dos tramos seguidos, si es en la mitad de cada uno que toca a
    /// la unión: lo que sobresale de ahí lo tapan los dos, y se puede quitar.
    fn inner(&self, q: &Piece, p: &Piece, side: f64) -> Option<Point> {
        let ((a, b), (c, d)) = (self.rim(q, side)?, self.rim(p, side)?);
        let (u, v, w) = (sub(a, b), sub(d, c), sub(c, b));
        let k = cross(u, v);
        let (s, t) = (cross(w, v) / k, cross(w, u) / k);
        ((0.0..=0.5).contains(&s) && (0.0..=0.5).contains(&t)).then(|| add(b, u, s))
    }

    /// Cierra la racha de retrocesos: el abanico del lado interior, con el mismo sentido que el resto.
    fn flush(&mut self, out: &mut Path) {
        if let (Some(&x), [a, b, ..]) = (self.hubs.first(), &self.fan[..]) {
            let flip = cross(sub(*b, *a), sub(x, *a)) < 0.0;
            self.fan.extend(self.hubs.drain(..).rev());
            if flip {
                self.fan.reverse();
            }
            self.polygon(&self.fan, out);
        }
        self.fan.clear();
        self.hubs.clear();
        self.back = 0.0;
    }

    /// Un tramo de guiones integrados, en la pasada de la dirección en que empezó. Donde la línea gira de golpe más de 60° empieza
    /// otra: los guiones de los dos lados caen en sitios distintos, y se tapan como los de cualquier cruce.
    fn lay(&mut self, p: &Piece, o: &mut Outline) {
        if let (Some(first), Some(q)) = (self.first, self.prev)
            && !p.smooth
            && o.alpha < 1.0
            && dot(first.ta, p.ta) < 0.5
        {
            let pass = o.pass(first.ta);
            self.flush(pass);
            self.whole = false;
            self.joint(&q, p, true, pass);
            self.start.get_or_insert(first);
            (self.first, self.prev) = (None, None);
        }
        let t = self.first.map_or(p.ta, |f| f.ta);
        self.push(p, o.pass(t));
    }

    fn push(&mut self, p: &Piece, out: &mut Path) {
        let hw = self.nib.hw;
        let (na, nb) = (left(p.ta), left(p.tb));
        let (l, r) = (add(p.b, nb, hw), add(p.b, nb, -hw));
        // Lado por el que la pluma retrocede al girar (el interior de una curva más cerrada que su radio), si lo hace.
        let back = |e: Point| p.ta != p.tb && dot(sub(e, p.a), p.ta) < 0.0;
        let side = if back(l) {
            1.0
        } else if back(r) {
            -1.0
        } else {
            0.0
        };
        let follows = side != 0.0 && side == self.back && self.prev.is_some_and(|q| q.tb == p.ta);
        if !follows {
            self.flush(out);
        }
        match self.prev {
            None => {
                self.first = Some(*p);
                self.whole = true;
                self.open(p.a, p.ta);
            }
            // Sigue la racha: el borde interior no sale todavía del centro de giro.
            Some(_) if follows => {
                if side > 0.0 {
                    self.left.pop()
                } else {
                    self.right.pop()
                };
            }
            Some(q) => self.joint(&q, p, false, out),
        }
        if side != 0.0 {
            let k = cross(sub(p.b, p.a), nb) / cross(na, nb);
            if k.is_finite() && k.abs() <= hw {
                // Los dos lados barren un abanico desde el centro de giro `x`, que está en las dos posiciones de la
                // pluma. El de fuera sigue el contorno, que por dentro pasa por `x`; el de dentro, que recorrido así
                // quedaría al revés, se junta con los de los tramos seguidos y sale aparte al acabar la racha.
                let x = add(p.a, na, k);
                if !follows {
                    self.edge(p.a, p.ta);
                    self.fan.push(add(p.a, na, side * hw));
                }
                let (inner, outer, b, o) = if side > 0.0 {
                    (&mut self.left, &mut self.right, l, r)
                } else {
                    (&mut self.right, &mut self.left, r, l)
                };
                inner.extend([x, b]);
                outer.push(o);
                self.fan.push(b);
                self.hubs.push(x);
                self.back = side;
            } else {
                // Sin centro de giro fiable: dos triángulos sueltos con el mismo sentido que el resto.
                self.edge(p.a, p.ta);
                self.shut(out);
                self.whole = false;
                let x = add(p.a, na, if k.is_finite() { k.clamp(-hw, hw) } else { 0.0 });
                for (a, b) in [(add(p.a, na, hw), l), (add(p.a, na, -hw), r)] {
                    let flip = cross(sub(b, a), sub(x, a)) < 0.0;
                    self.polygon(&if flip { [b, a, x] } else { [a, b, x] }, out);
                }
                self.open(p.b, p.tb);
            }
        } else if p.ta != p.tb {
            self.edge(p.b, p.tb);
        }
        self.prev = Some(*p);
    }

    /// Arco de radio `hw` desde `n` (vector unitario) girando `angle`: solo los puntos intermedios.
    fn arc(&self, c: Point, n: Point, angle: f64, mids: &mut Vec<Point>) {
        let k = (angle.abs() / self.nib.turn).ceil().max(1.0) as u32;
        if !self.afford(k) {
            return;
        }
        let step = angle / k as f64;
        let r = self.nib.hw * (1.0 + step * step / 12.0); // compensa el área de las cuerdas
        for i in 1..k {
            let (s, c1) = (step * i as f64).sin_cos();
            mids.push(add(c, Point { x: n.x * c1 - n.y * s, y: n.x * s + n.y * c1 }, r));
        }
    }

    /// Unión de `q` con `p`. Con `last` (cierre del subpath) nunca se encadena.
    fn joint(&mut self, q: &Piece, p: &Piece, last: bool, out: &mut Path) {
        let (ta, tb, at) = (q.tb, p.ta, p.a);
        let (c, d) = (cross(ta, tb), dot(ta, tb));
        let straight = q.ta == q.tb && p.ta == p.tb;
        if c.abs() < 1e-9 && d > 0.0 && !last {
            if !straight {
                self.edge(at, ta);
            }
            return;
        }
        // `side`: lado exterior del giro (+1 izquierda, -1 derecha).
        let hw = self.nib.hw;
        let side = if c >= 0.0 { -1.0 } else { 1.0 };
        let (na, nb) = (left(ta), left(tb));
        let (a, b) = (add(at, na, side * hw), add(at, nb, side * hw));
        let mut fan = vec![at, a];
        match if p.smooth { Join::Round } else { self.nib.join } {
            Join::Round => self.arc(at, Point { x: na.x * side, y: na.y * side }, -side * c.abs().atan2(d), &mut fan),
            Join::Miter if 0.5 * (1.0 + d) * self.nib.miter * self.nib.miter >= 1.0 - 1e-9 && d > -1.0 + 1e-12 => {
                fan.push(add(at, add(na, nb, 1.0), side * hw / (1.0 + d)));
            }
            _ => {}
        }
        fan.push(b);
        let inner = if !straight {
            self.inner(q, p, -side)
        } else if d > -0.5 && hw * c.abs() / (1.0 + d) <= 0.5 * q.len.min(p.len) {
            Some(add(at, add(na, nb, 1.0), -side * hw / (1.0 + d)))
        } else {
            None
        };
        // Al cerrar solo se encadena si no se ha roto nada: quedan los dos bordes, uno por contorno.
        if !last || self.whole {
            if inner.is_none() || q.ta == q.tb {
                self.edge(at, ta);
            }
            let (outer, other) =
                if side > 0.0 { (&mut self.left, &mut self.right) } else { (&mut self.right, &mut self.left) };
            outer.extend_from_slice(&fan[2..]);
            match inner {
                Some(x) => {
                    other.pop();
                    other.push(x);
                    if last {
                        other[0] = x;
                    }
                }
                // Por el eje: las mismas vueltas que con las tres piezas sueltas, sin los lados que se anulan.
                None => other.extend([at, add(at, nb, -side * hw)]),
            }
            if last {
                self.left.reverse();
                self.polygon(&self.right, out);
                self.polygon(&self.left, out);
            }
            return;
        }
        self.edge(q.b, ta);
        self.shut(out);
        self.whole = false;
        if side > 0.0 {
            fan[1..].reverse();
        }
        self.polygon(&fan, out);
    }

    /// Puntos del remate entre el borde derecho y el izquierdo, mirando hacia `t`.
    fn cap(&self, p: Point, t: Point, cap: Cap) -> Vec<Point> {
        let (n, hw) = (left(t), self.nib.hw);
        let mut mids = Vec::new();
        match cap {
            Cap::Butt => {}
            Cap::Round => self.arc(p, Point { x: -n.x, y: -n.y }, PI, &mut mids),
            Cap::Square => mids.extend([add(add(p, n, -hw), t, hw), add(add(p, n, hw), t, hw)]),
        }
        mids
    }

    fn end(&mut self, closed: bool, cap: Cap, out: &mut Path) {
        self.flush(out);
        let start = self.start.take();
        let (Some(first), Some(last)) = (self.first.take(), self.prev.take()) else { return };
        if closed {
            self.whole &= start.is_none();
            self.joint(&last, &start.unwrap_or(first), true, out);
            return;
        }
        // Un remate redondo es el disco entero: con segmentos más cortos que su radio asoma también por detrás.
        let full = |p: &Piece| cap == Cap::Round && p.len < self.nib.hw;
        let (disc_a, disc_b) = (full(&first), full(&last));
        self.edge(last.b, last.tb);
        let mids = self.cap(last.b, last.tb, cap);
        self.right.extend(mids);
        let t = Point { x: -first.ta.x, y: -first.ta.y };
        let mids = self.cap(first.a, t, cap);
        if self.whole {
            self.left.splice(0..0, mids.into_iter().rev());
            self.shut(out);
        } else {
            self.shut(out);
            if !mids.is_empty() {
                let n = left(t);
                let mut fan = vec![add(first.a, n, -self.nib.hw)];
                fan.extend(mids);
                fan.push(add(first.a, n, self.nib.hw));
                self.polygon(&fan, out);
            }
        }
        if disc_a {
            self.dot(first.a, None, out);
        }
        if disc_b {
            self.dot(last.b, None, out);
        }
    }

    /// Trazo de longitud cero: un disco; con `t`, el cuadrado de un guion de longitud cero.
    fn dot(&self, p: Point, t: Option<Point>, out: &mut Path) {
        let hw = self.nib.hw;
        if let Some(t) = t {
            let (n, mut sq) = (left(t), self.cap(p, t, Cap::Square));
            sq.extend([add(add(p, n, hw), t, -hw), add(add(p, n, -hw), t, -hw)]);
            return self.polygon(&sq, out);
        }
        let k = (2.0 * PI / self.nib.turn).ceil().max(8.0);
        if !self.afford(k as u32) {
            return;
        }
        let step = 2.0 * PI / k;
        let r = hw * (step / step.sin()).sqrt(); // misma área que el círculo
        let pts: Vec<Point> = (0..k as u32)
            .map(|i| {
                let (s, c) = (step * i as f64).sin_cos();
                add(p, Point { x: c, y: s }, r)
            })
            .collect();
        self.polygon(&pts, out);
    }
}

struct Dash {
    period: f64,
    phase: f64,
    /// Tramos pintados de un periodo, tal como vienen.
    on: Vec<(f64, f64)>,
    /// Los mismos, unidos cuando los remates tapan el hueco. Vacío: los tapan todos.
    joined: Vec<(f64, f64)>,
    /// Parte pintada del periodo, remates incluidos.
    alpha: f64,
    cap: Cap,
    /// Vector de la pluma a unidades de guion.
    metric: Matrix,
}

impl Dash {
    /// `unit`: unidades de pluma que mide, como mucho, una unidad de guion. `big`: píxeles por unidad de pluma.
    fn new(style: &StrokeStyle, metric: Matrix, hw: f64, unit: f64, big: f64) -> Option<Dash> {
        let mut list = style.dash.to_vec();
        if list.len() % 2 == 1 {
            list.extend_from_within(..);
        }
        let period: f64 = list.iter().sum();
        if !(period > 0.0 && period.is_finite()) || list.iter().any(|v| v.is_nan() || *v < 0.0) {
            return None;
        }
        let (mut on, mut s) = (Vec::new(), 0.0);
        for p in list.as_chunks::<2>().0 {
            if p[0] > 0.0 || style.cap != Cap::Butt {
                on.push((s, s + p[0]));
            }
            s += p[0] + p[1];
        }
        // Cuánto tapan los remates de un hueco de `g`: todo él, o esto de media a lo ancho del trazo.
        let covered = |g: f64| {
            let g = g * unit;
            // Solo huecos que no se verían ni en una esquina, donde los remates no llegan a taparlos.
            let tiny = g * big <= 0.25;
            let v = (hw * hw - 0.25 * g * g).max(0.0).sqrt();
            match style.cap {
                Cap::Butt => (g == 0.0, 0.0),
                Cap::Square => (tiny && g <= 2.0 * hw, g.min(2.0 * hw)),
                Cap::Round => (
                    tiny && g < 2.0 * hw && (hw - v) * big <= 0.002,
                    (0.5 * g.min(2.0 * hw) * v + hw * hw * (v / hw).acos()) / hw,
                ),
            }
        };
        let n = on.len();
        let gap = |i: usize| if i + 1 < n { on[i + 1].0 - on[i].1 } else { on[0].0 + period - on[i].1 };
        let paint: f64 = (0..n).map(|i| on[i].1 - on[i].0 + covered(gap(i)).1 / unit).sum();
        let mut joined: Vec<(f64, f64)> = Vec::new();
        if let Some(cut) = (0..n).find(|&i| !covered(gap(i)).0) {
            let mut fresh = true;
            for k in cut + 1..=cut + n {
                let turn = if k >= n { period } else { 0.0 };
                let (a, b) = (on[k % n].0 + turn, on[k % n].1 + turn);
                match joined.last_mut() {
                    Some(j) if !fresh => j.1 = b,
                    _ => joined.push((a, b)),
                }
                fresh = !covered(gap(k % n)).0;
            }
        }
        let phase = if style.phase.is_finite() { style.phase.rem_euclid(period) } else { 0.0 };
        Some(Dash { period, phase, on, joined, alpha: (paint / period).min(1.0), cap: style.cap, metric })
    }

    /// Primer tramo unido que acaba en `x` o después, como (periodo, índice).
    fn find(&self, x: f64) -> (i64, usize) {
        let k = ((x - self.joined[0].0) / self.period).floor() as i64;
        for k in [k.saturating_sub(1), k] {
            let j = self.joined.partition_point(|iv| iv.1 + k as f64 * self.period < x);
            if j < self.joined.len() {
                return (k, j);
            }
        }
        (k.saturating_add(1), 0)
    }

    #[allow(clippy::too_many_arguments)]
    fn apply(
        &self,
        pieces: &[Piece],
        at: Point,
        closed: bool,
        run: &mut Run,
        area: IRect,
        rows: &Option<Range<i32>>,
        fine: bool,
        o: &mut Outline,
    ) -> Result<()> {
        if self.on.is_empty() {
            return Ok(());
        }
        // Primer punto pintado desde `x` y último hasta `x`, en coordenadas del patrón.
        let k = |x: f64| (x / self.period).floor() * self.period;
        let from = |x: f64| {
            let (b, r) = (k(x), x - k(x));
            self.on
                .iter()
                .find(|i| i.1 > r || (i.0 == i.1 && i.0 == r))
                .map_or(b + self.period + self.on[0].0, |i| b + i.0.max(r))
        };
        let upto = |x: f64| {
            let (b, r) = (k(x), x - k(x));
            self.on
                .iter()
                .rev()
                .find(|i| i.0 < r)
                .map_or(b - self.period + self.on[self.on.len() - 1].1, |i| b + i.1.min(r))
        };
        let first = from(self.phase) - self.phase;
        if pieces.is_empty() {
            if self.cap == Cap::Round && first == 0.0 {
                run.dot(at, None, &mut o.solid);
            }
            return Ok(());
        }
        // `ends[i]`: longitud acumulada, en unidades de guion, al acabar el tramo `i`.
        let mut ends = Vec::new();
        ends.try_reserve(pieces.len()).map_err(|_| Error::Limit("memoria del trazo"))?;
        let mut total = 0.0;
        for p in pieces {
            total += p.measure(&self.metric);
            ends.push(total);
        }
        if !f64::is_finite(total) {
            return Err(Error::Limit("longitud del trazo"));
        }
        let last = upto(self.phase + total) - self.phase;
        let start = |i: usize| if i == 0 { 0.0 } else { ends[i - 1] };
        let emit = |a: f64, b: f64, run: &mut Run, o: &mut Outline| {
            if o.solid.len() > DASHES + 4 * pieces.len() || run.arcs.get() > ARCS {
                return Err(Error::Limit("guiones"));
            }
            let mut i = ends.partition_point(|&e| e <= a).min(pieces.len() - 1);
            if a >= b {
                let (p, l) = (&pieces[i], ends[i] - start(i));
                let q = part(p, (a - start(i)) / l, 1.0);
                match self.cap {
                    Cap::Butt => {}
                    Cap::Round => run.dot(q.a, None, &mut o.solid),
                    Cap::Square => run.dot(q.a, Some(q.ta), &mut o.solid),
                }
                return Ok(());
            }
            while i < pieces.len() && start(i) < b {
                let l = ends[i] - start(i);
                if l > 0.0 {
                    run.push(&part(&pieces[i], (a - start(i)) / l, (b - start(i)) / l), &mut o.solid);
                }
                run.trim(rows, false);
                i += 1;
            }
            run.trim(rows, true);
            run.end(closed && a <= 0.0 && b >= total, self.cap, &mut o.solid);
            Ok(())
        };
        if self.joined.is_empty() {
            return if first <= last { emit(first.max(0.0), last.min(total), run, o) } else { Ok(()) };
        }
        // Tramos cuyo periodo no se distingue: se pintan continuos aparte y luego se multiplican por `alpha`.
        let is_faint = |i: usize| {
            let (p, l) = (&pieces[i], ends[i] - start(i));
            let v = run.nib.pen.apply_vec(sub(p.b, p.a));
            fine && !p.zone && l >= PERIODS * self.period && self.period * v.x.hypot(v.y) < FINE * l
        };
        let faint: Vec<bool> = (0..pieces.len()).map(is_faint).collect();
        for i in 0..pieces.len() {
            if faint[i] {
                run.lay(&pieces[i], o);
                if i + 1 == pieces.len() || !faint[i + 1] {
                    let ring = closed && i + 1 == pieces.len() && faint.iter().all(|f| *f);
                    let pass = o.pass(run.first.map_or(pieces[i].ta, |p| p.ta));
                    run.end(ring, Cap::Butt, pass);
                }
            }
        }
        // Parte visible de un tramo, con margen para remates.
        let pen = run.nib.pen;
        let margin = 2.0 * run.nib.hw * stretch(&pen);
        let seen = |i: usize| {
            let p = &pieces[i];
            let a = pen.apply(p.a);
            let d = pen.apply_vec(sub(p.b, p.a));
            let (mut lo, mut hi) = (0.0f64, 1.0f64);
            for (v, dv, min, max) in [(a.x, d.x, area.x0, area.x1), (a.y, d.y, area.y0, area.y1)] {
                let (l, r) = (min as f64 - margin - v, max as f64 + margin - v);
                if dv == 0.0 {
                    if l > 0.0 || r < 0.0 {
                        return None;
                    }
                } else {
                    let (u, v) = (l / dv, r / dv);
                    lo = lo.max(u.min(v));
                    hi = hi.min(u.max(v));
                }
            }
            let k = ends[i] - start(i);
            (lo <= hi).then(|| (start(i) + lo * k, start(i) + hi * k))
        };
        let (mut i, mut s) = (0, first.max(0.0));
        let (mut done, mut turns): (Option<(i64, usize)>, usize) = (None, 0);
        let mut range = None;
        while i < pieces.len() {
            if faint[i] || ends[i] < s {
                (i, range) = (i + 1, None);
                continue;
            }
            let Some((v0, v1)) = *range.get_or_insert_with(|| seen(i)) else {
                (i, range) = (i + 1, None);
                continue;
            };
            if (v1 - v0) / self.period * self.joined.len() as f64 > DASHES as f64 {
                return Err(Error::Limit("guiones"));
            }
            if v1 < s {
                (i, range) = (i + 1, None);
                continue;
            }
            let mut n = self.find(s.max(v0) + self.phase);
            if let Some(d) = done
                && n <= d
            {
                n = if d.1 + 1 < self.joined.len() { (d.0, d.1 + 1) } else { (d.0.saturating_add(1), 0) };
            }
            let (a, b) = self.joined[n.1];
            let base = n.0 as f64 * self.period - self.phase;
            let (a0, b0) = (a + base, b + base);
            if a0 >= total {
                break;
            }
            if a0 > v1 {
                (i, range, s) = (i + 1, None, a0);
                continue;
            }
            done = Some(n);
            turns += 1;
            if turns > DASHES {
                return Err(Error::Limit("guiones")); // el periodo se pierde en el redondeo de la longitud
            }
            s = b0.max(s);
            let (a1, b1) = (a0.max(first), b0.min(last));
            if b0 > 0.0 && a1 <= b1 || a0 == b0 && a0 >= 0.0 {
                emit(a1.max(0.0), b1.max(a1.max(0.0)), run, o)?;
            }
        }
        Ok(())
    }
}

/// Subtramo de `p` entre las fracciones `f0` y `f1`.
fn part(p: &Piece, f0: f64, f1: f64) -> Piece {
    let (f0, f1) = (f0.clamp(0.0, 1.0), f1.clamp(0.0, 1.0));
    let d = sub(p.b, p.a);
    let dir = |f: f64| {
        if p.ta == p.tb { p.ta } else { unit(add(p.ta, sub(p.tb, p.ta), f)).unwrap_or(p.ta) }
    };
    Piece {
        a: if f0 == 0.0 { p.a } else { add(p.a, d, f0) },
        b: if f1 == 1.0 { p.b } else { add(p.a, d, f1) },
        ta: dir(f0),
        tb: dir(f1),
        len: p.len * (f1 - f0),
        smooth: p.smooth,
        zone: p.zone,
    }
}
