use super::{BLOCK, Blend, Layer, Mode, Pixel, coverage, track};
use crate::mode::{lum, set_lum_to};
use gr_base::{Coverage, IRect, Paint, Result, Rgba};

impl Blend<'_> {
    #[inline(always)]
    pub(super) fn constant(&self) -> f32 {
        self.alpha.clamp(0., 1.)
    }
    #[inline(always)]
    pub(super) fn factor(&self, x: i32, y: i32) -> f32 {
        self.constant() * self.soft_mask.map_or(1., |m| m.at(x, y))
    }
}

#[inline]
pub(super) fn over(dst: &mut Rgba, src: Rgba) {
    let keep = 1. - src[3];
    for c in 0..4 {
        dst[c] = src[c] + keep * dst[c];
    }
}

impl Layer {
    /// Pinta un solo píxel con un color opaco y Normal, con `coverage` en 0..=1. Fuera de la banda no hace nada.
    pub fn dab(&mut self, x: i32, y: i32, color: Rgba, coverage: f32) {
        let a = self.area;
        if x < a.x0 || y < a.y0 || x >= a.x1 || y >= a.y1 {
            return;
        }
        self.snap();
        let i = self.index(x, y);
        if let Some(w) = self.dabs.get_mut(i >> 6) {
            *w |= 1 << (i & 63);
        }
        self.touch(i..i + 1);
        if self.plain(Mode::Normal) {
            over(&mut self.pixels[i], color.map(|c| c * coverage));
        } else {
            let src = Pixel { rgba: color, k: 0. }.convert(None, self.space);
            self.compose(i, src, coverage, coverage, Mode::Normal);
        }
    }

    /// Una fila de 64 muestras en una capa RGB simple. Las máscaras de cobertura entera y parcial
    /// son disjuntas. Es la misma operación Normal que en `paint`, sin descomponer los bits en tramos.
    pub fn paint_samples(&mut self, row: usize, color: Rgba, alpha: f32, full: u64, tint: u64, value: f32) {
        debug_assert!(self.plain(Mode::Normal) && self.tracker.is_none() && self.area.width() == 64);
        let start = row * 64;
        let alpha = alpha.clamp(0., 1.);
        // Todas las muestras a la vez: si eran iguales, lo siguen siendo.
        for (mask, a) in [(full, alpha), (tint, alpha * value)] {
            if mask == u64::MAX {
                return self.wash(start..start + 64, Pixel { rgba: color.map(|v| v * a), k: 0. });
            }
        }
        self.touch(start..start + 64);
        let dst = &mut self.pixels[start..start + 64];
        for (mut mask, a) in [(full, alpha), (tint, alpha * value)] {
            if mask == 0 {
                continue;
            }
            let src = color.map(|v| v * a);
            while mask != 0 {
                let i = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                over(&mut dst[i], src);
            }
        }
    }

    /// Pone de un color las 64 muestras de una fila de una capa como la de [`Layer::paint_samples`].
    pub fn fill_samples(&mut self, row: usize, rgba: Rgba) {
        debug_assert!(self.plain(Mode::Normal) && self.area.width() == 64);
        self.flat[row] = Some(rgba);
    }

    /// La media de las 64 muestras de una fila de esa capa. Las que siguen iguales no hay que sumarlas: 64 veces un
    /// `f32` es exacto en `f64`.
    pub fn mean_samples(&self, row: usize) -> Rgba {
        debug_assert!(self.plain(Mode::Normal) && self.area.width() == 64);
        if let Some(rgba) = self.flat[row] {
            return rgba;
        }
        let mut sum = [0.0f64; 4];
        for p in &self.pixels[row * 64..][..64] {
            sum.iter_mut().zip(p).for_each(|(s, v)| *s += *v as f64);
        }
        sum.map(|s| (s / 64.0) as f32)
    }

    pub(super) fn plain(&self, mode: Mode) -> bool {
        mode == Mode::Normal && !self.knockout && self.shape.is_empty() && self.space.is_none()
    }

