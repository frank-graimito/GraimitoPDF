//! Grupos de transparencia, máscaras suaves y mosaicos. Páginas de 100 × 100 puntos a 100 píxeles.
use gr_base::Budget;
use gr_doc::Doc;
use gr_render::{Mark, Options, interpret, render};

/// PDF de una página. `page` son sus atributos; `extra`, más objetos, numerados desde 5.
fn pdf(page: &str, content: &str, extra: &[String]) -> Doc {
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!("<< /Type /Page /Parent 2 0 R /Contents 4 0 R /MediaBox [0 0 100 100] {page} >>"),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
    ];
    objs.extend(extra.iter().cloned());
    let mut out = "%PDF-1.7\n".to_string();
    let mut at = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        at.push(out.len());
        out += &format!("{} 0 obj\n{o}\nendobj\n", i + 1);
    }
    let pos = out.len();
    out += &format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1);
    at.iter().for_each(|p| out += &format!("{p:010} 00000 n \n"));
    out += &format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{pos}\n%%EOF\n", objs.len() + 1);
    Doc::from_bytes(out.into_bytes()).unwrap()
}

fn stream(dict: &str, content: &str) -> String {
    format!("<< {dict} /Length {} >>\nstream\n{content}\nendstream", content.len())
}

fn form(dict: &str, content: &str) -> String {
    stream(&format!("/Type /XObject /Subtype /Form /BBox [0 0 100 100] {dict}"), content)
}

const GROUP: &str = "/Group << /S /Transparency >>";
/// Estados de uso corriente: media opacidad, Multiply y vuelta a lo inicial.
const STATES: &str = "/ExtGState << /H << /ca 0.5 /CA 0.5 >> /M << /BM /Multiply >> >>";

struct Image(Vec<u8>);

impl Image {
    /// Píxel con `y` hacia arriba, como en la página.
    fn at(&self, x: usize, y: usize) -> [u8; 3] {
        self.0[((99 - y) * 100 + x) * 3..][..3].try_into().unwrap()
    }
}

fn draw_at(doc: &Doc, k: usize) -> Image {
    Image(render(doc, &doc.page(0).unwrap(), 100, 100, &Options { k: Some(k) }).unwrap())
}

/// La página a escala 1; a `k` = 2 y 4 tiene que salir igual (todo cae en fronteras de píxel).
fn draw(resources: &str, content: &str, extra: &[String]) -> Image {
    let doc = pdf(&format!("/Resources << {STATES} {resources} >>"), content, extra);
    let img = draw_at(&doc, 1);
    for k in [2, 4] {
        assert!(draw_at(&doc, k).0 == img.0, "k = {k} no coincide: {content}");
    }
    img
}

/// Capas que abre la cinta de la página.
fn layers(resources: &str, content: &str, extra: &[String]) -> usize {
    let doc = pdf(&format!("/Resources << {STATES} {resources} >>"), content, extra);
    let tape = interpret(&doc, &doc.page(0).unwrap(), 100, 100, &Budget::new(1 << 30, 1 << 30)).unwrap();
    assert_eq!(
        tape.marks.iter().filter(|m| matches!(m.1, Mark::Begin(_))).count(),
        tape.marks.iter().filter(|m| matches!(m.1, Mark::End)).count()
    );
    tape.marks.iter().filter(|m| matches!(m.1, Mark::Begin(_))).count()
}

/// Rojo y azul opacos que se solapan en 40..60.
const TWO: &str = "1 0 0 rg 20 20 40 60 re f 0 0 1 rg 40 20 40 60 re f";

#[test]
fn a_group_is_composited_once() {
    let x = "/XObject << /G 5 0 R /F 6 0 R >>";
    let forms = [form(GROUP, TWO), form("", TWO)];
    // Con /Group, la media opacidad se aplica al conjunto: en el solape solo se ve el azul.
    let img = draw(x, "/H gs /G Do", &forms);
    assert_eq!((img.at(30, 50), img.at(50, 50), img.at(70, 50)), ([255, 128, 128], [128, 128, 255], [128, 128, 255]));
    // Sin /Group no hay grupo: cada figura se funde por su cuenta y el rojo asoma bajo el azul.
    let img = draw(x, "/H gs /F Do", &forms);
    assert_eq!((img.at(30, 50), img.at(50, 50)), ([255, 128, 128], [128, 64, 191]));
    // Dentro del grupo la opacidad vuelve a 1 (§11.6.6); después del `Do` sigue la de fuera.
    let img = draw(x, "/H gs /G Do 0 1 0 rg 0 0 10 10 re f", &forms);
    assert_eq!((img.at(50, 50), img.at(5, 5)), ([128, 128, 255], [128, 255, 128]));
    // Anidados: media de media.
    let outer = form(&format!("{GROUP} /Resources << {STATES} /XObject << /G 6 0 R >> >>"), "/H gs /G Do");
    let img = draw("/XObject << /A 5 0 R >>", "/H gs /A Do", &[outer, form(GROUP, "1 0 0 rg 0 0 100 100 re f")]);
    assert_eq!(img.at(50, 50), [255, 191, 191]);
}

#[test]
fn knockout_and_isolation() {
    let halves = "/H gs 1 0 0 rg 20 20 40 60 re f 0 0 1 rg 40 20 40 60 re f";
    let res = format!("/Resources << {STATES} >>");
    let group = |flags: &str| [form(&format!("/Group << /S /Transparency {flags} >> {res}"), halves)];
    // Knockout: el azul compone contra el fondo inicial del grupo y sustituye al rojo.
    let img = draw("/XObject << /G 5 0 R >>", "0 1 0 rg 0 0 100 100 re f /G Do", &group("/I true /K true"));
    assert_eq!((img.at(30, 50), img.at(50, 50)), ([128, 128, 0], [0, 128, 128]));
    let img = draw("/XObject << /G 5 0 R >>", "0 1 0 rg 0 0 100 100 re f /G Do", &group("/I true"));
    assert_eq!(img.at(50, 50), [64, 64, 128]);
    // No aislado: Multiply dentro del grupo ve el fondo de la página. Aislado, no ve nada.
    let multiply = "/M gs 1 0.5 0 rg 20 20 60 60 re f";
    let group = |flags: &str| [form(&format!("/Group << /S /Transparency {flags} >> {res}"), multiply)];
    let gray = "0.5 g 0 0 100 100 re f /H gs /G Do";
    assert_eq!(draw("/XObject << /G 5 0 R >>", gray, &group("")).at(50, 50), [128, 96, 64]);
    assert_eq!(draw("/XObject << /G 5 0 R >>", gray, &group("/I true")).at(50, 50), [191, 128, 64]);
    // /Group de la página con /K: las figuras de la página son los elementos.
    let doc = pdf(&format!("/Group << /S /Transparency /K true >> {res}"), halves, &[]);
    assert_eq!(draw_at(&doc, 1).at(50, 50), [128, 128, 255]);
}

#[test]
fn ink_groups_blend_like_rgb_ones() {
    // Una foto RGB gris en una página con grupo DeviceCMYK, y encima una tinta en Multiply: el gris no se vuelve azul.
    let draw = |cs: &str| {
        let content = "0.4 g 0 0 100 100 re f /M gs 0.5 1 1 rg 20 20 60 60 re f";
        draw_at(&pdf(&format!("/Group << /S /Transparency {cs} >> /Resources << {STATES} >>"), content, &[]), 1)
    };
    let img = draw("/CS /DeviceCMYK");
    assert_eq!(img.at(50, 50), [51, 102, 102]);
    assert_eq!(img.0, draw("").0);
}

#[test]
fn isolated_ink_channels() {
    let group =
        "/Group << /S /Transparency /I true /CS /DeviceCMYK >> /Resources << /ExtGState << /S << /BM /Screen >> >> >>";
    for base in ["0 g", "0 0 0 1 k"] {
        let ops = format!("{base} 0 0 100 100 re f /S gs 1 0 0 0 k 0 0 100 100 re f");
        let p = draw("/XObject << /F 5 0 R >>", "1 0 0 rg 0 0 100 100 re f /H gs /F Do", &[form(group, &ops)]);
        assert_eq!(p.at(50, 50), [255, 128, 128]);
        let page = pdf(group, &ops, &[]);
        assert_eq!(draw_at(&page, 1).at(50, 50), WHITE);
    }
    // Muchas copias pequeñas van por una textura, que también funde las tintas.
    let quad = |n: usize| {
        let four = ["0 0", "0 50", "50 0", "50 50"].map(|at| format!("q .5 0 0 .5 {at} cm /F Do Q ")).concat();
        form(&format!("/Resources << /XObject << /F {n} 0 R >> >>"), &four)
    };
    let ops = "0 0 0 1 k 0 0 100 100 re f /S gs 1 0 0 0 k 0 0 100 100 re f";
    let forms = [quad(6), quad(7), quad(8), quad(9), form(group, ops)];
    assert_eq!(draw("/XObject << /F 5 0 R >>", "/F Do", &forms).at(50, 50), WHITE);
    let rgb = "0 0 0 rg 0 0 100 100 re f /S gs 1 0 0 0 k 0 0 100 100 re f";
    assert_eq!(
        draw_at(&pdf(group, rgb, &[]), 1).0,
        draw_at(&pdf(&group.replace("DeviceCMYK", "DeviceRGB"), rgb, &[]), 1).0
    );
}

