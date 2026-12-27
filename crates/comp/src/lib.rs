//! Composición por bandas. Las coordenadas de capas, coberturas y máscaras
//! pertenecen a la misma rejilla de subpíxeles. La página comienza transparente.
//!
//! Para anidar, reutilizar una capa auxiliar con [Layer::begin_group], pintar
//! en ella y llamar a [Layer::end_group] sobre el padre sin modificarlo entre
//! ambas operaciones. Solo [resolve] reduce la escala y cuantiza a RGB8.
mod coverage;
mod mask;
mod mode;
mod paint;
mod track;

pub use coverage::{product, union};
#[cfg(test)]
use gr_base::FULL;
use gr_base::{Error, IRect, Result, Rgba, try_vec};
pub use mask::Mask;
pub use mode::Mode;
pub use paint::{Direct, paint, paint_last};
use std::ops::Range;
pub use track::{Conflicts, Exact, Figure};

/// Estado de un objeto o de la devolución de un grupo.
#[derive(Clone, Copy)]
pub struct Blend<'a> {
    pub mode: Mode,
    /// Constante ca o CA.
    pub alpha: f32,
    /// AIS: la constante y la máscara modulan la forma en vez de la opacidad.
    pub shape_alpha: bool,
    pub soft_mask: Option<&'a Mask>,
}

impl Default for Blend<'_> {
    fn default() -> Self {
        Self { mode: Mode::Normal, alpha: 1., shape_alpha: false, soft_mask: None }
    }
}

/// Conversiones del intérprete, con componentes rectas en [0,1].
#[derive(Clone, Copy)]
pub struct Cmyk {
    pub from_rgb: fn([f32; 3]) -> [f32; 4],
    pub to_rgb: fn([f32; 4]) -> [f32; 3],
}

#[derive(Default, Clone, Copy)]
pub enum Space {
    #[default]
    Inherit,
    Rgb,
    Cmyk(Cmyk),
}

#[derive(Default, Clone, Copy)]
pub struct Group {
    pub isolated: bool,
    pub knockout: bool,
    pub space: Space,
    /// Nada de dentro mira lo que hay debajo (todo es Normal): no aislado, da lo mismo que aislado y sin copiar el fondo.
    pub blind: bool,
}

/// Una banda de hasta 16 M muestras (256 MiB de RGBA). El intérprete
/// presupuesta el espacio adicional de grupos y máscaras al elegir la altura.
const MAX_SAMPLES: usize = 1 << 24;
/// Píxeles seguidos de la capa que se dan por iguales mientras nadie los pinte a medias.
const BLOCK: usize = 64;

fn size(area: IRect) -> Result<usize> {
    area.width().checked_mul(area.height()).filter(|&n| n <= MAX_SAMPLES).ok_or(Error::Limit("tamaño de banda"))
}

/// Palabras de 64 bits para un bit por píxel de `area`.
fn n_bits(area: IRect) -> usize {
    (area.width() * area.height()).div_ceil(64)
}

fn reset_vec<T: Copy>(v: &mut Vec<T>, n: usize, zero: T) -> Result<()> {
    if n > v.capacity() {
        *v = try_vec(n, zero)?;
    } else {
        v.clear();
        v.resize(n, zero);
    }
    Ok(())
}

#[derive(Default, Clone, Copy, PartialEq)]
struct Pixel {
    rgba: Rgba,
    // En CMYK, rgba contiene los complementos de CMY y alfa. k es el
    // complemento de la cuarta tinta, también premultiplicado.
    k: f32,
}

impl Pixel {
    fn straight(self) -> [f32; 3] {
        let [r, g, b, a] = self.rgba;
        if a == 0. { [0.; 3] } else { [r, g, b].map(|v| (v / a).clamp(0., 1.)) }
    }

    fn convert(self, from: Option<Cmyk>, to: Option<Cmyk>) -> Self {
        let a = self.rgba[3];
        if a == 0. {
            return Self::default();
        }
        match (from, to) {
            (None, Some(space)) => {
                let [r, g, b, k] = (space.from_rgb)(self.straight()).map(|v| (1. - v.clamp(0., 1.)) * a);
                Self { rgba: [r, g, b, a], k }
            }
            (Some(space), None) => {
                let [r, g, b] = self.straight();
                let cmyk = [r, g, b, self.k / a].map(|v| 1. - v.clamp(0., 1.));
                let [r, g, b] = (space.to_rgb)(cmyk).map(|v| v.clamp(0., 1.) * a);
                Self { rgba: [r, g, b, a], k: 0. }
            }
            _ => self,
        }
    }