    /// Modos con forma cerrada en premultiplicado, válida para los cuatro canales y sin dividir por
    /// alfa. `src` ya lleva cobertura y opacidad, y `inks`, que solo se mira en una capa CMYK, es su `k`. false: hace
    /// falta [Layer::compose].
    pub(super) fn closed(
        &mut self,
        start: usize,
        mode: Mode,
        src: impl Iterator<Item = Rgba> + Clone,
        inks: impl Iterator<Item = f32>,
    ) -> bool {
        #[inline(always)]
        fn each(dst: &mut [Rgba], src: impl Iterator<Item = Rgba>, both: impl Fn(f32, f32, f32, f32) -> f32) {
            for (d, s) in dst.iter_mut().zip(src) {
                let (ab, a) = (d[3], s[3]);
                let mixed = |c: usize| if c < 3 { both(d[c], s[c], ab, a) } else { ab * a };
                *d = std::array::from_fn(|c| (1. - ab) * s[c] + (1. - a) * d[c] + mixed(c));
            }
        }
        // Los que miran los tres canales a la vez.
        #[inline(always)]
        fn whole(dst: &mut [Rgba], src: impl Iterator<Item = Rgba>, both: impl Fn(Rgba, Rgba) -> [f32; 3]) {
            for (d, s) in dst.iter_mut().zip(src) {
                let [r, g, b] = both(*d, s);
                let (mixed, ab, a) = ([r, g, b, d[3] * s[3]], d[3], s[3]);
                *d = std::array::from_fn(|c| (1. - ab) * s[c] + (1. - a) * d[c] + mixed[c]);
            }
        }
        let rgb = |p: Rgba, k: f32| [p[0] * k, p[1] * k, p[2] * k];
        if self.knockout || !self.shape.is_empty() || !self.backdrop.is_empty() {
            return false;
        }
        let both: fn(f32, f32, f32, f32) -> f32 = match mode {
            Mode::Multiply => |b, s, _, _| b * s,
            Mode::Screen => |b, s, ab, a| b * a + s * ab - b * s,
            Mode::Darken => |b, s, ab, a| (b * a).min(s * ab),
            Mode::Lighten => |b, s, ab, a| (b * a).max(s * ab),
            // En CMYK su negro no se funde como los demás canales.
            Mode::Difference | Mode::Exclusion | Mode::Luminosity | Mode::Color if self.space.is_none() => {
                |_, _, _, _| 0.
            }
            _ => return false,
        };
        if self.space.is_some() {
            // Antes que los demás canales, que cambian la alfa del fondo.
            let below = self.black[start..].iter_mut().zip(&self.pixels[start..]);
            for (((d, under), s), k) in below.zip(src.clone()).zip(inks) {
                let (ab, a) = (under[3], s[3]);
                *d = (1. - ab) * k + (1. - a) * *d + both(*d, k, ab, a);
            }
        }
        let dst = &mut self.pixels[start..];
        // Cada modo con su función, para que se resuelva al compilar.
        match mode {
            Mode::Multiply => each(dst, src, |b, s, _, _| b * s),
            Mode::Screen => each(dst, src, |b, s, ab, a| b * a + s * ab - b * s),
            Mode::Darken => each(dst, src, |b, s, ab, a| (b * a).min(s * ab)),
            Mode::Difference => each(dst, src, |b, s, ab, a| (b * a - s * ab).abs()),
            Mode::Exclusion => each(dst, src, |b, s, ab, a| b * a + s * ab - 2. * b * s),
            Mode::Luminosity => whole(dst, src, |b, s| set_lum_to(rgb(b, s[3]), lum(rgb(s, b[3])), b[3] * s[3])),
            Mode::Color => whole(dst, src, |b, s| set_lum_to(rgb(s, b[3]), lum(rgb(b, s[3])), b[3] * s[3])),
            _ => each(dst, src, |b, s, ab, a| (b * a).max(s * ab)),
        }
        true
    }

    // src ya lleva su alfa intrínseca. Para una figura, la cobertura escala
    // tanto la forma como el color. Para un grupo ya está incluida en ambos.
    pub(super) fn compose(&mut self, i: usize, mut src: Pixel, f: f32, factor: f32, mode: Mode) {
        if let Some(v) = self.shape.get_mut(i) {
            *v = f + (1. - f) * *v;
        }
        let a = src.rgba[3] * factor;
        let keep = 1. - if self.knockout { f } else { a };
        if mode != Mode::Normal && a > 0. {
            let b = self.base(i);
            let ab = b.rgba[3];
            if ab > 0. {
                let intrinsic = src.rgba[3];
                let mixed = mode.blend(b.straight(), src.straight());
                for (v, c) in src.rgba[..3].iter_mut().zip(mixed) {
                    *v = (1. - ab) * *v + ab * intrinsic * c;
                }
                if self.space.is_some() {
                    let k = mode.channel((b.k / ab).clamp(0., 1.), (src.k / src.rgba[3]).clamp(0., 1.));
                    src.k = (1. - ab) * src.k + ab * intrinsic * k;
                }
            }
        }
        for (d, s) in self.pixels[i].iter_mut().zip(src.rgba) {
            *d = s * factor + *d * keep;
        }
        if let Some(d) = self.black.get_mut(i) {
            *d = src.k * factor + *d * keep;
        }
    }
}

