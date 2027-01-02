//! Intérprete de contenido y cinta de órdenes. COSTURAS: dónde se engancha cada carril.
//!
//! El camino de una página: `render` → `Interp` (interp.rs) lee operadores y escribe una `Tape` (tape.rs) de
//! `Order { path, shape, ctm, paint, blend, clip }` → `Tape::replay` la dibuja por bandas en paralelo a
//! escala `k` (1, 2 o 4 subpíxeles por eje) con `gr_raster::fill` + `gr_comp::paint` y promedia con
//! `gr_comp::resolve`. Nada de lo que sigue obliga a tocar ese esqueleto.
//!
//! - **Rasterizador** (`gr-raster`, ya enlazado): `fill` y `stroke_outline` en `Tape::replay`; los trazos con
//!   guiones van por `stroke`, banda a banda, para que los guiones menores que el píxel se integren.
//! - **Transparencia** (group.rs, mask.rs): un grupo son dos marcas en la cinta (`tape::Mark`) alrededor
//!   de sus órdenes; `Interp::begin_group` / `end_group` las ponen y las quitan si la capa no hace falta.
//!   `stroke_group` junta relleno y trazo de un `B` (el texto en modo 2 puede usarlo igual). La máscara
//!   suave viaja interpretada en `tape::Blend::smask` y cada banda la dibuja una vez.
//! - **Color** (color.rs): `Interp::color_op` atiende todos los operadores y `Interp::space` da el espacio de un
//!   objeto, con Default* y caché. `color::function` es el único sitio que convierte una función PDF para
//!   `gr-psfn`. El resultado siempre es una `Arc<dyn Paint>` en `GState::fill` / `stroke`; la opacidad (`ca`,
//!   `CA`) no va en la pintura.
//! - **Sombreados** (shading.rs): `sh` y patrones de tipo 2. Un sombreado es una `Paint` en espacio de
//!   dispositivo a escala 1 (`tape::Zoom` la adapta a `k`); `sh` emite una orden cuyo trazado es la caja del
//!   recorte vigente.
//! - **Mosaicos** (tile.rs): `scn` con el nombre de un patrón de tipo 1. No se interpreta hasta que una figura lo
//!   enseña: o se ejecuta la celda en cada casilla, o se dibuja un periodo como textura (texture.rs).
//! - **Formularios** (nested.rs): si un `Do` llevaría a muchísimas invocaciones, cada formulario que se repite se
//!   dibuja una vez como textura. Si no, `Interp::form` lo ejecuta, o repite lo que dejó en otra página (repeat.rs).
//! - **Imágenes** (image.rs): `Do` y `BI`. Lo grande que acabe en Flate se lee por filas; los códecs se enganchan
//!   en `image::codec`, y su error omite la imagen, no la página. La imagen es una `Paint` y su orden, el
//!   cuadrado unidad con la CTM.
//! - **Texto**: `BT ET Td TD Tm T* Tj TJ ' "` caen hoy en el `_ => {}` de `Interp::op`. El estado de texto
//!   (`GState::text`: Tc Tw Tz TL Tf Tr Ts) ya se guarda y restaura con `q`/`Q`. Cada glifo es una orden
//!   `Shape::Fill` con el contorno de `gr-font`; Type 3 ejecuta su CharProc con `Interp::form`.
//! - **Anotaciones**: tras `Interp::page`, en `render`: por cada /Annots visible, `Interp::form` con su
//!   flujo /AP /N y la matriz que encaja /BBox en /Rect.
//! - **Épocas** (epochs.rs): el contenido se infla y se interpreta por trozos. Entre dos operadores, si la
//!   cinta de la página ya es grande, `Interp::cut` la dibuja sobre un `tape::Canvas` que persiste y la vacía.
//! - **Elección de `k`**: 1 salvo que se fuerce (`pick_k`), y entonces los píxeles donde coinciden bordes
//!   de varias figuras se repasan con 8 × 8 muestras (samples.rs). Forzar `k` deja la página sin repaso.
//! - **Límites**: `MAX_WORK` y `MAX_MEM` (un `Budget` por página) y `MAX_MASKS` en group.rs. Pasarse es
//!   un `Error::Limit`, nunca un dibujo a medias.
mod color;
mod group;
mod image;
mod interp;
mod mask;
mod nested;
mod onion;
mod repeat;
mod shading;
mod specks;
mod state;
mod tape;
mod texture;
mod tile;

