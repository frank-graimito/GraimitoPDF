//! Texturas: una cinta dibujada una vez en su propia rejilla, para ponerla muchas. Las usan los mosaicos (un
//! periodo que se repite, tile.rs) y los formularios anidados (una caja, nested.rs).
//!
//! Se hacen mientras se interpreta, no mientras se dibuja: así cada una se reparte entre los hilos por
//! bandas, y lo que una necesita de otra ya está hecho cuando le toca.
use crate::tape::{Prepared, Tape, band_rows, tall_rows};
use crate::tile::{MAX_TEXTURE_WORK, Shared, texture_work};
use gr_base::{Budget, Error, IRect, Matrix, Paint, Point, Result, Rgba, try_vec};
use gr_comp::Layer;
use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// Lado menor de una textura: por debajo no se ahorra nada, y encoger desde aquí es cosa de la pirámide.
const MIN_SIDE: f64 = 64.0;
/// Desplazamientos de la cinta que se preparan de una vez y se reparten por bandas.
pub(crate) const FEW: usize = 64;
/// Puntos seguidos que se leen juntos.
const RUN: usize = 64;
/// Ancho de una baldosa de puntos, y trabajo de descartar en ella cada orden de su banda y cada marca de la cinta.
const TILE: usize = 1024;
const PASS: u64 = 4;
/// Muestras por eje que toma un píxel, como mucho: las que hay con 16 por píxel y el lado redondeado a potencia de dos.
const TAPS: usize = 32;

/// Lado para `samples` muestras: la potencia de dos que las cubre, que deja pocas texturas distintas por
/// muchas escalas que se pidan. El margen es el redondeo de multiplicar matrices.
pub(crate) fn side(samples: f64, max: f64) -> usize {
    ((samples * (1.0 - 1e-6)).clamp(MIN_SIDE, max).ceil() as usize).next_power_of_two()
}

/// Lado para `samples` muestras de algo que se pone una sola vez: las justas.
pub(crate) fn exact_side(samples: f64, max: f64) -> usize {
    (samples * (1.0 - 1e-6)).clamp(MIN_SIDE, max).ceil() as usize
}

/// RGBA premultiplicado en 16 bits. Los lados son potencias de dos si se repite.
pub(crate) struct Texture {
    /// Una fila por reducción vertical, una columna por reducción horizontal.
    levels: Vec<(usize, usize, Vec<[u16; 4]>)>,
    /// Los puntos de una cinta de puntos, en vez del primer nivel y sin más: son muchos, y con ocho bits por canal la media de
    /// los de un píxel sale igual.
    dots: Vec<[u8; 4]>,
    /// Caja pintada, en muestras del primer nivel, para no recorrer el margen vacío de un formulario.
    pub(crate) bounds: IRect,
    opaque: bool,
    mean: Rgba,
    /// Lo que se ha cobrado por ella.
    pub(crate) bytes: u64,
}