/// Ancho de una figura estrecha.
const NARROW: usize = 32;

/// Pinta una figura completa. La alfa de un color plano es opacidad. Las demás
/// pinturas llevan en la alfa la forma que queda dentro de su caja.
pub fn paint(
    layer: &mut Layer,
    figure: &Coverage,
    clip: Option<&Coverage>,
    source: &dyn Paint,
    blend: &Blend<'_>,
) -> Result<()> {
    // La etiqueta vale para una sola figura, se llegue a pintar o no.
    let label = layer.label.take();
    let mut area = layer.area.intersect(figure.area);
    if let Some(c) = clip {
        area = area.intersect(c.area);
    }
    if area.is_empty() {
        return Ok(());
    }
    layer.snap();
    let solid = source.solid();
    let plain = layer.plain(blend.mode);
    let simple = plain && blend.soft_mask.is_none();
    let normal = blend.mode == Mode::Normal && !layer.knockout && layer.shape.is_empty() && blend.soft_mask.is_none();
    let alpha = blend.constant();
    // Un color plano se convierte al espacio de la capa una vez por figura.
    let ready = solid.map(|rgba| Pixel { rgba, k: 0. }.convert(None, layer.space));
    let opaque = simple && alpha == 1. && solid.is_none() && source.opaque();
    let mut samples = [[0.; 4]; 256];
    // En una figura estrecha cada fila son dos bordes y un interior de unos píxeles: se pide a la pintura una vez.
    let mut narrow = [[0.; 4]; NARROW];
    let mut narrow_row = (solid.is_none() && area.width() <= NARROW).then_some(i32::MIN);
    // Sin etiqueta no se sabe qué figura es: sus píxeles se dan por perdidos para el repaso.
    let watch = layer.tracker.clone().filter(|_| label.is_some());
    let mut watch = watch.as_ref().map(track::lock);
    let top = watch.as_mut().zip(label).map_or(1., |(t, l)| t.begin(l, figure));
    let unknown = label.is_none() && !layer.dabs.is_empty();
    let mut forms = vec![[0.; 4]; if plain || solid.is_some() { 0 } else { samples.len() }];
    coverage::runs(area, figure, clip, false, |x, y, n, p, q| {
        // Un tramo entero y sin recorte a medias no tiene bordes que apuntar.
        if let Some(t) = &mut watch
            && (p.is_some() || q.is_some())
        {
            t.note(x, y, n, p, q, top);
        }
        let start = layer.index(x, y);
        if unknown {
            (start..start + n).for_each(|i| layer.dabs[i >> 6] |= 1 << (i & 63));
        }
        if simple && let Some(color) = solid {
            if p.is_none() && q.is_none() {
                layer.wash(start..start + n, Pixel { rgba: color, k: 0. }.scale(alpha));
                return Ok(());
            }
            layer.touch(start..start + n);
            let dst = &mut layer.pixels[start..start + n];
            if let (Some(p), Some(q)) = (p, q) {
                for (d, (a, b)) in dst.iter_mut().zip(p.iter().zip(q)) {
                    over(d, color.map(|c| c * (alpha * (a * b))));
                }
            } else {
                for (d, v) in dst.iter_mut().zip(p.or(q).unwrap_or_default()) {
                    over(d, color.map(|c| c * (alpha * v)));
                }
            }
            return Ok(());
        }
        // Lo mismo en una capa CMYK: el color ya está convertido.
        if normal && let Some(ink) = ready {
            if p.is_none() && q.is_none() {
                layer.wash(start..start + n, ink.scale(alpha));
                return Ok(());
            }
            layer.touch(start..start + n);
            for j in 0..n {
                let coverage = p.map_or(1., |v| v[j]) * q.map_or(1., |v| v[j]);
                layer.cover(start + j..start + j + 1, ink.scale(alpha * coverage));
            }
            return Ok(());
        }
        let known = narrow_row.as_mut().map(|last| {
            if std::mem::replace(last, y) != y {
                source.row(area.x0, y, &mut narrow[..area.width()]);
            }
            &narrow[(x - area.x0) as usize..][..n]
        });
        if opaque && p.is_none() && q.is_none() {
            let to = layer.replace(start..start + n);
            match known {
                Some(known) => to.copy_from_slice(known),
                None => source.row(x, y, to),
            }
            return Ok(());
        }
        layer.touch(start..start + n);
        for offset in (0..n).step_by(samples.len()) {
            let row = &mut samples[..(n - offset).min(256)];
            if let Some(color) = solid {
                row.fill(color);
            } else {
                match known {
                    Some(known) => row.copy_from_slice(&known[offset..][..row.len()]),
                    None => source.row(x + offset as i32, y, row),
                }
                // Lo que ha salido opaco tapa lo de debajo aunque la pintura no lo supiera.
                if simple && alpha == 1. && p.is_none() && q.is_none() && row.iter().fold(true, |a, p| a & (p[3] == 1.))
                {
                    layer.pixels[start + offset..][..row.len()].copy_from_slice(row);
                    continue;
                }
            }
            let scaled = row.iter().enumerate().map(|(j, rgba)| {
                let j = offset + j;
                let coverage = p.map_or(1., |v| v[j]) * q.map_or(1., |v| v[j]);
                let factor = blend.factor(x + j as i32, y);
                rgba.map(|v| v * (factor * coverage))
            });
            // Las tintas de una pintura están por convertir: en CMYK, píxel a píxel.
            if layer.space.is_none() && layer.closed(start + offset, blend.mode, scaled, std::iter::empty()) {
                continue;
            }
            let formed = !forms.is_empty() && source.shape(x + offset as i32, y, &mut forms[..row.len()]);
            for (i, &rgba) in row.iter().enumerate() {
                let j = offset + i;
                let coverage = p.map_or(1., |v| v[j]) * q.map_or(1., |v| v[j]);
                let factor = blend.factor(x + j as i32, y);
                if plain {
                    over(&mut layer.pixels[start + j], rgba.map(|v| v * (factor * coverage)));
                } else {
                    let src = ready.unwrap_or_else(|| Pixel { rgba, k: 0. }.convert(None, layer.space));
                    let form = if formed { forms[i][3] } else { rgba[3] };
                    let shape = if solid.is_some() { coverage } else { coverage * form };
                    let f = if blend.shape_alpha { shape * factor } else { shape };
                    layer.compose(start + j, src, f, factor * coverage, blend.mode);
                }
            }
        }
        Ok(())
    })
}

