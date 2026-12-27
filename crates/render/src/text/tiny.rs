//! Texto ilegible: con el cuerpo por debajo del píxel solo se ve cuánta tinta hay y dónde. Cada glifo deja su área
//! exacta repartida por su caja, o por las dieciséis partes de su caja si es de los mayores; si la cadena entera no
//! llega al píxel, por la de la cadena.
use gr_base::{FillRule, IRect, Matrix, Path, Point, Rect, Seg};
use gr_font::Font;
use gr_raster::Cell;
use std::sync::{Arc, OnceLock};

/// Cuerpo máximo, en píxeles.
pub(crate) const TINY: f64 = 1.0;
/// Cuerpo desde el que se mira en qué parte de su caja tiene la tinta cada glifo.
const FINE: f64 = 0.4;
/// Partes por lado.
const PARTS: usize = 4;

/// Una fuente de códigos de un byte con su espaciado, y lo que ocupa cada glifo.
pub struct Tiny {
    pub face: Arc<Font>,
    /// Tz, Ts, Tc y Tw.
    pub spacing: [f64; 4],
    glyphs: Arc<Letters>,
}

/// Lo medido de las 256 letras de una fuente: no depende del espaciado.
pub(super) struct Letters(Vec<OnceLock<Glyph>>);

/// Unidades de `Budget` por medir una letra, aparte de sacarla, y por cada segmento suyo: unos 10 µs y 60 ns.
const MEASURE: u64 = 20_000;
const EDGE: u64 = 120;
/// Y por parte de una letra que se reparte entre los píxeles.
const DAB: u64 = 6;

/// En unidades del cuerpo.
struct Glyph {
    advance: f64,
    space: bool,
    area: f64,
    /// Longitud del contorno.
    edge: f64,
    /// Lo que de `area` cae en cada parte de la caja, por filas.
    parts: [[f64; PARTS]; PARTS],
    /// Cuántas tienen tinta, o una: recorrer un espacio también cuesta.
    inked: u64,
    bounds: Rect,
    /// Ver `Letters::work`.
    work: (u64, u64, usize),
}

/// Área de un contorno en cada parte de su caja, y esta, en unidades del cuerpo.
fn ink(path: &Path) -> ([[f64; PARTS]; PARTS], Rect) {
    const SIDE: usize = 64;
    let b = path.bounds();
    let (w, h) = (b.x1 - b.x0, b.y1 - b.y0);
    let mut parts = [[0.0; PARTS]; PARTS];
    if !(w > 0.0 && h > 0.0 && w < 1e6 && h < 1e6) {
        return (parts, Rect { x0: 0.0, y0: 0.0, x1: 0.0, y1: 0.0 });
    }
    let (kx, ky) = (SIDE as f64 / w, SIDE as f64 / h);
    let p = path.transform(&Matrix::new(kx, 0.0, 0.0, ky, -b.x0 * kx, -b.y0 * ky));
    if let Ok(c) = gr_raster::fill(&p, FillRule::NonZero, IRect::new(0, 0, SIDE as i32, SIDE as i32)) {
        for y in 0..SIDE {
            for s in c.row(y as i32) {
                for i in 0..s.len as usize {
                    let v = c.values(s).map_or(1.0, |v| v[i] as f64);
                    parts[y * PARTS / SIDE][(s.x as usize + i) * PARTS / SIDE] += v / (kx * ky * 1e6);
                }
            }
        }
    }
    (parts, Rect { x0: b.x0 / 1e3, y0: b.y0 / 1e3, x1: b.x1 / 1e3, y1: b.y1 / 1e3 })
}

/// Longitud de un contorno, con cada curva en cuatro cuerdas.
fn length(path: &Path) -> f64 {
    let (mut sum, mut start, mut cur) = (0.0, Point::default(), Point::default());
    let mut to = |cur: &mut Point, p: Point| {
        sum += (p.x - cur.x).hypot(p.y - cur.y);
        *cur = p;
    };
    for s in path.segs() {
        match s {
            Seg::Move(p) => (start, cur) = (p, p),
            Seg::Line(p) => to(&mut cur, p),
            Seg::Curve(a, b, c) => {
                let o = cur;
                for t in [0.25, 0.5, 0.75, 1.0f64] {
                    let s = 1.0 - t;
                    let k = [s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t];
                    let mix = |v: [f64; 4]| (0..4).map(|i| k[i] * v[i]).sum();
                    to(&mut cur, Point { x: mix([o.x, a.x, b.x, c.x]), y: mix([o.y, a.y, b.y, c.y]) });
                }
            }
            Seg::Close => to(&mut cur, start),
        }
    }
    sum
}