impl Texture {
    /// Dibuja `tape`, que ya viene en muestras de la textura, una vez por cada desplazamiento. La cinta va
    /// `fine` veces más fina y se promedia. `whole`, si está, es lo mismo con figuras lisas y tendría
    /// que ser opaca entera: donde no lo es, cada muestra recupera lo que le falta.
    pub(crate) fn draw(
        tape: &Tape,
        (w, h): (usize, usize),
        shifts: &[Matrix],
        fine: usize,
        whole: Option<&Tape>,
        mem: &Budget,
        work: &Budget,
    ) -> Result<Texture> {
        let (nx, ny) = (steps(w), steps(h));
        let (w, h) = (w * fine, h * fine);
        let texels = (w * h) as u64;
        // La suma geométrica de cada eje reducido no llega al doble.
        let factor = (1 + usize::from(nx > 1)) * (1 + usize::from(ny > 1));
        let dotted = tape.points && fine == 1;
        let bytes = if dotted { 4 * texels } else { 8 * texels / (fine * fine) as u64 * factor as u64 };
        mem.take(bytes)?;
        let all = IRect::new(0, 0, w as i32, h as i32);
        let few = shifts.len() <= FEW;
        let outlines = Arc::default();
        let make = |m| tape.prepare_with(m, all, Arc::clone(&outlines), work);
        let mut ready: Vec<Prepared> = if few { shifts.iter().map(make).collect::<Result<_>>()? } else { Vec::new() };
        let whole = whole.map(|t| Ok::<_, Error>((t, t.prepare(&Matrix::IDENTITY, all, work)?))).transpose()?;
        let dust = tape.dust();
        let rows = if few { ((4 << 20) / (w * 16)).clamp(1, 64).next_multiple_of(fine) } else { h };
        if tape.points {
            // Son decenas de miles de baldosas: que ninguna recorra toda la cinta.
            ready.iter_mut().for_each(|p| p.index(rows as i32, h as i32));
        }
        let (kept, each) = (w / fine * (h / fine), rows / fine * (w / fine));
        let mut top = gr_paint::blank::<[u16; 4]>(if dotted { 0 } else { kept })?;
        let mut dots = gr_paint::blank::<[u8; 4]>(if dotted { kept } else { 0 })?;
        let (mut tops, mut small) = (top.chunks_mut(each), dots.chunks_mut(each));
        let part = |_| Mutex::new((tops.next().unwrap_or_default(), small.next().unwrap_or_default()));
        let parts: Vec<_> = (0..kept.div_ceil(each)).map(part).collect();
        // Con puntos, por baldosas: son bandas muy anchas y con varios grupos abiertos, y sus capas ocuparían más que la textura.
        let wide = if tape.points { TILE.next_multiple_of(fine).min(w) } else { w };
        let bands = work.spread(parts.len(), |b, work| {
            let (y0, y1) = ((b * rows) as i32, ((b + 1) * rows).min(h) as i32);
            let mut layers = vec![Layer::default()];
            let mut covers = Vec::new();
            let mut out = parts[b].lock().unwrap_or_else(PoisonError::into_inner);
            let direct = fine == 1 && !dotted;
            let mut tile = try_vec(if direct { 0 } else { wide * (y1 - y0) as usize }, [0u16; 4])?;
            let (mut sum, mut opaque) = ([0f64; 4], true);
            for x in (0..w).step_by(wide) {
                let area = IRect::new(x as i32, y0, (x + wide).min(w) as i32, y1);
                layers[0].reset(area)?;
                for (i, m) in shifts.iter().enumerate() {
                    work.work(dust)?;
                    let own;
                    let pre = match ready.get(i) {
                        Some(p) => p,
                        None => {
                            own = tape.prepare(m, all, work)?;
                            &own
                        }
                    };
                    if tape.points {
                        let orders = pre.within(area).map_or(tape.orders.len(), <[u32]>::len);
                        work.work(PASS * (orders + tape.marks.len()) as u64)?;
                    }
                    // Las pinturas de una celda desplazada se leen donde estaban.
                    let back = Matrix::new(1.0, 0.0, 0.0, 1.0, -m.e, -m.f);
                    tape.draw_whole(pre, area, &back, &mut layers, 0, work)?;
                }
                if let Some((tape, pre)) = &whole {
                    covers = vec![Layer::new(area)?];
                    tape.draw_whole(pre, area, &Matrix::IDENTITY, &mut covers, 0, work)?;
                }
                let px = area.width() * area.height();
                let to = if direct { &mut *out.0 } else { &mut tile[..px] };
                let found = store(&layers[0], covers.first(), to);
                sum = std::array::from_fn(|c| sum[c] + found.0[c]);
                opaque &= found.1;
                if dotted {
                    let rows = tile[..px].chunks_exact(area.width()).zip(out.1.chunks_exact_mut(w));
                    for ((from, to), y) in rows.zip(y0..) {
                        for ((o, p), x) in to[x..].iter_mut().zip(from).zip(area.x0..) {
                            // Al de arriba o al de abajo según el sitio: en lo liso, redondear todos igual sería un sesgo.
                            let up = noise(x, y) >> 16;
                            *o = p.map(|v| ((v as u32 * 255 + up.min(65534)) / 65535) as u8);
                        }
                    }
                } else if !direct {
                    average(&tile[..px], area.width(), fine, out.0, w / fine, x / fine);
                }
            }
            Ok((sum, opaque))
        });
        drop(parts);
        let bands = bands?;
        let (mut sum, mut opaque) = ([0f64; 4], true);
        for band in bands {
            let (s, o) = band;
            sum = std::array::from_fn(|c| sum[c] + s[c]);
            opaque &= o;
        }
        let mean = sum.map(|v| (v / texels as f64 / 65535.0) as f32);
        let top = (w / fine, h / fine, top);
        let levels = if dotted { vec![top] } else { pyramid(top)? };
        let b = if ready.len() == 1 { ready[0].bounds } else { all };
        let k = fine as i32;
        let bounds = IRect::new(b.x0 / k, b.y0 / k, (b.x1 + k - 1) / k, (b.y1 + k - 1) / k);
        Ok(Texture { levels, dots, bounds, opaque, mean, bytes })
    }
}

/// Guarda en 16 bits lo dibujado en `layer`. `cover`, si está, tendría que ser opaca entera: donde no lo es, cada muestra
/// recupera lo que le falta. Devuelve la suma de las muestras y si son todas opacas.
fn store(layer: &Layer, cover: Option<&Layer>, mut out: &mut [[u16; 4]]) -> ([f64; 4], bool) {
    let full = [(Some([1.0; 4]), &[][..])];
    let covers = cover.map(Layer::blocks).into_iter().flatten().chain(full.into_iter().cycle());
    let mut sum = [0f64; 4];
    let mut opaque = true;
    for ((flat, pixels), cover) in layer.blocks().zip(covers) {
        let (block, more) = out.split_at_mut(pixels.len());
        out = more;
        match flat {
            Some(color) => block.fill(narrow(&color)),
            None => block.iter_mut().zip(pixels).for_each(|(t, p)| *t = narrow(p)),
        }
        if cover.0.is_none_or(|c| c[3] < 1.0) {
            for (i, p) in block.iter_mut().enumerate() {
                restore(p, narrow(cover.0.as_ref().unwrap_or_else(|| &cover.1[i]))[3]);
            }
        }
        let few = block.iter().fold([0u32; 4], |s, t| std::array::from_fn(|c| s[c] + t[c] as u32));
        opaque &= few[3] == u16::MAX as u32 * block.len() as u32;
        sum = std::array::from_fn(|c| sum[c] + few[c] as f64);
    }
    (sum, opaque)
}

