//! Rasterizador por área exacta: rellenos, trazos y guiones.
//!
//! - [`fill`]: área de la región que da la regla de vueltas, exacta (f64) también con autointersecciones, contornos
//!   superpuestos y aristas repetidas. Se trabaja en bandas de 32 filas. Solo si el arreglo exacto de una banda sale
//!   demasiado caro (trabajo contado, no reloj), esa banda se integra con **32 + 32 sublíneas** por píxel, horizontales y
//!   verticales, con el corte de cada arista a 1/1024 de píxel o menos, y las dos medidas se ponderan por su varianza (`dense.rs`).
//! - [`stroke`]: el contorno se calcula en espacio de usuario y se transforma, así que el grosor se deforma con la CTM.
//!   Es la unión de piezas orientadas todas igual: con la regla no nula, un trazo que se pisa pinta una vez.
//! - Las curvas se aplanan con error ≤ [`TOL`] y pasos que solo dependen de la curva.
mod dense;
mod edges;
mod exact;
mod fill;
mod flat;
mod hair;
mod masks;
mod samples;
mod stroke;
mod tiny;

pub use edges::{point, steps};
pub use fill::{BAND, Split, as_rect, fill, fill_fine, fine_cost, recycle, spent};
pub use flat::{Flat, Step};
pub use hair::Ink;
pub use masks::{Masks, groups, masks};
pub use samples::{GRID, Samples};
pub use stroke::{
    Cap, Join, StrokeStyle, Turn, alone, pieces, stroke, stroke_outline, stroke_parts, stroke_rows, wide_outline,
};
pub use tiny::{Cell, Dab, Stamp, line_outline};

/// Error máximo del aplanado, en píxeles de dispositivo.
pub const TOL: f64 = 0.02;