/// Ancho en píxeles de una pluma; 0 es la línea más fina.
pub(crate) fn pen(width: f64, ctm: &Matrix) -> f64 {
    if width == 0.0 { 1.0 } else { width.abs() * (ctm.a * ctm.d - ctm.b * ctm.c).abs().sqrt() }
}

impl Letters {
    /// `None` si la fuente no es de códigos de un byte en horizontal.
    pub(super) fn new(face: &Font) -> Option<Arc<Letters>> {
        let bytes =
            !face.is_vertical() && (0..=255).all(|b| face.decode(&[b, 0]).next().is_some_and(|g| g.code_len == 1));
        bytes.then(|| Arc::new(Letters((0..256).map(|_| OnceLock::new()).collect())))
    }

    /// Lo que ocupan.
    pub(super) const SIZE: usize = 256 * size_of::<OnceLock<Glyph>>();

    /// Lo que cuesta medir `b` y, si ha hecho falta, decidir si la fuente se instruye, en unidades de `Budget`; y los
    /// operadores de su contorno. La mide si no lo está.
    pub(super) fn work(&self, face: &Font, b: u8) -> (u64, u64, usize) {
        self.glyph(face, b).work
    }

    fn glyph(&self, face: &Font, b: u8) -> &Glyph {
        self.0[b as usize].get_or_init(|| {
            let g = face.decode(&[b]).next();
            let drawn = g.map(|g| face.drawn(g.gid));
            let (glyph, font) = drawn.as_ref().map_or((0, 0), |d| (d.glyph, d.font));
            let path = drawn.and_then(|d| d.path).unwrap_or_default();
            let work = (glyph + MEASURE + EDGE * path.len() as u64, font, path.len());
            let (parts, bounds) = ink(&path);
            let space = g.is_some_and(|g| face.is_space(g.code));
            Glyph {
                advance: g.map_or(0.0, |g| g.width) / 1000.0,
                space,
                area: parts.as_flattened().iter().sum(),
                edge: length(&path) / 1e3,
                inked: parts.as_flattened().iter().filter(|&&a| a > 0.0).count().max(1) as u64,
                parts,
                bounds,
                work,
            }
        })
    }
}

impl Tiny {
    pub(super) fn new(face: &Arc<Font>, spacing: [f64; 4], glyphs: Arc<Letters>) -> Tiny {
        Tiny { face: face.clone(), spacing, glyphs }
    }

    /// ¿Es ilegible con esa parte lineal de Tm y ese cuerpo?
    pub(crate) fn fits(&self, form: &[f64; 5], ctm: &Matrix) -> bool {
        let [a, b, c, d, size] = *form;
        let em = Matrix::new(size * self.spacing[0], 0., 0., size, 0., 0.).then(&Matrix::new(a, b, c, d, 0., 0.));
        let em = em.then(ctm);
        em.invert().is_some() && (em.a.abs() + em.c.abs()).max(em.b.abs() + em.d.abs()) <= TINY
    }

    fn glyph(&self, b: u8) -> &Glyph {
        self.glyphs.glyph(&self.face, b)
    }

    /// Lo que avanza `b` a lo largo del renglón con el cuerpo `size`.
    fn step(&self, g: &Glyph, size: f64) -> f64 {
        let [scale, _, char, word] = self.spacing;
        (g.advance * size + char + if g.space { word } else { 0.0 }) * scale
    }

    pub(crate) fn advance(&self, text: &[u8], size: f64) -> f64 {
        text.iter().map(|&b| self.step(self.glyph(b), size)).sum()
    }

    /// Con esa forma y esa CTM, ¿se reparte cada letra por las partes de su caja?
    fn fine(form: &[f64; 5], m: &Matrix) -> bool {
        let [a, b, c, d, size] = *form;
        let (along, up) = (m.apply_vec(Point { x: a, y: b }), m.apply_vec(Point { x: c, y: d }));
        size.abs() * along.x.hypot(along.y).max(up.x.hypot(up.y)) > FINE
    }

    /// Trabajo de `dabs`: depende de en cuántas partes tiene tinta cada letra.
    pub(crate) fn work(&self, text: &[u8], form: &[f64; 5], m: &Matrix) -> u64 {
        let fine = Self::fine(form, m);
        DAB * text.iter().map(|&b| if fine { self.glyph(b).inked } else { 1 }).sum::<u64>()
    }