    fn scale(self, factor: f32) -> Self {
        Self { rgba: self.rgba.map(|v| v * factor), k: self.k * factor }
    }

    fn over(self, base: Self) -> Self {
        let t = 1. - self.rgba[3];
        Self { rgba: std::array::from_fn(|i| self.rgba[i] + t * base.rgba[i]), k: self.k + t * base.k }
    }
}

/// Contribución del grupo premultiplicada, sin el fondo inicial (§11.4.8).
/// Si P es esa contribución, el resultado visible es P + (1−αg)·fondo.
/// Mantener P directamente evita restar dos cantidades casi iguales al salir.
pub struct Layer {
    area: IRect,
    /// Solo valen los de los bloques sin color en `flat`.
    pixels: Vec<Rgba>,
    /// Color de cada bloque de [`BLOCK`] píxeles seguidos que es todo igual: el papel y los fondos no se escriben
    /// hasta que algo los pinta a medias.
    flat: Vec<Option<Rgba>>,
    /// El `k` de cada bloque con color en `flat`, si la capa es CMYK.
    flat_k: Vec<f32>,
    shape: Vec<f32>,
    backdrop: Vec<Rgba>,
    space: Option<Cmyk>,
    black: Vec<f32>,
    back_black: Vec<f32>,
    knockout: bool,
    tracker: Option<track::Shared>,
    label: Option<(u32, Option<f32>)>,
    /// Mientras se apunta, un bit por píxel: los que ha pintado `dab` o un `paint` sin etiqueta. De esa
    /// pintura no se sabe a qué figura pertenece.
    dabs: Vec<u64>,
    /// Lo que había en la capa al empezar a apuntar, copiado justo antes de pintar encima (`due`: falta por
    /// copiar). Quien repasa un píxel vuelve a componer sobre esto.
    before: Vec<Rgba>,
    due: bool,
    /// Un bit por píxel, o vacío: los que [`paint_last`] dejó ya en la salida. Lo que la capa guarda de ellos es lo
    /// que tenían debajo.
    direct: Vec<u64>,
}

impl Default for Layer {
    fn default() -> Self {
        Self {
            area: IRect::new(0, 0, 0, 0),
            pixels: Vec::new(),
            flat: Vec::new(),
            flat_k: Vec::new(),
            shape: Vec::new(),
            backdrop: Vec::new(),
            space: None,
            black: Vec::new(),
            back_black: Vec::new(),
            knockout: false,
            tracker: None,
            label: None,
            dabs: Vec::new(),
            before: Vec::new(),
            due: false,
            direct: Vec::new(),
        }
    }
}

impl Layer {
    pub fn new(area: IRect) -> Result<Self> {
        let mut layer = Self::default();
        layer.reset(area)?;
        Ok(layer)
    }

    /// Nueva banda transparente conservando las reservas.
    pub fn reset(&mut self, area: IRect) -> Result<()> {
        self.prepare(area, false, false, false, None)
    }

    /// Capa que conserva su forma incluso fuera de una pila de grupos.
    pub fn reset_with_shape(&mut self, area: IRect) -> Result<()> {
        self.prepare(area, true, false, false, None)
    }

