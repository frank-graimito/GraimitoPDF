//! Tipos comunes a todos los módulos. **Contrato congelado**: cambiarlo afecta a todos los carriles,
//! así que solo lo toca el coordinador (ver ARCHITECTURE.md).
mod coverage;
mod error;
mod geom;
mod limits;
mod paint;
pub mod pool;

pub use coverage::{Coverage, FULL, Span};
pub use error::{Error, Result};
pub use geom::{FillRule, IRect, Matrix, Path, Point, Rect, Seg};
pub use limits::{Budget, try_vec};
pub use paint::{Paint, Rgba, Solid};
