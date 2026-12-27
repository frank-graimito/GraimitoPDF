//! Filtros de flujo: Flate en serie y en paralelo, predictores, LZW, ASCII85, ASCIIHex, RunLength y Brotli.
mod deflate;
pub use deflate::{InflateReader, inflate, inflate_ahead, inflate_counted, inflate_parallel, inflate_parallel_map};

/// Prefijo recuperado y fin de flujo válido, sin truncamiento por el límite.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Decoded {
    pub data: Vec<u8>,
    pub complete: bool,
    /// Nanosegundos que ha costado además de uno por cada byte leído y dado: hay bloques que son todo tablas.
    pub cost: u64,
}

/// Con más [`Decoded::cost`] que esto un filtro se deja a medias, y entonces cuesta `UNPAYABLE`: nadie puede pagarlo.
pub const MAX_COST: u64 = 5_000_000_000;
pub const UNPAYABLE: u64 = 1 << 40;

mod predict;
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
mod predictor_neon;
mod simple;
pub use predict::{PredictorParams, png_row, png_rows, predictor, tiff_rows};
pub use simple::{
    ascii_hex, ascii_hex_counted, ascii85, ascii85_counted, lzw, lzw_counted, run_length, run_length_counted,
};
impl Decoded {
    fn append(&mut self, bytes: &[u8], limit: usize) -> Option<()> {
        let n = bytes.len().min(limit - self.data.len());
        self.data.try_reserve(n).ok()?;
        self.data.extend_from_slice(&bytes[..n]);
        (n == bytes.len()).then_some(())
    }
}

mod brotli;
pub use brotli::brotli;