    fn prepare(&mut self, area: IRect, shape: bool, backdrop: bool, knockout: bool, space: Option<Cmyk>) -> Result<()> {
        let n = size(area)?;
        let mut layer = std::mem::take(self);
        // Lo que hubiera no se lee: todos los bloques empiezan transparentes.
        if n > layer.pixels.capacity() {
            // Sin estrenar la memoria: muchos bloques no se llegan a escribir.
            Vec::<Rgba>::new().try_reserve_exact(n).map_err(|_| Error::Limit("memoria"))?;
            layer.pixels = vec![[0.; 4]; n];
        } else {
            layer.pixels.resize(n, [0.; 4]);
        }
        reset_vec(&mut layer.flat, n.div_ceil(BLOCK), Some([0.; 4]))?;
        reset_vec(&mut layer.shape, if shape { n } else { 0 }, 0.)?;
        // begin_group sobrescribe todo el fondo. No borrar la reserva reutilizada.
        let back_len = if backdrop { n } else { 0 };
        if layer.backdrop.capacity() < back_len {
            layer.backdrop = try_vec(back_len, [0.; 4])?;
        } else {
            layer.backdrop.resize(back_len, [0.; 4]);
        }
        reset_vec(&mut layer.flat_k, if space.is_some() { n.div_ceil(BLOCK) } else { 0 }, 0.)?;
        let inks = if space.is_some() { n } else { 0 };
        if layer.black.capacity() < inks {
            layer.black = try_vec(inks, 0.)?;
        } else {
            layer.black.resize(inks, 0.);
        }
        reset_vec(&mut layer.back_black, if space.is_some() && backdrop { n } else { 0 }, 0.)?;
        layer.area = area;
        layer.space = space;
        layer.knockout = knockout;
        layer.tracker = None;
        layer.dabs.clear();
        layer.due = false;
        layer.direct.clear();
        *self = layer;
        Ok(())
    }

    pub fn area(&self) -> IRect {
        self.area
    }

    /// RGBA premultiplicado en RGB. En un grupo CMYK usar [Layer::rgba].
    pub fn pixels(&mut self) -> Option<&[Rgba]> {
        self.touch(0..self.pixels.len());
        self.space.is_none().then_some(&self.pixels)
    }

    /// Escribe los píxeles de `r` que aún son un color de `flat`: para leerlos o pintar encima de parte.
    fn touch(&mut self, r: Range<usize>) {
        if r.is_empty() {
            return;
        }
        for k in r.start / BLOCK..=(r.end - 1) / BLOCK {
            if let Some(color) = self.flat[k].take() {
                let end = ((k + 1) * BLOCK).min(self.pixels.len());
                self.pixels[k * BLOCK..end].fill(color);
                if let Some(&ink) = self.flat_k.get(k) {
                    self.black[k * BLOCK..end].fill(ink);
                }
            }
        }
    }

    /// Los píxeles de `r` para sobrescribirlos todos.
    fn replace(&mut self, r: Range<usize>) -> &mut [Rgba] {
        let whole = r.start.div_ceil(BLOCK)..r.end / BLOCK;
        if whole.is_empty() {
            self.touch(r.clone());
        } else {
            self.touch(r.start..whole.start * BLOCK);
            self.touch(whole.end * BLOCK..r.end);
            self.flat[whole].fill(None);
        }
        &mut self.pixels[r]
    }

    /// Pinta `r` de un solo color premultiplicado, en modo Normal.
    fn wash(&mut self, r: Range<usize>, src: Pixel) {
        let whole = r.start.div_ceil(BLOCK)..r.end / BLOCK;
        if whole.is_empty() {
            self.touch(r.clone());
            return self.cover(r, src);
        }
        for r in [r.start..whole.start * BLOCK, whole.end * BLOCK..r.end] {
            self.touch(r.clone());
            self.cover(r, src);
        }
        if src.rgba[3] == 1. {
            self.flat[whole.clone()].fill(Some(src.rgba));
            if !self.flat_k.is_empty() {
                self.flat_k[whole].fill(src.k);
            }
            return;
        }
        for k in whole {
            match &mut self.flat[k] {
                Some(color) => {
                    paint::over(color, src.rgba);
                    if let Some(ink) = self.flat_k.get_mut(k) {
                        *ink = src.k + (1. - src.rgba[3]) * *ink;
                    }
                }
                None => self.cover(k * BLOCK..(k + 1) * BLOCK, src),
            }
        }
    }

    /// Lo de [`Self::wash`] en píxeles que ya están escritos.
    fn cover(&mut self, r: Range<usize>, src: Pixel) {
        let keep = 1. - src.rgba[3];
        if let Some(black) = self.black.get_mut(r.clone()) {
            black.iter_mut().for_each(|d| *d = src.k + keep * *d);
        }
        let dst = &mut self.pixels[r];
        if keep == 0. { dst.fill(src.rgba) } else { dst.iter_mut().for_each(|d| paint::over(d, src.rgba)) }
    }

