//! Filtros de flujo: Flate en serie y en paralelo, predictores, LZW, ASCII85, ASCIIHex, RunLength y Brotli.
mod deflate;
pub use deflate::{InflateReader, inflate, inflate_ahead, inflate_counted, inflate_parallel, inflate_parallel_map};

/// Prefijo recuperado y fin de flujo válido, sin truncamiento por el límite.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Decoded {
    pub data: Vec<u8>,
    pub complete: bool,
}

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
