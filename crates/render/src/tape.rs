//! Cinta de órdenes: lo que el intérprete decide pintar, sin píxeles todavía. Se reproduce por bandas, en
//! paralelo, a escala `k` por eje, y se promedia al final.
//!
//! Los grupos de transparencia no cambian las órdenes: son marcas intercaladas (`Tape::marks`). Cada banda
//! lleva una pila de capas, una por profundidad, que se reutilizan de un grupo al siguiente.
use crate::interp::Tiny;
use crate::onion::Onion;
use crate::specks::{BATCH, Dabs, Kind, Pending, Specks};
use crate::state::SoftMask;
use gr_base::{
    Budget, Coverage, Error, FULL, FillRule, IRect, Matrix, Paint, Path, Point, Result, Rgba, Solid, Span, pool,
};
use gr_comp::{Layer, Mode};
use gr_raster::{Step, StrokeStyle};
use std::cell::Cell;
use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

#[path = "samples.rs"]
mod samples;

/// Recortes distintos que una banda recuerda a la vez; al pasarse, se olvidan todos.
const MAX_CLIPS_CACHED: usize = 256;
/// Máscaras suaves que una banda recuerda a la vez. ponytail: al pasarse se olvidan todas y la siguiente
/// que se use se vuelve a dibujar; si un PDF alterna más de estas, tocará una caché por uso reciente.
const MAX_MASKS_CACHED: usize = 8;
const COARSE: u32 = 2;

/// `r` en una rejilla `1 << shift` veces más gruesa.
fn coarse(r: IRect, shift: u32) -> IRect {
    // Sin sumar: `v` puede ser `i32::MAX`, que es «sin límite».
    let up = |v: i32| (v >> shift) + i32::from(v & ((1 << shift) - 1) != 0);
    IRect::new(r.x0 >> shift, r.y0 >> shift, up(r.x1), up(r.y1))
}

/// Estado de fusión de una orden.
#[derive(Clone)]
pub struct Blend {
    pub mode: Mode,
    /// `ca` o `CA`, según sea relleno o trazo.
    pub alpha: f32,
    /// `AIS`.
    pub shape_alpha: bool,
    /// Máscara suave vigente: modula la opacidad (o la forma, con `shape_alpha`) píxel a píxel.
    pub smask: Option<Arc<SoftMask>>,
}

/// Pintura vista desde otra rejilla: `self.1` lleva los píxeles de la superficie en la que se dibuja a los
/// de la página, que es donde está definida la pintura. Cada muestra es la del píxel de página en el que cae
/// el centro. Al componer a escala `k` eso repite cada muestra en sus `k × k` subpíxeles.
pub(crate) struct Warp<'a>(pub &'a dyn Paint, pub &'a Matrix);

impl Paint for Warp<'_> {
    fn row(&self, x: i32, y: i32, out: &mut [Rgba]) {
        let m = self.1;
        if m.b != 0.0 || m.c != 0.0 || m.a <= 0.0 {
            // Con giro o cizalla, cada píxel cae en una fila distinta de la pintura.
            for (i, o) in out.iter_mut().enumerate() {
                let p = m.apply(Point { x: (x + i as i32) as f64 + 0.5, y: y as f64 + 0.5 });
                self.0.row(p.x.floor() as i32, p.y.floor() as i32, std::slice::from_mut(o));
            }
            return;
        }
        let v = (m.d * (y as f64 + 0.5) + m.f).floor() as i32;
        let at = |i: usize| (m.a * ((x + i as i32) as f64 + 0.5) + m.e).floor() as i64;
        let mut buf = [[0.0; 4]; 64];
        let mut i = 0;
        while i < out.len() {
            let first = at(i);
            let n = (at(out.len() - 1) - first + 1).clamp(1, buf.len() as i64) as usize;
            self.0.row(first as i32, v, &mut buf[..n]);
            while i < out.len() && ((at(i) - first) as usize) < n {
                out[i] = buf[(at(i) - first) as usize];
                i += 1;
            }
        }
    }

    fn shape(&self, x: i32, y: i32, out: &mut [Rgba]) -> bool {
        struct Form<'a>(&'a dyn Paint);
        impl Paint for Form<'_> {
            fn row(&self, x: i32, y: i32, out: &mut [Rgba]) {
                self.0.shape(x, y, out);
            }
        }
        let own = self.0.shape(0, 0, &mut []);
        if own {
            Warp(&Form(self.0), self.1).row(x, y, out);
        }
        own
    }

    fn solid(&self) -> Option<Rgba> {
        self.0.solid()
    }

    fn opaque(&self) -> bool {
        self.0.opaque()
    }

    fn cost(&self) -> u64 {
        self.0.cost()
    }
}

#[derive(Clone)]
pub enum Shape {
    Fill(FillRule),
    Stroke(StrokeStyle),
    /// Muchas figuras diminutas de una vez: `Order::path` va vacío, y la pintura y la fusión no cuentan.
    Specks(Box<Specks>),
}

/// Una figura pintada. `path` está en espacio de usuario y `ctm` lo lleva a píxeles de la página (escala 1).
#[derive(Clone)]
pub struct Order {
    /// CMYK antes de convertir a RGB. En un gris solo hay negro.
    pub tints: Option<[f32; 4]>,
    pub path: Arc<Path>,
    pub shape: Shape,
    pub ctm: Matrix,
    /// Color por píxel final, en espacio de dispositivo. La opacidad va en `blend`.
    pub paint: Arc<dyn Paint>,
    pub blend: Blend,
    /// Nodo de `Tape::clips`; `None` es la página entera.
    pub clip: Option<u32>,
}

impl Order {
    /// Lo que distingue su contorno aplanado con la matriz `l`, si es de las figuras que se aplanan aparte.
    pub(crate) fn flat_key(&self, l: &Matrix) -> Option<crate::repeat::FlatKey> {
        let ink = match &self.shape {
            Shape::Fill(rule) => [(*rule == FillRule::NonZero) as u64, 0, 0],
            Shape::Stroke(s) if s.dash.is_empty() && s.width > 0.0 => {
                [2 + 3 * s.cap as u64 + s.join as u64, s.width.to_bits(), s.miter.to_bits()]
            }
            _ => return None,
        };
        let key = (Arc::as_ptr(&self.path) as usize, [l.a, l.b, l.c, l.d].map(f64::to_bits), ink);
        FLAT.contains(&self.path.len()).then_some(key)
    }

    /// El contorno de su relleno o de su trazo sin guiones, con `m` detrás de su matriz: el que no guarda `How::Flat`.
    pub(crate) fn placed(&self, m: &Matrix, area: IRect) -> Result<Path> {
        let m = self.ctm.then(m);
        match &self.shape {
            Shape::Stroke(style) => gr_raster::stroke_outline(&self.path, style, &m, area),
            _ => Ok(self.path.transform(&m)),
        }
    }
}

/// Recorte: su figura intersecada con la de `parent`. Los nodos forman un árbol dentro de un vector, así
/// que 200.000 recortes anidados no son 200.000 punteros encadenados que soltar.
#[derive(Clone)]
pub struct Clip {
    pub path: Arc<Path>,
    pub rule: FillRule,
    pub ctm: Matrix,
    /// Su caja en píxeles de la página: se pregunta en cada `Do`, y la figura puede tener millones de puntos.
    pub bounds: gr_base::Rect,
    pub parent: Option<u32>,
}

/// Grupo de transparencia (§11.4): lo que va entre su marca de inicio y la de fin se compone aparte y se
/// devuelve al padre de una vez, con `blend`. Dentro, las órdenes llevan su propio estado, ya reiniciado.
#[derive(Clone)]
pub struct Group {
    /// Se pueden fundir directamente los complementos de las tintas de todas las órdenes.
    pub cmyk: bool,
    pub isolated: bool,
    pub knockout: bool,
    /// Todo lo que lleva dentro es Normal: no hace falta saber qué hay debajo.
    pub blind: bool,
    pub blend: Blend,
}

#[derive(Clone)]
pub enum Mark {
    Begin(Group),
    End,
    /// Un grupo que resultó no necesitar capa: su inicio se queda en nada y no tiene fin.
    Skip,
}

#[derive(Default)]
pub struct Tape {
    pub orders: Vec<Order>,
    pub clips: Vec<Clip>,
    /// Marcas de grupo, en orden: cada una va delante de la orden cuyo índice la acompaña.
    pub marks: Vec<(u32, Mark)>,
    /// Lo que comparten los mosaicos de la página (tile.rs).
    pub(crate) shared: Option<Arc<crate::tile::Shared>>,
    /// Es la cinta de la página, no la de una celda o una máscara: se puede vaciar a medias.
    pub(crate) direct: bool,
    /// Veces que se ha vaciado.
    pub(crate) epoch: u32,
    /// Trazado y pintura de las órdenes que no usan los suyos.
    pub(crate) no_path: Arc<Path>,
    pub(crate) no_paint: Option<Arc<dyn Paint>>,
    /// A escala 1, repasar por muestras los píxeles donde coinciden bordes de varias figuras (samples.rs).
    pub fine: bool,
    /// Trazados que han venido de un formulario guardado (repeat.rs), por su dirección. Ejecutarlo habría hecho uno
    /// nuevo cada vez: aunque se compartan, cada figura cuenta como única.
    pub(crate) single: HashSet<usize>,
    /// Figuras ya aplanadas ([`Interp::flatten_ahead`](crate::interp::Interp::flatten_ahead)).
    pub(crate) ahead: Arc<crate::repeat::Ahead>,
    /// Muestras de esta superficie por píxel final. En la página vale uno.
    pub(crate) pixel: Option<f64>,
    /// Lleva muchos puntos por píxel (nested.rs): a sus máscaras suaves les sobran, y van `1 << COARSE` veces más pequeñas.
    pub(crate) points: bool,
    /// Órdenes de casillas pegadas cuyos bordes caen a medio píxel, por tramos en orden y sin pisarse (samples.rs).
    pub(crate) joints: Vec<Range<usize>>,
}

/// Figura lista para una escala: contorno en píxeles de esa escala, regla, caja y cómo se rasteriza.
pub(crate) type Ready = Result<(Path, FillRule, IRect, How)>;

pub(crate) enum How {
    Fill,
    /// Relleno de una banda muy cargada, calculado por adelantado con el mismo corte.
    Filled(Box<[Coverage]>),
    /// Relleno tan denso que gana con más sublíneas, si caben en la página ([`Prepared::deepen`]).
    Fine,
    /// Lo mismo, con el contorno partido porque es largo.
    Split(gr_raster::Split),
    /// Trazo con guiones: cada banda lo rasteriza con `gr_raster::stroke`, que integra los guiones menores
    /// que el píxel en vez de dibujarlos uno a uno. El del trazo continuo solo sirve de caja: de él quedan sus operadores.
    Dashed(Box<(StrokeStyle, Matrix, usize)>),
    /// Relleno que tapa entero su recorte, muy anidado (onion.rs).
    Cover(Rgba),
    /// Trazo finísimo de miles de segmentos: su tinta por píxel.
    Ink(gr_raster::Ink),
    /// Lote de figuras diminutas: ya son píxeles.
    Dabs(Arc<Dabs>),
    /// Figura pequeña y sencilla (una letra) ya aplanada, y dónde va: su contorno no se transforma ni se guarda, y las
    /// que se repiten comparten aristas.
    Flat(Arc<gr_raster::Flat>, f64, f64),
    /// No cabía con las demás ([`MAX_OUTLINES`]): cada banda que la toca la rehace. Los operadores de su contorno.
    Later(usize),
}

impl How {
    fn fill(path: &Path) -> How {
        gr_raster::Split::new(path).map_or(How::Fill, How::Split)
    }
}

/// Lo que pueden ocupar a la vez los contornos de una cinta y los de sus máscaras: los comparten muchas órdenes (una letra),
/// o salen de unas pocas curvas. Los que no quepan se rehacen al dibujarlos.
const MAX_OUTLINES: u64 = 768 << 20;
/// Lo que ocupa además cada orden lista, y lo que pueden ocupar entre todas sin contarlas: una época no llega; una máscara sí.
const READY: (u64, u64) = (320, 256 << 20);
/// Operadores de un contorno que se guarda siempre, porque no ocupa más que su orden, y de uno enorme, que ya no se parte
/// (`gr_raster::Split`) y se rehace solo por las filas que se piden.
const SHORT: usize = 16;
const HUGE: usize = 1 << 20;

