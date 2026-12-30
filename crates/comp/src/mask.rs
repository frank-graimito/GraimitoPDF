use super::{Layer, Pixel, mode::lum, size};
use gr_base::{IRect, Result, try_vec};

/// Máscara suave ya evaluada. El exterior incluye la transferencia de BC.
pub struct Mask {
    area: IRect,
    values: Vec<f32>,
    outside: f32,
    /// En el repaso, las muestras de una fila comparten el valor del píxel.
    by_row: bool,
    /// Cada valor es el de un cuadro de `1 << shift` píxeles de lado.
    shift: u32,
}

// NaN cuenta como 0.
fn unit(v: f32) -> f32 {
    if v > 0. { v.min(1.) } else { 0. }
}

// La salida de TR se fuerza a [0,1] (tabla 144) después de interpolar, no antes.
fn transfer(x: f32, table: &[f32]) -> f32 {
    let x = unit(x);
    if table.is_empty() {
        return x;
    }
    let t = x as f64 * (table.len() - 1) as f64;
    let i = (t as usize).min(table.len() - 1);
    // Finitos y con margen: ni inf - inf, ni inf * 0, ni desbordamiento.
    let at = |i: usize| if table[i].is_nan() { 0. } else { table[i].clamp(-1e30, 1e30) };
    let (a, b) = (at(i), at((i + 1).min(table.len() - 1)));
    unit(a + (b - a) * t.fract() as f32)
}

impl Mask {
    /// Muestras de TR equiespaciadas en [0,1]. Tabla vacía para Identity.
    pub fn alpha(layer: &Layer, table: &[f32]) -> Result<Self> {
        Self::sample(layer.area, transfer(0., table), |i| transfer(layer.pixel(i).rgba[3], table))
    }

    /// BC en RGB. Si intervienen modos distintos de Normal, la capa con BC debe
    /// estar en el CS del grupo de máscara: abrirla con begin_group aislado y
    /// ese espacio, pintar BC y colgar de ella el grupo, para que los modos
    /// vean el fondo al fusionar.
    // Aplazado (toca el contrato de crates/base): un BC o una fuente DeviceCMYK
    // solo entran en un grupo CMYK pasando por RGB, porque Paint entrega RGBA;
    // se pierde el reparto entre CMY y K. Hará falta un `Paint::cmyk` opcional
    // y un BC de cuatro componentes (dosier 10, lente norma, hallazgo 2).
    pub fn luminosity(layer: &Layer, bc: [f32; 3], table: &[f32]) -> Result<Self> {
        let [r, g, b] = bc.map(unit);
        let base = Pixel { rgba: [r, g, b, 1.], k: 0. }.convert(None, layer.space);
        // La misma expresión dentro y fuera de la caja: sin nada pintado, la máscara no cambia al cruzarla.
        let value = |p: Pixel| {
            let p = p.over(base);
            let [r, g, b, _] = p.rgba;
            // §11.5.3, nota 3: en DeviceCMYK, cada complemento va multiplicado por 1−K.
            let l = lum([r, g, b]);
            transfer(if layer.space.is_none() { l } else { l * p.k }, table)
        };
        Self::sample(layer.area, value(Pixel::default()), |i| value(layer.pixel(i)))
    }

    fn sample(area: IRect, outside: f32, mut f: impl FnMut(usize) -> f32) -> Result<Self> {
        let mut values = try_vec(size(area)?, 0.)?;
        for (i, v) in values.iter_mut().enumerate() {
            *v = f(i);
        }
        Ok(Self { area, values, outside, by_row: false, shift: 0 })
    }

    /// La misma, si se ha dibujado `1 << shift` veces más pequeña que lo que tapa.
    pub fn enlarged(self, shift: u32) -> Self {
        Self { shift, ..self }
    }

    /// La máscara vista desde una rejilla de muestras: la fila `j` repite `n` veces el valor del píxel `at[j]`.
    pub fn spread(&self, at: &[(i32, i32)], n: usize) -> Result<Self> {
        let area = IRect::new(0, 0, n as i32, at.len().min(i32::MAX as usize) as i32);
        let len = size(area)?;
        let mut values = try_vec(area.height().min(len), 0.)?;
        for (v, &(x, y)) in values.iter_mut().zip(at) {
            *v = self.at(x, y);
        }
        Ok(Self { area, values, outside: self.outside, by_row: true, shift: 0 })
    }

    pub(super) fn uniform_rows(&self, area: IRect) -> bool {
        self.by_row && self.area.intersect(area) == area
    }

    #[inline]
    pub fn at(&self, x: i32, y: i32) -> f32 {
        let (x, y) = (x >> self.shift, y >> self.shift);
        if x < self.area.x0 || x >= self.area.x1 || y < self.area.y0 || y >= self.area.y1 {
            return self.outside;
        }
        let row = (y as i64 - self.area.y0 as i64) as usize;
        if self.by_row {
            self.values[row]
        } else {
            self.values[row * self.area.width() + (x as i64 - self.area.x0 as i64) as usize]
        }
    }

    /// Solo para máscaras anidadas independientes. En un mismo estado gráfico
    /// una nueva SMask sustituye a la anterior.
    pub fn product(&self, other: &Self) -> Result<Self> {
        let a = self.area;
        let b = other.area;
        let area = if a.is_empty() {
            b
        } else if b.is_empty() {
            a
        } else {
            IRect::new(a.x0.min(b.x0), a.y0.min(b.y0), a.x1.max(b.x1), a.y1.max(b.y1))
        };
        Self::sample(area, self.outside * other.outside, |i| {
            let x = area.x0 + (i % area.width()) as i32;
            let y = area.y0 + (i / area.width()) as i32;
            self.at(x, y) * other.at(x, y)
        })
    }
}