    pub fn shape(&self) -> Option<&[f32]> {
        (!self.shape.is_empty()).then_some(&self.shape)
    }

    /// Contribución del grupo en RGB, transparente fuera de la banda.
    pub fn rgba(&self, x: i32, y: i32) -> Rgba {
        if x < self.area.x0 || x >= self.area.x1 || y < self.area.y0 || y >= self.area.y1 {
            return [0.; 4];
        }
        self.pixel(self.index(x, y)).convert(self.space, None).rgba
    }

    /// Los bloques, por filas: su color si es uno solo (y entonces sus píxeles no valen) y sus píxeles. `None` si la capa
    /// no es RGB.
    pub fn blocks(&self) -> Option<impl Iterator<Item = (Option<Rgba>, &[Rgba])>> {
        self.space.is_none().then(|| self.flat.iter().copied().zip(self.pixels.chunks(BLOCK)))
    }

    fn index(&self, x: i32, y: i32) -> usize {
        (y as i64 - self.area.y0 as i64) as usize * self.area.width() + (x as i64 - self.area.x0 as i64) as usize
    }

    fn pixel(&self, i: usize) -> Pixel {
        let k = if self.space.is_none() {
            0.
        } else if self.flat[i / BLOCK].is_some() {
            self.flat_k[i / BLOCK]
        } else {
            self.black[i]
        };
        Pixel { rgba: self.flat[i / BLOCK].unwrap_or(self.pixels[i]), k }
    }

    fn store(&mut self, i: usize, p: Pixel) {
        self.pixels[i] = p.rgba;
        if let Some(k) = self.black.get_mut(i) {
            *k = p.k;
        }
    }

    /// Cuántos píxeles, de `max` a partir de `i`, son del mismo bloque, y su color si es uno solo.
    fn piece(&self, i: usize, max: usize) -> (usize, Option<Rgba>) {
        ((BLOCK - i % BLOCK).min(max), self.flat[i / BLOCK])
    }

    // Un hijo de un grupo knockout ve exclusivamente el fondo inicial.
    fn base(&self, i: usize) -> Pixel {
        let initial = Pixel {
            rgba: self.backdrop.get(i).copied().unwrap_or_default(),
            k: self.back_black.get(i).copied().unwrap_or_default(),
        };
        if self.knockout { initial } else { self.pixel(i).over(initial) }
    }

    /// Limita el grupo al cruce de su caja y la banda del padre.
    pub fn begin_group(&mut self, parent: &Self, area: IRect, group: Group) -> Result<()> {
        let area = area.intersect(parent.area);
        // §11.7.2: solo un grupo aislado puede tener espacio propio.
        let space = match group.space {
            Space::Rgb if group.isolated => None,
            Space::Cmyk(c) if group.isolated => Some(c),
            _ => parent.space,
        };
        let shape = parent.knockout || !parent.shape.is_empty();
        let blind = group.isolated || group.blind;
        self.prepare(area, shape, !blind, group.knockout, space)?;
        self.tracker = parent.tracker.clone();
        if self.tracker.is_some() {
            reset_vec(&mut self.dabs, n_bits(area), 0)?;
        }
        if blind || area.is_empty() {
            return Ok(());
        }
        let w = area.width();
        for y in area.y0..area.y1 {
            let from = parent.index(area.x0, y);
            let to = self.index(area.x0, y);
            // Sin espacio propio (no es aislado), sus tintas son las del padre.
            if !parent.knockout && parent.backdrop.is_empty() {
                let mut at = 0;
                while at < w {
                    let (n, flat) = parent.piece(from + at, w - at);
                    let dst = &mut self.backdrop[to + at..][..n];
                    match flat {
                        Some(color) => dst.fill(color),
                        None => dst.copy_from_slice(&parent.pixels[from + at..][..n]),
                    }
                    if space.is_some() {
                        let dst = &mut self.back_black[to + at..][..n];
                        match flat {
                            Some(_) => dst.fill(parent.flat_k[(from + at) / BLOCK]),
                            None => dst.copy_from_slice(&parent.black[from + at..][..n]),
                        }
                    }
                    at += n;
                }
            } else {
                for j in 0..w {
                    let p = parent.base(from + j);
                    self.backdrop[to + j] = p.rgba;
                    if space.is_some() {
                        self.back_black[to + j] = p.k;
                    }
                }
            }
        }
        Ok(())
    }

