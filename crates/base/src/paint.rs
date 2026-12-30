/// Color RGBA **premultiplicado**, lineal en el espacio de la página (DeviceRGB sin linealizar), 0..=1.
pub type Rgba = [f32; 4];

/// Fuente de color de una figura: plana, sombreado, imagen o patrón.
///
/// `row` escribe los colores de los píxeles `(x + i, y)`; la muestra se toma en el **centro** del píxel,
/// `(x + i + 0.5, y + 0.5)`, en espacio de dispositivo. Debe dar lo mismo sea cual sea el reparto en
/// filas, bandas o hilos.
pub trait Paint: Send + Sync {
    fn row(&self, x: i32, y: i32, out: &mut [Rgba]);

    /// Color único, si lo es: el compositor evita llamar a `row`.
    fn solid(&self) -> Option<Rgba> {
        None
    }

    /// `true` solo si alfa vale 1 en todos los píxeles.
    fn opaque(&self) -> bool {
        self.solid().is_some_and(|c| c[3] >= 1.0)
    }

    /// Lo que cuesta sacar un píxel con `row`, en unidades del trabajo de la página: 1,5 ns de un hilo cada una.
    fn cost(&self) -> u64 {
        8
    }

    /// Como `row`, pero la alfa que deja es la forma y no la opacidad (§11.3.7.2): son distintas en una celda
    /// translúcida. `false`: la de `row` ya vale como forma.
    fn shape(&self, _x: i32, _y: i32, _out: &mut [Rgba]) -> bool {
        false
    }

    /// Cambia el color si es plano, para no estrenar otra pintura. `false`: no lo es.
    fn recolor(&mut self, _color: Rgba) -> bool {
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Solid(pub Rgba);

impl Paint for Solid {
    fn row(&self, _x: i32, _y: i32, out: &mut [Rgba]) {
        out.fill(self.0);
    }

    fn solid(&self) -> Option<Rgba> {
        Some(self.0)
    }

    fn recolor(&mut self, color: Rgba) -> bool {
        self.0 = color;
        true
    }
}