/// Trabajo de preparar una orden (se paga en serie y otra vez en el reparto) y de colocar cada operador de su trazado. Lo que
/// cuesta sacar el contorno de un trazo lo dice `gr_raster::spent`.
const PREPARE: u64 = 96;
const MOVE: u64 = 8;

/// Lo que ocupa guardar un contorno.
fn weight((path, _, _, how): &(Path, FillRule, IRect, How)) -> u64 {
    if path.len() <= SHORT {
        return 0;
    }
    let curves = path.segs().filter(|s| matches!(s, gr_base::Seg::Curve(..))).count();
    (17 * path.len() + 32 * curves) as u64 * if let How::Split(_) = how { 2 } else { 1 }
}

/// Lo suelta: quien lo dibuje lo vuelve a hacer.
fn drop_outline(r: &mut Ready) {
    if let Ok((path, _, _, how)) = r
        && !matches!(how, How::Later(_))
    {
        *how = How::Later(std::mem::take(path).len());
    }
}

/// La cinta lista para dibujarse con una matriz: se calcula una vez y la comparten todas las bandas.
pub(crate) struct Prepared {
    shapes: Vec<Ready>,
    /// ¿Es opaca la pintura de cada orden? Para saberlo una imagen se recorre entera, así que se pregunta una vez.
    opaque: Vec<OnceLock<bool>>,
    pub(crate) clips: Vec<Ready>,
    /// Por marca: la caja de lo que pinta el grupo que abre.
    groups: Vec<IRect>,
    /// Caja de todo lo que pinta la cinta.
    pub(crate) bounds: IRect,
    /// Las cintas de las máscaras suaves que usa esta, por la dirección de cada `SoftMask`.
    masks: HashMap<usize, Prepared>,
    /// Órdenes de fuera de los grupos que tapan un rectángulo grande si su pintura es opaca, y cuál.
    hiders: Vec<(u32, IRect)>,
    /// La matriz con la que se preparó, y la superficie.
    pub(crate) m: Matrix,
    page: IRect,
    /// Lo que ocupan todos los contornos que se guardan para ella y para lo que se dibuja con ella, y las órdenes.
    outlines: Arc<[AtomicU64; 2]>,
    /// Las órdenes que tocan cada banda, y las filas de una; vacío si no se ha repartido.
    bands: (i32, Vec<Vec<u32>>),
}

/// Operadores del trazado de una figura que se guarda aplanada (`How::Flat`): menos es un rectángulo y más no es
/// una letra.
pub(crate) const FLAT: std::ops::RangeInclusive<usize> = 6..=512;

/// Una pintura de la que se recuerda si es opaca.
struct Known<'a>(&'a dyn Paint, &'a OnceLock<bool>);

impl Paint for Known<'_> {
    fn row(&self, x: i32, y: i32, out: &mut [Rgba]) {
        self.0.row(x, y, out)
    }
    fn solid(&self) -> Option<Rgba> {
        self.0.solid()
    }
    fn opaque(&self) -> bool {
        *self.1.get_or_init(|| self.0.opaque())
    }
    fn cost(&self) -> u64 {
        self.0.cost()
    }
    fn shape(&self, x: i32, y: i32, out: &mut [Rgba]) -> bool {
        self.0.shape(x, y, out)
    }
}

thread_local! {
    /// Las capas de la última banda de este hilo: pedir su memoria otra vez cuesta más que muchas bandas.
    static LAYERS: Cell<Vec<Layer>> = const { Cell::new(Vec::new()) };
}

pub(crate) const NOWHERE: IRect = IRect::new(0, 0, 0, 0);

/// Lo que ocupa la capa de un grupo, con su fondo si lo mira. Anidados, están todas a la vez.
fn layer_bytes(group: &Group, part: IRect) -> u64 {
    let planes = if group.cmyk {
        3
    } else if group.isolated || group.blind {
        1
    } else {
        2
    };
    planes * (size_of::<gr_base::Rgba>() * part.width() * part.height()) as u64
}

/// Capas que se guardan para otros grupos aunque ya estén cerradas.
const DEEP: usize = 8;

/// Los demás modos calculan la luz y la saturación de cada píxel.
pub(crate) fn separable(mode: Mode) -> bool {
    !matches!(mode, Mode::Hue | Mode::Saturation | Mode::Color | Mode::Luminosity)
}

/// Trabajo de pintar una orden en una banda y de cada operador de su trazado, aparte de los píxeles. Lo que se hace mientras
/// los demás hilos esperan cuesta por todos.
const ORDER: u64 = 128;
const EDGE: u64 = 16;
/// Operadores recorridos con los que una página ya es pesada ([`Prepared::rows`]), los que vale cada uno con guiones o de algo
/// que se rehace, y los que vale mirar una orden o un grupo.
const HEAVY: usize = 1 << 20;
const EACH: usize = 8;
const DASH: usize = 16;
/// Operadores desde los que un relleno puede ser tan denso como para afinarlo, tramos de todos ellos hasta los que se mira, en
/// un solo hilo, y trabajo que se dedica a eso en la página, sumando el de todos los hilos.
const CROWDED: usize = 4096;
const MOST_PIECES: usize = 1 << 21;
const EXTRA: u64 = crate::MAX_WORK / 2 * 3;
/// Con más operadores que estos casi todo es leerlos para descartarlos: lo que cuestan los que quedan lo dice `gr_raster::spent`.
const LONG: usize = 3072;
const SKIM: u64 = 4;
const WAIT: u64 = 4;
/// Lo de un píxel de una capa: componerlo, abrir un grupo o cerrarlo.
pub(crate) const PIXEL: u64 = 4;
/// Lo de un tramo de cobertura, entre sacarlo y pintarlo: en una letra casi todo son bordes.
const SPAN: u64 = 12;

/// Órdenes por banda hasta las que se mira cuáles están solas (`Tape::lone`).
const LONE: usize = 4096;

/// Píxeles enteros dentro de un trazado que es un rectángulo recto: ahí su cobertura es 1 sin más.
fn inner(path: &Path) -> Option<IRect> {
    let (a, b) = gr_raster::as_rect(path)?;
    // Las esquinas son finitas, y `as i32` satura.
    let r = IRect::new(
        a.x.min(b.x).ceil() as i32,
        a.y.min(b.y).ceil() as i32,
        a.x.max(b.x).floor() as i32,
        a.y.max(b.y).floor() as i32,
    );
    (!r.is_empty()).then_some(r)
}

/// Píxeles que tiene que tapar un rectángulo opaco para mirar qué deja debajo, y cuántos se recuerdan.
const HIDER: usize = 1 << 14;
const MAX_HIDERS: usize = 32;

/// `cov` sin lo que tiene dentro de `hole`.
fn carve(cov: &Coverage, hole: IRect) -> Coverage {
    let mut out = Coverage { area: cov.area, rows: vec![0], spans: Vec::new(), values: cov.values.clone() };
    for y in cov.area.y0..cov.area.y1 {
        for s in cov.row(y) {
            let end = s.x + s.len as i32;
            let (a, b) = if (hole.y0..hole.y1).contains(&y) { (hole.x0, hole.x1) } else { (end, end) };
            for (x0, x1) in [(s.x, end.min(a)), (s.x.max(b), end)] {
                if x0 < x1 {
                    let at = if s.at == FULL { FULL } else { s.at + (x0 - s.x) as u32 };
                    out.spans.push(Span { x: x0, len: (x1 - x0) as u32, at });
                }
            }
        }
        out.rows.push(out.spans.len() as u32);
    }
    out
}

pub(crate) fn union(a: IRect, b: IRect) -> IRect {
    if a.is_empty() {
        b
    } else if b.is_empty() {
        a
    } else {
        IRect::new(a.x0.min(b.x0), a.y0.min(b.y0), a.x1.max(b.x1), a.y1.max(b.y1))
    }
}

/// Matriz de los píxeles de una superficie a escala `k` a los de la página.
fn shrink(k: usize) -> Matrix {
    Matrix::new(1.0 / k as f64, 0.0, 0.0, 1.0 / k as f64, 0.0, 0.0)
}

/// Filas de salida por banda: hasta 2 MB de lienzo, que caben en la caché, y pocas, porque la página espera a la más
/// cargada.
pub(crate) fn band_rows(w: usize, k: usize) -> usize {
    tall_rows(w, k).min(16)
}

/// Y si la página es pesada: cuatro veces menos bandas.
pub(crate) fn tall_rows(w: usize, k: usize) -> usize {
    ((2 << 20) / (w * k * k * 16).max(1)).clamp(1, 64)
}

impl Prepared {
    /// Apunta qué órdenes toca cada banda de `step` filas, para que ninguna las recorra todas. Con figuras que tocan
    /// demasiadas no se hace: las listas ocuparían más que la cinta.
    pub(crate) fn index(&mut self, step: i32, height: i32) {
        let mut lists = vec![Vec::new(); height.div_euclid(step) as usize + 1];
        let mut room = 8 * self.shapes.len() + 4096;
        for (i, shape) in self.shapes.iter().enumerate() {
            let touched = match shape {
                Ok((_, _, b, how)) if !matches!(how, How::Dabs(_)) => {
                    if b.is_empty() {
                        continue;
                    }
                    (b.y0 / step) as usize..((b.y1 - 1) / step) as usize + 1
                }
                // Un error es de todas, y un lote cierra en cada banda lo que hubiera a medias.
                _ => 0..lists.len(),
            };
            let Some(left) = room.checked_sub(touched.len()) else { return };
            room = left;
            lists[touched].iter_mut().for_each(|l| l.push(i as u32));
        }
        self.bands = (step, lists);
    }

    /// Las órdenes que hay que mirar en `area`, si es una de las bandas de [`Prepared::index`].
    pub(crate) fn within(&self, area: IRect) -> Option<&[u32]> {
        let (step, lists) = &self.bands;
        let one = *step > 0 && area.y0 % step == 0 && area.height() <= *step as usize;
        one.then(|| lists.get((area.y0 / step) as usize)).flatten().map(|l| &l[..])
    }

    /// Filas por banda. Con pocas la página espera menos a la más cargada, pero cada una vuelve a recorrer todo lo que la toca:
    /// si con las bajas, contando lo de los mosaicos (`strips`), es mucho, altas.
    fn rows(&self, w: usize, k: usize, strips: usize) -> usize {
        let low = band_rows(w, k);
        if self.weight(low * k) + strips > HEAVY { tall_rows(w, k) } else { low }
    }

    /// Operadores que recorren entre todas las bandas de `step` filas.
    pub(crate) fn weight(&self, step: usize) -> usize {
        let one = |s: &Ready| match s {
            Ok((path, _, b, how)) if !b.is_empty() => {
                let ops = match how {
                    How::Later(n) => DASH * n,
                    How::Dashed(d) => DASH * d.2,
                    _ => path.len(),
                };
                (EACH + ops) * ((b.y1 - 1) as usize / step - b.y0 as usize / step + 1)
            }
            _ => 0,
        };
        // Los grupos los abren y cierran todas.
        EACH * self.groups.len() * self.page.height().div_ceil(step)
            + self.shapes.iter().chain(&self.clips).map(one).sum::<usize>()
            + self.masks.values().map(|m| m.weight(step)).sum::<usize>()
    }