    /// Pinta el grupo una sola vez. La forma interna modula el borrado en un
    /// padre knockout incluso si el grupo ha quedado totalmente transparente.
    pub fn end_group(&mut self, child: &Self, blend: &Blend<'_>) -> Result<()> {
        self.snap();
        self.dabbed(child);
        let area = self.area.intersect(child.area);
        if area.is_empty() {
            return Ok(());
        }
        let shaped = self.knockout || !self.shape.is_empty();
        if shaped && child.shape.is_empty() {
            return Err(Error::Syntax("grupo sin forma"));
        }
        let fast = self.plain(blend.mode) && child.space.is_none();
        // Normal, sin que nada dependa del fondo ni de la forma, en cualquier par de espacios.
        let normal = blend.mode == Mode::Normal && !shaped;
        let same = child.space.is_some() == self.space.is_some();
        let uniform = normal && blend.soft_mask.is_some_and(|mask| mask.uniform_rows(area));
        // El último color convertido.
        let mut seen = (Pixel::default(), Pixel::default());
        let mut turned = |p: Pixel, to: Option<Cmyk>| {
            if seen.0 != p {
                seen = (p, p.convert(child.space, to));
            }
            seen.1
        };
        // Convertir y fundir es caro y los vecinos suelen ser iguales: la última cuenta, con todo lo que entra en ella.
        let alone = !shaped && self.backdrop.is_empty();
        let mut last = None;
        for y in area.y0..area.y1 {
            // Una fila de muestras corresponde a un único píxel de la máscara suave.
            let alpha = if uniform { blend.factor(area.x0, y) } else { blend.constant() };
            if uniform && alpha == 0. {
                continue;
            }
            let mut x = area.x0;
            while x < area.x1 {
                let (from, to) = (child.index(x, y), self.index(x, y));
                let (n, flat) = child.piece(from, (area.x1 - x) as usize);
                let at = x;
                x += n as i32;
                // Donde el hijo no pintó nada no cambia nada, salvo que su forma borre.
                if flat == Some([0.; 4]) && !shaped {
                    continue;
                }
                if normal && flat.is_some() && (uniform || blend.soft_mask.is_none()) {
                    let color = turned(child.pixel(from), self.space).scale(alpha);
                    self.wash(to..to + n, color);
                    continue;
                }
                if normal && !fast {
                    self.touch(to..to + n);
                    for j in 0..n {
                        let p = child.pixel(from + j);
                        // Lo transparente no cambia nada.
                        if p.rgba[3] != 0. {
                            let factor = blend.factor(at + j as i32, y);
                            self.cover(to + j..to + j + 1, turned(p, self.space).scale(factor));
                        }
                    }
                    continue;
                }
                let filled = [flat.unwrap_or_default(); BLOCK];
                let src = if flat.is_some() { &filled[..n] } else { &child.pixels[from..from + n] };
                self.touch(to..to + n);
                if fast {
                    let pairs = self.pixels[to..to + n].iter_mut().zip(src);
                    if blend.soft_mask.is_some() && !uniform {
                        for (x, (dst, src)) in (at..).zip(pairs) {
                            let factor = blend.factor(x, y);
                            paint::over(dst, src.map(|v| v * factor));
                        }
                    } else if alpha == 1. {
                        for (dst, src) in pairs {
                            paint::over(dst, *src);
                        }
                    } else {
                        for (dst, src) in pairs {
                            paint::over(dst, src.map(|v| v * alpha));
                        }
                    }
                    continue;
                }
                let scaled = (at..).zip(src).map(|(x, src)| {
                    let factor = blend.factor(x, y);
                    src.map(|v| v * factor)
                });
                let inks = (at..).zip(from..from + n).map(|(x, i)| child.pixel(i).k * blend.factor(x, y));
                if !same || !self.closed(to, blend.mode, scaled, inks) {
                    for (j, p) in src.iter().enumerate() {
                        let shape = child.shape.get(from + j).copied().unwrap_or(1.);
                        // Un hijo transparente solo cuenta si su forma borra en un padre knockout.
                        if p[3] == 0. && (!shaped || shape == 0.) {
                            continue;
                        }
                        let factor = blend.factor(at + j as i32, y);
                        let input = (child.pixel(from + j), self.pixel(to + j), factor);
                        if let Some((known, out)) = &last
                            && *known == input
                        {
                            self.store(to + j, *out);
                            continue;
                        }
                        let src = input.0.convert(child.space, self.space);
                        let f = if blend.shape_alpha { shape * factor } else { shape };
                        self.compose(to + j, src, f, factor, blend.mode);
                        last = alone.then(|| (input, self.pixel(to + j)));
                    }
                }
            }
        }
        Ok(())
    }
}