    /// Reparte la tinta de `text`, que empieza en `at`, con la parte lineal de Tm y el cuerpo en `form` y la CTM `m`. Un
    /// trazo de ancho `stroke` pinta encima toda la pluma a lo largo del contorno, sin pasar de llenar la caja.
    pub(crate) fn dabs(
        &self,
        text: &[u8],
        at: Point,
        form: &[f64; 5],
        stroke: Option<f64>,
        m: &Matrix,
        mut put: impl FnMut(i32, i32, Cell),
    ) {
        let [a, b, c, d, size] = *form;
        let [tz, rise, ..] = self.spacing;
        let along = m.apply_vec(Point { x: a, y: b });
        let up = m.apply_vec(Point { x: c, y: d });
        let o = m.apply(at);
        let o = Point { x: o.x + rise * up.x, y: o.y + rise * up.y };
        let (ex, ey) = (size * tz, size);
        let unit = (ex * ey * (along.x * up.y - along.y * up.x)).abs();
        // Caja en píxeles de un rectángulo del renglón.
        let place = |x0: f64, x1: f64, y0: f64, y1: f64| {
            let mut r = Rect::EMPTY;
            for (x, y) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
                r.add(Point { x: o.x + x * along.x + y * up.x, y: o.y + x * along.y + y * up.y });
            }
            r
        };
        let wide = stroke.map_or(0.0, |w| pen(w, m));
        let grow = |r: Rect| {
            let k = 0.5 * wide;
            Rect { x0: r.x0 - k, y0: r.y0 - k, x1: r.x1 + k, y1: r.y1 + k }
        };
        // Por cuánto se multiplica la tinta de un glifo para que esté en píxeles y cuente el trazo.
        let long = unit.sqrt();
        let scale = |g: &Glyph| {
            if wide == 0.0 || g.area <= 0.0 {
                return unit;
            }
            let r = &g.bounds;
            let most = ((r.x1 - r.x0) * long + wide) * ((r.y1 - r.y0) * long + wide);
            // Media pluma por fuera y la otra media por dentro, donde cabe; y son dos figuras, una encima de otra: cada
            // una tapa su parte de la caja.
            let (fill, half) = (g.area * unit, 0.5 * g.edge * long * wide);
            let (fill, line) = (fill / most, ((half + half.min(fill)) / most).min(1.0));
            (fill + line - fill * line) * most / g.area
        };
        let (mut x, mut area, mut y0, mut y1) = (0.0, 0.0, 0.0f64, 0.0f64);
        for &b in text {
            let g = self.glyph(b);
            area += g.area * scale(g);
            (y0, y1) = (y0.min(g.bounds.y0), y1.max(g.bounds.y1));
            x += self.step(g, size);
        }
        let all = grow(place(0.0, x, y0 * ey, y1 * ey));
        if all.x1 - all.x0 <= 1.0 && all.y1 - all.y0 <= 1.0 {
            return spread(&all, area, &mut put);
        }
        let fine = Self::fine(form, m);
        x = 0.0;
        for &b in text {
            let g = self.glyph(b);
            let (r, unit) = (&g.bounds, scale(g));
            if fine {
                let (w, h) = ((r.x1 - r.x0) / PARTS as f64, (r.y1 - r.y0) / PARTS as f64);
                for (j, row) in g.parts.iter().enumerate() {
                    for (i, &area) in row.iter().enumerate().filter(|a| *a.1 > 0.0) {
                        let (x0, y0) = (r.x0 + i as f64 * w, r.y0 + j as f64 * h);
                        let part = place(x + x0 * ex, x + (x0 + w) * ex, y0 * ey, (y0 + h) * ey);
                        spread(&grow(part), area * unit, &mut put);
                    }
                }
            } else if g.area > 0.0 {
                let all = place(x + r.x0 * ex, x + r.x1 * ex, r.y0 * ey, r.y1 * ey);
                spread(&grow(all), g.area * unit, &mut put);
            }
            x += self.step(g, size);
        }
    }
}

/// Reparte `ink` por igual en una caja de hasta un píxel de lado; si es mayor, en su centro.
fn spread(r: &Rect, ink: f64, put: &mut impl FnMut(i32, i32, Cell)) {
    let cut = |lo: f64, hi: f64| {
        let mid = 0.5 * (lo + hi);
        let half = (0.5 * (hi - lo)).min(0.5);
        let (lo, hi) = (mid - half, mid + half);
        let at = lo.floor();
        (at, if hi <= at + 1.0 { 1.0 } else { (at + 1.0 - lo) / (hi - lo) })
    };
    let ((x, u), (y, v)) = (cut(r.x0, r.x1), cut(r.y0, r.y1));
    // También descarta lo que no sea finito.
    if !(x.abs() < 1e9 && y.abs() < 1e9 && ink > 0.0) {
        return;
    }
    for (j, v) in [v, 1.0 - v].into_iter().enumerate() {
        for (i, u) in [u, 1.0 - u].into_iter().enumerate() {
            if u * v > 0.0 {
                put(x as i32 + i as i32, y as i32 + j as i32, Cell::ink(ink * u * v));
            }
        }
    }
}