    /// Afina los rellenos más densos si entre todos no pasan de [`EXTRA`], que va aparte del trabajo de la página: afinar no
    /// puede perder una que sin eso cabe.
    fn deepen(&mut self, orders: &[Order], step: usize, budget: &Budget) -> Result<()> {
        let (mut dense, mut pieces, mut extra) = (Vec::new(), 0, vec![0u64; self.page.height().div_ceil(step)]);
        for (i, shape) in self.shapes.iter().enumerate() {
            let Ok((path, _, area, How::Fill | How::Split(_))) = shape else { continue };
            // El contorno de un trazo así de cargado sale lleno también con pocas.
            if path.len() < CROWDED || !matches!(orders[i].shape, Shape::Fill(_)) {
                continue;
            }
            pieces += gr_raster::pieces(path, &Matrix::IDENTITY);
            if pieces > MOST_PIECES {
                return Ok(());
            }
            gr_raster::spent(); // lo de otros no es de esta
            let cost = gr_raster::fine_cost(path, *area, step);
            budget.work(gr_raster::spent())?;
            extra.iter_mut().zip(&cost).for_each(|(a, b)| *a += b);
            // Una banda la hace un solo hilo.
            if extra.iter().sum::<u64>() > EXTRA || extra.iter().any(|e| *e > EXTRA / 4) {
                return Ok(());
            }
            dense.extend(cost.iter().any(|c| *c > 0).then_some(i));
        }
        for i in dense {
            if let Ok((.., how)) = &mut self.shapes[i] {
                *how = How::Fine;
            }
        }
        Ok(())
    }

    /// Si una sola banda concentra una parte grande del trazado, repartir sus figuras
    /// entre los hilos antes de componer. Cada cobertura conserva la caja y los cortes
    /// exactos de la banda. Limitar la memoria por el área, incluso si todo son bordes.
    fn distribute(&mut self, step: i32, height: i32) {
        if !(1024..=16384).contains(&self.shapes.len()) || height > 256 * step {
            return;
        }
        let bands = |b: IRect| (b.y0 / step) as usize..=((b.y1 - 1) / step) as usize;
        let mut load = [0usize; 256];
        let mut sum = 0;
        for (path, _, b, how) in self.shapes.iter().flatten() {
            if !b.is_empty() && matches!(how, How::Fill) {
                for j in bands(*b) {
                    load[j] += path.len();
                    sum += path.len();
                }
            }
        }
        let limit = (sum / 5).max(8192);
        if load.iter().all(|n| *n < limit) {
            return;
        }
        let mut room = 1 << 20;
        let mut jobs = Vec::new();
        for (i, shape) in self.shapes.iter().enumerate() {
            let Ok((path, _, b, How::Fill)) = shape else { continue };
            if b.is_empty() || !(5..=1024).contains(&path.len()) {
                continue;
            }
            // Además de los píxeles, contar la cabecera y las reservas de cada trozo.
            let size = b.width() * b.height() + 16 * bands(*b).count();
            if size <= room.min(16384) && bands(*b).any(|j| load[j] >= limit) {
                jobs.push(i);
                room -= size;
            }
        }
        let covers = pool::map(jobs.len(), |j| {
            let (path, rule, b, _) = self.shapes[jobs[j]].as_ref().ok()?;
            bands(*b)
                .map(|k| {
                    let top = k as i32 * step;
                    let part = b.intersect(IRect::new(b.x0, top, b.x1, top + step));
                    gr_raster::fill(path, *rule, part).ok()
                })
                .collect::<Option<Box<[_]>>>()
        });
        for (i, cover) in jobs.into_iter().zip(covers) {
            if let (Ok((_, _, _, how)), Some(c)) = (&mut self.shapes[i], cover) {
                *how = How::Filled(c);
            }
        }
    }
}

/// Página a medio dibujar entre dos épocas: por banda, sus capas y los grupos que siguen abiertos.
pub(crate) struct Canvas {
    size: (usize, usize),
    k: usize,
    bands: Vec<Mutex<Band>>,
}

struct Band {
    layers: Vec<Layer>,
    open: Vec<Group>,
    held: Held,
}

/// Lo que una banda ya sabe que pinta y aún no ha compuesto. Una de las dos cosas está siempre vacía.
#[derive(Default)]
pub(crate) struct Held {
    dabs: Pending,
    onion: Onion,
}