/// Media de k × k subpíxeles sobre blanco, en orden RGB sin relleno de fila.
/// La banda debe contener píxeles de salida completos.
pub fn resolve(layer: &Layer, k: usize) -> Result<Vec<u8>> {
    let mut out = try_vec(output_len(layer, k)?, 0)?;
    resolve_into(layer, k, &mut out)?;
    Ok(out)
}

fn output_len(layer: &Layer, k: usize) -> Result<usize> {
    let (w, h) = (layer.area.width(), layer.area.height());
    if k == 0 || !w.is_multiple_of(k) || !h.is_multiple_of(k) {
        return Err(Error::Syntax("escala de banda"));
    }
    Ok((w / k) * (h / k) * 3)
}

/// Como [resolve_into] a escala 1, cuando `out` ya tiene el papel en blanco y lo que haya dejado [`paint_last`]: solo
/// escribe lo que la capa tiene pintado. `false`, sin escribir nada, si la capa no es RGB.
pub fn resolve_over_paper(layer: &Layer, out: &mut [u8]) -> Result<bool> {
    if layer.space.is_some() {
        return Ok(false);
    }
    if out.len() != output_len(layer, 1)? {
        return Err(Error::Syntax("tamaño de salida de banda"));
    }
    let blocks = layer.pixels.chunks(BLOCK).zip(out.chunks_mut(3 * BLOCK)).zip(&layer.flat);
    for (k, ((src, dst), flat)) in blocks.enumerate() {
        let direct = layer.direct.get(k).copied().unwrap_or(0);
        match flat {
            // Papel, o un bloque que ya se pasó entero a la salida.
            Some(color) if *color == [0.; 4] || direct != 0 => {}
            Some(color) => flood(dst.as_chunks_mut::<3>().0, byte(*color)),
            None if direct == 0 => rgb(src, dst),
            None => {
                let mut all = [0; 3 * BLOCK];
                rgb(src, &mut all[..dst.len()]);
                for (j, (d, s)) in dst.as_chunks_mut::<3>().0.iter_mut().zip(all.as_chunks::<3>().0).enumerate() {
                    if direct >> j & 1 == 0 {
                        *d = *s;
                    }
                }
            }
        }
    }
    Ok(true)
}

/// Como [resolve], directamente en las filas de destino de la banda.
pub fn resolve_into(layer: &Layer, k: usize, out: &mut [u8]) -> Result<()> {
    if out.len() != output_len(layer, k)? {
        return Err(Error::Syntax("tamaño de salida de banda"));
    }
    if out.is_empty() {
        return Ok(());
    }
    if k == 1 && layer.space.is_none() {
        for ((src, dst), flat) in layer.pixels.chunks(BLOCK).zip(out.chunks_mut(3 * BLOCK)).zip(&layer.flat) {
            match flat {
                Some(color) => dst.as_chunks_mut::<3>().0.fill(byte(*color)),
                None => rgb(src, dst),
            }
        }
        return Ok(());
    }
    let w = layer.area.width();
    let count = (k * k) as f64;
    for (y, row) in out.as_chunks_mut::<3>().0.chunks_exact_mut(w / k).enumerate() {
        for (x, pixel) in row.iter_mut().enumerate() {
            let start = (y * w + x) * k;
            let mut sum = [0_f64; 3];
            for y in 0..k {
                for x in 0..k {
                    let idx = start + y * w + x;
                    let p = layer.pixel(idx).convert(layer.space, None).rgba;
                    for c in 0..3 {
                        sum[c] += p[c] as f64 + (1. - p[3] as f64);
                    }
                }
            }
            for c in 0..3 {
                pixel[c] = (255. * (sum[c] / count) + 0.5).floor() as u8;
            }
        }
    }
    Ok(())
}