/// Los nombres de un grupo, de un modo y de un formulario pueden ser indirectos.
#[test]
fn indirect_names() {
    let form = |dict: &str| stream(dict, "/M gs 0 1 0 rg 0 0 100 100 re f");
    let res = "/ExtGState << /M << /BM [7 0 R /Normal] >> >> /XObject << /F 5 0 R >>";
    let dict = format!("/Subtype 8 0 R /BBox [0 0 100 100] /Resources << {res} >>");
    let names = ["/Transparency".into(), "/Multiply".into(), "/Form".into()];
    // Aislado no ve el rojo de debajo; sin grupo, Multiply da negro.
    for (group, want) in [("", [0, 0, 0]), ("/Group << /S 6 0 R /I true >>", [0, 255, 0])] {
        let objs = [&[form(&format!("{dict} {group}"))], &names[..]].concat();
        assert_eq!(draw(res, "1 0 0 rg 0 0 100 100 re f /F Do", &objs).at(50, 50), want);
    }
}

/// Un mosaico dentro de otro funde con la página en todas sus casillas, no solo en las primeras.
#[test]
fn nested_tilings_blend_with_the_page() {
    let p = "/Resources << /Pattern << /P 6 0 R >> >>";
    let outer = stream(
        &format!("/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 10 10] /XStep 10 /YStep 10 {p}"),
        "/Pattern cs /P scn 0 0 10 10 re f",
    );
    let inner = stream(
        "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 2 2] /XStep 2 /YStep 2 /Resources << /ExtGState << /M << /BM /Multiply >> >> >>",
        "/M gs 0 1 0 rg 0 0 2 2 re f",
    );
    let img = draw(
        "/Pattern << /P 5 0 R >>",
        "1 0 0 rg 0 0 100 100 re f /Pattern cs /P scn 0 0 100 100 re f",
        &[outer, inner],
    );
    assert!(img.0.iter().all(|&v| v == 0));
}

#[test]
fn fill_and_stroke_are_one_object() {
    // Trazo de 10 a media opacidad sobre relleno rojo: bajo el trazo no asoma el relleno (§11.7.4.4).
    let img = draw("", "/H gs 1 0 0 rg 0 0 1 RG 10 w 20 20 60 60 re B", &[]);
    assert_eq!((img.at(17, 50), img.at(22, 50), img.at(50, 50)), ([128, 128, 255], [128, 128, 255], [255, 128, 128]));
    // Con el trazo opaco no hace falta grupo, y sale lo mismo que pintando uno encima de otro.
    assert_eq!(layers("", "1 0 0 rg 10 w 20 20 60 60 re B", &[]), 0);
    assert_eq!(layers("", "/H gs 10 w 20 20 60 60 re B 20 20 60 60 re f 20 20 60 60 re S", &[]), 1);
}

#[test]
fn layers_only_when_needed() {
    let x = "/XObject << /G 5 0 R >>";
    let res = format!("/Resources << {STATES} >>");
    // Normal, alfa 1 y sin máscara: aislado o no, es pintar las órdenes una a una.
    assert_eq!(layers(x, "/G Do", &[form(GROUP, TWO)]), 0);
    assert_eq!(layers(x, "/G Do", &[form("/Group << /S /Transparency /I true >>", TWO)]), 0);
    // Un modo de fusión dentro mira el fondo: aislado, necesita su capa; no aislado, no.
    let multiply = "/M gs 20 20 60 60 re f";
    assert_eq!(layers(x, "/G Do", &[form(&format!("/Group << /S /Transparency /I true >> {res}"), multiply)]), 1);
    assert_eq!(layers(x, "/G Do", &[form(&format!("{GROUP} {res}"), multiply)]), 0);
    // Devuelto con opacidad, con modo o siendo knockout, siempre.
    assert_eq!(layers(x, "/H gs /G Do /M gs /G Do", &[form(GROUP, TWO)]), 2);
    assert_eq!(layers(x, "/G Do", &[form("/Group << /S /Transparency /K true >>", TWO)]), 1);
    // 2.000 usos seguidos: una capa por banda y profundidad, no por formulario.
    let img = draw(x, &"/H gs /G Do ".repeat(2000), &[form(GROUP, "1 0 0 rg 0 0 100 100 re f")]);
    assert_eq!(img.at(50, 50), [255, 0, 0]);
}

const WHITE: [u8; 3] = [255; 3];
const RED: [u8; 3] = [255, 0, 0];
/// Negro, pero de un sombreado: entre colores lisos no se repasan los bordes.
const SHADE: &str = "/Pattern << /P << /PatternType 2 /Shading << /ShadingType 2 /ColorSpace /DeviceGray \
                     /Coords [0 0 1 0] /Extend [true true] \
                     /Function << /FunctionType 2 /Domain [0 1] /C0 [0] /C1 [0] /N 1 >> >> >> >>";
const SHADED: &str = "/Pattern cs /P scn";
const GRAY_GROUP: &str = "/Group << /S /Transparency /CS /DeviceGray >>";

/// Un grupo que no necesita capa no separa las dos mitades de un píxel.
#[test]
fn dissolved_groups_keep_shared_edges() {
    let doc =
        pdf("/Resources << /XObject << /F 5 0 R >> >>", "10 10 .5 1 re f /F Do", &[form(GROUP, "10.5 10 .5 1 re f")]);
    assert_eq!(draw_at(&doc, 1).at(10, 10), [0; 3]);
}

/// Rojo en toda la página bajo la máscara `/Mk`, cuyo diccionario es `smask` (su grupo es el objeto 5).
fn masked(smask: &str, group: &str) -> Image {
    let res = format!("/ExtGState << /Mk << /SMask << {smask} /G 5 0 R >> >> >>");
    draw(&res, "/Mk gs 1 0 0 rg 0 0 100 100 re f", &[group.to_string()])
}

#[test]
fn soft_masks() {
    // Luminosidad: un gris 0,5 deja pasar la mitad.
    let half = form(GRAY_GROUP, "0.5 g 0 0 100 100 re f");
    assert_eq!(masked("/S /Luminosity", &half).at(50, 50), [255, 128, 128]);
    // Alfa: cuenta la opacidad del grupo, no su color.
    let left = form(GRAY_GROUP, "1 g 0 0 50 100 re f");
    let img = masked("/S /Alpha", &left);
    assert_eq!((img.at(25, 50), img.at(75, 50)), (RED, WHITE));
    // /BC: lo que el grupo no pinta, y lo que queda fuera de su caja, vale la luminosidad del fondo.
    let black =
        stream("/Type /XObject /Subtype /Form /BBox [0 0 50 100] /Group << /S /Transparency >>", "0 g 0 0 25 100 re f");
    let img = masked("/S /Luminosity /BC [1]", &black);
    assert_eq!((img.at(10, 50), img.at(40, 50), img.at(75, 50)), (WHITE, RED, RED));
    let img = masked("/S /Luminosity", &black);
    assert_eq!((img.at(10, 50), img.at(40, 50), img.at(75, 50)), (WHITE, WHITE, WHITE));
    // /TR invierte: gris 0,25 pasa a 0,75. /Identity no hace nada.
    let quarter = form(GRAY_GROUP, "0.25 g 0 0 100 100 re f");
    let tr = "/TR << /FunctionType 2 /Domain [0 1] /C0 [1] /C1 [0] /N 1 >>";
    assert_eq!(masked(&format!("/S /Luminosity {tr}"), &quarter).at(50, 50), [255, 64, 64]);
    assert_eq!(masked("/S /Luminosity /TR /Identity", &quarter).at(50, 50), [255, 191, 191]);
    // Un modo de fusión dentro del grupo de la máscara ve /BC como fondo.
    let res = format!("/Resources << {STATES} >>");
    let multiply = form(&format!("{GRAY_GROUP} {res}"), "/M gs 0.5 g 0 0 100 100 re f");
    assert_eq!(masked("/S /Luminosity /BC [0.5]", &multiply).at(50, 50), [255, 191, 191]);
}