impl Held {
    /// Lo compone. Hay que llamarla antes de pintar en la capa cualquier otra cosa.
    pub(crate) fn flush(&mut self, layer: &mut Layer) -> Result<()> {
        self.dabs.flush(layer);
        self.onion.flush(layer)
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Canvas {
    pub(crate) fn new(w: usize, h: usize, k: usize) -> Result<Canvas> {
        // Si no cabe en una época, es pesada.
        let rows = tall_rows(w, k);
        let band = |b: usize| {
            let (y0, y1) = (b * rows * k, ((b + 1) * rows).min(h) * k);
            let layer = Layer::new(IRect::new(0, y0 as i32, (w * k) as i32, y1 as i32))?;
            Ok(Mutex::new(Band { layers: vec![layer], open: Vec::new(), held: Held::default() }))
        };
        Ok(Canvas { size: (w, h), k, bands: (0..h.div_ceil(rows)).map(band).collect::<Result<_>>()? })
    }

    /// Dibuja una época encima de lo que haya.
    pub(crate) fn replay(&mut self, tape: &Tape, budget: &Budget) -> Result<()> {
        let k = self.k;
        let page = IRect::new(0, 0, (self.size.0 * k) as i32, (self.size.1 * k) as i32);
        let m = Matrix::new(k as f64, 0.0, 0.0, k as f64, 0.0, 0.0);
        let mut pre = tape.prepare(&m, page, budget)?;
        // Los grupos abiertos en otra época pueden cerrarse en esta, y su máscara no está en la cinta.
        if let Some(band) = self.bands.first() {
            let mut late = HashMap::new();
            for sm in lock(band).open.iter().filter_map(|g| g.blend.smask.as_ref()) {
                if let Entry::Vacant(e) = late.entry(Arc::as_ptr(sm) as usize) {
                    e.insert(sm.tape.prepare_with(&m, page, pre.outlines.clone(), budget)?);
                }
            }
            // También las que ya estuvieran: aquellas solo llegan hasta donde las usa esta cinta.
            pre.masks.extend(late);
        }
        // Lo que quede abierto en cada banda hasta la época siguiente.
        let kept = Budget::part(1, 0);
        let done = budget.spread(self.bands.len(), |b, budget| {
            let Band { layers, open, held } = &mut *lock(&self.bands[b]);
            let area = layers[0].area();
            budget.take(open.iter().zip(&layers[1..]).map(|(g, l)| layer_bytes(g, l.area())).sum())?;
            // Con un grupo abierto desde otra época no se puede volver a componer lo que ya hay en su capa.
            let fine = tape.fine && k == 1 && open.is_empty();
            if fine {
                layers[0].track(true)?;
            }
            let masks = tape.draw(&pre, area, &shrink(k), layers, 0, (open, held, None), budget);
            layers.truncate(open.len() + 2);
            let masks = masks.inspect_err(|_| layers.truncate(1))?;
            if fine {
                samples::refine(tape, &pre, layers, &masks, budget)?;
            }
            kept.take(budget.used().0)
        });
        done.map(|_| ())
    }

    /// La cinta ha renumerado sus recortes (ver `Tape::restart`).
    pub(crate) fn renumber(&mut self, moved: &[Option<u32>]) {
        for b in &self.bands {
            let held = &mut lock(b).held;
            held.dabs.renumber(moved);
            held.onion.renumber(moved);
        }
    }

    /// La página en RGB8. Un grupo sin cerrar se cierra solo.
    pub(crate) fn finish(self) -> Result<Vec<u8>> {
        let (w, h) = self.size;
        let mut out = gr_base::try_vec(w * h * 3, 0)?;
        let parts: Vec<_> = out.chunks_mut(tall_rows(w, self.k) * w * 3).map(Mutex::new).collect();
        let done = pool::map(parts.len(), |b| {
            let Band { layers, open, held } = &mut *lock(&self.bands[b]);
            held.flush(&mut layers[open.len()])?;
            gr_comp::resolve_into(&layers[0], self.k, &mut lock(&parts[b]))
        });
        done.into_iter().collect::<Result<()>>()?;
        Ok(out)
    }
}

impl Tape {
    /// Empieza otra época. De los recortes solo quedan los que usa alguno de `states` y sus antepasados;
    /// devuelve el número nuevo de cada uno.
    pub(crate) fn restart<'s>(&mut self, states: impl Iterator<Item = &'s mut Option<u32>>) -> Vec<Option<u32>> {
        self.orders.clear();
        self.marks.clear();
        self.single.clear();
        self.joints.clear();
        self.epoch += 1;
        let states: Vec<_> = states.filter(|c| c.is_some()).collect();
        let mut used = vec![false; self.clips.len()];
        for mut at in states.iter().map(|c| **c) {
            while let Some(i) = at.filter(|&i| !used[i as usize]) {
                used[i as usize] = true;
                at = self.clips[i as usize].parent;
            }
        }
        // Un padre va antes que sus hijos: al llegar a cada uno, el suyo ya tiene número nuevo.
        let mut moved = vec![None; self.clips.len()];
        let (mut n, mut i) = (0, 0);
        self.clips.retain_mut(|c| {
            let keep = used[i];
            if keep {
                moved[i] = Some(n);
                n += 1;
                c.parent = c.parent.and_then(|p| moved[p as usize]);
            }
            i += 1;
            keep
        });
        for c in states {
            *c = c.and_then(|i| moved[i as usize]);
        }
        moved
    }

    /// Lo que ocupa la orden de un lote de figuras diminutas.
    pub(crate) const BATCH: u64 = (size_of::<Order>() + size_of::<Specks>()) as u64;

    /// ¿Sigue ese lote a otro igual? Entonces lo son solo por cómo se ha repartido el contenido.
    fn follows(&self, specks: &Specks, clip: Option<u32>) -> bool {
        let font = |s: &Specks| s.font.as_ref().map(Arc::as_ptr);
        self.marks.last().is_none_or(|m| (m.0 as usize) < self.orders.len())
            && self.orders.last().is_some_and(|o| match &o.shape {
                Shape::Specks(s) => {
                    s.kind == specks.kind && s.ctm == specks.ctm && o.clip == clip && font(s) == font(specks)
                }
                _ => false,
            })
    }

    /// Un lote de figuras diminutas ya hecho.
    pub(crate) fn batch(&mut self, specks: Specks, clip: Option<u32>, budget: &Budget) -> Result<()> {
        // Solo se cobra lo que no depende del reparto: con ello se decide dónde se cortan las épocas.
        if !self.follows(&specks, clip) {
            budget.take(Self::BATCH)?;
        }
        self.orders.push(Order {
            tints: None,
            path: self.no_path.clone(),
            ctm: specks.ctm,
            shape: Shape::Specks(Box::new(specks)),
            paint: self.no_paint.get_or_insert_with(|| Arc::new(Solid([0.0; 4]))).clone(),
            blend: Blend::NORMAL,
            clip,
        });
        Ok(())
    }

    /// El lote de figuras diminutas en el que cabe una más de esta clase: el de la última orden o uno nuevo.
    pub(crate) fn specks(
        &mut self,
        kind: Kind,
        ctm: Matrix,
        clip: Option<u32>,
        font: Option<&Arc<Tiny>>,
        budget: &Budget,
    ) -> Result<&mut Specks> {
        let new = Specks { font: font.cloned(), ..Specks::new(kind, ctm) };
        let open = |o: &Order| matches!(&o.shape, Shape::Specks(s) if s.ends.len() < BATCH && s.done.is_none());
        if !(self.follows(&new, clip) && self.orders.last().is_some_and(open)) {
            self.batch(new, clip, budget)?;
        }
        match self.orders.last_mut().map(|o| &mut o.shape) {
            Some(Shape::Specks(s)) => Ok(s),
            _ => Err(Error::Limit("lote de figuras")),
        }
    }

    /// Dibuja la cinta en `w × h` píxeles RGB8 componiendo a escala `k`. El resultado no depende de en
    /// cuántas bandas ni entre cuántos hilos se reparta.
    pub fn replay(&self, w: usize, h: usize, k: usize, budget: &Budget) -> Result<Vec<u8>> {
        self.replay_on(Vec::new(), w, h, k, budget)
    }

    /// Como [`Tape::replay`], en la memoria de `out`, que llega vacío.
    pub(crate) fn replay_on(&self, mut out: Vec<u8>, w: usize, h: usize, k: usize, budget: &Budget) -> Result<Vec<u8>> {
        let page = IRect::new(0, 0, (w * k) as i32, (h * k) as i32);
        let mut pre = self.prepare(&Matrix::new(k as f64, 0.0, 0.0, k as f64, 0.0, 0.0), page, budget)?;
        let back = shrink(k);
        let rows = pre.rows(w, k, self.shared.as_ref().map_or(0, |s| s.weight.load(Relaxed)));
        if let Some(s) = &self.shared {
            s.rows.store((rows * k) as i32, Relaxed);
        }
        pre.distribute((rows * k) as i32, page.y1);
        pre.deepen(&self.orders, rows * k, budget)?;
        pre.index((rows * k) as i32, page.y1);
        // Cada banda es dueña de sus filas RGB. El cierre compartido del pool
        // toma cada trozo una sola vez, sin copiar al reunir los resultados.
        let len = w.checked_mul(h).and_then(|n| n.checked_mul(3)).ok_or(Error::Limit("tamaño de salida"))?;
        out.try_reserve_exact(len).map_err(|_| Error::Limit("memoria"))?;
        let parts: Vec<_> = out.spare_capacity_mut()[..len].chunks_mut((rows * w * 3).max(1)).map(Mutex::new).collect();
        let draw = |b: usize, budget: &Budget| {
            let (y0, y1) = (b * rows, ((b + 1) * rows).min(h));
            let area = IRect::new(0, (y0 * k) as i32, (w * k) as i32, (y1 * k) as i32);
            let mut layers = LAYERS.take();
            layers.resize_with(layers.len().max(1), Layer::default);
            layers[0].reset(area)?;
            let fine = self.fine && k == 1;
            if fine {
                layers[0].track(false)?;
            }
            let mut dst = lock(&parts[b]);
            // A escala 1 el papel se pone ya, una vez: lo que nadie pinte no se vuelve a escribir.
            dst.fill(std::mem::MaybeUninit::new(if k == 1 { 255 } else { 0 }));
            // SAFETY: fill acaba de inicializar todos los bytes de estas filas.
            let dst = unsafe { dst.assume_init_mut() };
            let (mut open, mut held) = Default::default();
            let to = (&mut open, &mut held, (k == 1).then_some(&mut *dst));
            let masks = self.draw(&pre, area, &back, &mut layers, 0, to, budget)?;
            held.flush(&mut layers[open.len()])?;
            if fine {
                samples::refine(self, &pre, &mut layers, &masks, budget)?;
            }
            if k == 1 {
                gr_comp::resolve_over_paper(&layers[0], dst)?;
            } else {
                gr_comp::resolve_into(&layers[0], k, dst)?;
            }
            layers.truncate(2);
            LAYERS.set(layers);
            Ok(())
        };
        // Con una banda perdida no hay página: las de después no se dibujan.
        let lost = AtomicUsize::new(usize::MAX);
        budget.spread(parts.len(), |b, budget| {
            if lost.load(Relaxed) < b {
                return Ok(());
            }
            draw(b, budget).inspect_err(|_| _ = lost.fetch_min(b, Relaxed))
        })?;
        // SAFETY: el pool terminó sin errores y cada banda inicializó con
        // fill su trozo disjunto. Entre todas cubren 0..len.
        unsafe { out.set_len(len) };
        self.failed()?;
        Ok(out)
    }

    /// Una textura de mosaico que no se pudo hacer es un error de la página, no un hueco.
    pub(crate) fn failed(&self) -> Result<()> {
        self.shared.as_ref().and_then(|s| s.failed.get()).map_or(Ok(()), |e| Err(e.clone()))
    }

    /// El trazo sin su patrón de guiones. Grosor 0: un píxel de la imagen final, no una muestra de la rejilla k.
    fn pen(&self, style: &StrokeStyle, ctm: &Matrix) -> StrokeStyle {
        let scale = ctm.det().abs().sqrt();
        let mut style = StrokeStyle { dash: Arc::default(), ..style.clone() };
        if style.width <= 0.0 && scale.is_finite() && scale > 0.0 {
            style.width = self.pixel.unwrap_or(1.0) / scale;
        }
        style
    }

    /// Otra vez el contorno de `n` operadores que no se guardó (`How::Later`), para rellenarlo en `area`.
    fn redo(&self, pre: &Prepared, order: &Order, n: usize, area: IRect) -> Result<(Path, How, gr_raster::Turn)> {
        if let Shape::Stroke(style) = &order.shape {
            let (style, m) = (self.pen(style, &order.ctm), order.ctm.then(&pre.m));
            let (path, turn) = gr_raster::stroke_rows(&order.path, &style, &m, pre.page, area.y0..area.y1)?;
            return Ok((path, How::Fill, turn));
        }
        // Varias copias de uno enorme tampoco caben.
        let turn = (n > HUGE).then(gr_raster::alone);
        let (path, _, _, how) = self.ready(&order.path, &order.shape, &order.ctm, &pre.m, pre.page)?;
        Ok((path, how, turn))
    }

    /// El contorno de una figura con `m` detrás de su matriz, recortado a `page`, y cómo se rasteriza.
    fn ready(&self, path: &Path, shape: &Shape, ctm: &Matrix, m: &Matrix, page: IRect) -> Ready {
        let m = ctm.then(m);
        let (path, rule, how) = match shape {
            Shape::Fill(rule) => {
                let path = path.transform(&m);
                let how = How::fill(&path);
                (path, *rule, how)
            }
            Shape::Specks(s) => {
                // Lo ya hecho se hizo con esta matriz: los lotes solo existen a escala 1.
                let dabs = s.done.clone().unwrap_or_else(|| Arc::new(s.spread(&m, page)));
                return Ok((Path::new(), FillRule::NonZero, dabs.bounds, How::Dabs(dabs)));
            }
            Shape::Stroke(style) => {
                let dash = &style.dash;
                let pen = self.pen(style, ctm);
                let mut b = path.bounds().transform(&m);
                (b.x0, b.y0, b.x1, b.y1) = (b.x0 - 1.0, b.y0 - 1.0, b.x1 + 1.0, b.y1 + 1.0);
                let bounds = b.pixels(page);
                if dash.is_empty()
                    && let Some(ink) = gr_raster::Ink::new(path, &pen, &m, bounds)?
                {
                    return Ok((Path::new(), FillRule::NonZero, bounds, How::Ink(ink)));
                }
                let outline = gr_raster::stroke_outline(path, &pen, &m, page)?;
                if !dash.is_empty() {
                    let (n, bounds) = (outline.len(), outline.bounds().pixels(page));
                    let style = StrokeStyle { dash: dash.clone(), ..pen };
                    return Ok((Path::new(), FillRule::NonZero, bounds, How::Dashed(Box::new((style, m, n)))));
                }
                let how = How::fill(&outline);
                (outline, FillRule::NonZero, how)
            }
        };
        let bounds = path.bounds().pixels(page);
        Ok((path, rule, bounds, how))
    }

    /// Contornos de figuras y recortes con `m` detrás de la matriz de cada orden, recortados a `page`.
    pub(crate) fn prepare(&self, m: &Matrix, page: IRect, budget: &Budget) -> Result<Prepared> {
        self.prepare_with(m, page, Arc::default(), budget)
    }

    /// Como [`Tape::prepare`], para lo que se dibuja a la vez que otra cinta: `outlines` son sus contornos.
    pub(crate) fn prepare_with(
        &self,
        m: &Matrix,
        page: IRect,
        outlines: Arc<[AtomicU64; 2]>,
        budget: &Budget,
    ) -> Result<Prepared> {
        // Tienen que caber con lo demás hasta que se acabe de dibujar.
        let bytes = READY.0 * self.orders.len() as u64;
        let over = (outlines[1].fetch_add(bytes, Relaxed) + bytes).saturating_sub(READY.1);
        budget.take(over)?;
        budget.give(over);
        let clips: Vec<Ready> = pool::map(self.clips.len(), |i| {
            let c = &self.clips[i];
            self.ready(&c.path, &Shape::Fill(c.rule), &c.ctm, m, page)
        });
        // Nada se pinta fuera de su recorte: la caja de cada orden se queda en la de su cadena de recortes
        // (un padre va siempre antes que sus hijos). Así un sello pequeño solo cuenta en sus bandas, por
        // grande que sea lo que dibuja, y la capa de un grupo recortado es del tamaño de su recorte.
        let mut boxes: Vec<IRect> = Vec::with_capacity(clips.len());
        for (i, c) in self.clips.iter().enumerate() {
            let own = clips[i].as_ref().map_or(page, |r| r.2);
            let up = c.parent.and_then(|p| boxes.get(p as usize)).map_or(page, |b| *b);
            boxes.push(own.intersect(up));
        }
        let (flats, work) = self.flats(m);
        let flat = |i: usize| flats.get(i).and_then(|f| f.as_ref());
        let order = |i: usize| {
            let o = &self.orders[i];
            let at = o.ctm.then(m);
            if let Some(flat) = flat(i).filter(|_| at.e.is_finite() && at.f.is_finite()) {
                let bounds = flat.bounds(at.e, at.f).pixels(page);
                let rule = if let Shape::Fill(rule) = &o.shape { *rule } else { FillRule::NonZero };
                return Ok((Path::new(), rule, bounds, How::Flat(flat.clone(), at.e, at.f)));
            }
            // Lo que su recorte no deja ver no necesita contorno.
            if !matches!(o.shape, Shape::Specks(_))
                && o.clip.and_then(|c| boxes.get(c as usize)).is_some_and(|b| b.is_empty())
            {
                return Ok((Path::new(), FillRule::NonZero, NOWHERE, How::Fill));
            }
            self.ready(&o.path, &o.shape, &o.ctm, m, page)
        };
        // Colocar una letra ya aplanada cuesta menos que repartirla.
        let rest: Vec<usize> = (0..self.orders.len()).filter(|&i| flat(i).is_none()).collect();
        budget.work(PREPARE * self.orders.len() as u64 + work).inspect_err(|_| budget.close())?;
        let step = rest.len().div_ceil(512).max(1);
        let base = outlines[0].load(Relaxed);
        let held = AtomicU64::new(base);
        let made = budget.spread(rest.len().div_ceil(step), |j, budget| {
            let one = |&i: &usize| {
                gr_raster::spent(); // lo de otros no es de esta
                let mut r = order(i);
                budget.work(PREPARE + MOVE * self.orders[i].path.len() as u64 + gr_raster::spent())?;
                let bytes = r.as_ref().map_or(0, weight);
                if held.fetch_add(bytes, Relaxed) + bytes > MAX_OUTLINES {
                    held.fetch_sub(bytes, Relaxed);
                    drop_outline(&mut r);
                }
                Ok((r, bytes))
            };
            rest[j * step..].iter().take(step).map(one).collect::<Result<Vec<_>>>()
        })?;
        // Quién se queda con el suyo lo decide el orden de la cinta, no el de los hilos: rehacerlo se paga.
        let (mut made, mut all, mut missing): (Vec<_>, _, _) = (made.into_iter().flatten().collect(), base, Vec::new());
        for (j, (r, bytes)) in made.iter_mut().enumerate() {
            if all + *bytes > MAX_OUTLINES {
                drop_outline(r);
                continue;
            }
            all += *bytes;
            if matches!(r, Ok((.., How::Later(_)))) {
                missing.push(j);
            }
        }
        outlines[0].store(all, Relaxed);
        for (&j, r) in missing.iter().zip(pool::map(missing.len(), |j| order(rest[missing[j]]))) {
            made[j].0 = r;
        }
        let mut made = made.into_iter().map(|m| m.0);
        let mut shapes: Vec<Ready> = (0..self.orders.len())
            .map(|i| if flat(i).is_some() { order(i) } else { made.next().unwrap_or(Err(Error::Limit("figura"))) })
            .collect();
        // Cada trazo finísimo de miles de segmentos da trabajo a todos los hilos: van de uno en uno.
        for (o, r) in self.orders.iter().zip(&mut shapes) {
            if let (Ok((.., How::Ink(ink))), Shape::Stroke(style)) = (r, &o.shape) {
                let n = o.path.len();
                let tasks = ink.tasks(n);
                let m = o.ctm.then(m);
                budget.spread(tasks, |i, budget| {
                    gr_raster::spent(); // lo de otros no es de esta
                    ink.stroke(&o.path, style, &m, n * i / tasks, n * (i + 1) / tasks)?;
                    budget.work(gr_raster::spent())
                })?;
                ink.finish();
            }
        }
        crate::onion::covers(self, &mut shapes, &boxes, m);
        for (shape, order) in shapes.iter_mut().zip(&self.orders) {
            if let (Ok(shape), Some(b)) = (shape, order.clip.and_then(|c| boxes.get(c as usize))) {
                shape.2 = shape.2.intersect(*b);
            }
        }
        // La caja de un grupo es la de lo que pinta: fuera de ahí no aporta nada. Si sigue abierto al acabar
        // la época, aún no se sabe.
        let mut groups = vec![NOWHERE; self.marks.len()];
        let mut bounds = NOWHERE;
        let mut open: Vec<(usize, IRect)> = Vec::new();
        let mut marks = self.marks.iter().enumerate().peekable();
        for i in 0..=shapes.len() {
            while let Some((at, (_, mark))) = marks.next_if(|(_, (at, _))| *at as usize <= i) {
                match mark {
                    Mark::Begin(_) => open.push((at, NOWHERE)),
                    Mark::End => {
                        if let Some((at, area)) = open.pop() {
                            groups[at] = area;
                            if let Some(up) = open.last_mut() {
                                up.1 = union(up.1, area);
                            }
                        }
                    }
                    Mark::Skip => {}
                }
            }
            if let Some(Ok(shape)) = shapes.get(i) {
                bounds = union(bounds, shape.2);
                if let Some(up) = open.last_mut() {
                    up.1 = union(up.1, shape.2);
                }
            }
        }
        for (at, _) in open {
            groups[at] = page;
        }
        // Las máscaras de dentro de otras las acota y las cobra quien las crea (mask.rs).
        // Solo hacen falta donde se usan.
        let mut masks: HashMap<usize, Prepared> = HashMap::new();
        let mut used: HashMap<usize, IRect> = HashMap::new();
        let shift = self.coarseness();
        let small = m.then(&shrink(1 << shift));
        let boxed =
            shapes.iter().map(|s| s.as_ref().map_or(NOWHERE, |s| s.2)).zip(self.orders.iter().map(|o| &o.blend));
        let begun = |(area, (_, mark)): (&IRect, &'_ (u32, Mark))| match mark {
            Mark::Begin(g) => g.blend.smask.clone().map(|sm| (*area, sm)),
            _ => None,
        };
        let begun = groups.iter().zip(&self.marks).filter_map(begun);
        for (area, sm) in boxed.filter_map(|(area, b)| Some((area, b.smask.clone()?))).chain(begun) {
            let key = Arc::as_ptr(&sm) as usize;
            let all = used.entry(key).or_insert(NOWHERE);
            *all = union(*all, area);
            if let Entry::Vacant(e) = masks.entry(key) {
                e.insert(sm.tape.prepare_with(&small, coarse(page, shift), outlines.clone(), budget)?);
            }
        }
        for (key, pre) in &mut masks {
            pre.bounds = pre.bounds.intersect(coarse(used[key], shift));
        }
        let opaque = shapes.iter().map(|_| OnceLock::new()).collect();
        let mut pre = Prepared {
            shapes,
            opaque,
            clips,
            groups,
            bounds,
            masks,
            hiders: Vec::new(),
            m: *m,
            page,
            outlines,
            bands: (0, Vec::new()),
        };
        pre.hiders = self.hiders(&pre);
        Ok(pre)
    }

    /// Ver [`Prepared::hiders`]. Las últimas, que son las que más pueden tapar.
    fn hiders(&self, pre: &Prepared) -> Vec<(u32, IRect)> {
        let mut found = Vec::new();
        // Se va hacia atrás, así que se empieza dentro de los grupos que siguen abiertos al cortar la época.
        let mut depth = self.marks.iter().fold(0usize, |depth, (_, mark)| match mark {
            Mark::Begin(_) => depth + 1,
            Mark::End => depth.saturating_sub(1),
            Mark::Skip => depth,
        });
        let mut marks = self.marks.iter().rev().peekable();
        for i in (0..self.orders.len()).rev() {
            while let Some((_, mark)) = marks.next_if(|(at, _)| *at as usize > i) {
                match mark {
                    Mark::End => depth += 1,
                    Mark::Begin(_) => depth = depth.saturating_sub(1),
                    Mark::Skip => {}
                }
            }
            let b = &self.orders[i].blend;
            let big = |r: IRect| r.width() * r.height() >= HIDER;
            if depth == 0
                && pre.shapes[i].as_ref().is_ok_and(|s| big(s.2))
                && b.mode == Mode::Normal
                && b.alpha == 1.0
                && b.smask.is_none()
                && let Some(r) = self.solid(pre, i).filter(|r| big(*r))
            {
                found.push((i as u32, r));
                if found.len() == MAX_HIDERS {
                    break;
                }
            }
        }
        found
    }

    /// Quita de `cov`, que es de la orden `i`, lo que taparán enteras otras posteriores: pintarlo no se vería.
    /// `None` si no hay nada que quitar.
    fn visible(&self, pre: &Prepared, i: usize, cov: &Coverage) -> Option<Coverage> {
        let mut left: Option<Coverage> = None;
        for &(over, r) in pre.hiders.iter().take_while(|h| h.0 as usize > i) {
            let hole = r.intersect(cov.area);
            if hole.width() * hole.height() < 4096 {
                continue;
            }
            let over = over as usize;
            if Known(&*self.orders[over].paint, &pre.opaque[over]).opaque() {
                left = Some(carve(left.as_ref().unwrap_or(cov), hole));
            }
        }
        left
    }

    /// Por orden, el contorno ya aplanado de las figuras pequeñas (`How::Flat`). Las que comparten trazado y parte
    /// lineal, como la misma letra de un texto, comparten también el resultado. Y el trabajo de aplanarlas todas.
    fn flats(&self, m: &Matrix) -> (Vec<Option<Arc<gr_raster::Flat>>>, u64) {
        let mut index: HashMap<crate::repeat::FlatKey, usize> = HashMap::new();
        // De cada figura distinta, la primera orden que la usa; y de cada orden, su figura.
        let (mut first, mut which): (Vec<(crate::repeat::FlatKey, _, _, _)>, _) = (Vec::new(), Vec::new());
        // Por la dirección del trazado, la última figura vista: casi siempre es ella, y compararla cuesta menos que la tabla.
        let mut recent = [0usize; 1024];
        for (i, o) in self.orders.iter().enumerate() {
            let l = o.ctm.then(m);
            let Some(key) = o.flat_key(&l) else { continue };
            let n = first.len();
            let guess = &mut recent[(key.0 >> 4 ^ key.0 >> 14) % 1024];
            if first.get(*guess).is_none_or(|f| f.0 != key) {
                *guess = *index.entry(key).or_insert_with(|| {
                    first.push((key, o, l, 0));
                    n
                });
            }
            let at = *guess;
            first[at].3 += 1;
            which.resize(i, usize::MAX);
            which.push(at);
        }
        let (made, cost) = crate::repeat::flats(&first, &self.single, &self.ahead);
        let work = PREPARE * first.len() as u64 + cost;
        (which.iter().map(|&at| made.get(at).cloned().flatten()).collect(), work)
    }

    /// Sin opacidades: la alfa que deja es la forma (§11.3.7.2). `None` si ya lo era.
    pub(crate) fn bare(mut self) -> Option<Tape> {
        let groups =
            self.marks.iter_mut().filter_map(|(_, m)| if let Mark::Begin(g) = m { Some(&mut g.blend) } else { None });
        let mut any = false;
        for b in self.orders.iter_mut().map(|o| &mut o.blend).chain(groups) {
            // Con `AIS`, la constante y la máscara son forma.
            if !b.shape_alpha && (b.alpha != 1. || b.smask.is_some()) {
                (b.alpha, b.smask, any) = (1., None, true);
            }
        }
        any.then_some(self)
    }

    fn coarseness(&self) -> u32 {
        if self.points { COARSE } else { 0 }
    }

    /// Estados de fusión de las órdenes y de los grupos.
    pub(crate) fn blends(&self) -> impl Iterator<Item = &Blend> {
        let groups = self.marks.iter().filter_map(|(_, m)| if let Mark::Begin(g) = m { Some(&g.blend) } else { None });
        self.orders.iter().map(|o| &o.blend).chain(groups)
    }

    /// Como [`Tape::draw`], sin nada a medias ni antes ni después.
    pub(crate) fn draw_whole(
        &self,
        pre: &Prepared,
        area: IRect,
        back: &Matrix,
        layers: &mut Vec<Layer>,
        depth: usize,
        budget: &Budget,
    ) -> Result<HashMap<usize, gr_comp::Mask>> {
        let (mut open, mut held) = Default::default();
        let masks = self.draw(pre, area, back, layers, depth, (&mut open, &mut held, None), budget)?;
        held.flush(&mut layers[depth + open.len()])?;
        Ok(masks)
    }

    /// Dibuja la parte de la cinta que cae en `area` sobre `layers[depth]`, que ya tiene que cubrirla. Las
    /// capas siguientes son de los grupos y de las máscaras: una por profundidad, se crean según hacen
    /// falta. `back` lleva los píxeles de esta superficie a los de la página (ver `Warp`). `open` son los
    /// grupos que ya estaban abiertos, y al volver, los que quedan; `held`, lo que quien llama tiene que acabar
    /// componiendo en la última capa. Con `out` (el RGB8 de `area`, con el papel en blanco), las figuras que están
    /// solas van directamente a él, y al final hay que resolver con `gr_comp::resolve_over_paper`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw(
        &self,
        pre: &Prepared,
        area: IRect,
        back: &Matrix,
        layers: &mut Vec<Layer>,
        depth: usize,
        (open, held, mut out): (&mut Vec<Group>, &mut Held, Option<&mut [u8]>),
        budget: &Budget,
    ) -> Result<HashMap<usize, gr_comp::Mask>> {
        budget.work(PIXEL * (area.width() * area.height()) as u64)?;
        gr_raster::spent(); // lo de otros no es de esta banda
        let lone = if out.is_some() { self.lone(pre, area) } else { Vec::new() };
        let mut cache: HashMap<u32, Arc<Coverage>> = HashMap::new();
        let mut masks: HashMap<usize, gr_comp::Mask> = HashMap::new();
        // La cobertura de las figuras aplanadas, una tras otra en la misma memoria.
        let mut spare = Coverage::empty(NOWHERE);
        // La máscara de un estado de fusión, dibujada la primera vez que hace falta en esta banda.
        let mask = |b: &Blend, masks: &mut HashMap<usize, gr_comp::Mask>, layers: &mut Vec<Layer>, free: usize| {
            let Some(sm) = &b.smask else { return Ok(None) };
            let key = Arc::as_ptr(sm) as usize;
            if !masks.contains_key(&key) {
                if masks.len() >= MAX_MASKS_CACHED {
                    masks.clear();
                }
                let pre = pre.masks.get(&key).ok_or(Error::Limit("máscara"))?;
                let shift = self.coarseness();
                let back = shrink(1 << shift).invert().unwrap_or(Matrix::IDENTITY).then(back);
                let drawn = sm.render(pre, coarse(area, shift), &back, layers, free, budget)?;
                masks.insert(key, drawn.enlarged(shift));
            }
            Ok::<_, Error>(Some(key))
        };
        let mut marks = self.marks.iter().enumerate().peekable();
        // Fuera de las bandas de la página, y si no se pudieron repartir, se recorren todas y se descarta por caja.
        let mine = pre.within(area);
        let count = mine.map_or(self.orders.len(), <[u32]>::len);
        // Un grupo de tintas solo contiene órdenes de color plano, sin grupos hijos.
        let mut black = Layer::default();
        let mut hidden = 0usize;
        for at in 0..=count {
            let i = if at == count { self.orders.len() } else { mine.map_or(at, |m| m[at] as usize) };
            while let Some((at, (_, mark))) = marks.next_if(|(_, (at, _))| *at as usize <= i) {
                if matches!(mark, Mark::Skip) {
                    continue; // sin capa: las figuras diminutas de un lado y otro se siguen juntando
                }
                if hidden > 0 {
                    hidden = if matches!(mark, Mark::End) { hidden - 1 } else { hidden + 1 };
                    continue;
                }
                let top = depth + open.len();
                held.flush(&mut layers[top])?;
                match mark {
                    Mark::Begin(group) => {
                        if layers.len() < top + 2 {
                            layers.push(Layer::default());
                        }
                        let part = pre.groups[at].intersect(area);
                        if self.points && part.is_empty() {
                            hidden = 1; // ni él ni lo que lleva dentro tocan esta baldosa, y hay decenas de miles
                            continue;
                        }
                        budget.take(layer_bytes(group, part))?;
                        let (parents, children) = layers.split_at_mut(top + 1);
                        budget.work(PIXEL * (part.width() * part.height()) as u64)?;
                        let (isolated, knockout, blind) = (group.isolated, group.knockout, group.blind);
                        let spec = gr_comp::Group { isolated, knockout, blind };
                        children[0].begin_group(&parents[top], part, spec)?;
                        if group.cmyk {
                            budget.work(40 * (part.width() * part.height()) as u64)?;
                            black.begin_group(&parents[top], part, spec)?;
                        }
                        open.push(group.clone());
                    }
                    Mark::End => {
                        if let Some(group) = open.pop() {
                            let b = &group.blend;
                            if !separable(b.mode) {
                                let part = layers[top].area();
                                budget.work(4 * PIXEL * (part.width() * part.height()) as u64)?;
                            }
                            let key = mask(b, &mut masks, layers, top + 1)?;
                            let blend = gr_comp::Blend {
                                mode: b.mode,
                                alpha: b.alpha,
                                shape_alpha: b.shape_alpha,
                                soft_mask: key.map(|k| &masks[&k]),
                            };
                            let (parents, children) = layers.split_at_mut(top);
                            if group.cmyk {
                                // Ambas pasadas llevan la misma alfa. Se deshace la premultiplicación
                                // para convertir el color una vez, justo al devolver el grupo.
                                // Casi siempre es el mismo color que en el píxel de antes.
                                let mut last = ([f32::NAN; 4], f32::NAN, [0.; 4]);
                                for (p, k) in children[0].pixels_mut().iter_mut().zip(black.pixels()) {
                                    let [c, m, y, a] = *p;
                                    if (*p, k[0]) == (last.0, last.1) {
                                        *p = last.2;
                                    } else if a > 0. {
                                        last = (*p, k[0], last.2);
                                        let [r, g, b] =
                                            gr_paint::cmyk(1. - c / a, 1. - m / a, 1. - y / a, 1. - k[0] / a);
                                        *p = [r * a, g * a, b * a, a];
                                        last.2 = *p;
                                    }
                                }
                                black = Layer::default();
                            }
                            parents[top - 1].end_group(&children[0], &blend)?;
                            budget.give(layer_bytes(&group, children[0].area()));
                            // Con miles de pisos, la suya y la de su máscara no se guardan para el siguiente.
                            layers.truncate(top.max(DEEP));
                        }
                    }
                    Mark::Skip => {}
                }
            }
            let Some(order) = self.orders.get(i) else { break };
            let top = depth + open.len();
            let (path, rule, bounds, how) = pre.shapes[i].as_ref().map_err(Clone::clone)?;
            if hidden > 0 {
                continue;
            }
            let part = bounds.intersect(layers[top].area());
            if let (How::Dabs(d), Shape::Specks(s)) = (how, &order.shape) {
                let clip = match order.clip {
                    Some(c) if !part.is_empty() => Some(self.clip(c, &pre.clips, area, &mut cache, budget)?),
                    _ => None,
                };
                held.onion.flush(&mut layers[top])?;
                held.dabs.apply(d, &s.inks, &mut layers[top], (order.clip, clip));
                continue;
            }
            if part.is_empty() {
                continue;
            }
            if let (How::Cover(color), Some(c)) = (how, order.clip) {
                held.dabs.flush(&mut layers[top]);
                let cov = || self.clip(c, &pre.clips, area, &mut cache, budget);
                held.onion.fill(self, pre, (i as u32, c), *color, &mut layers[top], budget, cov)?;
                continue;
            }
            held.flush(&mut layers[top])?;
            let b = &order.blend;
            // Sola, de un color y con el recorte entero encima: no necesita ni recorte ni capa.
            let last = lone.get(i / 64).is_some_and(|w| w >> (i % 64) & 1 == 1)
                && open.is_empty()
                && b.mode == Mode::Normal
                && b.smask.is_none()
                && order
                    .clip
                    .is_none_or(|c| self.clip_inner(pre, c).is_some_and(|inner| inner.intersect(part) == part));
            let clip = match order.clip {
                Some(c) if !last => Some(self.clip(c, &pre.clips, area, &mut cache, budget)?),
                _ => None,
            };
            if clip.as_ref().is_some_and(|c| c.is_empty()) {
                continue;
            }
            // Cada banda recorre también la lista de guiones entera.
            let dash = if let How::Dashed(d) = how { d.0.dash.len() } else { 0 };
            // Lo que tapa un color plano va por bloques; lo demás, píxel a píxel.
            let px = (part.width() * part.height()) as u64;
            let px = match order.paint.solid() {
                Some(c) if b.mode == Mode::Normal && b.smask.is_none() => {
                    px / if c[3] * b.alpha >= 1.0 { 4 } else { 1 }
                }
                Some(_) => PIXEL * px,
                None => px.saturating_mul(PIXEL + order.paint.cost()),
            };
            let px = if separable(b.mode) { px } else { 4 * px };
            let n = if let How::Dashed(d) = how { d.2 } else { path.len() }.max(order.path.len()) + dash;
            budget.work(ORDER + if n > LONG { SKIM } else { EDGE } * n as u64 + px)?;
            if last
                && let (How::Flat(f, dx, dy), Some(out), Some(color)) = (how, out.as_deref_mut(), order.paint.solid())
                && let Some(mut direct) = gr_comp::Direct::new(&mut layers[top], out, part, color, b.alpha)?
                && f.each(*dx, *dy, part, |step| match step {
                    Step::Run { y, x, len, v } => direct.run(y, x, len, v),
                    Step::Same { y } => direct.same(y),
                })?
            {
                continue;
            }
            let saved = match how {
                How::Filled(c) => c.iter().find(|c| c.area == part),
                _ => None,
            };
            let mut local = None;
            let cov = if let Some(c) = saved {
                c
            } else if let How::Flat(f, dx, dy) = how
                && f.fill(*dx, *dy, part, &mut spare)?
            {
                &spare
            } else {
                local.insert(match how {
                    How::Dashed(d) => gr_raster::stroke(&order.path, &d.0, &d.1, part)?,
                    How::Ink(ink) => ink.coverage(part)?,
                    How::Split(s) => s.fill(*rule, part)?,
                    How::Fine => gr_raster::fill_fine(path, *rule, part)?,
                    // El área la corta por un lado: como cualquier otra figura.
                    How::Flat(..) => gr_raster::fill(&order.placed(&pre.m, part)?, *rule, part)?,
                    How::Later(n) => {
                        // Se suelta en cuanto se rellena, y con él el turno: la máscara de la orden puede pedir otro.
                        let (path, how, turn) = self.redo(pre, order, *n, part)?;
                        let made = gr_raster::spent();
                        let cov = match how {
                            How::Split(s) => s.fill(*rule, part)?,
                            _ => gr_raster::fill(&path, *rule, part)?,
                        };
                        let wait = if turn.is_some() { WAIT } else { 1 };
                        budget.work(made + wait * ((EDGE + MOVE) * path.len() as u64 + gr_raster::spent()))?;
                        cov
                    }
                    _ => gr_raster::fill(path, *rule, part)?,
                })
            };
            budget.work(gr_raster::spent() + SPAN * cov.spans.len() as u64)?;
            if last
                && let (Some(out), Some(color)) = (out.as_deref_mut(), order.paint.solid())
                && gr_comp::paint_last(&mut layers[top], out, cov, color, b.alpha)?
            {
                if let Some(cov) = local {
                    gr_raster::recycle(cov);
                }
                continue;
            }
            // Un color plano cuesta menos que mirar si se ve.
            let seen = match order.paint.solid() {
                None if open.is_empty() => self.visible(pre, i, cov),
                _ => None,
            };
            let cov = seen.as_ref().unwrap_or(cov);
            let key = mask(b, &mut masks, layers, top + 1)?;
            let soft_mask = key.map(|k| &masks[&k]);
            let blend = gr_comp::Blend { mode: b.mode, alpha: b.alpha, shape_alpha: b.shape_alpha, soft_mask };
            let layer = &mut layers[top];
            layer.label(i, matches!(how, How::Dashed(_)));
            if open.last().is_some_and(|g| g.cmyk) {
                let [c, m, y, k] = order.tints.ok_or(Error::Syntax("tintas de grupo"))?;
                budget.work(ORDER + px)?;
                gr_comp::paint(layer, cov, clip.as_deref(), &Solid([1. - c, 1. - m, 1. - y, 1.]), &blend)?;
                gr_comp::paint(&mut black, cov, clip.as_deref(), &Solid([1. - k, 1. - k, 1. - k, 1.]), &blend)?;
            } else if *back == Matrix::IDENTITY || order.paint.solid().is_some() {
                let source = Known(&*order.paint, &pre.opaque[i]);
                gr_comp::paint(layer, cov, clip.as_deref(), &source, &blend)?;
            } else {
                gr_comp::paint(layer, cov, clip.as_deref(), &Warp(&*order.paint, back), &blend)?;
            }
            if let Some(cov) = local {
                gr_raster::recycle(cov);
            }
        }
        Ok(masks)
    }