/// Llena de un color píxeles que aún tienen el papel. Un fondo blanco ya está puesto, y uno gris es un `memset`.
fn flood(out: &mut [[u8; 3]], color: [u8; 3]) {
    match color {
        [255, 255, 255] => {}
        [r, g, b] if r == g && g == b => out.as_flattened_mut().fill(r),
        _ => out.fill(color),
    }
}

#[inline]
fn byte(p: Rgba) -> [u8; 3] {
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use std::arch::aarch64::*;
        let v = sixteen(&p);
        // SAFETY: NEON habilitado; no se toca memoria.
        let [r, g, b, _] =
            unsafe { vget_lane_u32::<0>(vreinterpret_u32_u8(vqmovn_u16(vcombine_u16(v, v)))) }.to_le_bytes();
        [r, g, b]
    }
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
    {
        let white = 1. - f64::from(p[3]);
        std::array::from_fn(|i| (255. * (f64::from(p[i]) + white) + 0.5) as u8)
    }
}

/// Un píxel sobre el papel, de 0 a 255 y redondeado: `255 · (c + (1 − α)) + ½` en f64. Las conversiones saturan igual que
/// `as`, y NaN da 0. El cuarto canal no vale.
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline(always)]
fn sixteen(p: &Rgba) -> std::arch::aarch64::uint16x4_t {
    use std::arch::aarch64::*;
    // SAFETY: NEON habilitado; se leen los cuatro f32 del píxel.
    unsafe {
        let v = vld1q_f32(p.as_ptr());
        let (lo, hi) = (vcvt_f64_f32(vget_low_f32(v)), vcvt_high_f64_f32(v));
        let white = vsubq_f64(vdupq_n_f64(1.), vdupq_laneq_f64::<1>(hi));
        let round = |v| vcvtq_u64_f64(vaddq_f64(vmulq_f64(vaddq_f64(v, white), vdupq_n_f64(255.)), vdupq_n_f64(0.5)));
        vqmovn_u32(vqmovn_high_u64(vqmovn_u64(round(lo)), round(hi)))
    }
}

/// Escala 1, sin conversión CMYK. En fondos y tintas planas se repite el mismo RGBA durante muchos
/// píxeles: un bloque de un solo color se escribe de una vez, y el color solo se convierte cuando cambia.
fn rgb(src: &[Rgba], out: &mut [u8]) {
    // Último color convertido y sus 16 píxeles de salida.
    let (mut last, mut flat) = (None, [0u8; 48]);
    let (blocks, tail) = src.as_chunks::<16>();
    let (dst, rest) = out.as_chunks_mut::<48>();
    for (block, bytes) in blocks.iter().zip(dst) {
        let first = block[0].map(f32::to_bits);
        // Cada canal contra el del píxel anterior, sin salida anticipada: 15 comparaciones de 128 bits.
        let all = block.as_flattened();
        if (4..64).fold(0, |d, i| d | (all[i].to_bits() ^ all[i - 4].to_bits())) == 0 {
            if last != Some(first) {
                last = Some(first);
                flat.as_chunks_mut::<3>().0.fill(byte(block[0]));
            }
            *bytes = flat;
            continue;
        }
        mixed(block, bytes);
    }
    mixed(tail, rest);
}