#[test]
fn soft_mask_state() {
    let hidden = form(GRAY_GROUP, "0 g 0 0 100 100 re f");
    let half = form(GRAY_GROUP, "0.5 g 0 0 100 100 re f");
    let res = "/ExtGState << /A << /SMask << /S /Luminosity /G 5 0 R >> >> /B << /SMask << /S /Luminosity /G 6 0 R >> >> \
               /N << /SMask /None >> >> /XObject << /G 7 0 R >>";
    let objs = [hidden, half, form(GROUP, TWO)];
    // Cada máscara sustituye a la anterior (no se multiplican) y /None la quita.
    let img = draw(res, "1 0 0 rg /A gs /B gs 0 0 50 100 re f /N gs 50 0 50 100 re f", &objs);
    assert_eq!((img.at(25, 50), img.at(75, 50)), ([255, 128, 128], RED));
    // `Q` devuelve la de antes; cada figura bajo la máscara es un objeto: en el solape, 0,75.
    let img = draw(res, "1 0 0 rg q /A gs Q /B gs 0 0 60 100 re f 40 0 60 100 re f", &objs);
    assert_eq!((img.at(20, 50), img.at(50, 50)), ([255, 128, 128], [255, 64, 64]));
    // Un grupo bajo máscara se enmascara entero, una vez.
    let img = draw(res, "/B gs /G Do", &objs);
    assert_eq!((img.at(30, 50), img.at(50, 50)), ([255, 128, 128], [128, 128, 255]));
    // La máscara se dibuja con la CTM del `gs`, no con la de la figura.
    let small = [stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 25 100] /Group << /S /Transparency >>",
        "1 g 0 0 25 100 re f",
    )];
    let res = "/ExtGState << /Mk << /SMask << /S /Luminosity /G 5 0 R >> >> >>";
    let img = draw(res, "1 0 0 1 50 0 cm /Mk gs 1 0 0 1 -50 0 cm 1 0 0 rg 0 0 100 100 re f", &small);
    assert_eq!((img.at(25, 50), img.at(60, 50), img.at(90, 50)), (WHITE, RED, WHITE));
    // Anidadas: el grupo de una máscara pinta bajo otra máscara.
    let inner = "/Resources << /ExtGState << /B << /SMask << /S /Luminosity /G 6 0 R >> >> >> >>";
    let outer = form(&format!("{GRAY_GROUP} {inner}"), "/B gs 1 g 0 0 100 100 re f");
    let res = "/ExtGState << /Mk << /SMask << /S /Luminosity /G 5 0 R >> >> >>";
    let img = draw(res, "/Mk gs 1 0 0 rg 0 0 100 100 re f", &[outer, form(GRAY_GROUP, "0.5 g 0 0 100 100 re f")]);
    assert_eq!(img.at(50, 50), [255, 128, 128]);
    // La /SMask de una imagen sustituye a la del estado, solo para esa imagen.
    let image = |more: &str| {
        let head =
            "/Subtype /Image /Width 2 /Height 1 /BitsPerComponent 8 /ColorSpace /DeviceGray /Filter /ASCIIHexDecode";
        stream(&format!("{head} {more}"), if more.is_empty() { "FF00>" } else { "0000>" })
    };
    let objs = [form(GRAY_GROUP, ""), image("/SMask 7 0 R"), image("")];
    let res = "/ExtGState << /Mk << /SMask << /S /Luminosity /G 5 0 R >> >> >> /XObject << /I 6 0 R >>";
    let img = draw(res, "/Mk gs q 100 0 0 50 0 0 cm /I Do Q 0 50 100 50 re f", &objs);
    assert_eq!((img.at(25, 25), img.at(75, 25), img.at(25, 75)), ([0; 3], WHITE, WHITE));
    // Una máscara que se usa a sí misma, o sin grupo, no cuelga ni rompe nada.
    let selfish = form(
        &format!("{GRAY_GROUP} /Resources << /ExtGState << /Mk << /SMask << /S /Alpha /G 5 0 R >> >> >> >>"),
        "/Mk gs 1 g 0 0 100 100 re f",
    );
    masked("/S /Alpha", &selfish);
    draw("/ExtGState << /Mk << /SMask << /S /Alpha >> >> >>", "/Mk gs 0 0 100 100 re f", &[]);
}

const BLUE: [u8; 3] = [0, 0, 255];

/// Mosaico de celda `side × side` con ese contenido; `more` añade o cambia entradas del diccionario.
fn tiling(side: u32, more: &str, content: &str) -> String {
    let dict =
        format!("/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 {side} {side}] /XStep {side} /YStep {side}");
    stream(&format!("{dict} /Resources << {STATES} >> {more}"), content)
}

const P: &str = "/Pattern << /P 5 0 R >>";
/// Celda de 20: rojo abajo a la izquierda, azul arriba a la derecha, el resto sin pintar.
const CHECKS: &str = "1 0 0 rg 0 0 10 10 re f 0 0 1 rg 10 10 10 10 re f";
const FILL: &str = "/Pattern cs /P scn 0 0 100 100 re f";

#[test]
fn tilings_by_repeating_the_cell() {
    let img = draw(P, FILL, &[tiling(20, "", CHECKS)]);
    assert_eq!(
        (img.at(5, 5), img.at(15, 15), img.at(15, 5), img.at(25, 45), img.at(95, 95)),
        (RED, BLUE, WHITE, RED, BLUE)
    );
    // El espacio del patrón es el de la página: ni la CTM vigente ni la figura lo mueven o lo escalan.
    let img = draw(P, "/Pattern cs /P scn 2 0 0 2 7 3 cm 10 10 20 20 re f", &[tiling(20, "", CHECKS)]);
    assert_eq!(
        (img.at(30, 30), img.at(45, 45), img.at(45, 30), img.at(25, 25), img.at(50, 50)),
        (BLUE, RED, WHITE, WHITE, BLUE)
    );
    assert_eq!((img.at(27, 23), img.at(29, 29), img.at(35, 35)), (RED, RED, BLUE));
    // /Matrix sí: desplazado 5 a la derecha. Y dentro de un formulario, el espacio es el del formulario.
    let moved = tiling(20, "/Matrix [1 0 0 1 5 0]", CHECKS);
    let img = draw(P, FILL, std::slice::from_ref(&moved));
    assert_eq!((img.at(2, 15), img.at(7, 5), img.at(17, 5)), (BLUE, RED, WHITE));
    let inside = form(&format!("/Matrix [1 0 0 1 0 10] /Resources << {P} >>"), FILL);
    let img = draw("/XObject << /F 6 0 R >>", "/F Do", &[moved, inside]);
    assert_eq!((img.at(7, 5), img.at(7, 15), img.at(17, 25)), (WHITE, RED, BLUE));
    // Girado un cuarto de vuelta: la x del patrón sube por la página.
    let img = draw(P, FILL, &[tiling(20, "/Matrix [0 1 -1 0 0 0]", "1 0 0 rg 0 0 10 20 re f")]);
    assert_eq!((img.at(50, 5), img.at(50, 15), img.at(3, 25)), (RED, WHITE, RED));
    // Pasos negativos: la misma retícula. Paso menor que la caja: cada celda pisa a la anterior.
    let img = draw(P, FILL, &[tiling(20, "/XStep -20 /YStep -20", CHECKS)]);
    assert_eq!((img.at(5, 5), img.at(15, 15), img.at(15, 5)), (RED, BLUE, WHITE));
    let wide = tiling(20, "/BBox [0 0 30 20]", "1 0 0 rg 0 0 30 10 re f 0 0 1 rg 0 0 10 20 re f");
    let img = draw(P, FILL, &[wide]);
    assert_eq!((img.at(25, 5), img.at(35, 5), img.at(25, 15), img.at(35, 15)), (BLUE, RED, BLUE, WHITE));
}

#[test]
fn tilings_with_colour_and_transparency() {
    // Sin color propio (PaintType 2): pinta con el que acompaña al nombre y la celda no puede cambiarlo.
    let res = format!("{P} /ColorSpace << /Cs [/Pattern /DeviceRGB] >>");
    let img =
        draw(&res, "/Cs cs 0 0 1 /P scn 0 0 100 100 re f", &[tiling(20, "/PaintType 2", "1 0 0 rg 0 0 10 10 re f")]);
    assert_eq!((img.at(5, 5), img.at(15, 5)), (BLUE, WHITE));
    // Otro operador de color quita el mosaico.
    assert_eq!(draw(P, "/Pattern cs /P scn 1 0 0 rg 0 0 100 100 re f", &[tiling(20, "", CHECKS)]).at(15, 5), RED);
    // Transparencia dentro de la celda: cada orden con la suya.
    let glass = "/H gs 1 0 0 rg 0 0 20 10 re f 0 0 1 rg 0 0 10 20 re f";
    let img = draw(P, FILL, &[tiling(20, "", glass)]);
    assert_eq!((img.at(15, 5), img.at(5, 5), img.at(5, 15)), ([255, 128, 128], [128, 64, 191], [128, 128, 255]));
    // Opacidad en la figura: la celda entera es un objeto y se funde una vez.
    let solid = "1 0 0 rg 0 0 20 10 re f 0 0 1 rg 0 0 10 20 re f";
    let img = draw(P, &format!("/H gs {FILL}"), &[tiling(20, "", solid)]);
    assert_eq!((img.at(15, 5), img.at(5, 5), img.at(15, 15)), ([255, 128, 128], [128, 128, 255], WHITE));
    // Anidados: una celda mayor que la página pinta fondo y encima un mosaico con huecos.
    let inner = tiling(20, "", "1 0 0 rg 0 0 10 20 re f");
    let outer = stream(
        "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 1000 1000] /XStep 1000 /YStep 1000 /Resources << /Pattern << /Q 6 0 R >> >>",
        "0 0 1 rg 0 0 1000 1000 re f /Pattern cs /Q scn 0 0 1000 1000 re f",
    );
    let img = draw(P, FILL, &[outer, inner]);
    assert_eq!((img.at(5, 50), img.at(15, 50), img.at(85, 5)), (RED, BLUE, RED));
}