    /// Figuras y letras diminutas que lleva, se repartan como se repartan en lotes.
    pub(crate) fn dust(&self) -> u64 {
        let count = |o: &Order| if let Shape::Specks(s) = &o.shape { s.ends.len() + s.bytes.len() } else { 0 };
        self.orders.iter().map(count).sum::<usize>() as u64
    }

    /// Las órdenes que en `area` están solas, un bit por orden: ninguna otra pinta en su caja, salvo antes y
    /// cubriéndola entera (un fondo). Lo que pinte una así queda encima de todo y sus bordes no coinciden con los
    /// de nadie, así que puede ir ya a la salida (`gr_comp::paint_last`). Vacío si en la banda hay tantas órdenes,
    /// o tan montadas, que averiguarlo costaría más de lo que ahorra.
    fn lone(&self, pre: &Prepared, area: IRect) -> Vec<u64> {
        let mut boxes: Vec<(IRect, u32)> = Vec::new();
        let mine = pre.within(area);
        for at in 0..mine.map_or(pre.shapes.len(), <[u32]>::len) {
            let i = mine.map_or(at, |m| m[at] as usize);
            let Ok(shape) = &pre.shapes[i] else { return Vec::new() };
            let b = shape.2.intersect(area);
            if !b.is_empty() {
                if boxes.len() == LONE {
                    return Vec::new();
                }
                boxes.push((b, i as u32));
            }
        }
        // De izquierda a derecha, cada una solo se compara con las que empiezan antes de que acabe.
        boxes.sort_unstable_by_key(|b| b.0.x0);
        let mut taken = vec![false; boxes.len()];
        let mut work = 0;
        let mut solid = (u32::MAX, None);
        for (a, &(ra, ia)) in boxes.iter().enumerate() {
            for (b, &(rb, ib)) in boxes.iter().enumerate().skip(a + 1) {
                if rb.x0 >= ra.x1 {
                    break;
                }
                work += 1;
                if work > 16 * boxes.len() + 256 {
                    return Vec::new();
                }
                if rb.y0 >= ra.y1 || ra.y0 >= rb.y1 {
                    continue;
                }
                let ((under, i), (over, r)) = if ia < ib { ((a, ia), (b, rb)) } else { ((b, ib), (a, ra)) };
                taken[under] = true;
                if !taken[over] {
                    if solid.0 != i {
                        solid = (i, self.solid(pre, i as usize));
                    }
                    taken[over] = !solid.1.is_some_and(|inner: IRect| inner.intersect(r) == r);
                }
            }
        }
        let mut lone = vec![0u64; self.orders.len().div_ceil(64)];
        for (_, &(_, i)) in taken.iter().zip(&boxes).filter(|t| !t.0) {
            lone[i as usize / 64] |= 1 << (i % 64);
        }
        lone
    }