/// Píxeles de colores distintos.
fn mixed(src: &[Rgba], out: &mut [u8]) {
    let out = out.as_chunks_mut::<3>().0;
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use std::arch::aarch64::*;
        let (fours, tail) = src.as_chunks::<4>();
        let (dst, rest) = out.as_chunks_mut::<4>();
        for (four, bytes) in fours.iter().zip(dst) {
            // SAFETY: NEON habilitado; se escriben 12 bytes de los 12 de `bytes`.
            unsafe {
                let [a, b, c, d] = four.each_ref().map(sixteen);
                let all = vcombine_u8(vqmovn_u16(vcombine_u16(a, b)), vqmovn_u16(vcombine_u16(c, d)));
                const PICK: [u8; 16] = [0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, 255, 255, 255, 255];
                let all = vqtbl1q_u8(all, vld1q_u8(PICK.as_ptr()));
                let to = bytes.as_mut_ptr().cast::<u8>();
                vst1_u8(to, vget_low_u8(all));
                vst1q_lane_u32::<2>(to.add(8).cast(), vreinterpretq_u32_u8(all));
            }
        }
        tail.iter().zip(rest).for_each(|(p, d)| *d = byte(*p));
    }
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
    src.iter().zip(out).for_each(|(p, d)| *d = byte(*p));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_writes_complete_bands() {
        let layer = Layer::new(IRect::new(0, 7, 12, 15)).unwrap();
        for k in [1, 2, 4] {
            let mut out = vec![0; 12 * 8 * 3 / (k * k)];
            resolve_into(&layer, k, &mut out).unwrap();
            assert!(out.iter().all(|&x| x == 255));
            assert!(resolve_into(&layer, k, &mut out[1..]).is_err());
        }
        assert!(resolve_into(&layer, 0, &mut []).is_err());
    }

    /// Lo que `paint_last` deja en la salida es lo que saldría de componer en la capa y resolver.
    #[test]
    fn last_figures_match_the_layer() {
        use gr_base::{Coverage, Solid, Span};
        let area = IRect::new(3, 5, 203, 8);
        let n = 200 * 3 * 3;
        // Una figura por fila: tramos llenos y a medias, a caballo entre bloques.
        let figure = |y: i32, x: i32, len: u32| {
            let mut c = Coverage::empty(IRect::new(x, y, x + len as i32, y + 1));
            let values: Vec<f32> = (0..len).map(|i| if i % 7 < 3 { 1. } else { (i % 11) as f32 / 11. }).collect();
            let half = len / 2;
            c.spans = vec![Span { x, len: half, at: 0 }, Span { x: x + half as i32, len: len - half, at: FULL }];
            (c.rows, c.values) = (vec![0, 2], values[..half as usize].to_vec());
            c
        };
        let back = Coverage::full(IRect::new(40, 5, 150, 8));
        let (ink, alpha) = ([0.2, 0.4, 0.1, 1.], [1., 0.6, 1.]);
        let figures = [figure(5, 10, 150), figure(6, 60, 131), figure(7, 3, 200)];
        let mut out = [vec![0; n], vec![255; n]];
        for last in [false, true] {
            let mut layer = Layer::new(area).unwrap();
            // Debajo, papel y un fondo: liso en los bloques enteros y escrito en los demás.
            paint(&mut layer, &back, None, &Solid([0.5, 0.25, 0., 0.5]), &Blend::default()).unwrap();
            for (f, alpha) in figures.iter().zip(alpha) {
                let blend = Blend { alpha, ..Blend::default() };
                if last {
                    assert!(paint_last(&mut layer, &mut out[1], f, ink, alpha).unwrap());
                } else {
                    paint(&mut layer, f, None, &Solid(ink), &blend).unwrap();
                }
            }
            if last {
                // Un repaso sustituye un píxel directo, y lo que se pinta al lado no lo pisa.
                layer.set(20, 5, [0., 0., 1., 1.]);
                assert!(resolve_over_paper(&layer, &mut out[1]).unwrap());
            } else {
                layer.set(20, 5, [0., 0., 1., 1.]);
                resolve_into(&layer, 1, &mut out[0]).unwrap();
            }
        }
        assert!(out[0] == out[1]);
        assert!(out[0].iter().any(|&v| v != 255));
    }

    #[test]
    fn rgb_matches_average_at_unit_scale() {
        // Varios bloques seguidos del mismo color, y luego otro.
        let mut src = vec![[0.25, 0.5, 0.75, 1.]; 40];
        src.extend([[f32::NAN; 4]; 40]);
        for n in 0..=255 {
            let v = (n as f64 + 0.5) / 255.;
            let p = v as f32;
            src.extend([[p.next_down(), p, p.next_up(), 1.]; 16]);
            for a in [0., p, 1.] {
                src.push([p * a, 0., a, a]);
            }
        }
        src.push([f32::NAN, -1., 2., 1.]);
        let mut out = vec![0; src.len() * 3];
        rgb(&src, &mut out);
        for (p, bytes) in src.iter().zip(out.as_chunks::<3>().0) {
            for c in 0..3 {
                let v = f64::from(p[c]) + (1. - f64::from(p[3]));
                assert_eq!(bytes[c], (255. * v + 0.5).floor() as u8);
            }
        }
    }
}