#[test]
fn tilings_as_a_texture() {
    // Un trazo pinta con la textura del periodo. Celda de 4 píxeles, mitad izquierda roja.
    let stripes = tiling(4, "", "1 0 0 rg 0 0 2 4 re f");
    let img = draw(P, "/Pattern CS /P SCN 20 w 0 50 m 100 50 l S", std::slice::from_ref(&stripes));
    assert_eq!(
        (img.at(0, 50), img.at(1, 50), img.at(2, 50), img.at(3, 50), img.at(41, 55), img.at(43, 45)),
        (RED, RED, WHITE, WHITE, RED, WHITE)
    );
    assert_eq!((img.at(1, 65), img.at(1, 35)), (WHITE, WHITE));
    // Muchas casillas: el relleno también. 2.500 celdas de 2 con cuatro figuras cada una.
    let four = "1 0 0 rg 0 0 1 1 re f 0 0 1 1 re f 0 0 1 1 re f 0 0 1 rg 1 1 1 1 re f";
    let img = draw(P, FILL, &[tiling(2, "", four)]);
    assert_eq!(
        (img.at(0, 0), img.at(1, 1), img.at(1, 0), img.at(98, 98), img.at(99, 99)),
        (RED, BLUE, WHITE, RED, BLUE)
    );
    // Por debajo del píxel: el color medio de la celda. Media celda roja opaca sobre blanco.
    let fine = stream(
        "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 0.5 0.5] /XStep 0.5 /YStep 0.5",
        "1 0 0 rg 0 0 0.25 0.5 re f",
    );
    let img = draw(P, FILL, &[fine]);
    assert_eq!((img.at(0, 0), img.at(50, 50), img.at(99, 99)), ([255, 128, 128], [255, 128, 128], [255, 128, 128]));
    // La textura lleva la transparencia de la celda y la figura pone la suya.
    let glass = tiling(4, "", "/H gs 1 0 0 rg 0 0 2 4 re f");
    let img = draw(P, "/H gs /Pattern CS /P SCN 20 w 0 50 m 100 50 l S", &[glass]);
    assert_eq!((img.at(1, 50), img.at(2, 50)), ([255, 191, 191], WHITE));
}

#[test]
fn distant_fills_share_the_period() {
    for cell in [
        "0 0 2 4 re f 999998 999996 2 4 re f",
        "999996 999996 4 4 re f",
        "0 0 m 2 0 l 2 4 l 0 4 l h f 999998 4 2 4 re f",
    ] {
        let tile = tiling(4, "/BBox [0 0 1000000 1000000]", &format!("1 0 0 rg {cell}"));
        let doc = pdf(&format!("/Resources << {P} >>"), FILL, &[tile]);
        assert!(draw_at(&doc, 1).0.as_chunks::<3>().0.iter().all(|&p| p == RED));
    }
    let dense = tiling(1, "/BBox [0 0 1000000 1000000] /XStep .001 /YStep .001", "0 0 1000000 1000000 re f");
    let doc = pdf(&format!("/Resources << {P} >>"), FILL, &[dense]);
    assert!(matches!(
        render(&doc, &doc.page(0).unwrap(), 100, 100, &Options::default()),
        Err(gr_base::Error::Limit(_))
    ));
}

#[test]
fn hostile_tilings_end_cleanly() {
    let cell = "1 0 0 rg 0 0 10 10 re f";
    for more in [
        "/XStep 0",
        "/YStep (x)",
        "/BBox [0 0 1]",
        "/Matrix [0 0 0 0 0 0]",
        "/Matrix [1 2 3]",
        "/BBox [20 20 0 0]",
        "/XStep 1e-9 /YStep 1e-9",
    ] {
        let doc = pdf(
            &format!("/Resources << {P} >>"),
            &format!("{FILL} /Pattern CS /P SCN 0 0 m 100 100 l S"),
            &[tiling(20, more, cell)],
        );
        // Con error o sin él, pero acaba.
        _ = render(&doc, &doc.page(0).unwrap(), 100, 100, &Options::default());
    }
    // Un mosaico que se rellena consigo mismo.
    let own = stream(
        &format!(
            "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 20 20] /XStep 20 /YStep 20 /Resources << {P} >>"
        ),
        &format!("{cell} {FILL}"),
    );
    assert_eq!(draw(P, FILL, &[own]).at(5, 5), RED);
    // Un nombre que no existe, o que no es un patrón, deja el color como estaba.
    assert_eq!(
        draw(
            "/Pattern << /P 5 0 R >>",
            "1 0 0 rg /Nada scn /P scn 0 0 100 100 re f",
            &["<< /PatternType 9 >>".to_string()]
        )
        .at(5, 5),
        RED
    );
}

/// Celda de 100 con dos mosaicos dentro: el `a` en la mitad izquierda, el `b` en la derecha, y un cuadro encima.
fn floor(matrix: &str, a: usize, b: usize, more: &str) -> String {
    stream(
        &format!(
            "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [-12 -70 88 30] /XStep 100 /YStep 100 /Matrix [{matrix}] \
             /Resources << /Pattern << /A {a} 0 R /B {b} 0 R >> >>"
        ),
        &format!("/Pattern cs /A scn -12 -70 50 100 re f /B scn 38 -70 50 100 re f {more}"),
    )
}

/// `n` pisos de dos patrones, cada uno con los dos del siguiente; abajo, rojo y azul lisos.
fn tower(n: usize, first: &str, a: &str, b: &str, more: &str) -> Vec<String> {
    let mut all = Vec::new();
    for i in 0..n {
        let next = 7 + 2 * i;
        for m in [a, b] {
            all.push(floor(if i == 0 { first } else { m }, next, next + 1, more));
        }
    }
    for color in ["1 0 0", "0 0 1"] {
        let dict = "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [-12 -70 88 30] /XStep 100 /YStep 100";
        all.push(stream(dict, &format!("{color} rg -12 -70 100 100 re f")));
    }
    all
}

#[test]
fn nested_tilings() {
    // Sin exigir que k = 2 dé los mismos bytes: aquí todo son medias.
    let draw = |all: &[String]| draw_at(&pdf(&format!("/Resources << {P} >>"), FILL, all), 1);
    let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 2);
    // Cada piso, diez veces menor y girado: 2^42 celdas. De lejos, la media de los dos colores de abajo.
    let (a, b) = ("0.09 -0.04 0.04 0.09 0 0", "0.08 0.06 -0.06 0.08 0 0");
    let img = draw(&tower(42, "1 0 0 1 0 0", a, b, ""));
    assert!((0..100).all(|i| near(img.at(i, i), [128, 0, 128])), "{:?}", img.at(50, 50));
    // Ampliado: en el centro de la celda enorme de los primeros pisos se ven los de más abajo.
    let zoom = &format!("{0} 0 0 {0} 50 50", 1e20); // en PDF no hay exponentes
    let flat = |c| draw(&tower(21, zoom, a, b, c)).at(97, 3);
    assert_eq!(flat("0 1 0 rg -12 -70 100 100 re f"), [0, 255, 0]);
    let img = draw(&tower(21, zoom, "0.1 0 0 0.1 0 0", "0.1 0 0 0.1 0 0", ""));
    assert_eq!((img.at(20, 50), img.at(60, 50), img.at(95, 50)), (BLUE, RED, BLUE));
    // Del mismo tamaño y todos a la vista, con dos hijos por piso: acaba, dibujado o con un error limpio.
    for m in ["1 0 0 1 0 0", "0.8 0.6 -0.6 0.8 0 0", "0.01 0 0 0.01 0 0"] {
        let doc = pdf(&format!("/Resources << {P} >>"), FILL, &tower(60, m, m, m, ""));
        _ = render(&doc, &doc.page(0).unwrap(), 100, 100, &Options::default());
    }
}

/// Un mosaico dentro de otro se mira en 16 × 16 puntos por píxel, y una celda que no llega a ocho, por su color medio.
#[test]
fn nested_tilings_by_points() {
    let nest = |cell: &str, inner: &str, dot: &str| {
        let inside = "/Resources << /Pattern << /P 6 0 R >> /ExtGState << /H << /ca 0.5 >> >> >>";
        let small = "/Resources << /Pattern << /P 7 0 R >> >> /Matrix [0.1 0 0 0.1 0 0]";
        let all = [
            tiling(20, inside, &format!("/Pattern cs /P scn 0 0 20 20 re f {cell}")),
            tiling(100, small, &format!("/Pattern cs /P scn 0 0 100 100 re f {inner}")),
            tiling(100, "/Resources << >> /Matrix [0.01 0 0 0.01 0 0]", dot),
        ];
        draw_at(&pdf(&format!("/Resources << {P} >>"), FILL, &all), 1)
    };
    let half = "1 0 0 rg 0 0 50 100 re f 0 0 1 rg 50 0 50 100 re f";
    // La raya de 4 centésimas de píxel pasa entre dos puntos; la de una décima, por dos de cada dieciséis.
    let img = nest("0 1 0 rg 5.48 0 0.04 20 re f 12.45 0 0.1 20 re f", "", half);
    assert_eq!((img.at(5, 50), img.at(12, 50), img.at(7, 50)), ([128, 0, 128], [112, 32, 112], [128, 0, 128]));
    // Un trazo, una curva y un recorte, también punto a punto y en su sitio.
    let img = nest("0 1 0 RG 4 w 2 2 16 16 re S q 6 6 4 8 re W n 1 0 0 rg 6 10 m 6 16 14 16 14 10 c f Q", "", half);
    assert_eq!((img.at(21, 30), img.at(27, 32), img.at(32, 32)), ([0, 255, 0], RED, [128, 0, 128]));
    // Con algo translúcido, como cualquier otro mosaico.
    let img = nest("/H gs 0 1 0 rg 0 0 10 20 re f", "", half);
    assert_eq!((img.at(5, 50), img.at(15, 50)), ([64, 128, 64], [128, 0, 128]));
}

