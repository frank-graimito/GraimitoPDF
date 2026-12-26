//! Estado gráfico completo (ISO 32000 §8.4, tablas 52 y 53, y el de texto de §9.3). Guardarlo con `q` es
//! copiar la estructura: todo lo voluminoso va compartido.
use crate::color::Ink;
use gr_base::Matrix;
use gr_comp::Mode;
use gr_doc::{Bytes, Dict, Obj};
use std::sync::Arc;

/// Modo de fusión por su nombre en /BM.
pub fn blend_mode(name: &[u8]) -> Option<Mode> {
    use Mode::*;
    Some(match name {
        b"Normal" | b"Compatible" => Normal,
        b"Multiply" => Multiply,
        b"Screen" => Screen,
        b"Overlay" => Overlay,
        b"Darken" => Darken,
        b"Lighten" => Lighten,
        b"ColorDodge" => ColorDodge,
        b"ColorBurn" => ColorBurn,
        b"HardLight" => HardLight,
        b"SoftLight" => SoftLight,
        b"Difference" => Difference,
        b"Exclusion" => Exclusion,
        b"Hue" => Hue,
        b"Saturation" => Saturation,
        b"Color" => Color,
        b"Luminosity" => Luminosity,
        _ => return None,
    })
}

/// Máscara suave tal como la deja `gs`: su diccionario y la CTM de ese momento, que es en la que se dibuja,
/// y lo que hace falta para dibujarla (mask.rs).
pub struct SoftMask {
    /// Máscaras una dentro de otra, contando esta, y órdenes que se preparan con ella, contando las de las demás.
    pub depth: usize,
    pub orders: u64,
    pub dict: Arc<Dict>,
    pub ctm: Matrix,
    /// El grupo /G ya interpretado, en píxeles de página.
    pub(crate) tape: crate::tape::Tape,
    /// /S /Luminosity; si no, /Alpha.
    pub(crate) luminosity: bool,
    /// /BC en RGB.
    pub(crate) backdrop: [f32; 3],
    /// /TR en muestras equiespaciadas; vacía si es la identidad.
    pub(crate) transfer: Vec<f32>,
}

pub use gr_raster::{Cap, Join};

/// Estado de texto: lo guardan `q`/`Q` como todo lo demás.
#[derive(Debug, Clone, PartialEq)]
pub struct TextState {
    pub char_space: f64,
    pub word_space: f64,
    /// Escala horizontal como factor (`Tz` la da en tanto por ciento).
    pub scale: f64,
    pub leading: f64,
    /// Diccionario de la fuente, ya resuelto (`null` si no hay).
    pub font: Obj,
    pub size: f64,
    pub mode: u8,
    pub rise: f64,
}

/// Guiones de una lista corriente. Las que pasan se cobran aparte y no se comparan ni se guardan de una página a otra.
pub(crate) const MAX_DASH: usize = 64;

#[derive(Clone)]
pub struct GState {
    pub ctm: Matrix,
    /// CTM al empezar el contenido en curso (página, formulario o celda): el espacio de los patrones.
    pub home: Matrix,
    /// Mosaico puesto como tinta de relleno o de trazo (tile.rs); solo cuenta mientras siga siendo la
    /// pintura de esa tinta.
    pub(crate) fill_tiling: Option<Arc<crate::tile::Tiling>>,
    pub(crate) stroke_tiling: Option<Arc<crate::tile::Tiling>>,
    /// Nodo de recorte vigente en la cinta; `None` es la página entera.
    pub clip: Option<u32>,
    pub fill: Ink,
    pub stroke: Ink,
    pub line_width: f64,
    pub cap: Cap,
    pub join: Join,
    pub miter: f64,
    pub dash: Arc<[f64]>,
    pub dash_phase: f64,
    pub intent: Bytes,
    pub stroke_adjust: bool,
    pub blend: Mode,
    pub smask: Option<Arc<SoftMask>>,
    /// `ca` y `CA`.
    pub alpha_fill: f32,
    pub alpha_stroke: f32,
    /// `AIS`: los alfas anteriores y la máscara son forma, no opacidad.
    pub alpha_is_shape: bool,
    /// `TK`.
    pub text_knockout: bool,
    /// `op`, `OP` y `OPM`.
    pub overprint_fill: bool,
    pub overprint_stroke: bool,
    pub overprint_mode: u8,
    pub flatness: f64,
    pub smoothness: f64,
    /// Dependientes del dispositivo, tal como vienen: generación de negro, UCR, transferencia y trama.
    pub black_generation: Obj,
    pub undercolor_removal: Obj,
    pub transfer: Obj,
    pub halftone: Obj,
    pub text: TextState,
}

impl GState {
    pub fn new(ctm: Matrix) -> GState {
        GState {
            ctm,
            home: ctm,
            fill_tiling: None,
            stroke_tiling: None,
            clip: None,
            fill: Ink::default(),
            stroke: Ink::default(),
            line_width: 1.0,
            cap: Cap::Butt,
            join: Join::Miter,
            miter: 10.0,
            dash: Arc::new([]),
            dash_phase: 0.0,
            intent: b"RelativeColorimetric"[..].into(),
            stroke_adjust: false,
            blend: Mode::Normal,
            smask: None,
            alpha_fill: 1.0,
            alpha_stroke: 1.0,
            alpha_is_shape: false,
            text_knockout: true,
            overprint_fill: false,
            overprint_stroke: false,
            overprint_mode: 0,
            flatness: 1.0,
            smoothness: 0.0,
            black_generation: Obj::Null,
            undercolor_removal: Obj::Null,
            transfer: Obj::Null,
            halftone: Obj::Null,
            text: TextState {
                char_space: 0.0,
                word_space: 0.0,
                scale: 1.0,
                leading: 0.0,
                font: Obj::Null,
                size: 0.0,
                mode: 0,
                rise: 0.0,
            },
        }
    }
}
