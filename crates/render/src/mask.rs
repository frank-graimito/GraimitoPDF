//! Máscaras suaves (§11.6.5.2). `gs` interpreta el grupo /G una vez, en una cinta aparte y con la CTM de
//! ese momento; cada banda lo dibuja la primera vez que una orden o un grupo lo usa y lo comparte.
use crate::color::{Space, function};
use crate::group::{MAX_MASKS, numbers};
use crate::interp::Interp;
use crate::state::SoftMask;
use crate::tape::Prepared;
use gr_base::{Budget, Coverage, Error, IRect, Matrix, Result, Solid};
use gr_comp::{Layer, Mask};
use gr_doc::{Dict, Doc, Obj};
use gr_paint::ColorSpace;
use std::sync::Arc;

/// Muestras de /TR. Entre dos se interpola, así que una función suave queda dentro de 1/512 de nivel.
const TRANSFER: usize = 256;

/// /TR en `TRANSFER` muestras; vacío si es la identidad o no se entiende.
fn transfer(doc: &Doc, budget: &Budget, tr: &Obj) -> Vec<f32> {
    let Ok(f) = function(doc, budget, tr) else { return Vec::new() };
    if f.inputs() != 1 || f.outputs() != 1 {
        return Vec::new();
    }
    let sample = |i| {
        let mut y = [0.0];
        f.eval(&[i as f64 / (TRANSFER - 1) as f64], &mut y).map(|_| y[0] as f32)
    };
    (0..TRANSFER).map(sample).collect::<Result<_>>().unwrap_or_default()
}

impl Interp<'_> {
    /// Valor de /SMask en un `gs`: `None` para /None o para un diccionario sin grupo. La misma máscara
    /// puesta otra vez con la misma CTM es la misma, y las bandas la dibujan una sola vez.
    pub(crate) fn soft_mask(&mut self, value: &Obj) -> Result<Option<Arc<SoftMask>>> {
        let Obj::Dict(dict) = value else { return Ok(None) };
        let m = self.gs.ctm;
        let key = (Arc::as_ptr(dict) as usize, [m.a, m.b, m.c, m.d, m.e, m.f].map(f64::to_bits));
        if let Some((mask, _)) = self.fx.masks.get(&key) {
            return Ok(Some(mask.clone()));
        }
        let Obj::Stream(group) = self.doc.at(dict, b"G")? else { return Ok(None) };
        self.no_dots()?;
        // /BC viene en el espacio del grupo; si no lo dice, el de dispositivo con esos componentes.
        let bc = numbers(self.doc, dict, b"BC")?;
        let attributes = self.doc.at(&group.dict, b"Group")?;
        let own = match attributes.as_dict().and_then(|g| g.get(b"CS")) {
            Some(cs) if !bc.is_empty() => self.space(cs, &Dict::default())?,
            _ => Space::Unknown,
        };
        let backdrop = match own {
            Space::Color(cs) if cs.comps() == bc.len() => cs.to_rgb(&bc),
            _ => ColorSpace::device(bc.len()).map_or([0.0; 3], |cs| cs.to_rgb(&bc)),
        };
        // El grupo se dibuja en una cinta propia, con el estado inicial y la CTM de este `gs`.
        if self.fx.masking >= MAX_MASKS {
            return Err(Error::Limit("máscaras anidadas"));
        }
        self.fx.masking += 1;
        let before = (self.on_tape(), self.fx.masked);
        let tape = self.aside(m, None, |it| it.form(&group, &Dict::default()));
        self.fx.masking -= 1;
        let tape = tape?;
        // Lo de las que haya dentro va en cada una de ellas.
        let bytes = self.on_tape().saturating_sub(before.0).saturating_sub(self.fx.masked - before.1);
        self.fx.masked += bytes;
        // Hacer su cinta y soltarla, aunque nadie llegue a usarla: unas cuatro por nanosegundo y medio.
        self.budget.work(bytes / 4)?;
        // Una máscara de la caché trae las suyas: `masking` no las ve, y prepararlas y soltarlas es recursivo.
        let inner: std::collections::HashMap<_, _> =
            tape.blends().filter_map(|b| b.smask.as_ref()).map(|m| (Arc::as_ptr(m), m)).collect();
        let depth = 1 + inner.values().map(|m| m.depth).max().unwrap_or(0);
        if depth > MAX_MASKS {
            return Err(Error::Limit("máscaras anidadas"));
        }
        // Cada una se vuelve a preparar en todas las que la usan: con dos por piso, el doble en cada uno.
        let again = inner.values().fold(0u64, |n, m| n.saturating_add(m.orders));
        self.budget.work(again.saturating_mul(256))?;
        let orders = again.saturating_add(64 + tape.orders.len() as u64);
        let mask = Arc::new(SoftMask {
            dict: dict.clone(),
            depth,
            orders,
            ctm: m,
            tape,
            luminosity: self.doc.at(dict, b"S")?.as_name() == Some(b"Luminosity"),
            backdrop,
            transfer: transfer(self.doc, self.budget, &self.doc.at(dict, b"TR")?),
        });
        self.fx.masks.insert(key, (mask.clone(), bytes));
        Ok(Some(mask))
    }
}

impl SoftMask {
    /// La máscara en la parte de `area` que toca su grupo, dibujada sobre `layers[depth]`. Fuera de ahí
    /// vale lo que dé /BC, que es también el fondo sobre el que se compone el grupo para la luminosidad:
    /// así lo ven los modos de fusión de dentro.
    pub(crate) fn render(
        &self,
        pre: &Prepared,
        area: IRect,
        zoom: &Matrix,
        layers: &mut Vec<Layer>,
        depth: usize,
        budget: &Budget,
    ) -> Result<Mask> {
        while layers.len() <= depth {
            layers.push(Layer::default());
        }
        let part = pre.bounds.intersect(area);
        layers[depth].reset(part)?;
        if self.luminosity && !part.is_empty() {
            let [r, g, b] = self.backdrop;
            gr_comp::paint(
                &mut layers[depth],
                &Coverage::full(part),
                None,
                &Solid([r, g, b, 1.0]),
                &Default::default(),
            )?;
        }
        self.tape.draw_whole(pre, part, zoom, layers, depth, budget)?;
        if self.luminosity {
            Mask::luminosity(&layers[depth], self.backdrop, &self.transfer)
        } else {
            Mask::alpha(&layers[depth], &self.transfer)
        }
    }
}