/// Una celda de `side` llena con el mosaico del objeto `inner`, y `more` encima.
fn nest(inner: usize, side: f64, matrix: &str, res: &str, more: &str) -> String {
    stream(
        &format!(
            "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 {side} {side}] /XStep {side} /YStep {side} \
             /Matrix [{matrix}] /Resources << /Pattern << /P {inner} 0 R >> {res} >>"
        ),
        &format!("q /Pattern cs /P scn 0 0 {side} {side} re f Q {more}"),
    )
}

/// Lo que cabe entre dos puntos regulares no desaparece porque la celda mida un número justo de ellos.
#[test]
fn thin_things_in_aligned_cells_are_seen() {
    let white = tiling(100, "/Resources << >>", "1 g 0 0 100 100 re f");
    let draw = |outer: String, inner: String| {
        draw_at(&pdf(&format!("/Resources << {P} >>"), FILL, &[outer, inner, white.clone()]), 1)
    };
    let one = "1 0 0 1 0 0";
    // Una raya de cuatro centésimas en celdas de un cuarto y de un píxel. Con puntos regulares, toda la página blanca.
    for scale in [0.0025, 0.01] {
        let line = nest(6, 100.0, &format!("{scale} 0 0 {scale} 0 0"), "", "0 g 14 0 4 100 re f");
        let img = draw(line, nest(7, 100.0, one, "", ""));
        for (x, y) in [(0, 0), (50, 50), (99, 3)] {
            assert!((243..=247).contains(&img.at(x, y)[0]), "{scale}: {:?}", img.at(x, y));
        }
    }
    // Celdas de un píxel por una centésima, mitad negras: también a lo corto.
    let half = nest(7, 100.0, "0.01 0 0 0.000625 0 0", "", "0 g 0 0 100 50 re f");
    let img = draw(nest(6, 100.0, one, "", ""), half);
    assert!((126..=129).contains(&img.at(50, 50)[0]), "{:?}", img.at(50, 50));
}

/// El color medio de una celda es el del trozo que enseña de los mosaicos que no le caben, no el de ellos enteros.
#[test]
fn the_mean_of_a_cell_smaller_than_its_tiles() {
    let big = tiling(400, "/Resources << >>", "0 0 1 rg 0 0 400 400 re f 1 0 0 rg 0 0 100 100 re f");
    let all = [nest(6, 10.0, "1 0 0 1 0 0", "", ""), nest(7, 100.0, "0.001 0 0 0.001 0 0", "", ""), big];
    assert_eq!(draw_at(&pdf(&format!("/Resources << {P} >>"), FILL, &all), 1).at(50, 50), RED);
}

/// Una coordenada que no es un número se deja a los demás caminos.
#[test]
fn nested_tilings_without_a_number() {
    let big = format!("1{}", "0".repeat(200));
    let more = format!("0 1 0 rg {big} {big} -{big} -1{big} 9 9 cm 0 0 m {big} {big} l h f");
    let inner = tiling(100, "/Resources << >>", "1 0 0 rg 0 0 100 100 re f");
    let img =
        draw_at(&pdf(&format!("/Resources << {P} >>"), FILL, &[nest(6, 20.0, "1 0 0 1 0 0", "", &more), inner]), 1);
    assert_eq!(img.at(2, 2), RED);
}

/// Mirar una celda para dibujarla a puntos no deja nada a medias para cuando se dibuje de otra manera: los formularios
/// que repite llevan un mosaico dentro.
#[test]
fn nested_tilings_leave_nothing_behind() {
    let copies: String = (0..16).map(|i| format!("q .25 0 0 .25 {} {} cm /X Do Q ", i % 4 * 10, i / 4 * 10)).collect();
    let form = |next: usize, res: &str, content: &str| {
        let res = format!("/Resources << /XObject << /X {next} 0 R >> {res} >>");
        stream(&format!("/Type /XObject /Subtype /Form /BBox [0 0 40 40] {res}"), content)
    };
    let all = [
        nest(6, 40.0, "2.5 0 0 2.5 0 0", "/XObject << /X 7 0 R >>", "/X Do"),
        tiling(100, "/Resources << >>", "0 0 1 rg 0 0 100 100 re f"),
        form(8, "", &copies),
        form(9, "", &copies),
        form(10, "", &copies),
        form(10, "/Pattern << /P 11 0 R >> /ExtGState << /M << /BM /Multiply >> >>", FILL),
        tiling(100, "/Resources << >>", "1 0 0 rg 0 0 100 100 re f"),
    ];
    assert_eq!(draw_at(&pdf(&format!("/Resources << {P} >>"), FILL, &all), 1).at(50, 50), RED);
}

#[test]
fn tight_tiles_leave_no_seam() {
    let draw = |fig: &str, cell: String| {
        let content = format!("1 0 0 rg 0 0 100 100 re f /Pattern cs /P scn {fig} re f");
        draw_at(&pdf(&format!("/Resources << {P} >>"), &content, &[cell]), 1)
    };
    // Bordes a medio píxel, girados o no, en pocas casillas o en muchas: el fondo rojo no asoma por ninguno.
    for (side, m, fig) in [
        (80, "0.8 0.6 -0.6 0.8 50.3 20.7", "20 10 60 60"),
        (80, "1 0 0 1 40.5 30.5", "0 0 100 100"),
        (10, "1.03 0 0 1.03 0.4 0.3", "0 0 100 100"),
    ] {
        let whole = format!("0 0 1 rg 0 0 {side} {side} re f");
        let img = draw(fig, tiling(side, &format!("/Matrix [{m}]"), &whole));
        let odd = (0..10000).map(|i| img.at(i % 100, i / 100)).filter(|p| *p != BLUE && *p != RED).count();
        assert_eq!(odd, 0, "celda de {side} con {m}");
        // Lo que la celda deja sin pintar junto al borde sigue sin pintar.
        let gap = format!("0 0 1 rg 0 0 {} {side} re f", side - 4);
        let img = draw(fig, tiling(side, &format!("/Matrix [{m}]"), &gap));
        assert!((0..10000).any(|i| i % 100 > 30 && i % 100 < 70 && img.at(i % 100, 40) == RED), "{side} con {m}");
    }
}

#[test]
fn repeated_forms() {
    // Un sello: dibuja mucho más que su /BBox y hereda el color de quien lo invoca.
    let stamp = stream("/Type /XObject /Subtype /Form /BBox [0 0 10 10]", "-300 -300 600 600 re f");
    let x = "/XObject << /F 5 0 R >>";
    let content = "1 0 0 rg /F Do q 0 0 1 rg 1 0 0 1 50 50 cm /F Do Q 0 1 0 rg 1 0 0 1 70 20 cm /F Do";
    let img = draw(x, content, &[stamp]);
    assert_eq!(
        (img.at(5, 5), img.at(55, 55), img.at(75, 25), img.at(15, 5), img.at(45, 55)),
        (RED, BLUE, [0, 255, 0], WHITE, WHITE)
    );
    // Miles de usos con grupo propio y opacidad: cada uno en su sitio y fundido una vez.
    let glass = stream(&format!("/Type /XObject /Subtype /Form /BBox [0 0 1 1] {GROUP}"), "-300 -300 600 600 re f");
    let mut content = String::from("/H gs 1 0 0 rg ");
    for i in 0..2500 {
        content += &format!("q 1 0 0 1 {} {} cm /F Do Q ", i % 50 * 2, i / 50 * 2);
    }
    let img = draw(&format!("{x} {STATES}"), &content, &[glass]);
    let pink = [255, 128, 128];
    assert_eq!((img.at(0, 0), img.at(1, 0), img.at(98, 98), img.at(99, 99)), (pink, WHITE, pink, WHITE));
}

/// Un formulario en mitad de un texto translúcido no guarda como suyo el grupo de las letras de antes: a la tercera vez,
/// que es cuando sale de lo guardado, lo ponía en otras figuras.
#[test]
fn forms_inside_a_text_object() {
    let res =
        "/Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >> >> /XObject << /X 5 0 R /Y 6 0 R >>";
    let draw = |last: &str| {
        let content = format!(
            "/H gs 1 0 0 rg BT /F 40 Tf 10 60 Td (I) Tj 3 0 Td (I) Tj /X Do ET \
             BT /F 40 Tf 50 60 Td (I) Tj 3 0 Td (I) Tj /X Do ET \
             8 10 30 30 re f BT /F 40 Tf 10 10 Td (I) Tj {last} Do ET"
        );
        let leaf = || form("", "0 0 5 5 re f");
        draw_at(&pdf(&format!("/Resources << {STATES} {res} >>"), &content, &[leaf(), leaf()]), 4)
    };
    let (again, other) = (draw("/X"), draw("/Y"));
    assert!(again.0 == other.0);
    // Las letras de un mismo texto se tapan; una letra y el rectángulo de antes, no.
    assert_eq!(
        (again.at(17, 75), again.at(57, 75), again.at(15, 20)),
        ([255, 128, 128], [255, 128, 128], [255, 64, 64])
    );
}

/// `n` pisos: cada uno pone el siguiente en sus cuatro cuadrantes con el estado `gs`; abajo, `leaf`.
fn quadrants(n: usize, group: &str, gs: &str, leaf: &str) -> Vec<String> {
    let mut all = Vec::new();
    for i in 0..n {
        let kids: String =
            ["0 0", "50 0", "0 50", "50 50"].iter().map(|at| format!("q {gs} 0.5 0 0 0.5 {at} cm /F Do Q ")).collect();
        let dict = format!("/BBox [0 0 100 100] {group} /Resources << {STATES} /XObject << /F {} 0 R >> >>", 6 + i);
        all.push(stream(&format!("/Type /XObject /Subtype /Form {dict}"), &kids));
    }
    all.push(stream("/Type /XObject /Subtype /Form /BBox [0 0 100 100]", leaf));
    all
}