/// Como [`paint_last`], para una figura que llega fila a fila y que cae entera sobre un fondo de un solo color: cada
/// píxel sale de su cobertura sin guardarla antes.
pub struct Direct<'a> {
    out: &'a mut [[u8; 3]],
    /// Píxeles de una fila de la banda, y de la figura.
    stride: usize,
    width: usize,
    under: Rgba,
    color: Rgba,
    alpha: f32,
    /// Los bytes de un píxel cubierto entero.
    whole: [u8; 3],
}

impl<'a> Direct<'a> {
    /// `area` es la caja de la figura, dentro de la banda. `None`, sin tocar nada, si lo que hay debajo no es de un
    /// solo color o la capa no es una banda RGB corriente.
    pub fn new(
        layer: &mut Layer,
        out: &'a mut [u8],
        area: IRect,
        color: Rgba,
        alpha: f32,
    ) -> Result<Option<Direct<'a>>> {
        let len = layer.pixels.len();
        if !layer.plain(Mode::Normal) || layer.due || out.len() != 3 * len || area.is_empty() {
            return Ok(None);
        }
        debug_assert!(area.intersect(layer.area) == area);
        let (stride, width) = (layer.area.width(), area.width());
        let start = layer.index(area.x0, area.y0);
        let rows = (0..area.height()).map(|y| start + y * stride);
        let Some(under) = layer.flat[start / BLOCK] else { return Ok(None) };
        let same = |i: usize| layer.flat[i / BLOCK..=(i + width - 1) / BLOCK].iter().all(|f| *f == Some(under));
        if !rows.clone().all(same) {
            return Ok(None);
        }
        if layer.direct.is_empty() {
            super::reset_vec(&mut layer.direct, len.div_ceil(BLOCK), 0)?;
        }
        let out = out.as_chunks_mut::<3>().0;
        let paper = super::byte(under);
        // Toda la caja queda en la salida: nada más pinta en ella.
        for i in rows {
            for k in i / BLOCK..=(i + width - 1) / BLOCK {
                let (a, b) = (i.max(k * BLOCK) % BLOCK, (i + width).min((k + 1) * BLOCK) - k * BLOCK);
                if under != [0.; 4] && layer.direct[k] == 0 {
                    super::flood(&mut out[k * BLOCK..((k + 1) * BLOCK).min(len)], paper);
                }
                layer.direct[k] |= (u64::MAX >> (BLOCK - (b - a))) << a;
            }
        }
        let alpha = alpha.clamp(0., 1.);
        let mut to = Direct { out: &mut out[start..], stride, width, under, color, alpha, whole: [0; 3] };
        to.whole = to.tint(1.);
        Ok(Some(to))
    }

    fn tint(&self, v: f32) -> [u8; 3] {
        let mut d = self.under;
        over(&mut d, self.color.map(|c| c * (self.alpha * v)));
        super::byte(d)
    }

    /// `len` píxeles de cobertura `v` en la fila `y`, desde la columna `x` de la caja.
    #[inline]
    pub fn run(&mut self, y: usize, x: usize, len: usize, v: f32) {
        let bytes = if v == 1. { self.whole } else { self.tint(v) };
        self.out[y * self.stride + x..][..len].fill(bytes);
    }

    /// La fila `y` sale como la anterior.
    #[inline]
    pub fn same(&mut self, y: usize) {
        let from = (y - 1) * self.stride;
        self.out.copy_within(from..from + self.width, from + self.stride);
    }
}

