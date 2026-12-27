//! Códecs de imagen: DCT, CCITT, JBIG2 y JPX.
//!
//! Los tamaños salen del fichero: se comprueban con aritmética saturada y se
//! reservan con `try_vec`. Un flujo hostil acaba en error limpio o, si el códec
//! lo permite, en la imagen parcial que se haya podido recuperar.
//!
//! Las funciones `*_counted` dan además lo que ha costado, también si falla: nanosegundos en un M1 con todos sus
//! hilos, más o menos. Se cuenta por bytes, bloques y muestras, nunca por reloj: sale lo mismo en cualquier máquina.

use gr_base::{Error, Result, pool, try_vec};

pub mod ccitt;
pub mod dct;
pub mod jbig2;
pub mod jpx;

/// Tope de píxeles y de bytes retenidos. El valor por defecto cubre un escaneo
/// grande y rechaza los tamaños mentirosos de los casos hostiles.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_pixels: u64,
    pub max_bytes: u64,
    /// `/ColorTransform` de DecodeParms. `None` = valor por defecto del PDF
    /// (1 si hay 3 componentes, 0 si no). El marcador Adobe, si aparece, manda.
    pub color_transform: Option<u8>,
    /// Quien llama ya tiene a todos los hilos ocupados, cada uno con su imagen: no se hace trabajo de más para acabar
    /// antes, y la memoria se divide entre ellos. Si una da `Error::Limit`, hay que repetirla sin esto.
    pub nested: bool,
    /// Con `nested`: quedan hilos libres, y el trabajo de más para acabar antes sí se hace.
    pub spare: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_pixels: 1 << 28, max_bytes: 512 << 20, color_transform: None, nested: false, spare: false }
    }
}

impl Limits {
    /// Entre cuántos se divide la memoria.
    pub fn share(&self) -> usize {
        if self.nested { pool::threads() } else { 1 }
    }

    pub fn check_pixels(&self, w: u32, h: u32) -> Result<u64> {
        if w == 0 || h == 0 {
            return Err(Error::Syntax("imagen vacía"));
        }
        let n = (w as u64).checked_mul(h as u64).ok_or(Error::Limit("píxeles"))?;
        if n > self.max_pixels {
            return Err(Error::Limit("píxeles"));
        }
        Ok(n)
    }

    pub fn check_bytes(&self, n: u64) -> Result<usize> {
        if n > self.max_bytes / self.share() as u64 || n > usize::MAX as u64 {
            return Err(Error::Limit("memoria"));
        }
        Ok(n as usize)
    }
}

/// Imagen de 8 bits, muestras intercaladas. `components` es 1, 3 o 4.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image8 {
    pub width: u32,
    pub height: u32,
    pub components: u8,
    pub data: Vec<u8>,
}

/// Mapa de bits de 1 bit por muestra, filas alineadas a byte, MSB primero.
/// En CCITT y JBIG2 el valor 1 es negro, salvo que `black_is_1` diga otra cosa.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub data: Vec<u8>,
}

pub(crate) fn alloc(n: usize, limits: &Limits) -> Result<Vec<u8>> {
    limits.check_bytes(n as u64)?;
    try_vec(n, 0u8)
}

pub(crate) fn alloc_i16(n: usize, limits: &Limits) -> Result<Vec<i16>> {
    limits.check_bytes((n as u64).saturating_mul(2))?;
    try_vec(n, 0i16)
}