#[test]
fn nested_forms() {
    let draw = |content: &str, all: &[String]| {
        let doc = pdf(&format!("/Resources << {STATES} /XObject << /F 5 0 R >> >>"), content, all);
        let tape = interpret(&doc, &doc.page(0).unwrap(), 100, 100, &Budget::new(1 << 30, 1 << 30)).unwrap();
        (draw_at(&doc, 1), tape.orders.len())
    };
    let alone = "/Group << /S /Transparency /I true >>";
    let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 3);
    // 4^20 hojas con la mitad izquierda roja: la media, y una sola orden en la cinta.
    let (img, orders) = draw("/F Do", &quadrants(20, alone, "", "1 0 0 rg 0 0 50 100 re f"));
    assert!(near(img.at(33, 71), [255, 128, 128]) && orders == 1, "{:?} {orders}", img.at(33, 71));
    // La hoja no es un grupo: sus dos grises multiplicados se funden uno a uno, 0,5 · 0,5.
    let grey = "0.5 g 0 0 100 100 re f 0 0 100 100 re f";
    let (img, orders) = draw("/F Do", &quadrants(5, alone, "/M gs", grey));
    assert!(near(img.at(33, 71), [64, 64, 64]) && orders == 1, "{:?} {orders}", img.at(33, 71));
    // Un sombreado con un periodo por muestra de la textura (100 / 64): lo que se ve es su media.
    let mut all = quadrants(5, alone, "", "");
    let wave = "/Shading << /W << /ShadingType 1 /ColorSpace /DeviceGray /Domain [0 100 0 100] /Function 11 0 R >> >>";
    *all.last_mut().unwrap() = form(&format!("/Resources << {wave} >>"), "/W sh");
    all.push(stream("/FunctionType 4 /Domain [0 100 0 100] /Range [0 1]", "{ pop 230.4 mul cos 1 add 2 div }"));
    let img = draw("/F Do", &all).0;
    assert!(near(img.at(33, 71), [128; 3]), "{:?}", img.at(33, 71));
    // Sin aislar y con Multiply, el grupo depende de lo que tenga debajo: se ejecuta.
    let page = "0 1 1 rg 0 0 100 100 re f /F Do";
    let (img, orders) = draw(page, &quadrants(5, GROUP, "/M gs", "1 1 0 rg 0 0 100 100 re f"));
    // (1, 1) es interior a una celda de 3,125 px; en un borde se vería el antialias de las dos vecinas.
    assert!(near(img.at(1, 1), [0, 255, 0]) && orders == 1025, "{:?} {orders}", img.at(1, 1));
    // Pocas invocaciones: no compensa.
    assert_eq!(draw("/F Do", &quadrants(2, alone, "/M gs", grey)).1, 32);
    // Sesenta pisos de dos formularios, cada uno con los dos del siguiente, y un ciclo al final.
    let two: Vec<String> = (0..120)
        .map(|i| {
            let next = if i < 118 { 7 + i / 2 * 2 } else { 5 };
            let dict = format!("/BBox [0 0 100 100] /Resources << /XObject << /A {next} 0 R /B {} 0 R >> >>", next + 1);
            let content = "1 0 0 rg 0 0 9 9 re f q 0.9 0.1 -0.1 0.9 3 3 cm /A Do Q /B Do";
            stream(&format!("/Type /XObject /Subtype /Form {dict}"), content)
        })
        .collect();
    assert_eq!(draw("/F Do", &two).0.at(4, 4), RED);
}

#[test]
fn knockout_stencil_holes() {
    let doc = pdf(
        "/Group << /S /Transparency /I true /K true >>",
        "1 0 0 rg 0 0 100 100 re f 0 g 100 0 0 100 0 0 cm BI /W 2 /H 1 /IM true /F /AHx ID 40> EI",
        &[],
    );
    let img = draw_at(&doc, 1);
    assert_eq!((img.at(5, 50), img.at(95, 50)), ([0; 3], RED));
}

/// Miles de casillas translúcidas van con una textura: en un grupo knockout quitan lo de debajo igual que una.
#[test]
fn knockout_translucent_pattern() {
    let cell = stream(
        "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 1 1] /XStep 1 /YStep 1 \
         /Resources << /ExtGState << /A << /ca .5 >> >> >>",
        "/A gs 0 0 1 rg 0 0 1 1 re f",
    );
    let group = form(
        "/Group << /S /Transparency /K true >> /Resources << /Pattern << /P 6 0 R >> >>",
        "0 1 0 rg 0 0 100 100 re f /Pattern cs /P scn 0 0 100 100 re f",
    );
    let img = draw("/XObject << /K 5 0 R >>", "1 0 0 rg 0 0 100 100 re f /K Do", &[group, cell]);
    let [r, g, b] = img.at(50, 50);
    assert!(r.abs_diff(128) < 2 && g < 2 && b.abs_diff(128) < 2, "{r} {g} {b}");
}

/// Y da lo mismo que su color con la misma opacidad, se pinte lo que se pinte con él.
#[test]
fn knockout_pattern_matches_its_ink() {
    let ink = "/H gs 0 0 1 rg 0 0 1 RG";
    let stencil = "q 60 0 0 60 20 20 cm BI /W 2 /H 2 /IM true /BPC 1 /F /AHx ID 4080> EI Q";
    let mask = stream("/Subtype /Image /Width 2 /Height 2 /ImageMask true /BitsPerComponent 1", "\x40\x40");
    let square = "20.4 20.4 60.3 60.3 re f";
    for (side, figure, subgroup) in [
        (1.0, stencil, false),
        (30.0, stencil, false),
        (1.0, "q 60 0 0 60 20 20 cm /S Do Q", false),
        (1.0, "BT /F 9 Tf 25 50 Td (HMHMHM) Tj ET", false),
        (1.0, "BT /F 60 Tf 5 20 Td (HM) Tj ET", false),
        (1.0, "4 w BT 1 Tr /F 60 Tf 5 20 Td (HM) Tj ET", false),
        (7.3, "0 0 100 100 re f", false),
        (1.0, square, false),
        (1.0, square, true),
    ] {
        let cell = stream(
            &format!(
                "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 {side} {side}] /XStep {side} /YStep {side} \
                 /Resources << {STATES} >>"
            ),
            &format!("{ink} 0 0 {side} {side} re f"),
        );
        let page = |color: &str| {
            let res = format!(
                "/Resources << {STATES} /Pattern << /P 6 0 R >> /XObject << /G 7 0 R /S 8 0 R >> \
                 /Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >>"
            );
            let inner = format!("{color} {figure}");
            let last = if subgroup { "/G Do" } else { &inner };
            let knockout =
                form(&format!("/Group << /S /Transparency /K true >> {res}"), &format!("0 1 0 rg {square} {last}"));
            let group = form(&format!("{GROUP} {res}"), &inner);
            let doc = pdf(
                "/Resources << /XObject << /K 5 0 R >> >>",
                "1 0 0 rg 0 0 100 100 re f /K Do",
                &[knockout, cell.clone(), group, mask.clone()],
            );
            render(&doc, &doc.page(0).unwrap(), 100, 100, &Options { k: None }).unwrap()
        };
        let (tiled, plain) = (page("/Pattern cs /P scn /Pattern CS /P SCN"), page(ink));
        let worst = tiled.iter().zip(&plain).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(worst <= 2, "{worst}: {side} {figure} {subgroup}");
    }
}

/// Las formas de los mosaicos no quitan el sitio a las pinturas: caben seis de 32 MB, y la página sale.
#[test]
fn knockout_shapes_have_their_own_memory() {
    let mut objs = vec![String::new()];
    let (mut names, mut content) = (String::new(), String::from("[90 10] 0 d 100 w "));
    for i in 0..6 {
        names += &format!("/P{i} {} 0 R ", i + 6);
        content += &format!("/Pattern CS /P{i} SCN 0 50 m 100 50 l S ");
        objs.push(tiling(70, "", "/H gs 0 0 1 rg 0 0 40 70 re f"));
    }
    objs[0] = form(&format!("/Group << /S /Transparency /K true >> /Resources << /Pattern << {names} >> >>"), &content);
    draw_at(&pdf("/Resources << /XObject << /K 5 0 R >> >>", "/K Do", &objs), 1);
}

/// Que un mosaico opaco no necesita otra forma se averigua una vez, no en cada uso.
#[test]
fn knockout_opaque_pattern_is_read_once() {
    let cell = stream(
        "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 5 5] /XStep 5 /YStep 5 /Matrix [.8 .6 -.6 .8 0 0]",
        &("0 0 5 5 re f ".to_string() + &"q Q ".repeat(20000)),
    );
    let group = form(
        "/Group << /S /Transparency /K true >> /Resources << /Pattern << /P 6 0 R >> >>",
        "/Pattern cs /P scn 0 0 40 40 re f",
    );
    let work = |uses: usize| {
        let content: String = (0..uses).map(|i| format!("q 1 0 0 1 {i} 0 cm /K Do Q ")).collect();
        let doc = pdf("/Resources << /XObject << /K 5 0 R >> >>", &content, &[group.clone(), cell.clone()]);
        let budget = Budget::new(1 << 30, 1 << 30);
        interpret(&doc, &doc.page(0).unwrap(), 100, 100, &budget).unwrap();
        budget.used().1
    };
    let (one, many) = (work(1), work(20));
    assert!(many < 2 * one, "{one} {many}");
}