/// Pinta de un color, en modo Normal y sin recorte, una figura que en esta banda queda encima de todo lo que toca
/// y cuyos bordes no coinciden con los de ninguna otra. En vez de componerla en la capa deja ya en `out` (el RGB8
/// de la banda, con el papel en blanco) lo que saldría de componerla sobre lo que la capa tiene debajo: las mismas
/// cuentas, sin escribir la capa ni apuntar bordes. Quien llama garantiza que nada más pinta después en sus
/// píxeles, y al final resuelve con [`super::resolve_over_paper`]. `false`, sin pintar, si la capa no es una banda
/// RGB corriente.
pub fn paint_last(layer: &mut Layer, out: &mut [u8], figure: &Coverage, color: Rgba, alpha: f32) -> Result<bool> {
    let len = layer.pixels.len();
    if !layer.plain(Mode::Normal) || layer.due || out.len() != 3 * len {
        return Ok(false);
    }
    let area = layer.area.intersect(figure.area);
    if layer.direct.is_empty() {
        super::reset_vec(&mut layer.direct, len.div_ceil(BLOCK), 0)?;
    }
    let alpha = alpha.clamp(0., 1.);
    let whole = color.map(|c| c * alpha);
    // Un tramo lleno y opaco no depende del fondo: son los mismos tres bytes, sin pasar por coma flotante.
    let solid = (whole[3] == 1.).then(|| super::byte(whole));
    coverage::runs(area, figure, None, false, |x, y, n, p, _| {
        let start = layer.index(x, y);
        let mut at = 0;
        while at < n {
            // Trozo a trozo de bloque: el fondo es un color o lo que haya escrito.
            let i = start + at;
            let (k, m) = (i / BLOCK, (BLOCK - i % BLOCK).min(n - at));
            let flat = layer.flat[k];
            // El resto del bloque pasa a la salida tal cual: al resolver ya no se escribe.
            if let Some(color) = flat
                && color != [0.; 4]
                && layer.direct[k] == 0
            {
                let end = ((k + 1) * BLOCK).min(len);
                super::flood(out[3 * k * BLOCK..3 * end].as_chunks_mut::<3>().0, super::byte(color));
            }
            if let (None, Some(bytes)) = (p, solid) {
                out[3 * i..3 * (i + m)].as_chunks_mut::<3>().0.fill(bytes);
            } else {
                let dst = out[3 * i..3 * (i + m)].as_chunks_mut::<3>().0;
                let under = |j: usize| flat.unwrap_or_else(|| layer.pixels[i + j]);
                // Como `paint` con un color plano: `over` con la cobertura de cada píxel.
                for (j, b) in dst.iter_mut().enumerate() {
                    let mut d = under(j);
                    over(&mut d, p.map_or(whole, |p| color.map(|c| c * (alpha * p[at + j]))));
                    *b = super::byte(d);
                }
            }
            layer.direct[k] |= (u64::MAX >> (BLOCK - m)) << (i % BLOCK);
            at += m;
        }
        Ok(())
    })?;
    Ok(true)
}