use interp::epochs_limit;

pub use color::{Ink, Space};
pub use gr_raster::StrokeStyle;
pub use state::{Cap, GState, Join, SoftMask, TextState};
pub use tape::{Blend, Clip, Group, Mark, Order, Shape, Tape};

use gr_base::{Budget, Error, Matrix, Result};
use gr_doc::{Doc, Page};

/// Trabajo por página. **Una unidad vale 1,5 ns de reloj** en un M1 con todos sus núcleos, y agotarlo, unos 15 s: lo que
/// se hace en serie cobra una por cada 1,5 ns, y lo que se reparte, lo de la parte más cargada (`Budget::spread`).
/// Una palabra del contenido son 19 (`marks::price`); un píxel compuesto, 4; un byte inflado o un píxel decodificado, 1 o 2.
/// Lo que más gasta de los corpus es un mapa de un giga de contenido, con 3.300 millones: menos de la tercera parte.
const MAX_WORK: u64 = 10_000_000_000;
/// Memoria retenida por página (contenido inflado, cinta, pila de estados).
const MAX_MEM: u64 = 1 << 30;
/// Lado máximo en píxeles.
const MAX_SIDE: usize = 1 << 16;

#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    /// Fuerza la escala de composición (1, 2 o 4), sin repaso por muestras; `None`: la de `pick_k`, con él.
    pub k: Option<usize>,
}

/// Tamaño de la página tal como se ve, en puntos: con /Rotate y /UserUnit aplicados.
pub fn page_size(page: &Page) -> (f64, f64) {
    let (w, h) = ((page.bbox.x1 - page.bbox.x0) * page.user_unit, (page.bbox.y1 - page.bbox.y0) * page.user_unit);
    if page.rotate % 180 == 0 { (w, h) } else { (h, w) }
}

/// Matriz que lleva el espacio de usuario de la página a `w × h` píxeles, con `y` hacia abajo y la esquina
/// superior izquierda de lo que se ve en el origen. Si al lado menor le falta o le sobra menos de un píxel para
/// ser proporcional, es que viene redondeado, y la escala es la del mayor en los dos ejes: redondear el tamaño
/// de la imagen no deforma la página. La última fila o columna puede quedar cubierta a medias.
pub fn base_matrix(page: &Page, w: usize, h: usize) -> Matrix {
    page_transform(page, w, h).0
}

fn page_transform(page: &Page, w: usize, h: usize) -> (Matrix, (f64, f64)) {
    let b = page.bbox;
    let (bw, bh, mut w, mut h) = (b.x1 - b.x0, b.y1 - b.y0, w as f64, h as f64);
    let (pw, ph) = if page.rotate % 180 == 0 { (bw, bh) } else { (bh, bw) };
    let (exact_w, exact_h) = (h * pw / ph, w * ph / pw);
    if pw >= ph && (exact_h - h).abs() < 1.0 {
        h = exact_h;
    } else if pw < ph && (exact_w - w).abs() < 1.0 {
        w = exact_w;
    }
    let base = match page.rotate {
        90 => Matrix::new(0.0, h / bw, w / bh, 0.0, -b.y0 * (w / bh), -b.x0 * (h / bw)),
        180 => Matrix::new(-w / bw, 0.0, 0.0, h / bh, b.x1 * (w / bw), -b.y0 * (h / bh)),
        270 => Matrix::new(0.0, -h / bw, -w / bh, 0.0, b.y1 * (w / bh), b.x1 * (h / bw)),
        _ => Matrix::new(w / bw, 0.0, 0.0, -h / bh, -b.x0 * (w / bw), b.y1 * (h / bh)),
    };
    (base, (w, h))
}