/// Rayas más finas que un píxel, multiplicadas por sí mismas cientos de veces: cada punto es raya o no lo es, y la
/// media sigue siendo gris. Fundiendo medias saldría negro.
#[test]
fn repeated_groups_blend_by_points() {
    let mode = "/ExtGState << /M << /BM /Multiply >> >>";
    let group = |child: usize, content: &str| {
        let dict =
            format!("/Group << /S /Transparency /I true >> /Resources << {mode} /XObject << /F {child} 0 R >> >>");
        form(&dict, content)
    };
    let many = "/F Do ".repeat(20);
    let bars: String = (0..100).map(|i| format!("{i} 0 .5 100 re ")).collect();
    let objs = [
        group(6, &format!("/M gs .5 0 0 .5 0 0 cm {many}")),
        group(7, &format!("/M gs {many}")),
        group(7, &format!("0 g {bars} f")),
    ];
    let doc = pdf("/Resources << /XObject << /F 5 0 R >> >>", "/F Do", &objs);
    let img = draw_at(&doc, 1);
    for (x, y) in [(10, 10), (20, 35), (37, 21)] {
        assert!(img.at(x, y).iter().all(|v| v.abs_diff(128) < 16), "{:?}", img.at(x, y));
    }
    // Muchas copias pequeñas no van a puntos: cada una pagaría sus texturas y se perdería la página.
    let doc = pdf("/Resources << /XObject << /F 5 0 R >> >>", &"q .2 0 0 .2 0 0 cm /F Do Q ".repeat(300), &objs);
    interpret(&doc, &doc.page(0).unwrap(), 100, 100, &Budget::new(1 << 30, 1 << 30)).unwrap();
}

#[test]
fn nested_form_ink_bounds() {
    let mut all = quadrants(4, "", "", "0 0 1 1 re f");
    // Todas las copias en el mismo sitio. La caja de las órdenes debe ceñirse a la tinta.
    for obj in &mut all {
        for at in ["50 0", "0 50", "50 50"] {
            *obj = obj.replace(&format!(" {at} cm"), " 0 0 cm");
        }
    }
    let doc = pdf("/Resources << /XObject << /F 5 0 R >> >>", "/F Do", &all);
    let tape = interpret(&doc, &doc.page(0).unwrap(), 100, 100, &Budget::new(1 << 30, 1 << 30)).unwrap();
    assert_eq!(tape.orders.len(), 1);
    assert!(tape.orders[0].path.bounds().x1 < 10.);
}

#[test]
fn nested_form_can_clear_inherited_mask() {
    let mut all = quadrants(4, "", "", "");
    all[4] = form(
        "/Resources << /ExtGState << /N << /SMask /None >> >> >>",
        "q /N gs 1 0 0 rg 0 0 50 100 re f Q 0 0 50 100 re f 50 0 50 100 re f",
    );
    all.push(form(GROUP, ""));
    let doc = pdf(
        "/Resources << /XObject << /F 5 0 R >> /ExtGState << /S << /SMask << /S /Alpha /G 10 0 R >> >> >> >>",
        "/S gs /F Do",
        &all,
    );
    let img = draw_at(&doc, 1);
    assert_eq!((img.at(1, 50), img.at(4, 50)), (RED, WHITE));
}

#[test]
fn nested_form_inherits_space_and_mask() {
    let mut all = quadrants(4, "", "", ".5 scn 0 0 100 100 re f");
    all.push(form(GROUP, ""));
    let res = "/Resources << /XObject << /F 5 0 R >>
        /ExtGState << /M << /SMask << /S /Alpha /G 10 0 R >> >> >>
        /ColorSpace << /Spot [/Separation /Red /DeviceRGB
        << /FunctionType 2 /Domain [0 1] /C0 [0 0 0] /C1 [1 0 0] /N 1 >>] >> >>";
    for (state, expected) in [("/M gs", WHITE), ("/Spot cs 0 scn", [128, 0, 0])] {
        let doc = pdf(res, &format!(".5 0 0 .5 0 0 cm 0 g /F Do 1 0 0 1 100 0 cm {state} /F Do"), &all);
        let img = draw_at(&doc, 1);
        assert!(img.at(20, 20)[1].abs_diff(128) <= 1);
        assert!(img.at(70, 20).iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1), "{state} {:?}", img.at(70, 20));
    }
}

#[test]
fn large_period_dashed_stroke() {
    let tile = tiling(100, "/XStep 32767 /YStep 32767", "1 0 0 rg 70 0 2 100 re f");
    let doc = pdf(
        "/Resources << /Pattern << /P 5 0 R >> >>",
        "/Pattern CS /P SCN [90 10] 0 d 10 w q 0 0 40 100 re W n 0 20 m 100 20 l S Q 0 50 m 100 50 l S",
        &[tile],
    );
    let img = draw_at(&doc, 1);
    assert_eq!((img.at(70, 50), img.at(72, 50), img.at(70, 20)), (RED, WHITE, WHITE));
}

#[test]
fn codec_limit_keeps_page() {
    let img = stream(
        "/Subtype /Image /Width 50000 /Height 50000 /ColorSpace /DeviceGray /BitsPerComponent 1
        /Filter /CCITTFaxDecode /DecodeParms << /Columns 50000 /K -1 >>",
        "x",
    );
    let page = draw("/XObject << /I 5 0 R >>", "/I Do 1 0 0 rg 0 0 10 10 re f", &[img]);
    assert_eq!(page.at(5, 5), RED);
}

#[test]
fn refinement_reuses_soft_mask() {
    let doc = pdf(
        &format!("/Resources << {SHADE} /ExtGState << /M << /SMask << /S /Alpha /G 5 0 R >> >> >> >>"),
        &format!("/M gs {SHADED} 0 0 50.5 100 re f 50.5 0 49.5 100 re f"),
        &[form(GROUP, "0 0 100 100 re f")],
    );
    let budget = Budget::new(1 << 30, 1 << 30);
    let mut tape = interpret(&doc, &doc.page(0).unwrap(), 100, 100, &budget).unwrap();
    tape.fine = false;
    tape.replay(100, 100, 1, &budget).unwrap();
    let work = budget.used().1;
    tape.fine = true;
    let pixels = tape.replay(100, 100, 1, &Budget::new(1 << 30, work)).unwrap();
    assert_eq!(Image(pixels).at(50, 50), [0; 3]);
}

#[test]
fn masked_inline_stencil_pattern() {
    let doc = pdf(
        "/Resources << /ExtGState << /M << /SMask << /S /Alpha /G 5 0 R >> >> >> /Pattern << /P 6 0 R >> >>",
        "/M gs /Pattern cs /P scn 100 0 0 100 0 0 cm BI /W 1 /H 1 /IM true /F /AHx ID 00> EI",
        &[form(GROUP, "0 0 50 100 re f"), tiling(20, "", "1 0 0 rg 0 0 20 20 re f")],
    );
    let img = draw_at(&doc, 1);
    assert_eq!((img.at(25, 50), img.at(75, 50)), (RED, WHITE));
}

#[test]
fn fax_filter_dimensions() {
    // Dos filas de 16 bits, con grupos de cuatro negros y cuatro blancos alternados.
    for rows in [1, 4] {
        let image = stream(
            &format!(
                "/Subtype /Image /Width 12 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 1
                /Filter [/ASCIIHexDecode /CCITTFaxDecode] /DecodeParms [null << /Columns 16 /Rows {rows} /K -1 >>]"
            ),
            "26acdb9b66d8008008>",
        );
        let doc = pdf("/Resources << /XObject << /I 5 0 R >> >>", "96 0 0 100 0 0 cm /I Do", &[image]);
        let img = draw_at(&doc, 1);
        assert_eq!((img.at(28, 75), img.at(28, 25)), ([0; 3], WHITE));
    }
}

#[test]
fn tall_image_pays_per_row() {
    let img = stream("/Subtype /Image /Width 1 /Height 10000 /ColorSpace /DeviceGray /BitsPerComponent 8", "a");
    let doc = pdf("/Resources << /XObject << /I 5 0 R >> >>", "10 0 0 10 0 0 cm /I Do", &[img]);
    let budget = Budget::new(1 << 30, 1 << 30);
    interpret(&doc, &doc.page(0).unwrap(), 100, 100, &budget).unwrap();
    assert!(budget.used().1 >= 80_000);
}

#[test]
fn small_blended_cells_keep_the_backdrop() {
    let tile = tiling(1, "", "/M gs 1 1 0 rg 0 0 1 1 re f");
    let doc = pdf(&format!("/Resources << {P} >>"), &format!("0 1 1 rg 0 0 100 100 re f {FILL}"), &[tile]);
    assert_eq!(draw_at(&doc, 1).at(30, 30), [0, 255, 0]);
    // Ni repetir billones de veces ni multiplicar el trabajo de un mosaico interior.
    for more in ["/XStep .001 /YStep .001 /BBox [0 0 .001 .001]", "/Matrix [.001 0 0 .001 0 0]"] {
        let doc = pdf(&format!("/Resources << {P} >>"), FILL, &[tiling(1, more, "/M gs 1 0 0 rg 0 0 1 1 re f")]);
        assert_eq!(draw_at(&doc, 1).at(50, 50), RED);
    }
}

