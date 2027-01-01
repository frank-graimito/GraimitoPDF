//! Pinturas: color, sombreados, mallas e imágenes.
//!
//! Todo entra como especificación plana, sin saber de objetos PDF, y sale como [`gr_base::Paint`] en espacio
//! de dispositivo a escala 1. Orden normal de uso: [`ColorSpace::new`] una vez por recurso y, por elemento,
//! [`Shading::new`], [`Mesh::new`] + [`Mesh::raster`] o [`Rows`] + [`Image::new`] (o [`Stencil::new`]).
mod color;
mod decode;
mod icc;
mod image;
mod mesh;
mod shade;

pub use color::{ColorSpace, ColorSpec, Defaults, cmyk};
pub use image::{Image, ImageSpec, MaskKind, Place, Plane, Rows, Slab, Stencil, converted};
pub use mesh::{Mesh, MeshKind, MeshPaint, MeshSpec};
pub use shade::{Geometry, Look, Shading};

/// `n` valores en blanco. Como `gr_base::try_vec`, pero sin tocar la memoria: la estrena quien la escribe, que suelen
/// ser varios hilos.
pub fn blank<T: Clone + Default>(n: usize) -> gr_base::Result<Vec<T>> {
    Vec::<T>::new().try_reserve_exact(n).map_err(|_| gr_base::Error::Limit("memoria"))?;
    Ok(vec![T::default(); n])
}