/// Escala de composición cuando no se fuerza: 1. Lo que una escala mayor arreglaría, los píxeles donde
/// coinciden bordes de varias figuras, se repasa solo en ellos (`Tape::fine`, samples.rs).
fn pick_k(_tape: &Tape, _w: usize, _h: usize) -> usize {
    1
}

/// Interpreta la página y devuelve su cinta, con las órdenes en píxeles de una página de `w × h`.
pub fn interpret(doc: &Doc, page: &Page, w: usize, h: usize, budget: &Budget) -> Result<Tape> {
    walk(doc, page, (w, h), None, budget).map(|(tape, _)| tape)
}

/// Lo que queda por dibujar al acabar de interpretar y, con `k`, la página con lo que ya se haya dibujado.
fn walk(
    doc: &Doc,
    page: &Page,
    (w, h): (usize, usize),
    k: Option<Option<usize>>,
    budget: &Budget,
) -> Result<(Tape, Option<tape::Canvas>)> {
    gr_base::pool::beside(
        |errand: interp::Errand| errand(doc),
        |beside| walk_beside(doc, page, (w, h), k, budget, beside),
    )
}

fn walk_beside(
    doc: &Doc,
    page: &Page,
    (w, h): (usize, usize),
    k: Option<Option<usize>>,
    budget: &Budget,
    beside: &gr_base::pool::Queue<interp::Errand>,
) -> Result<(Tape, Option<tape::Canvas>)> {
    let (base, pixels) = page_transform(page, w, h);
    let mut it = interp::Interp::new(doc, budget, base);
    it.shadings.page = Some((page.bbox, pixels, page.rotate));
    it.fx.page = Some(gr_base::Rect { x0: 0.0, y0: 0.0, x1: w as f64, y1: h as f64 });
    if let Some(k) = k {
        it.target = Some((w, h, k));
        it.beside = Some(beside);
        it.tape.direct = true;
        // Sin escala forzada, los píxeles donde coinciden bordes se repasan por muestras (samples.rs).
        it.tape.fine = k.is_none();
    }
    let res = doc.resolve(&page.resources)?;
    let empty = gr_doc::Dict::default();
    it.layers_load();
    let group = it.page_group(&page.dict)?;
    it.page(page.dict.get(b"Contents").unwrap_or(&gr_doc::Obj::Null), res.as_dict().unwrap_or(&empty))?;
    it.end_group(group);
    // Un fallo del contenido es de la página; el de una anotación se queda en ella.
    beside.finish();
    it.settle()?;
    it.images.at_once = true;
    it.annotations(page, res.as_dict().unwrap_or(&empty))?;
    let done = it.finish();
    doc.check()?; // si no se han podido cargar todos los objetos, a cuáles les ha tocado depende de los hilos
    Ok(done)
}

/// Bytes de una página cuya memoria se estrena mientras se interpreta.
const PAPER: std::ops::RangeInclusive<usize> = 8 << 20..=64 << 20;

/// Memoria para `len` bytes ya estrenada, en un hilo aparte: el intérprete trabaja solo y los demás están parados. Si la
/// estrenan las bandas, ocho hilos se estorban en el sistema y tardan el doble que uno que la pide de una vez.
fn paper(len: usize) -> Option<std::thread::JoinHandle<Vec<u8>>> {
    if !PAPER.contains(&len) || gr_base::pool::threads() == 1 {
        return None;
    }
    let make = move || {
        gr_base::pool::awaited();
        let mut out = Vec::<u8>::new();
        if out.try_reserve_exact(len).is_ok() {
            warm(out.spare_capacity_mut());
        }
        out
    };
    std::thread::Builder::new().spawn(make).ok()
}

/// Pide al sistema las páginas de `m` de una vez. Es solo un aviso: si no lo atiende, llegan al escribirlas.
fn warm(m: &mut [std::mem::MaybeUninit<u8>]) {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn madvise(addr: *mut std::ffi::c_void, len: usize, advice: i32) -> i32;
        }
        const WILLNEED: i32 = 3;
        let skip = m.as_ptr().align_offset(16 << 10).min(m.len());
        let m = &mut m[skip..];
        // SAFETY: es memoria nuestra y el aviso no cambia lo que contiene.
        unsafe { madvise(m.as_mut_ptr().cast(), m.len(), WILLNEED) };
    }
    #[cfg(not(target_os = "macos"))]
    let _ = m;
}