fn narrow(p: &Rgba) -> [u16; 4] {
    p.map(|v| (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16)
}

/// Devuelve a una muestra lo que perdió donde `q`, que tendría que ser opaca, no lo es.
fn restore(p: &mut [u16; 4], q: u16) {
    let (a, q) = (p[3] as f32, q as f32);
    if a > 0.0 && q > 0.0 && q < 65535.0 {
        let k = 65535.0 / q.max(a);
        *p = p.map(|v| (v as f32 * k + 0.5).min(65535.0) as u16);
    }
}

/// La media de cada cuadro de `n` × `n` muestras de `px`, de `w` por fila, en `out`, de `wide` por fila, desde la columna `x`.
fn average(px: &[[u16; 4]], w: usize, n: usize, out: &mut [[u16; 4]], wide: usize, x: usize) {
    let all = (n * n) as u32;
    let mut sums = vec![[0u32; 4]; w / n];
    for (rows, out) in px.chunks_exact(w * n).zip(out.chunks_exact_mut(wide)) {
        sums.fill([all / 2; 4]);
        for row in rows.chunks_exact(w) {
            for (sum, cell) in sums.iter_mut().zip(row.chunks_exact(n)) {
                *sum = cell.iter().fold(*sum, |s, p| std::array::from_fn(|c| s[c] + p[c] as u32));
            }
        }
        out[x..].iter_mut().zip(&sums).for_each(|(o, s)| *o = s.map(|v| (v / all) as u16));
    }
}

type Level = (usize, usize, Vec<[u16; 4]>);

/// Solo un eje que topó con el mínimo puede tener más del doble de muestras de las pedidas.
fn steps(n: usize) -> usize {
    if n as f64 <= MIN_SIDE && n.is_power_of_two() { n.ilog2() as usize + 1 } else { 1 }
}

fn pyramid(first: Level) -> Result<Vec<Level>> {
    let (nx, ny) = (steps(first.0), steps(first.1));
    let mut levels = vec![first];
    for y in 0..ny {
        for x in 0..nx {
            if x + y != 0 {
                let from = levels.len() - usize::from(x > 0) - nx * usize::from(y > 0);
                levels.push(halve(&levels[from], x > 0, y > 0)?);
            }
        }
    }
    Ok(levels)
}

fn halve(&(w, h, ref px): &Level, x: bool, y: bool) -> Result<Level> {
    let (fx, fy) = (1 + usize::from(x), 1 + usize::from(y));
    let (nw, nh) = (w / fx, h / fy);
    let mut next = try_vec(nw * nh, [0u16; 4])?;
    for (n, out) in next.iter_mut().enumerate() {
        let (x, y) = (n % nw * fx, n / nw * fy);
        let mut sum = [(fx * fy / 2) as u32; 4];
        for dy in 0..fy {
            for p in &px[(y + dy) * w + x..][..fx] {
                sum = std::array::from_fn(|c| sum[c] + p[c] as u32);
            }
        }
        *out = sum.map(|v| (v / (fx * fy) as u32) as u16);
    }
    Ok((nw, nh, next))
}

/// Una textura puesta en su sitio.
pub(crate) struct Placed {
    texture: Arc<Texture>,
    level: usize,
    /// Píxeles de la superficie en la que se dibuja → muestras de `level`.
    inv: Matrix,
    /// Se repite en los dos ejes; si no, fuera es transparente.
    wrap: bool,
    /// Lo que se pinta con ella nunca se sale.
    pub(crate) within: bool,
    /// Muestras bilineales por píxel en cada eje: rejilla regular.
    taps: (usize, usize),
}

impl Placed {
    /// `inv` lleva píxeles a muestras del nivel mayor. Se lee del nivel más pequeño que aún da `density`
    /// muestras por píxel y eje; con `fit`, tomando tantas como tenga, para que el promedio sea el del píxel.
    pub(crate) fn new(texture: Arc<Texture>, inv: &Matrix, wrap: bool, density: usize, fit: bool) -> Placed {
        // Recorrido en cada eje de la textura, también si está girada.
        let (w0, h0, _) = &texture.levels[0];
        let pick = |n, f: f64| {
            let spare = f / density as f64 * (1.0 + 1e-6);
            (spare.log2() as usize).min(steps(n) - 1)
        };
        let level = pick(*w0, inv.a.hypot(inv.c)) + steps(*w0) * pick(*h0, inv.b.hypot(inv.d));
        let (w, h, _) = &texture.levels[level];
        let (sx, sy) = (*w as f64 / *w0 as f64, *h as f64 / *h0 as f64);
        let inv = inv.then(&Matrix::new(sx, 0.0, 0.0, sy, 0.0, 0.0));
        let taps = |f: f64| if fit { ((f - 1e-6).ceil() as usize).clamp(1, TAPS) } else { density };
        Placed { level, inv, wrap, within: wrap, taps: (taps(inv.a.hypot(inv.b)), taps(inv.c.hypot(inv.d))), texture }
    }

    /// Cada píxel es un punto ([`Placed::scattered`]): la muestra en la que cae, sin promediar.
    pub(crate) fn point(texture: Arc<Texture>, inv: &Matrix) -> Placed {
        Placed { texture, level: 0, inv: *inv, wrap: false, within: false, taps: (0, 0) }
    }

    /// Lo que ocupa una muestra del nivel que se lee, en muestras del mayor.
    pub(crate) fn texel(&self) -> (f64, f64) {
        let ((w0, h0, _), (w, h, _)) = (&self.texture.levels[0], &self.texture.levels[self.level]);
        ((w0 / w) as f64, (h0 / h) as f64)
    }
}

/// Un número por píxel, repartido como al azar y siempre el mismo.
#[inline(always)]
fn noise(x: i32, y: i32) -> u32 {
    let mut h = (x as u32).wrapping_mul(0x9e37_79b1) ^ (y as u32).wrapping_mul(0x85eb_ca77).rotate_left(13);
    h = (h ^ h >> 15).wrapping_mul(0x2c1b_3c6d);
    h = (h ^ h >> 12).wrapping_mul(0x297a_2d39);
    h ^ h >> 15
}

/// Suma `weight · p` a `sum`.
#[inline(always)]
fn add(sum: &mut Rgba, p: [u16; 4], weight: f32) {
    for (s, v) in sum.iter_mut().zip(p) {
        *s += v as f32 * weight;
    }
}

impl Placed {
    /// [`Paint::row`] de un punto por píxel: la muestra en la que cae. El punto de un píxel es siempre el mismo, para que todo
    /// lo que se funde ahí se mire en el mismo sitio, y no es justo el centro: con copias a media escala caería siempre en la
    /// raya entre dos muestras, y del mismo lado. Lejos del centro habría más ruido.
    ///
    /// Es casi todo lo que cuesta dibujar a puntos: primero salen los índices de una tanda, sin saltos, y luego se leen.
    fn scattered(&self, x: i32, y: i32, out: &mut [Rgba]) {
        let (w, h, _) = &self.texture.levels[0];
        let (w, h, px) = (*w as u32, *h as u32, &self.texture.dots[..]);
        let m = &self.inv;
        let from = m.apply(Point { x: x as f64, y: y as f64 });
        let [a, b, c, d] = [m.a, m.b, m.c, m.d].map(|v| v as f32);
        let small = [a, b, c, d].iter().all(|v| v.abs() < (1 << 20) as f32);
        let mut at = [0u32; RUN];
        for (n, out) in out.chunks_mut(RUN).enumerate() {
            let first = (n * RUN) as i32;
            let (u, v) = (from.x + first as f64 * m.a, from.y + first as f64 * m.b);
            // Lejos de la textura, o lo que no sea un número.
            if !(small && u.abs() < (1 << 30) as f64 && v.abs() < (1 << 30) as f64) {
                out.fill([0.0; 4]);
                continue;
            }
            // Dentro de la tanda, f32 sobra.
            let (iu, iv) = (u.floor(), v.floor());
            let (fu, fv) = ((u - iu) as f32, (v - iv) as f32);
            let (iu, iv) = (iu as i32, iv as i32);
            for (i, at) in at.iter_mut().enumerate() {
                let hash = noise(x.wrapping_add(first + i as i32), y);
                let near = |v: u32| 0.5 + (v as f32 - 32767.5) * (1.0 / (32.0 * 65536.0));
                let (dx, dy) = (i as f32 + near(hash & 0xffff), near(hash >> 16));
                let floor = |t: f32| t as i32 - i32::from(t < t as i32 as f32);
                let (u, v) = (floor(fu + dx * a + dy * c) + iu, floor(fv + dx * b + dy * d) + iv);
                let inside = ((u as u32) < w) & ((v as u32) < h);
                *at = if inside { (v as u32).wrapping_mul(w).wrapping_add(u as u32) } else { u32::MAX };
            }
            for (o, k) in out.iter_mut().zip(at) {
                *o = px.get(k as usize).map_or([0.0; 4], |p| p.map(|v| v as f32 * (1.0 / 255.0)));
            }
        }
    }

    /// [`Paint::row`] sin giro: los pesos son producto de los de cada eje, así que se juntan primero las filas de la
    /// textura y luego sus columnas.
    fn straight(&self, x: i32, y: i32, out: &mut [Rgba]) {
        let (w, h, px) = &self.texture.levels[self.level];
        let (w, h, m) = (*w, *h, &self.inv);
        // Muestra que contiene cada una de las `n` del píxel centrado en `c`, y cuánto pasa de su centro.
        let near = |c: f64, len: usize, k: usize, n: usize, step: f64| {
            let c = if self.wrap { c - (c / len as f64).floor() * len as f64 } else { c };
            let t = c - 0.5 + ((k as f64 + 0.5) / n as f64 - 0.5) * step;
            (t.floor(), (t - t.floor()) as f32)
        };
        let index = |t: f64, len: usize| {
            if self.wrap {
                Some(t as i64 as usize & (len - 1))
            } else {
                (t >= 0.0 && t < len as f64).then_some(t as usize)
            }
        };
        let (nx, ny) = self.taps;
        let mut column = vec![[0f32; 4]; w];
        for k in 0..ny {
            let (t, f) = near(m.d * (y as f64 + 0.5) + m.f, h, k, ny, m.d);
            for (t, weight) in [(t, 1.0 - f), (t + 1.0, f)] {
                if let Some(v) = index(t, h) {
                    column.iter_mut().zip(&px[v * w..][..w]).for_each(|(c, p)| add(c, *p, weight));
                }
            }
        }
        let scale = 1.0 / (65535.0 * (nx * ny) as f32);
        for (i, o) in out.iter_mut().enumerate() {
            let c = m.a * ((x as i64 + i as i64) as f64 + 0.5) + m.e;
            let mut sum = [0f32; 4];
            for k in 0..nx {
                let (t, f) = near(c, w, k, nx, m.a);
                for (t, weight) in [(t, 1.0 - f), (t + 1.0, f)] {
                    if let Some(u) = index(t, w) {
                        sum = std::array::from_fn(|n| sum[n] + column[u][n] * weight);
                    }
                }
            }
            *o = sum.map(|v| v * scale);
        }
    }
}

impl Paint for Placed {
    fn row(&self, x: i32, y: i32, out: &mut [Rgba]) {
        if let Some(color) = self.solid() {
            return out.fill(color);
        }
        let (w, h, px) = &self.texture.levels[self.level];
        let (w, h, px) = (*w, *h, &px[..]);
        let (nx, ny) = self.taps;
        let m = &self.inv;
        // Una muestra por píxel y en su sitio: se copian.
        let whole = |v: f64| v.fract() == 0.0 && v.abs() < (1u64 << 31) as f64;
        if (nx, ny, m.a, m.b, m.c, m.d) == (1, 1, 1.0, 0.0, 0.0, 1.0) && whole(m.e) && whole(m.f) {
            let (u, v) = (x as i64 + m.e as i64, y as i64 + m.f as i64);
            let scale = 1.0 / 65535.0;
            if self.wrap {
                let line = &px[v.rem_euclid(h as i64) as usize * w..][..w];
                for (i, o) in out.iter_mut().enumerate() {
                    *o = line[(u + i as i64).rem_euclid(w as i64) as usize].map(|v| v as f32 * scale);
                }
                return;
            }
            // Fuera de la textura, transparente.
            let from = (-u).clamp(0, out.len() as i64) as usize;
            let to = (w as i64 - u).clamp(from as i64, out.len() as i64) as usize;
            if !(0..h as i64).contains(&v) || from == to {
                return out.fill([0.0; 4]);
            }
            out[..from].fill([0.0; 4]);
            out[to..].fill([0.0; 4]);
            let line = &px[v as usize * w + (u + from as i64) as usize..];
            out[from..to].iter_mut().zip(line).for_each(|(o, p)| *o = p.map(|v| v as f32 * scale));
            return;
        }
        if nx == 0 {
            return self.scattered(x, y, out);
        }
        if m.b == 0.0 && m.c == 0.0 && 2 * w * (ny + 1) < out.len() * nx * ny {
            return self.straight(x, y, out);
        }
        // Centros de las muestras respecto al centro del píxel, ya en muestras de la textura.
        let mut offsets = [(0f32, 0f32); TAPS * TAPS];
        let offsets = &mut offsets[..nx * ny];
        for (i, o) in offsets.iter_mut().enumerate() {
            let at = |k: usize, n: usize| (k as f64 + 0.5) / n as f64 - 0.5;
            let d = m.apply_vec(Point { x: at(i % nx, nx), y: at(i / nx, ny) });
            *o = (d.x as f32, d.y as f32);
        }
        let scale = 1.0 / (65535.0 * (nx * ny) as f32);
        for (i, o) in out.iter_mut().enumerate() {
            let c = m.apply(Point { x: (x as i64 + i as i64) as f64 + 0.5, y: y as f64 + 0.5 });
            let mut sum = [0f32; 4];
            if self.wrap {
                // Dentro del periodo, f32 sobra; los lados son potencias de dos.
                let u = (c.x - (c.x / w as f64).floor() * w as f64 - 0.5) as f32;
                let v = (c.y - (c.y / h as f64).floor() * h as f64 - 0.5) as f32;
                for (du, dv) in offsets.iter() {
                    let (tx, ty) = (u + du, v + dv);
                    let (x0, y0) = (tx.floor(), ty.floor());
                    let (fx, fy) = (tx - x0, ty - y0);
                    let (xa, ya) = (x0 as i32 as usize, y0 as i32 as usize);
                    let (xb, yb) = (xa.wrapping_add(1) & (w - 1), (ya.wrapping_add(1) & (h - 1)) * w);
                    let (xa, ya) = (xa & (w - 1), (ya & (h - 1)) * w);
                    add(&mut sum, px[ya + xa], (1.0 - fx) * (1.0 - fy));
                    add(&mut sum, px[ya + xb], fx * (1.0 - fy));
                    add(&mut sum, px[yb + xa], (1.0 - fx) * fy);
                    add(&mut sum, px[yb + xb], fx * fy);
                }
            } else {
                let (u, v) = (c.x - 0.5, c.y - 0.5);
                for (du, dv) in offsets.iter() {
                    let (tx, ty) = (u + *du as f64, v + *dv as f64);
                    // También descarta lo que no sea un número.
                    if !(tx > -1.0 && tx < w as f64 && ty > -1.0 && ty < h as f64) {
                        continue;
                    }
                    let (x0, y0) = (tx.floor(), ty.floor());
                    let (fx, fy) = ((tx - x0) as f32, (ty - y0) as f32);
                    let (x0, y0) = (x0 as isize, y0 as isize);
                    if x0 >= 0 && y0 >= 0 && (x0 as usize) + 1 < w && (y0 as usize) + 1 < h {
                        let k = y0 as usize * w + x0 as usize;
                        add(&mut sum, px[k], (1.0 - fx) * (1.0 - fy));
                        add(&mut sum, px[k + 1], fx * (1.0 - fy));
                        add(&mut sum, px[k + w], (1.0 - fx) * fy);
                        add(&mut sum, px[k + w + 1], fx * fy);
                        continue;
                    }
                    let mut edge = |x: isize, y: isize, weight: f32| {
                        if (0..w as isize).contains(&x) && (0..h as isize).contains(&y) {
                            add(&mut sum, px[y as usize * w + x as usize], weight);
                        }
                    };
                    edge(x0, y0, (1.0 - fx) * (1.0 - fy));
                    edge(x0 + 1, y0, fx * (1.0 - fy));
                    edge(x0, y0 + 1, (1.0 - fx) * fy);
                    edge(x0 + 1, y0 + 1, fx * fy);
                }
            }
            *o = sum.map(|v| v * scale);
        }
    }

    /// Un píxel que tapa muchos periodos ve siempre lo mismo: la media.
    fn solid(&self) -> Option<Rgba> {
        let (w, h, _) = &self.texture.levels[self.level];
        (self.wrap && *w == 1 && *h == 1).then_some(self.texture.mean)
    }

    fn opaque(&self) -> bool {
        self.within && self.texture.opaque
    }

    fn cost(&self) -> u64 {
        4 + 5 * (self.taps.0 * self.taps.1) as u64 / 2
    }
}

/// Lo mismo que una [`Texture`] a la resolución de la página puesta en `at`, sin guardarla: cada hilo dibuja la franja
/// que le toca pintar y la recuerda mientras no pase a otra. Una del tamaño de la página son 80 MB que no se estrenan.
pub(crate) struct Strips {
    tape: Tape,
    whole: Tape,
    ready: [Prepared; 2],
    at: (i32, i32),
    size: (i32, i32),
    /// Filas por franja si la página aún no ha elegido las de sus bandas, contadas desde la primera.
    rows: i32,
    id: usize,
    work: Budget,
    shared: Arc<Shared>,
}

/// Franjas que recuerda cada hilo; una página no usa más [`Strips`] que estas.
pub(crate) const STRIPS: usize = 2;

/// Columnas de una franja que se dibujan juntas: de un fondo casi tapado solo hacen falta las de los lados.
const COLUMN: usize = 512;

/// La imagen, la franja, sus filas y sus muestras por columnas (vacías las que nadie ha pedido), con las capas que hicieron falta.
#[derive(Default)]
struct Strip {
    of: (usize, i32, i32),
    columns: Vec<Vec<[u16; 4]>>,
    layers: Vec<Layer>,
    covers: Vec<Layer>,
}

thread_local!(static DRAWN: RefCell<[Strip; STRIPS]> = RefCell::default());

impl Strips {
    /// `whole`: como en [`Texture::draw`]. `page`: ancho de la página.
    pub(crate) fn new(
        (tape, whole): (Tape, Tape),
        at: (i32, i32),
        (w, h): (i32, i32),
        page: usize,
        shared: Arc<Shared>,
        budget: &Budget,
    ) -> Result<Strips> {
        static ID: AtomicUsize = AtomicUsize::new(1);
        let all = IRect::new(0, 0, w, h);
        let [first, second] = [&tape, &whole].map(|t| t.prepare(&Matrix::IDENTITY, all, budget));
        let id = ID.fetch_add(1, Ordering::Relaxed);
        let ready = [first?, second?];
        let rows = tall_rows(page, 1) as i32;
        shared.weight.fetch_add(ready[0].weight(band_rows(page, 1)), Ordering::Relaxed);
        Ok(Strips { tape, whole, ready, at, size: (w, h), rows, id, work: texture_work(), shared })
    }

    fn draw(&self, area: IRect, strip: &mut Strip) -> Result<()> {
        let Strip { columns, layers, covers, .. } = strip;
        let px = &mut columns[area.x0 as usize / COLUMN];
        // Todos los hilos pueden estar con una.
        let work = Budget::part(usize::MAX, MAX_TEXTURE_WORK);
        for (tape, pre, to) in [(&self.tape, &self.ready[0], &mut *layers), (&self.whole, &self.ready[1], covers)] {
            to.resize_with(to.len().max(1), Layer::default);
            to[0].reset(area)?;
            tape.draw_whole(pre, area, &Matrix::IDENTITY, to, 0, &work)?;
        }
        self.work.work(work.used().1)?;
        px.try_reserve(area.width() * area.height()).map_err(|_| Error::Limit("memoria"))?;
        px.resize(area.width() * area.height(), [0; 4]);
        store(&layers[0], covers.first(), px);
        Ok(())
    }
}

impl Paint for Strips {
    fn row(&self, x: i32, y: i32, out: &mut [Rgba]) {
        let (w, h) = self.size;
        let v = y as i64 - self.at.1 as i64;
        let u = x as i64 - self.at.0 as i64;
        let from = (-u).clamp(0, out.len() as i64) as usize;
        let to = (w as i64 - u).clamp(from as i64, out.len() as i64) as usize;
        out[..from].fill([0.0; 4]);
        out[to..].fill([0.0; 4]);
        // Si una franja ha fallado, la página ya es un error: que las demás filas no vuelvan a intentarlo.
        if !(0..h as i64).contains(&v) || from == to || self.shared.failed.get().is_some() {
            return out.fill([0.0; 4]);
        }
        // Con las filas de las bandas de la página, cada una se dibuja una vez.
        let rows = Some(self.shared.rows.load(Ordering::Relaxed)).filter(|&n| n > 0).unwrap_or(self.rows);
        let n = y.div_euclid(rows);
        let slot = self.id % STRIPS;
        let first = n as i64 * rows as i64 - self.at.1 as i64;
        let [top, end] = [first, first + rows as i64].map(|v| v.clamp(0, h as i64) as i32);
        let (from, to) = (from as i64 + u, to as i64 + u);
        for c in from as usize / COLUMN..(to as usize).div_ceil(COLUMN) {
            let x0 = c * COLUMN;
            let width = COLUMN.min(w as usize - x0);
            let hit = DRAWN.with_borrow(|d| {
                d[slot].of == (self.id, n, rows) && d[slot].columns.get(c).is_some_and(|px| !px.is_empty())
            });
            if !hit {
                // Mientras se dibuja, la memoria no es de nadie: dentro puede haber otras franjas.
                let mut strip = DRAWN.with_borrow_mut(|d| std::mem::take(&mut d[slot]));
                if strip.of != (self.id, n, rows) {
                    strip.columns.iter_mut().for_each(Vec::clear);
                    strip.of = (self.id, n, rows);
                }
                let count = (w as usize).div_ceil(COLUMN);
                strip.columns.resize_with(count.max(strip.columns.len()), Vec::new);
                if let Err(e) = self.draw(IRect::new(x0 as i32, top, (x0 + width) as i32, end), &mut strip) {
                    _ = self.shared.failed.set(e);
                }
                DRAWN.with_borrow_mut(|d| d[slot] = strip);
            }
            let (a, b) = (from.max(x0 as i64), to.min((x0 + width) as i64));
            let out = &mut out[(a - u) as usize..(b - u) as usize];
            let start = (v as i32 - top) as usize * width + a as usize - x0;
            DRAWN.with_borrow(|d| match d[slot].columns[c].get(start..start + out.len()) {
                Some(line) => {
                    let scale = 1.0 / 65535.0;
                    out.iter_mut().zip(line).for_each(|(o, p)| *o = p.map(|v| v as f32 * scale));
                }
                None => out.fill([0.0; 4]),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checks(wrap: bool, m: Matrix, density: usize, fit: bool) -> Placed {
        // Damero de cuatro cuadros de 32 en una textura de 64.
        let px: Vec<[u16; 4]> =
            (0..4096).map(|i| if (i % 64 < 32) == (i / 64 < 32) { [u16::MAX; 4] } else { [0; 4] }).collect();
        let levels = pyramid((64, 64, px)).unwrap();
        let texture = Arc::new(Texture {
            levels,
            dots: Vec::new(),
            bounds: crate::tape::NOWHERE,
            opaque: false,
            bytes: 0,
            mean: [0.5; 4],
        });
        Placed::new(texture, &m, wrap, density, fit)
    }

    /// Por franjas y columnas, en cualquier orden, sale lo mismo que con la textura entera.
    #[test]
    fn strips_match_the_whole_texture() {
        use crate::tape::{Blend, Order, Shape};
        let (w, h) = (700usize, 160usize);
        // Casillas que se tocan a mitad de píxel: unas opacas y otras no, y las mismas lisas.
        let tape = |plain: bool| {
            let mut tape = Tape::default();
            for i in 0..60 {
                let (x, y) = ((i % 12) as f64 * 58.37, (i / 12) as f64 * 31.9);
                let mut path = gr_base::Path::new();
                path.rect(x, y, 58.37, 31.9);
                let a = if i % 7 == 3 { 0.4 } else { 1.0 };
                let color = [i as f32 / 60.0 * a, 0.3 * a, (i % 5) as f32 / 5.0 * a, a];
                tape.orders.push(Order {
                    tints: None,
                    path: Arc::new(path),
                    shape: Shape::Fill(gr_base::FillRule::NonZero),
                    ctm: Matrix::IDENTITY,
                    paint: Arc::new(gr_base::Solid(if plain { [1.0; 4] } else { color })),
                    blend: Blend::NORMAL,
                    clip: None,
                });
            }
            tape
        };
        let (mem, work, at) = (Budget::new(1 << 30, 1 << 40), texture_work(), (13, -7));
        let whole = Texture::draw(&tape(false), (w, h), &[Matrix::IDENTITY], 1, Some(&tape(true)), &mem, &work);
        let back = Matrix::new(1.0, 0.0, 0.0, 1.0, -at.0 as f64, -at.1 as f64);
        let whole = Placed::new(Arc::new(whole.unwrap()), &back, false, 1, false);
        let shared = Arc::new(Shared::default());
        let strips =
            Strips::new((tape(false), tape(true)), at, (w as i32, h as i32), 2500, shared.clone(), &work).unwrap();
        for i in 0..400 {
            // La página elige las filas de sus bandas cuando ya se ha pintado algo.
            if i == 200 {
                shared.rows.store(16, Ordering::Relaxed);
            }
            let (x, y, n) = (i * 37 % 760 - 20, i * 53 % 180 - 12, 1 + i as usize * 29 % 700);
            let (mut a, mut b) = (vec![[9.0; 4]; n], vec![[9.0; 4]; n]);
            whole.row(x, y, &mut a);
            strips.row(x, y, &mut b);
            assert!(a == b, "{x} {y} {n}");
        }
        assert!(shared.failed.get().is_none());
        // Con una franja rota la página es un error: las demás ni se intentan.
        _ = shared.failed.set(Error::Limit("franja"));
        let mut row = [[9.0; 4]; 50];
        strips.row(100, 50, &mut row);
        assert!(row == [[0.0; 4]; 50]);
    }

    /// Una baldosa de puntos se salta los grupos que no la tocan, sale lo mismo que sin baldosas y mirarlos se cobra: con
    /// cientos de miles, el trabajo anotado era el de unos pocos y la página se perdía por tiempo.
    #[test]
    fn tiles_pay_for_the_groups_they_skip() {
        use crate::tape::{Blend, Group, Mark, Order, Shape};
        let draw = |w: usize, n: usize, points: bool, fine: usize| {
            let mut tape = Tape { points, ..Tape::default() };
            for i in 0..n {
                let mut path = gr_base::Path::new();
                path.rect((i * 37 % 1000) as f64, (i * 91 % 1000) as f64, 9.3, 7.6);
                let blend = Blend { mode: gr_comp::Mode::Multiply, alpha: 0.5, ..Blend::NORMAL };
                let group = Group { isolated: true, knockout: false, blind: false, blend, cmyk: false };
                for color in [[0.2, 0.4, 0.1, 0.5], [0.9, 0.1, 0.3, 1.0]] {
                    let at = tape.orders.len() as u32;
                    tape.marks.push((at, Mark::Begin(group.clone())));
                    tape.orders.push(Order {
                        tints: None,
                        path: Arc::new(path.clone()),
                        shape: Shape::Fill(gr_base::FillRule::NonZero),
                        ctm: Matrix::IDENTITY,
                        paint: Arc::new(gr_base::Solid(color)),
                        blend: Blend::NORMAL,
                        clip: None,
                    });
                }
                let end = tape.orders.len() as u32;
                tape.marks.extend([(end, Mark::End), (end, Mark::End)]);
            }
            let budget = Budget::new(1 << 30, 1 << 40);
            let t = Texture::draw(&tape, (w / fine, 1024 / fine), &[Matrix::IDENTITY], fine, None, &budget, &budget);
            (t.unwrap().levels, budget.used().1)
        };
        assert!(draw(4096, 500, true, 4).0 == draw(4096, 500, false, 4).0);
        let extra = |w| draw(w, 500, true, 1).1 - draw(w, 0, true, 1).1;
        // 48 baldosas más, con 2.000 marcas cada una, entre cuatro hilos.
        assert!(extra(4096) - extra(1024) >= 48 * 2000 * PASS / 4);
    }

    #[test]
    fn straight_matches_the_general_row() {
        for (wrap, a, d) in [(true, 14.3, -13.7), (true, -9.0, 3.3), (false, 1.7, 2.2), (false, -0.9, 0.8)] {
            let at = |b| checks(wrap, Matrix::new(a, b, 0.0, d, 31.3, 20.9), 8, true);
            let (p, q) = (at(0.0), at(1e-9));
            for y in -40..40 {
                let (mut a, mut b) = ([[9.0; 4]; 80], [[9.0; 4]; 80]);
                p.straight(-40, y, &mut a);
                q.row(-40, y, &mut b);
                assert!(a.iter().flatten().zip(b.iter().flatten()).all(|(a, b)| (a - b).abs() < 1e-4), "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn still_texture_is_a_copy() {
        // Media millonésima de giro no llega a la copia y tiene que dar lo mismo.
        for (e, f) in [(0.0, 0.0), (-5.0, 7.0), (60.0, -61.0), (900.0, 0.0)] {
            let p = checks(false, Matrix::new(1.0, 0.0, 0.0, 1.0, e, f), 1, false);
            let q = checks(false, Matrix::new(1.0, 5e-10, 0.0, 1.0, e, f), 1, false);
            for y in -3..70 {
                let (mut a, mut b) = ([[9.0; 4]; 80], [[9.0; 4]; 80]);
                p.row(-4, y, &mut a);
                q.row(-4, y, &mut b);
                assert!(a.iter().flatten().zip(b.iter().flatten()).all(|(a, b)| (a - b).abs() < 1e-5), "{e} {f} {y}");
            }
        }
    }

    #[test]
    fn placed_textures() {
        let at = |p: &Placed, x: i32, y: i32| {
            let mut o = [[0.0; 4]];
            p.row(x, y, &mut o);
            o[0][3]
        };
        let zoom = |s: f64| Matrix::new(s, 0.0, 0.0, s, 0.0, 0.0);
        // Una muestra por píxel: el texel tal cual; fuera, transparente o la vuelta.
        let (one, tiled) = (checks(false, zoom(1.0), 1, false), checks(true, zoom(1.0), 1, false));
        assert_eq!((at(&one, 0, 0), at(&one, 32, 0), at(&one, 64, 64), at(&one, -1, 0)), (1.0, 0.0, 0.0, 0.0));
        assert_eq!((at(&tiled, 64, 64), at(&tiled, -1, 0), at(&tiled, -1, -1)), (1.0, 0.0, 1.0));
        // Un píxel de 64 muestras promedia el periodo; de 32, un cuadro entero.
        let (mean, cell) = (checks(true, zoom(64.0), 16, true), checks(true, zoom(32.0), 16, true));
        assert!((at(&mean, 3, 5) - 0.5).abs() < 1e-3);
        assert!(at(&cell, 0, 0) > 0.9 && at(&cell, 1, 0) < 0.1);
        // Periodo de 16 × 1: la reducción vertical deja intactas las cuatro muestras por píxel en x.
        for m in [Matrix::new(4., 0., 0., 64., 0., 0.), Matrix::new(0., 64., -4., 0., 0., 0.)] {
            assert_eq!(checks(false, m, 4, false).texel(), (1., 16.));
        }
        // Cuando el periodo no llega a una muestra, es un color plano.
        assert_eq!(checks(true, zoom(1024.0), 16, true).solid(), Some([0.5; 4]));
        assert_eq!((side(64.00000001, 2048.0), side(1.0, 2048.0), side(1e9, 2048.0)), (64, 64, 2048));
    }
}