/// Casillas que no caen en píxeles enteros, pocas o muchísimas: ni costuras ni fondo perdido.
#[test]
fn many_blended_cells_leave_no_seams() {
    for step in [".78125", "1.3", "3.7", "7.3", ".05"] {
        let cell = stream(
            &format!(
                "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 {step} {step}] /XStep {step} /YStep {step}
                 /Resources << /ExtGState << /M << /BM /Multiply >> >> >>"
            ),
            &format!("/M gs 0 1 1 rg 0 0 {step} {step} re f"),
        );
        let p =
            draw("/Pattern << /P 5 0 R >>", "1 1 0 rg 0 0 100 100 re f /Pattern cs /P scn 10 10 80 80 re f", &[cell]);
        assert!((11..89).all(|x| p.at(x, 50) == [0, 255, 0]), "{step}");
        assert_eq!(p.at(5, 50), [255, 255, 0]);
    }
    // Lo mismo si la que funde es la de un mosaico de dentro, y la de fuera no dice nada.
    let more = "/Resources << /ExtGState << /M << /BM /Multiply >> >> >>";
    for side in [10, 40] {
        let outer =
            format!("/BBox [0 0 {side} {side}] /XStep {side} /YStep {side} /Resources << /Pattern << /P 6 0 R >> >>");
        let cells = [tiling(1, &outer, FILL), tiling(1, more, "/M gs 0 1 1 rg 0 0 1 1 re f")];
        let p = draw("/Pattern << /P 5 0 R >>", &format!("1 1 0 rg 0 0 100 100 re f {FILL}"), &cells);
        assert!((0..100).all(|x| p.at(x, 50) == [0, 255, 0]), "{side}");
    }
}

#[test]
fn shifted_pattern_blends_with_page() {
    for matrix in ["1 0 0 1 .5 .5", "0 1 -1 .1 0 0"] {
        let tile = tiling(20, &format!("/Matrix [{matrix}]"), "/M gs 1 1 0 rg 0 0 20 20 re f");
        let doc = pdf(
            "/Resources << /Pattern << /P 5 0 R >> >>",
            "0 1 1 rg 0 0 100 100 re f /Pattern cs /P scn 0 0 100 100 re f",
            &[tile],
        );
        assert_eq!(draw_at(&doc, 1).at(10, 10), [0, 255, 0]);
    }
}

#[test]
fn hairline_in_pattern_texture() {
    let tile = tiling(20, "", "0 w 0 10.5 m 20 10.5 l S");
    let doc = pdf(
        "/Resources << /Pattern << /P 5 0 R >> >>",
        "/Pattern CS /P SCN [90 10] 0 d 20 w 0 10 m 100 10 l S",
        &[tile],
    );
    let img = draw_at(&doc, 1);
    assert!(img.at(10, 10)[0] < 16);
    assert!(img.at(10, 11)[0] > 240);
}

#[test]
fn thin_clips_keep_exact_coverage() {
    // Una tira entre columnas de muestras, con y sin recortes descendientes.
    for n in [2, 9] {
        let mut content = String::from("20.07 0 .1 100 re W n 1 g 0 0 100 100 re f 0 g ");
        for i in 1..n {
            content += &format!("{i} 0 80 100 re W n 0 0 100 100 re f ");
        }
        let doc = pdf("", &content, &[]);
        let img = Image(render(&doc, &doc.page(0).unwrap(), 100, 100, &Options { k: None }).unwrap());
        assert!(img.at(20, 50)[0].abs_diff(230) <= 1);
    }
}

#[test]
fn thin_stripes_are_unbiased() {
    // De cada dos tiras de 1/16, una toca la rejilla y otra cae en el hueco.
    for (n, expected) in [(2, 223), (16, 0)] {
        let mut content = format!("{SHADED} ");
        for i in 0..n {
            let y = 10.02 + i as f64 / 16.;
            content += &format!("0 {y} 100 .0625 re f ");
        }
        let doc = pdf(&format!("/Resources << {SHADE} >>"), &content, &[]);
        let img = Image(render(&doc, &doc.page(0).unwrap(), 100, 100, &Options { k: None }).unwrap());
        assert_eq!(img.at(20, 10), [expected; 3]);
    }
}

#[test]
fn a_line_drawn_twice_keeps_its_ink() {
    // 0,3 píxeles de alto repartidos entre dos filas, y la misma tabla con la línea en las dos casillas.
    let line = "0 10.76 100 .3 re f ";
    let ink = |content: &str| {
        let doc = pdf("", content, &[]);
        let img = Image(render(&doc, &doc.page(0).unwrap(), 100, 100, &Options { k: None }).unwrap());
        [11, 10].map(|y| 255 - img.at(20, y)[0])
    };
    assert_eq!(ink(line), [15, 61]);
    let (twice, thrice) = (ink(&line.repeat(2)), ink(&line.repeat(3)));
    assert!(twice[0] >= 15 && twice[1] >= 100, "{twice:?}");
    assert!(thrice[0] > twice[0] && thrice[1] > twice[1], "{thrice:?}");
}

/// Lo que se parece a una raya repetida y no lo es: sale como si la otra no estuviera.
#[test]
fn only_what_shows_is_a_repeated_line() {
    let ink = |content: &str, x: usize, y: usize| {
        let doc = pdf(&format!("/Resources << {SHADE} >>"), content, &[]);
        255 - Image(render(&doc, &doc.page(0).unwrap(), 100, 100, &Options { k: None }).unwrap()).at(x, y)[0]
    };
    // La primera no se ve en (60, 70): cae fuera de su recorte. La otra va recortada por su propia figura.
    let clipped = "q 20 10 60 60.5 re W n 20 10 60 60.5 re f Q ";
    let hidden = format!("q 0 0 m 100 0 l 0 100 l h W n 20 10 60 60.5 re f Q {clipped}");
    assert_eq!(ink(&hidden, 60, 70), ink(clipped, 60, 70));
    // Dos trazados que repiten una raya y se reparten otra fila por mitades.
    let halves = format!("{SHADED} 0 10 100 .5 re 0 20.25 100 .5 re f 0 10.5 100 .5 re 0 20.25 100 .5 re f");
    assert_eq!(ink(&halves, 40, 10), 255);
    // La primera queda tapada por el blanco, y la última es la vecina de la segunda.
    let line = format!("{SHADED} 20 10.5 40 10 re f ");
    assert_eq!(ink(&format!("{line}1 g 20 5 40 20 re f {line}20 5 40 5.5 re f"), 40, 10), 255);
    // Con guiones también se repite.
    let dashed = "[3 3] 0 d .3 w 0 11 m 100 11 l S ";
    assert!(ink(&dashed.repeat(2), 1, 10) as u32 * 10 > ink(dashed, 1, 10) as u32 * 16);
}

#[test]
fn nested_clip_edge_in_knockout() {
    let mut content = String::from("1 0 0 rg 0 0 100 100 re f 0 g ");
    for i in 1..=8 {
        content += &format!("10.5 0 {} 100 re W n 0 0 100 100 re f ", 90 - i);
    }
    let doc = pdf("/Group << /S /Transparency /I true /K true >>", &content, &[]);
    let img = draw_at(&doc, 1);
    assert_eq!(img.at(10, 50), [128, 0, 0]);
}

/// `floors` pisos de `wide` máscaras suaves, cada una con las del piso de abajo dentro, y la página las pone todas de abajo arriba.
fn mask_tower(floors: usize, wide: usize) -> Result<Vec<u8>, gr_base::Error> {
    let gs = |floor: usize, i: usize| 5 + 2 * (floor * wide + i);
    let names = |floor: usize| (0..wide).map(|i| format!("/M{floor}x{i} {} 0 R ", gs(floor, i))).collect::<String>();
    let used = |floor: usize| (0..wide).map(|i| format!("/M{floor}x{i} gs 0 0 90 90 re f ")).collect::<String>();
    let mut extra = Vec::new();
    for floor in 0..floors {
        let (inner, content) = if floor > 0 { (names(floor - 1), used(floor - 1)) } else { Default::default() };
        for i in 0..wide {
            extra.push(format!("<< /SMask << /S /Alpha /G {} 0 R >> >>", gs(floor, i) + 1));
            let dict = format!("{GROUP} /Resources << /ExtGState << {inner} >> >>");
            extra.push(form(&dict, &(content.clone() + "0 0 80 80 re f")));
        }
    }
    let all: String = (0..floors).map(names).collect();
    let content: String = (0..floors).map(used).collect();
    let doc = pdf(&format!("/Resources << /ExtGState << {all} >> >>"), &content, &extra);
    render(&doc, &doc.page(0).unwrap(), 100, 100, &Options { k: Some(1) })
}

/// Las de la caché también cuentan: ni una cadena de mil agota la pila, ni veintiocho pisos de dos se preparan 2^28 veces.
#[test]
fn cached_masks_count_as_nested() {
    assert!(mask_tower(20, 1).is_ok());
    assert!(mask_tower(6, 2).is_ok());
    assert!(matches!(mask_tower(1000, 1), Err(gr_base::Error::Limit(_))));
    assert!(matches!(mask_tower(28, 2), Err(gr_base::Error::Limit(_))));
}