/// Dibuja la página en `w × h` píxeles: RGB8, fila a fila, sobre blanco.
pub fn render(doc: &Doc, page: &Page, w: usize, h: usize, opts: &Options) -> Result<Vec<u8>> {
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return Err(Error::Limit("tamaño de salida"));
    }
    if opts.k.is_some_and(|k| !matches!(k, 1 | 2 | 4)) {
        return Err(Error::Unsupported("escala de composición"));
    }
    let budget = Budget::new(MAX_MEM, MAX_WORK);
    let paper = paper(3 * w * h);
    let (tape, canvas) = walk(doc, page, (w, h), Some(opts.k), &budget)?;
    let paper = paper.and_then(|p| p.join().ok()).unwrap_or_default();
    match canvas {
        None => tape.replay_on(paper, w, h, opts.k.unwrap_or_else(|| pick_k(&tape, w, h)), &budget),
        Some(mut canvas) => {
            canvas.replay(&tape, &budget)?;
            tape.failed()?;
            canvas.finish()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Una página de 100 × 100 puntos con `content`, los recursos `res` y los objetos `objs`, numerados desde el 5.
    fn doc(objs: &[String], res: &str, content: &str) -> Doc {
        let mut pdf = format!(
            "%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj 2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj \
             3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 100 100]/Contents 4 0 R/Resources<<{res}>>>>endobj \
             4 0 obj<</Length {}>>stream\n{content}\nendstream endobj ",
            content.len()
        );
        for (i, o) in objs.iter().enumerate() {
            pdf += &format!("{} 0 obj{o} endobj ", i + 5);
        }
        Doc::from_bytes((pdf + "trailer<</Root 1 0 R>>").into_bytes()).unwrap()
    }

    fn form(dict: &str, content: &str) -> String {
        format!(
            "<</Type/XObject/Subtype/Form/BBox[0 0 100 100]{dict}/Length {}>>stream\n{content}\nendstream",
            content.len()
        )
    }

    /// Trabajo de interpretarla.
    fn work(objs: &[String], res: &str, content: &str) -> u64 {
        let (doc, budget) = (doc(objs, res, content), Budget::new(MAX_MEM, MAX_WORK));
        interpret(&doc, &doc.page(0).unwrap(), 100, 100, &budget).unwrap();
        budget.used().1
    }

    #[test]
    fn cached_forms_pay_for_their_content_every_time() {
        let forms = [form("", &" ".repeat(10_000))];
        let used = work(&forms, "/XObject<</X 5 0 R>>", &"/X Do ".repeat(200));
        assert!(used > 200 * 10_000 / 2, "{used}");
        // Y las cadenas, que se leen carácter a carácter, aunque no lleguen a un operador.
        let forms = [form("", &format!("({})", "a".repeat(10_000)))];
        let used = work(&forms, "/XObject<</X 5 0 R>>", &"/X Do ".repeat(200));
        assert!(used > 200 * 10_000 * 3 / 2, "{used}");
    }

    /// Lo que inflan los filtros de en medio no se ve en lo que sale, y un flujo se puede citar miles de veces.
    #[test]
    fn discarded_bytes_are_paid() {
        let blanks =
            |dict: &str| format!("<<{dict}/Filter[/AHx/AHx]/Length 60000>>stream\n{}\nendstream", "20".repeat(30_000));
        let used = work(&[blanks("/Subtype/Form/BBox[0 0 9 9]")], "/XObject<</X 5 0 R>>", "/X Do");
        assert!(used >= 60_000, "{used}");
        let font = |more: &str| {
            let res = format!("/Font<</F<</Subtype/Type1/BaseFont/Helvetica{more}>>>>");
            work(&[blanks("")], &res, "BT /F 9 Tf (a) Tj ET")
        };
        let (with, without) = (font("/ToUnicode 5 0 R"), font(""));
        assert!(with >= without + 60_000, "{with} {without}");
    }

    /// Quedarse sin presupuesto en una capa o en una anotación es un error de la página: tragárselo sería seguir gratis.
    #[test]
    fn layers_and_annotations_do_not_swallow_the_limit() {
        let (group, form) = ("<</Type/OCG>>".to_string(), form("", &" ".repeat(50_000)));
        let layers = format!("/Properties<</P<</Type/OCMD/OCGs[{}]>>>>", "5 0 R ".repeat(500));
        let note = "<</Subtype/Stamp/Rect[0 0 9 9]/AP<</N 5 0 R>>>>".repeat(40);
        for (obj, res, content) in [
            (&group, layers, "/OC/P BDC EMC ".repeat(500)),
            (&form, format!(">>/Annots[{note}]/Rest<<"), String::new()),
        ] {
            let (doc, budget) = (doc(std::slice::from_ref(obj), &res, &content), Budget::new(MAX_MEM, 200_000));
            assert_eq!(interpret(&doc, &doc.page(0).unwrap(), 100, 100, &budget).err(), Some(Budget::SPENT));
        }
    }

    /// Una pertenencia escrita en línea se vuelve a leer cada vez: no tiene número por el que recordarla.
    #[test]
    fn inline_memberships_are_paid() {
        let spans = |tag: &str| {
            let one = format!("/{tag} <</Type/OCMD/OCGs 5 0 R>> BDC EMC ");
            work(&["<</Type/OCG>>".into()], "", &one.repeat(500))
        };
        let (seen, other) = (spans("OC"), spans("XX"));
        assert!(seen >= other + 500 * 48, "{seen} {other}");
    }

    #[test]
    fn graphics_states_pay_for_their_lists() {
        for list in [format!("/D[[{}]0]", "1 ".repeat(5000)), format!("/BM[{}]", "/Nada ".repeat(5000))] {
            let used = work(&[], &format!("/ExtGState<</G<<{list}>>>>"), &"/G gs ".repeat(100));
            assert!(used > 100 * 5000 * 4, "{used}");
        }
    }

    #[test]
    fn plans_pay_for_every_form_they_visit() {
        let names: String = (0..200).map(|i| format!("/F{i} 5 0 R")).collect();
        let mut forms = vec![form("", "")];
        forms.extend((0..50).map(|_| form(&format!("/Resources<</XObject<<{names}>>>>"), "/F0 Do")));
        let roots: String = (0..50).map(|i| format!("/R{i} {} 0 R", i + 6)).collect();
        let used =
            work(&forms, &format!("/XObject<<{roots}>>"), &(0..50).map(|i| format!("/R{i} Do ")).collect::<String>());
        assert!(used > 50 * 200 * 20, "{used}");
    }

    #[test]
    fn long_dashes_must_repeat_to_the_end() {
        let dash = |list: &str| {
            let doc = doc(&[], "", &format!("[{list}] 17 d 0 20 m 100 20 l S"));
            let tape = interpret(&doc, &doc.page(0).unwrap(), 100, 100, &Budget::new(MAX_MEM, MAX_WORK)).unwrap();
            let Shape::Stroke(style) = &tape.orders[0].shape else { panic!() };
            assert_eq!(style.phase, 17.);
            style.dash.clone()
        };
        let long = "1 0 3 ".repeat(2000);
        assert_eq!(&*dash(&long), &[1., 0., 3., 1., 0., 3.]);
        assert_eq!(dash(&format!("{long}1 0 3 1 0 4")).len(), 6006);
        assert_eq!(dash(&format!("{long}1 0 3")).len(), 6003);
    }

    #[test]
    fn nested_tiles_propagate_only_proven_solid_ink() {
        let tile = |res: &str, body: &str| {
            format!(
                "<</PatternType 1/PaintType 1/TilingType 1/BBox[0 0 40 40]/XStep 40/YStep 40\
             /Resources<<{res}>>/Length {}>>stream\n{body}\nendstream",
                body.len()
            )
        };
        let fill = "/Pattern cs /P scn 0 0 40 40 re f";
        for (more, expected) in [("", Some([1., 0., 0., 1.])), ("0 g 2 0 .01 40 re f", None)] {
            let cells = [
                tile("/Pattern<</P 6 0 R>>", fill),
                tile("/Pattern<</P 7 0 R>>", fill),
                tile("", &format!("1 0 0 rg 0 0 40 40 re f {more}")),
            ];
            let doc = doc(&cells, "/Pattern<</P 5 0 R>>", "/Pattern cs /P scn 0 0 100 100 re f");
            let budget = Budget::new(MAX_MEM, MAX_WORK);
            let (tape, _) = walk(&doc, &doc.page(0).unwrap(), (100, 100), Some(None), &budget).unwrap();
            assert_eq!(tape.orders[0].paint.solid(), expected);
        }
    }

    #[test]
    fn textures_spend_the_page_budget() {
        let cell = "1 0 0 rg 0 0 2 2 re f";
        let pattern = format!(
            "<</PatternType 1/PaintType 1/TilingType 1/BBox[0 0 3 3]/XStep 3/YStep 3/Matrix[.7 .7 -.7 .7 0 0]\
             /Resources<<>>/Length {}>>stream\n{cell}\nendstream",
            cell.len()
        );
        let used = work(&[pattern], "/Pattern<</P 5 0 R>>", "/Pattern cs /P scn 0 0 100 100 re f");
        assert!(used > 64 * 64, "{used}");
    }

    /// A 1e30, la casilla siguiente es la misma: se cuentan, y la que toca se pinta una vez.
    #[test]
    fn far_tiles_are_counted() {
        let far = format!("1{}", "0".repeat(30));
        let cell = "0 0 1 1 re f";
        let pattern = format!(
            "<</PatternType 1/PaintType 1/TilingType 1/BBox[0 0 1 1]/XStep 1/YStep 1/Matrix[1 0 0 1 {far} 0]\
             /Resources<<>>/Length {}>>stream\n{cell}\nendstream",
            cell.len()
        );
        let doc = doc(&[pattern], "/Pattern<</P 5 0 R>>", "/Pattern cs /P scn 0 0 1 1 re f");
        let tape = interpret(&doc, &doc.page(0).unwrap(), 100, 100, &Budget::new(MAX_MEM, 1 << 20)).unwrap();
        assert_eq!(tape.orders.len(), 1);
    }

    /// Con hilos libres se adelantan las imágenes, la tinta de las letras y el aplanado; dentro de un reparto, nada. Sale
    /// el mismo dibujo o el mismo error, y se cobra lo mismo.
    #[test]
    fn work_done_ahead_changes_nothing() {
        let image = |dict: &str, data: String| {
            let head = "/Subtype/Image/Width 80/Height 80/BitsPerComponent 8/ColorSpace/DeviceGray";
            format!("<<{head}{dict}/Length {}>>stream\n{data}\nendstream", data.len())
        };
        let noise = |n: usize| (0..6400).map(|i| format!("{:02x}", (i * i / 7 + i * n) % 251)).collect::<String>();
        let objs = [
            image("/Filter/AHx", noise(1)),
            image("/Filter/AHx/SMask 5 0 R", noise(3)),
            image("/Filter/DCTDecode", noise(5)),
            image("/Filter[/AHx/DCTDecode]", noise(7)),
        ];
        let res = "/Font<</F<</Subtype/Type1/BaseFont/Times-Roman>>>>/XObject<</A 5 0 R/B 6 0 R/C 7 0 R/D 8 0 R>>";
        let place =
            |i: usize| format!("q 40 {} 9 40 {} {} cm /{} Do Q ", i % 5, 9 * i, 7 * i, ["A", "B", "C", "D"][i % 4]);
        let text = |i: usize| format!("BT /F 2.{} Tf 3 {} Td (Letras menudas y seguidas {i}) Tj ET ", i % 9, 2 * i);
        let shape =
            |i: usize| format!("{} {} m 9 9 {i} 8 20 {} c 5 5 l 7 {i} l 8 8 l 1 1 l h f ", i % 90, i % 70, i % 60);
        let content =
            [(0..9).map(place).collect(), (0..40).map(text).collect(), (0..300).map(shape).collect::<String>()];
        let doc = doc(&objs, res, &content.concat());
        let draw = |most: u64| {
            let budget = Budget::new(MAX_MEM, most);
            let page = doc.page(0).unwrap();
            let done = walk(&doc, &page, (300, 300), Some(None), &budget)
                .and_then(|(tape, _)| tape.replay_on(Vec::new(), 300, 300, 1, &budget));
            (done.map_err(|e| format!("{e:?}")), budget.used().1)
        };
        for most in [MAX_WORK, 300_000, 30_000] {
            let alone = gr_base::pool::map(2, |_| draw(most)).pop().unwrap();
            for _ in 0..5 {
                assert!(draw(most) == alone);
            }
        }
        assert!(draw(MAX_WORK).0.is_ok() && draw(30_000).0.is_err());
    }

    /// Los puntos de unos mosaicos anidados no se pagan con lo de la página ni con lo de sus texturas: con ellos o sin ellos,
    /// a lo demás le llega.
    #[test]
    fn dots_are_paid_apart() {
        let tiling = |res: &str, matrix: &str, content: &str| {
            format!(
                "<</PatternType 1/PaintType 1/BBox[0 0 50 50]/XStep 50/YStep 50/Matrix[{matrix}]/Resources<<{res}>>\
                 /Length {}>>stream\n{content}\nendstream",
                content.len()
            )
        };
        let fill = "/Pattern cs/P scn 0 0 100 100 re f ";
        let objs = [
            tiling("/Pattern<</P 6 0 R>>", ".2 .1 -.1 .2 0 0", &format!("{fill} 1 0 0 rg 9 9 9 9 re f")),
            tiling("/Pattern<</P 7 0 R>>", ".02 0 0 .02 0 0", &format!("{fill} 0 g 0 0 9 9 re f")),
            tiling("", "1 0 0 1 0 0", "1 g 0 0 50 50 re f"),
        ];
        let doc = doc(&objs, "/Pattern<</P 5 0 R>>", fill);
        let budget = Budget::new(MAX_MEM, 1 << 20);
        let (tape, _) = walk(&doc, &doc.page(0).unwrap(), (100, 100), Some(None), &budget).unwrap();
        assert!(tape.orders.len() == 1 && tape.orders[0].paint.solid().is_none());
        assert!(tape.replay_on(Vec::new(), 100, 100, 1, &budget).is_ok());
    }

    /// Miles de grupos abiertos a la vez son otras tantas capas en cada hilo: a partir de un tope, error limpio.
    #[test]
    fn nested_groups_run_out_of_memory_cleanly() {
        let draw = |deep: usize| {
            let forms: Vec<String> = (0..deep)
                .map(|i| {
                    let (next, call) = if i + 1 < deep { (i + 6, "/G gs /X Do") } else { (5, "/G gs 0 0 90 90 re f") };
                    let res = format!("/Resources<</ExtGState<</G<</ca .5>>>>/XObject<</X {next} 0 R>>>>");
                    form(&format!("/Group<</S/Transparency/I true>>{res}"), call)
                })
                .collect();
            let doc = doc(&forms, "/ExtGState<</G<</ca .5>>>>/XObject<</X 5 0 R>>", "/G gs /X Do");
            let budget = Budget::new(MAX_MEM, MAX_WORK);
            let tape = interpret(&doc, &doc.page(0).unwrap(), 100, 100, &budget).unwrap();
            let area = gr_base::IRect::new(0, 0, 100, 100);
            let pre = tape.prepare(&Matrix::IDENTITY, area, &budget).unwrap();
            let mut layers = vec![gr_comp::Layer::new(area).unwrap()];
            // Sitio para diez capas.
            let budget = Budget::new(10 * 16 * 100 * 100, MAX_WORK);
            tape.draw_whole(&pre, area, &Matrix::IDENTITY, &mut layers, 0, &budget).map(|_| budget.used().0)
        };
        assert_eq!(draw(5), Ok(0));
        assert_eq!(draw(40).err(), Some(Error::Limit("memoria de la página")));
    }
}