    /// Píxeles que la orden `i` cubre enteros con seguridad, sin bordes suyos ni de su recorte dentro: los de un
    /// rectángulo recto.
    fn solid(&self, pre: &Prepared, i: usize) -> Option<IRect> {
        let Ok((path, _, _, How::Fill)) = &pre.shapes[i] else { return None };
        let own = inner(path)?;
        match self.orders[i].clip {
            Some(c) => Some(own.intersect(self.clip_inner(pre, c)?)),
            None => Some(own),
        }
    }

    /// Píxeles que el recorte `c` deja pasar enteros: los de dentro de todos sus rectángulos. `None` si él o alguno
    /// de sus antepasados no es un rectángulo recto, o si son muchos.
    fn clip_inner(&self, pre: &Prepared, mut c: u32) -> Option<IRect> {
        let mut all: Option<IRect> = None;
        for _ in 0..8 {
            let Ok((path, _, _, How::Fill)) = pre.clips.get(c as usize)? else { return None };
            let own = inner(path)?;
            all = Some(all.map_or(own, |a| a.intersect(own)));
            match self.clips.get(c as usize)?.parent {
                Some(up) => c = up,
                None => return all,
            }
        }
        None
    }

    /// Cobertura del recorte `id` en `area`: la suya intersecada con la de sus antepasados. Se sube hasta
    /// el primero ya calculado en esta banda y se baja intersecando: sin recursión. Solo se recuerda el
    /// nodo pedido, no los intermedios: una cadena de 200.000 recortes ocupa lo que uno.
    fn clip(
        &self,
        id: u32,
        ready: &[Ready],
        area: IRect,
        cache: &mut HashMap<u32, Arc<Coverage>>,
        budget: &Budget,
    ) -> Result<Arc<Coverage>> {
        let mut chain = Vec::new();
        let mut at = Some(id);
        let mut cov = None;
        while let Some(i) = at {
            if let Some(c) = cache.get(&i) {
                cov = Some(c.clone());
                break;
            }
            chain.push(i);
            at = self.clips[i as usize].parent;
        }
        for &i in chain.iter().rev() {
            let (path, rule, bounds, how) = ready[i as usize].as_ref().map_err(Clone::clone)?;
            let part = match &cov {
                Some(up) => bounds.intersect(up.area),
                None => bounds.intersect(area),
            };
            budget.work(ORDER + EDGE * path.len() as u64 + (part.width() * part.height()) as u64 / 4)?;
            // Con el antepasado ya vacío no hay nada que calcular.
            let own = if cov.as_ref().is_some_and(|c| c.is_empty()) {
                Coverage::empty(part)
            } else if let How::Split(s) = how {
                s.fill(*rule, part)?
            } else {
                gr_raster::fill(path, *rule, part)?
            };
            cov = Some(Arc::new(match &cov {
                Some(up) => gr_comp::product(up, &own)?,
                None => own,
            }));
        }
        budget.work(gr_raster::spent())?;
        let cov = cov.ok_or(Error::Limit("recorte"))?;
        if cache.len() >= MAX_CLIPS_CACHED {
            cache.clear();
        }
        cache.insert(id, cov.clone());
        Ok(cov)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coarse_grid_reaches_the_limit() {
        assert_eq!(coarse(IRect::new(-5, 0, i32::MAX, 5), 2), IRect::new(-2, 0, 1 << 29, 2));
    }

    /// En el repaso ayudan otros hilos, pero las pinturas las evalúa el de la banda: las que dibujan por franjas recuerdan
    /// las suyas en cada hilo, y cobrarían otra vez la misma.
    #[test]
    fn paints_stay_in_the_thread_of_the_band() {
        use std::{collections::HashSet, sync::Mutex, thread};
        struct Seen(Mutex<HashSet<thread::ThreadId>>);
        impl Paint for Seen {
            fn row(&self, x: i32, y: i32, out: &mut [Rgba]) {
                self.0.lock().unwrap().insert(thread::current().id());
                out.fill([(x % 7) as f32 / 7.0, (y % 5) as f32 / 5.0, 0.5, 1.0]);
            }
        }
        let paint = Arc::new(Seen(Mutex::default()));
        // Casillas que se tocan a mitad de píxel.
        let order = |i: usize| {
            let mut path = Path::new();
            path.rect((i % 60) as f64 * 5.3, (i / 60) as f64 * 5.3, 5.3, 5.3);
            let (shape, ctm) = (Shape::Fill(FillRule::NonZero), Matrix::IDENTITY);
            Order {
                tints: None,
                path: Arc::new(path),
                shape,
                ctm,
                paint: paint.clone(),
                blend: Blend::NORMAL,
                clip: None,
            }
        };
        let tape = Tape { orders: (0..3600).map(order).collect(), ..Tape::default() };
        let (area, budget) = (IRect::new(0, 0, 318, 318), Budget::new(1 << 30, 1 << 40));
        let pre = tape.prepare(&Matrix::IDENTITY, area, &budget).unwrap();
        for _ in 0..5 {
            let mut layers = vec![Layer::new(area).unwrap()];
            layers[0].track(false).unwrap();
            let masks = tape.draw_whole(&pre, area, &Matrix::IDENTITY, &mut layers, 0, &budget).unwrap();
            let before = gr_comp::resolve(&layers[0], 1).unwrap();
            samples::refine(&tape, &pre, &mut layers, &masks, &budget).unwrap();
            assert!(before != gr_comp::resolve(&layers[0], 1).unwrap());
        }
        assert_eq!(paint.0.lock().unwrap().len(), 1);
    }

    /// Los rellenos muy densos se afinan si entre todos caben en su cupo; si no, se quedan como estaban. Y el trabajo de la
    /// página es el mismo.
    #[test]
    fn dense_fills_deepen_within_their_share() {
        let dense = |lines: usize| {
            let mut path = Path::new();
            for i in 0..lines {
                let y = i as f64 * 0.619 % 16.0;
                path.move_to(Point { x: 0.0, y });
                path.line_to(Point { x: 1000.0, y: (y + 5.3) % 16.0 });
                path.line_to(Point { x: 1000.0, y: (y + 5.4) % 16.0 });
            }
            Order {
                tints: None,
                path: Arc::new(path),
                shape: Shape::Fill(FillRule::EvenOdd),
                ctm: Matrix::IDENTITY,
                paint: Arc::new(Solid([1.0; 4])),
                blend: Blend::NORMAL,
                clip: None,
            }
        };
        let page = IRect::new(0, 0, 1000, 16);
        let fine = |figures: usize, lines: usize, step: usize| {
            let tape = Tape { orders: vec![dense(lines); figures], ..Tape::default() };
            let budget = Budget::new(1 << 30, 1 << 40);
            let mut pre = tape.prepare(&Matrix::IDENTITY, page, &budget).unwrap();
            pre.deepen(&tape.orders, step, &budget).unwrap();
            pre.shapes.iter().filter(|s| matches!(s, Ok((.., How::Fine)))).count()
        };
        // Bandas altas, pocas líneas y demasiadas figuras para un solo hilo.
        let cases = [(1, 3000, 16), (12, 3000, 16), (3, 3000, 64), (3, 1500, 16), (16, 3000, 16)];
        assert_eq!(cases.map(|(n, lines, step)| fine(n, lines, step)), [1, 12, 3, 0, 0]);
        let (order, whole) = (dense(3000), |r: Result<Coverage>| (r.unwrap(), gr_raster::spent()));
        gr_raster::spent();
        let coarse = whole(gr_raster::fill(&order.path, FillRule::EvenOdd, page));
        let deep = whole(gr_raster::fill_fine(&order.path, FillRule::EvenOdd, page));
        assert!(coarse.1 == deep.1 && coarse.0.values != deep.0.values);
    }

    /// Una página pesada, también si lo es por una máscara o un mosaico, va en bandas altas; las figuras bajas no cuentan en
    /// las que no tocan.
    #[test]
    fn heavy_pages_go_in_tall_bands() {
        let order = |shape, high: usize, blend| {
            let mut path = Path::new();
            (0..14_000).for_each(|i| path.rect(0.0, (i % high) as f64, 1000.0, 0.5));
            Order {
                tints: None,
                path: Arc::new(path),
                shape,
                ctm: Matrix::IDENTITY,
                paint: Arc::new(Solid([1.0; 4])),
                blend,
                clip: None,
            }
        };
        let one = |order| Tape { orders: vec![order], ..Tape::default() };
        let dash = || StrokeStyle { dash: vec![1.0].into(), ..StrokeStyle::default() };
        let dashed = || one(order(Shape::Stroke(dash()), 200, Blend::NORMAL));
        let mask = crate::state::SoftMask {
            depth: 1,
            orders: 1,
            dict: Default::default(),
            ctm: Matrix::IDENTITY,
            tape: dashed(),
            luminosity: true,
            backdrop: [0.0; 3],
            transfer: Vec::new(),
        };
        let blend = Blend { smask: Some(Arc::new(mask)), ..Blend::NORMAL };
        let fill = |high, blend| one(order(Shape::Fill(FillRule::NonZero), high, blend));
        let rows = |tape: Tape, strips| {
            let budget = Budget::new(1 << 30, 1 << 40);
            let ready = tape.prepare(&Matrix::IDENTITY, IRect::new(0, 0, 1000, 1000), &budget).unwrap();
            ready.rows(1000, 1, strips)
        };
        let (tall, low) = (tall_rows(1000, 1), band_rows(1000, 1));
        assert!(tall > low);
        assert_eq!([rows(fill(200, Blend::NORMAL), 0), rows(fill(200, Blend::NORMAL), HEAVY)], [low, tall]);
        let mut cut = fill(200, Blend::NORMAL);
        cut.clips.push(Clip {
            path: fill(1000, Blend::NORMAL).orders[0].path.clone(),
            rule: FillRule::NonZero,
            ctm: Matrix::IDENTITY,
            parent: None,
            bounds: gr_base::Rect { x0: 0.0, y0: 0.0, x1: 1000.0, y1: 1000.0 },
        });
        assert_eq!([dashed(), fill(200, blend), fill(1000, Blend::NORMAL), cut].map(|t| rows(t, 0)), [tall; 4]);
    }

    /// Quitar el hueco deja lo demás igual, también dentro de un tramo con valores.
    #[test]
    fn carved_coverage() {
        let area = IRect::new(2, 3, 12, 6);
        let mut cov = Coverage::full(area);
        cov.spans[1].at = 0;
        cov.values = (1..=10).map(|v| v as f32 / 16.0).collect();
        for hole in [IRect::new(5, 4, 8, 6), IRect::new(0, 3, 20, 5), IRect::new(2, 0, 4, 9), IRect::new(12, 3, 14, 6)]
        {
            let cut = carve(&cov, hole);
            for y in 3..6 {
                let (mut a, mut b) = ([0.0; 14], [0.0; 14]);
                cov.dense_row(y, 0, &mut a);
                cut.dense_row(y, 0, &mut b);
                (hole.x0..hole.x1.min(14))
                    .filter(|_| (hole.y0..hole.y1).contains(&y))
                    .for_each(|x| a[x as usize] = 0.0);
                assert_eq!(a, b, "{hole:?} {y}");
            }
        }
    }

    /// Lo que hay dentro de un grupo no tapa lo de fuera, tampoco si la época se corta con el grupo abierto.
    #[test]
    fn open_groups_hide_nothing_outside() {
        let mut square = Path::new();
        square.rect(0.0, 0.0, 200.0, 200.0);
        let order = Order {
            tints: None,
            path: Arc::new(square),
            shape: Shape::Fill(FillRule::NonZero),
            ctm: Matrix::IDENTITY,
            paint: Arc::new(Solid([1.0; 4])),
            blend: Blend::NORMAL,
            clip: None,
        };
        let blend = Blend { alpha: 0.5, ..Blend::NORMAL };
        let group =
            || Mark::Begin(Group { isolated: true, knockout: false, blind: true, blend: blend.clone(), cmyk: false });
        let hiders = |marks: Vec<(u32, Mark)>| {
            let tape = Tape { orders: vec![order.clone(); 3], marks, ..Tape::default() };
            let budget = Budget::new(1 << 30, 1 << 30);
            let pre = tape.prepare(&Matrix::IDENTITY, IRect::new(0, 0, 200, 200), &budget).unwrap();
            pre.hiders.iter().map(|h| h.0).collect::<Vec<_>>()
        };
        assert_eq!(hiders(vec![]), [2, 1, 0]);
        assert_eq!(hiders(vec![(1, group())]), [0]);
        assert_eq!(hiders(vec![(1, group()), (2, Mark::End)]), [2, 0]);
        // El grupo que se cierra aquí viene de la época anterior.
        assert_eq!(hiders(vec![(1, Mark::End), (2, group())]), [1]);
        assert_eq!(hiders(vec![(0, group()), (1, group()), (2, Mark::End)]), [0u32; 0]);
    }

    /// Las figuras solas van directamente a la salida: tiene que salir lo mismo que componiéndolas en la capa.
    #[test]
    fn lone_figures_straight_to_the_output() {
        let (w, h) = (300usize, 150usize);
        let blob = |x: f64, y: f64, s: f64| {
            let mut p = Path::new();
            p.move_to(Point { x, y });
            p.curve_to(
                Point { x: x + s, y: y - s },
                Point { x: x + 2.0 * s, y: y + s },
                Point { x: x + s, y: y + 2.0 * s },
            );
            // Con bastantes puntos para que se guarde aplanada, y un lado recto de varias filas.
            for (dx, dy) in [(-0.3, 1.1), (-0.3, 0.4), (-0.2, 0.3)] {
                p.line_to(Point { x: x + dx * s, y: y + dy * s });
            }
            p.close();
            p
        };
        let rect = |x: f64, y: f64, w: f64, h: f64| {
            let mut p = Path::new();
            p.rect(x, y, w, h);
            p
        };
        let mut tape = Tape { fine: true, ..Tape::default() };
        tape.clips.push(Clip {
            path: Arc::new(rect(150.5, 20.0, 100.0, 100.0)),
            rule: FillRule::NonZero,
            ctm: Matrix::IDENTITY,
            bounds: gr_base::Rect { x0: 150.5, y0: 20.0, x1: 250.5, y1: 120.0 },
            parent: None,
        });
        let mut add = |path: Path, color: Rgba, alpha: f32, clip: Option<u32>| {
            tape.orders.push(Order {
                tints: None,
                path: Arc::new(path),
                shape: Shape::Fill(FillRule::NonZero),
                ctm: Matrix::IDENTITY,
                paint: Arc::new(Solid(color)),
                blend: Blend { alpha, ..Blend::NORMAL },
                clip,
            });
        };
        // Un fondo que no llega a todo, letras sobre él y sobre el papel, dos que se pisan, una a caballo del
        // borde del fondo, una dentro de un recorte y otra cortada por él.
        add(rect(10.3, 10.6, 120.0, 130.0), [0.9, 0.8, 0.2, 1.0], 1.0, None);
        for i in 0..12 {
            add(blob(20.0 + 23.7 * i as f64, 30.3 + 6.1 * i as f64, 7.0), [0.1, 0.0, 0.3, 1.0], 1.0, None);
        }
        add(blob(40.0, 100.0, 9.0), [0.0, 0.5, 0.0, 1.0], 0.5, None);
        add(blob(46.0, 104.0, 9.0), [0.5, 0.0, 0.0, 1.0], 1.0, None);
        add(blob(125.0, 60.2, 6.0), [0.0, 0.0, 0.0, 1.0], 1.0, None);
        add(blob(190.0, 50.0, 8.0), [0.0, 0.2, 0.9, 1.0], 1.0, Some(0));
        add(blob(245.0, 80.0, 8.0), [0.0, 0.2, 0.9, 1.0], 0.7, Some(0));
        let budget = Budget::new(1 << 30, 1 << 40);
        let got = tape.replay(w, h, 1, &budget).unwrap();
        // Lo mismo, todo por la capa.
        let page = IRect::new(0, 0, w as i32, h as i32);
        let budget = Budget::new(1 << 30, 1 << 30);
        let pre = tape.prepare(&Matrix::IDENTITY, page, &budget).unwrap();
        assert!(tape.lone(&pre, page).iter().any(|&w| w != 0));
        assert!(pre.shapes.iter().filter(|s| matches!(s, Ok((.., How::Flat(..))))).count() > 10);
        let mut want = Vec::new();
        let rows = band_rows(w, 1);
        for y0 in (0..h).step_by(rows) {
            let area = IRect::new(0, y0 as i32, w as i32, (y0 + rows).min(h) as i32);
            let mut layers = vec![Layer::new(area).unwrap()];
            layers[0].track(false).unwrap();
            let masks = tape.draw_whole(&pre, area, &Matrix::IDENTITY, &mut layers, 0, &budget).unwrap();
            samples::refine(&tape, &pre, &mut layers, &masks, &budget).unwrap();
            want.extend(gr_comp::resolve(&layers[0], 1).unwrap());
        }
        assert!(got == want);
        assert!(got.iter().any(|&v| v != 255));
    }

    /// Los contornos que no caben se rehacen en cada banda, también los enormes, y dibujan lo mismo. Cuáles son lo dice el orden
    /// de la cinta. Y preparar se cobra.
    #[test]
    fn outlines_that_do_not_fit_are_redone() {
        let zigzag = |n: usize, y: f64| {
            let mut path = Path::new();
            path.move_to(Point { x: 5.0, y });
            (0..n).for_each(|i| path.line_to(Point { x: (i * 37 % 190) as f64 + 0.3, y: y + (i * 23 % 60) as f64 }));
            path
        };
        let mut marks = Path::new();
        for i in 0..HUGE / 4 {
            let (x, y) = ((i * 37 % 1901) as f64 / 10.0, (i * 23 % 1907) as f64 / 10.0);
            marks.move_to(Point { x, y });
            marks.line_to(Point { x: x + 0.3, y: y + 0.2 });
        }
        let stroke = |dash: &[f64]| Shape::Stroke(StrokeStyle { width: 2.5, dash: dash.into(), ..Default::default() });
        let fine = Shape::Stroke(StrokeStyle { width: 0.1, ..Default::default() });
        let tape = |shapes: Vec<(Path, Shape)>| {
            let order = |(i, (path, shape)): (usize, (Path, Shape))| Order {
                tints: None,
                path: Arc::new(path),
                shape,
                ctm: Matrix::IDENTITY,
                paint: Arc::new(Solid([0.2, 0.1 * i as f32, 0.5, 1.0])),
                blend: Blend::NORMAL,
                clip: None,
            };
            Tape { orders: shapes.into_iter().enumerate().map(order).collect(), ..Tape::default() }
        };
        let small = tape(vec![
            (zigzag(600, 20.0), Shape::Fill(FillRule::EvenOdd)),
            (zigzag(600, 70.0), stroke(&[])),
            (zigzag(600, 120.0), stroke(&[4.0, 3.0])),
        ]);
        let huge = tape(vec![(zigzag(HUGE, 20.0), Shape::Fill(FillRule::EvenOdd)), (marks, fine)]);
        let page = IRect::new(0, 0, 200, 200);
        let draw = |tape: &Tape, full: u64| {
            let (budget, outlines) = (Budget::new(1 << 30, 1 << 34), Arc::new([full, 0].map(AtomicU64::new)));
            let pre = tape.prepare_with(&Matrix::IDENTITY, page, outlines, &budget).unwrap();
            let paid = budget.used().1;
            let later = |s: &Ready| matches!(s, Ok((.., How::Later(_))));
            let redone: Vec<bool> = pre.shapes.iter().map(later).collect();
            let mut out = Vec::new();
            for y in [0, 64, 128] {
                let mut layers = vec![Layer::new(page.intersect(IRect::new(0, y, 200, y + 64))).unwrap()];
                layers[0].track(false).unwrap();
                let masks =
                    tape.draw_whole(&pre, layers[0].area(), &Matrix::IDENTITY, &mut layers, 0, &budget).unwrap();
                samples::refine(tape, &pre, &mut layers, &masks, &budget).unwrap();
                out.extend(gr_comp::resolve(&layers[0], 1).unwrap());
            }
            (redone, paid, out)
        };
        let (kept, redone) = (draw(&small, 0), draw(&small, MAX_OUTLINES));
        assert_eq!((&kept.0[..], &redone.0[..]), (&[false; 3][..], &[true, true, false][..]));
        assert!(kept.1 > 600 * 2 * 48 / 4 && kept.2 == redone.2);
        assert!(kept.2.iter().any(|&v| v != 255));
        // Donde solo cabe el primero, se guarda el primero.
        assert_eq!(draw(&small, MAX_OUTLINES - 600 * 40).0, [false, true, false]);
        let (kept, redone) = (draw(&huge, 0), draw(&huge, MAX_OUTLINES));
        assert_eq!((&kept.0[..], &redone.0[..]), (&[false; 2][..], &[true; 2][..]));
        assert!(kept.2 == redone.2);
        // Las órdenes, si con las de otras cintas no caben, son un error.
        let (budget, outlines) = (Budget::new(1 << 30, 1 << 30), Arc::new([0, 5 << 28].map(AtomicU64::new)));
        assert!(small.prepare_with(&Matrix::IDENTITY, page, outlines, &budget).is_err());
    }

    /// La tinta de los trazos finísimos se paga por lo que recorre, no por sus operadores.
    #[test]
    fn ink_is_paid() {
        let paid = |side: f64| {
            let mut path = Path::new();
            path.move_to(Point::default());
            (0..5000).for_each(|i| path.line_to(Point { x: side * (i % 2) as f64, y: side * (i % 3) as f64 / 2.0 }));
            let order = Order {
                tints: None,
                path: Arc::new(path),
                shape: Shape::Stroke(StrokeStyle { width: 0.02, ..Default::default() }),
                ctm: Matrix::IDENTITY,
                paint: Arc::new(Solid([0.0; 4])),
                blend: Blend::NORMAL,
                clip: None,
            };
            let (tape, budget) = (Tape { orders: vec![order], ..Tape::default() }, Budget::new(1 << 30, 1 << 34));
            let pre = tape.prepare(&Matrix::IDENTITY, IRect::new(0, 0, 200, 200), &budget).unwrap();
            assert!(matches!(pre.shapes[0], Ok((.., How::Ink(_)))));
            budget.used().1
        };
        assert!(paid(199.0) > 10 * paid(5.0));
    }

    #[test]
    fn distributed_fills_keep_band_cuts() {
        let mut path = Path::new();
        path.rect(1.7, 61.2, 6.1, 9.5);
        path.rect(2.4, 63.1, 2.3, 5.2);
        let budget = Budget::new(1 << 30, 1 << 30);
        let mut pre = Tape::default().prepare(&Matrix::IDENTITY, IRect::new(0, 0, 8, 128), &budget).unwrap();
        let b = IRect::new(1, 61, 8, 71);
        pre.shapes = (0..1024).map(|_| Ok((path.clone(), FillRule::EvenOdd, b, How::Fill))).collect();
        pre.distribute(64, 128);
        let expected = [IRect::new(1, 61, 8, 64), IRect::new(1, 64, 8, 71)]
            .map(|part| gr_raster::fill(&path, FillRule::EvenOdd, part).unwrap());
        for shape in pre.shapes {
            let Ok((_, _, _, How::Filled(c))) = shape else { panic!("faltan las coberturas") };
            assert_eq!(c.as_ref(), expected);
        }
    }
}
