//! Páginas de 100 × 100 puntos a 100 píxeles: un punto, un píxel, y las cuentas salen exactas.
use gr_base::Error;
use gr_doc::Doc;
use gr_render::{Options, page_size, render};

const RED: [u8; 3] = [255, 0, 0];
const BLACK: [u8; 3] = [0, 0, 0];

/// PDF de una página. `page` son sus atributos; `extra`, más objetos, numerados desde 5.
fn pdf(page: &str, content: &str, extra: &[&str]) -> Doc {
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!("<< /Type /Page /Parent 2 0 R /Contents 4 0 R {page} >>"),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
    ];
    objs.extend(extra.iter().map(|s| s.to_string()));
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

fn form(dict: &str, content: &str) -> String {
    format!("<< /Type /XObject /Subtype /Form {dict} /Length {} >>\nstream\n{content}\nendstream", content.len())
}

struct Image {
    w: usize,
    px: Vec<u8>,
}

impl Image {
    fn at(&self, x: usize, y: usize) -> [u8; 3] {
        self.px[(y * self.w + x) * 3..][..3].try_into().unwrap()
    }

    /// Caja (x0, y0, x1, y1) y número de píxeles de un color; las cajas, con `y` hacia abajo.
    fn find(&self, color: [u8; 3]) -> (usize, usize, usize, usize, usize) {
        let (mut b, mut n) = ((usize::MAX, usize::MAX, 0, 0), 0);
        for (i, p) in self.px.chunks(3).enumerate() {
            if p == color {
                let (x, y) = (i % self.w, i / self.w);
                b = (b.0.min(x), b.1.min(y), b.2.max(x + 1), b.3.max(y + 1));
                n += 1;
            }
        }
        (b.0, b.1, b.2, b.3, n)
    }
}

fn draw_at(doc: &Doc, w: usize, h: usize, k: usize) -> Result<Image, Error> {
    let page = doc.page(0)?;
    render(doc, &page, w, h, &Options { k: Some(k) }).map(|px| Image { w, px })
}

/// Página de 100 × 100 con `content`, a escala 1. Además comprueba que a `k` = 2 y 4 sale lo mismo: todo lo
/// que se dibuja con esta función cae en fronteras de píxel o cubre píxeles a medias sin solaparse.
fn draw(resources: &str, content: &str, extra: &[&str]) -> Image {
    let doc = pdf(&format!("/MediaBox [0 0 100 100] /Resources << {resources} >>"), content, extra);
    let img = draw_at(&doc, 100, 100, 1).unwrap();
    for k in [2, 4] {
        assert!(draw_at(&doc, 100, 100, k).unwrap().px == img.px, "k = {k} no coincide: {content}");
    }
    img
}

#[test]
fn cm_in_both_orders() {
    // Traslación y después escala: el rectángulo de 5 se dobla y luego se desplaza.
    let img = draw("", "1 0 0 rg 1 0 0 1 10 20 cm 2 0 0 2 0 0 cm 0 0 5 5 re f", &[]);
    assert_eq!(img.find(RED), (10, 70, 20, 80, 100));
    // Escala y después traslación: el desplazamiento también se dobla.
    let img = draw("", "1 0 0 rg 2 0 0 2 0 0 cm 1 0 0 1 10 20 cm 0 0 5 5 re f", &[]);
    assert_eq!(img.find(RED), (20, 50, 30, 60, 100));
    // Una matriz que desborda o no es finita se ignora.
    let img = draw("", "1 0 0 rg 1e308 0 0 1e308 0 0 cm 1e308 0 0 1 0 0 cm 0 0 0 0 0 0 cm 0 0 5 5 re f", &[]);
    assert_eq!(img.find(RED).4, 0);
}

#[test]
fn state_stack_and_device_colors() {
    let img = draw(
        "",
        "q 1 0 0 rg 0 0 10 10 re f Q 20 0 10 10 re f Q Q 0.5 g 40 0 10 10 re f 0 1 1 0 k 60 0 10 10 re f",
        &[],
    );
    assert_eq!(img.find(RED), (0, 90, 10, 100, 100));
    assert!(matches!(img.at(65, 95), [200..=255, 0..60, 0..60])); // el rojo de imprenta no es (255, 0, 0)
    assert_eq!(img.find(BLACK), (20, 90, 30, 100, 100)); // Q devuelve el negro inicial
    assert_eq!(img.at(45, 95), [128, 128, 128]);
    // cs/sc/scn y sus variantes de trazo, con operandos de sobra o de menos.
    let img =
        draw("", "/DeviceRGB cs 9 9 1 0 0 sc 0 0 10 10 re f /DeviceGray CS 0.5 SCN 4 w 0 50 m 100 50 l S 1 sc", &[]);
    assert_eq!(img.find(RED).4, 100);
    assert_eq!(img.find([128, 128, 128]), (0, 48, 100, 52, 400));
    // 100.000 `q` sin cerrar y `Q` de más: nada se rompe.
    let img = draw("", &format!("{} 1 0 0 rg 0 0 10 10 re f {}", "q ".repeat(100_000), "Q ".repeat(100_100)), &[]);
    assert_eq!(img.find(RED).4, 100);
}

#[test]
fn paths_and_fill_rules() {
    // Dos cuadrados concéntricos en el mismo sentido: con f se pinta todo; con f*, el anillo.
    let squares = "1 0 0 rg 10 10 m 50 10 l 50 50 l 10 50 l h 20 20 m 40 20 l 40 40 l 20 40 l h";
    assert_eq!(draw("", &format!("{squares} f"), &[]).find(RED), (10, 50, 50, 90, 1600));
    assert_eq!(draw("", &format!("{squares} f*"), &[]).find(RED), (10, 50, 50, 90, 1200));
    // Sin cerrar, el relleno cierra solo; `n` no pinta; `l` sin punto actual se ignora.
    assert_eq!(draw("", "1 0 0 rg 5 5 l 10 10 m 50 10 l 50 50 l 10 50 l f 60 60 30 30 re n", &[]).find(RED).4, 1600);
    // Curvas: un círculo de radio 40 con c, v e y. Área πr² con un error menor que el perímetro en píxeles.
    let k = 22.09139;
    let circle = format!(
        "0 0 0 rg 90 50 m 90 {a} {a} 90 50 90 c {b} 90 10 {a} 10 50 c 10 {b} {b} 10 50 10 c {a} 10 90 {b} 90 50 c f",
        a = 50.0 + k,
        b = 50.0 - k
    );
    let doc = pdf("/MediaBox [0 0 100 100]", &circle, &[]);
    let img = draw_at(&doc, 100, 100, 1).unwrap();
    let ink: f64 = img.px.chunks(3).map(|p| 1.0 - p[0] as f64 / 255.0).sum();
    assert!((ink - std::f64::consts::PI * 1600.0).abs() < 2.0, "{ink}");
    assert_eq!((img.at(50, 50), img.at(3, 3)), (BLACK, [255; 3]));
    let img = draw("", "1 0 0 rg 10 10 m 10 10 50 10 v 50 50 50 50 y 10 50 l f", &[]);
    assert_eq!(img.find(RED).4, 1600);
}

#[test]
fn strokes_and_dashes() {
    let img = draw("", "4 w 10 50 m 90 50 l S", &[]);
    assert_eq!(img.find(BLACK), (10, 48, 90, 52, 320));
    // Remate cuadrado, y `s` que cierra: un marco de 20 × 20 con trazo de 2.
    assert_eq!(draw("", "2 J 4 w 10 50 m 90 50 l S", &[]).find(BLACK), (8, 48, 92, 52, 336));
    assert_eq!(draw("", "2 w 20 20 m 40 20 l 40 40 l 20 40 l s", &[]).find(BLACK), (19, 59, 41, 81, 22 * 22 - 18 * 18));
    // Guiones de 5 y huecos de 5 con fase 5: empieza por el hueco.
    let img = draw("", "[5] 5 d 2 w 0 50 m 100 50 l S", &[]);
    assert_eq!(img.find(BLACK), (5, 49, 100, 51, 100));
    // B: relleno y trazo; el trazo queda encima y la CTM deforma su grosor.
    let img = draw("", "1 0 0 rg 0 0 1 RG 1 0 0 2 0 0 cm 2 w 20 10 20 10 re B", &[]);
    assert_eq!(img.find([0, 0, 255]), (19, 58, 41, 82, 22 * 24 - 18 * 16));
    assert_eq!(img.find(RED), (21, 62, 39, 78, 18 * 16));
    // Grosor 0: un píxel. Patrones de guiones imposibles: línea continua.
    assert_eq!(draw("", "0 w 10 50.5 m 90 50.5 l S", &[]).find(BLACK), (10, 49, 90, 50, 80));
    assert_eq!(draw("", "[0 0] 0 d [-1 2] 0 d [(x)] 0 d 2 w 10 50 m 90 50 l S", &[]).find(BLACK).4, 160);
    // Guiones mucho menores que el píxel: media tinta, no ochenta mil piezas ni un error por demasiadas.
    let doc = pdf("/MediaBox [0 0 100 100]", "[0.001] 0 d 4 w 10 50 m 90 50 l S", &[]);
    let v = draw_at(&doc, 100, 100, 1).unwrap().at(50, 50)[0];
    assert!((120..=135).contains(&v), "{v}");
}

#[test]
fn clipping() {
    let img = draw("", "10 10 30 30 re W n 1 0 0 rg 0 0 100 100 re f", &[]);
    assert_eq!(img.find(RED), (10, 60, 40, 90, 900));
    // Par-impar: el recorte es un anillo. Y el recorte se interseca con el anterior, no lo sustituye.
    let img = draw("", "10 10 40 40 re 20 20 20 20 re W* n 0 0 30 100 re W n 1 0 0 rg 0 0 100 100 re f", &[]);
    assert_eq!(img.find(RED), (10, 50, 30, 90, 20 * 40 - 10 * 20));
    // Q lo devuelve; W sin trazado no hace nada; el trazado que recorta también puede pintarse.
    let img = draw("", "q 10 10 30 30 re W n Q W n 1 0 0 rg 0 0 50 50 re W f 0 g 0 0 100 100 re f", &[]);
    assert_eq!((img.find(RED).4, img.find(BLACK)), (0, (0, 50, 50, 100, 2500)));
    // 20.000 recortes anidados y un relleno al fondo.
    let img = draw("", &format!("{} 1 0 0 rg 0 0 100 100 re f", "q 10 10 30 30 re W n ".repeat(20_000)), &[]);
    assert_eq!(img.find(RED).4, 900);
}

/// Una figura recortada a sí misma cubre lo que cubría, y un trazado que va y vuelve no es un rectángulo.
#[test]
fn clips_that_hold_the_whole_figure() {
    let px = |s: &str| draw_at(&pdf("/MediaBox [0 0 100 100]", s, &[]), 100, 100, 1).unwrap().at(10, 89);
    let alone = px("10.3 10.3 .2 .2 re f");
    assert_eq!(alone, [245; 3]);
    assert_eq!(px("10.3 10.3 .2 .2 re W n 10.3 10.3 .2 .2 re f"), alone);
    assert_eq!(px("0 1 -1 0 20.8 0 cm 10.3 10.3 .2 .2 re W n 10.3 10.3 .2 .2 re f"), alone);
    assert_eq!(px("0 0 m 50 0 l 0 0 l 0 50 l h W n 5 5 20 20 re f"), [255; 3]);
    // Con miles de recortes, cada figura mira unos cuantos.
    let doc = pdf("/MediaBox [0 0 100 100]", &("0 0 90 90 re W n ".repeat(200) + "5 5 20 20 re f"), &[]);
    let tape = gr_render::interpret(&doc, &doc.page(0).unwrap(), 100, 100, &gr_base::Budget::new(1 << 30, 1 << 30));
    assert!(tape.unwrap().orders[0].clip.is_some());
}

/// Lo que se pinta encima de una figura que llena su recorte, con ese mismo recorte, la tapa también en los píxeles del borde.
#[test]
fn clips_that_open_for_all() {
    let res = "/XObject << /I 4 0 R >>";
    let image = "<< /Subtype /Image /Width 1 /Height 1 /BitsPerComponent 8 /ColorSpace /DeviceGray /Length 1 >>\nstream\n0\nendstream";
    let draw_once = |res: &str, s: &str| {
        draw_at(&pdf(&format!("/MediaBox [0 0 100 100] /Resources << {res} >>"), s, &[image]), 100, 100, 1).unwrap()
    };
    let row = |s: &str| {
        let img = draw_once(res, &format!("10.5 10.5 50 50 re W n {s} 1 g 0 0 80 80 re f"));
        (5..70).map(|x| img.at(x, 60)).min().unwrap()
    };
    assert_eq!(row("0 g 10.5 10.5 50 50 re f"), [255; 3]);
    assert_eq!(row("q 50 0 0 50 10.5 10.5 cm /I Do Q"), [255; 3]);
    // Dos recortes que no se pisan, aunque toquen el mismo píxel, no dejan ver una raya entera.
    let shade = "/Shading << /H << /ShadingType 2 /ColorSpace /DeviceGray /Coords [0 0 1 0] /Extend [true true] \
                 /Function << /FunctionType 2 /Domain [0 1] /C0 [0] /C1 [0] /N 1 >> >> >>";
    for ink in ["100 0 0 100 0 0 cm /I Do", "/H sh"] {
        let both = format!("10.3 10 20 20 re W n 30.3 10 20 20 re W n {ink}");
        let img = draw_once(&format!("{res} {shade}"), &both);
        assert!(img.at(30, 80)[0] > 180, "{ink}: {:?}", img.at(30, 80));
    }
}

#[test]
fn ext_gstate() {
    let res = "/ExtGState << /Half << /ca 0.5 /CA 0.25 /LW 10 /BM [/Rara /Normal] /SMask /None /AIS false /OP true /Font [77 0 R 12] >> >>";
    let img = draw(res, "/Half gs 1 0 0 rg 0 0 50 50 re f 0 45 m 0 80 l S /Nada gs", &[]);
    assert_eq!(img.at(25, 75), [255, 128, 128]); // ca
    assert_eq!(img.at(2, 40), [191, 191, 191]); // CA y LW
    assert_eq!(img.at(2, 53), [191, 96, 96]); // trazo sobre relleno
    // Dos capas a medias sobre el mismo sitio, a cualquier escala.
    let img = draw(res, "/Half gs 0 0 1 rg 0 0 10 10 re f 0 0 10 10 re f", &[]);
    assert_eq!(img.at(5, 95), [64, 64, 255]);
}

#[test]
fn forms() {
    let res = "/XObject << /F 5 0 R /Loop 6 0 R /Deep 7 0 R >> /ExtGState << /Half << /ca 0.5 >> >>";
    let extra = [
        // Sin /Resources: usa los de la página. Sus `Q` de más y su recorte no salen de él.
        form("/Matrix [2 0 0 2 10 10] /BBox [0 0 10 10]", "Q Q /Half gs 0 0 1 rg 0 0 20 20 re f 0 0 5 5 re W n"),
        // Se dibuja a sí mismo (directamente y a través de otro).
        form(
            "/BBox [0 0 100 100] /Resources << /XObject << /Loop 6 0 R /Deep 7 0 R >> >>",
            "1 0 0 rg 0 0 5 5 re f /Loop Do /Deep Do",
        ),
        form("/BBox [0 0 100 100] /Resources << /XObject << /Loop 6 0 R >> >>", "/Loop Do 1 0 0 rg 50 0 5 5 re f"),
    ];
    let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
    let img = draw(res, "q 1 0 0 rg /F Do 60 60 10 10 re f Q 0 0 5 5 re f", &extra);
    assert_eq!(img.find([128, 128, 255]), (10, 70, 30, 90, 400)); // /Matrix, /BBox y `gs` heredado
    assert_eq!(img.find(RED), (60, 30, 70, 40, 100)); // el color de quien invoca sigue siendo el suyo
    assert_eq!(img.find(BLACK).4, 25); // y su `q` sigue abierto
    assert_eq!(draw(res, "/Loop Do", &extra).find(RED).4, 50);
    // Trazado a medias al invocar: el formulario no lo ve ni lo toca.
    assert_eq!(draw(res, "1 0 0 rg 0 0 5 5 re /F Do f", &extra).find(RED).4, 25);

    // Formularios distintos encadenados: la profundidad la limita la memoria, no un número ni la pila.
    let chain = |n: usize| {
        let mut extra: Vec<String> =
            (0..n).map(|i| form(&format!("/Resources << /XObject << /N {} 0 R >> >>", i + 6), "/N Do")).collect();
        extra.push(form("", "1 0 0 rg 0 0 10 10 re f"));
        let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
        let doc = pdf("/MediaBox [0 0 100 100] /Resources << /XObject << /N 5 0 R >> >>", "/N Do", &extra);
        draw_at(&doc, 100, 100, 1).map(|i| i.find(RED).4)
    };
    assert_eq!(chain(30), Ok(100));
    assert_eq!(chain(5000), Ok(100));
}

#[test]
fn partial_coverage_is_exact() {
    // Medio píxel a cada lado y un cuarto en las esquinas.
    let img = draw("", "10.5 10.5 10 10 re f", &[]);
    assert_eq!((img.at(10, 85), img.at(15, 79), img.at(10, 79), img.at(15, 85)), ([128; 3], [128; 3], [191; 3], BLACK));
    assert_eq!(img.at(20, 89), [191; 3]);
}

#[test]
fn rounded_sizes_do_not_stretch_the_page() {
    // La esquina superior izquierda de lo que se ve y la opuesta, en espacio de usuario, con cada giro.
    let (w, h) = (1000.0, 712.7);
    for unit in ["", "/UserUnit 3"] {
        for (rotate, first, last) in
            [(0, (0.0, h), (w, 0.0)), (90, (0.0, 0.0), (w, h)), (180, (w, 0.0), (0.0, h)), (270, (w, h), (0.0, 0.0))]
        {
            // La caja no empieza en el origen, para que cuente.
            let doc = pdf(&format!("/MediaBox [5 7 1005 719.7] /Rotate {rotate} {unit}"), "", &[]);
            let page = doc.page(0).unwrap();
            let look = |w: usize, h: usize| {
                let m = gr_render::base_matrix(&page, w, h);
                [first, last].map(|(x, y)| {
                    let p = m.apply(gr_base::Point { x: x + 5.0, y: y + 7.0 });
                    ((p.x * 1000.0).round() / 1000.0 + 0.0, (p.y * 1000.0).round() / 1000.0 + 0.0)
                })
            };
            let turn = |a: f64, b: f64| if rotate % 180 == 0 { (a, b) } else { (b, a) };
            let size = |a: usize, b: usize| if rotate % 180 == 0 { (a, b) } else { (b, a) };
            // 712,7 redondeado hacia arriba o hacia abajo da lo mismo; un tamaño de otra proporción se respeta.
            for (small, end) in [(713, 712.7), (712, 712.7), (714, 714.0), (300, 300.0)] {
                let (a, b) = size(1000, small);
                assert_eq!(look(a, b), [(0.0, 0.0), turn(1000.0, end)], "{rotate} {small} {unit}");
            }
        }
    }
}

#[test]
fn rotation_user_unit_and_boxes() {
    // Página de 100 × 200 con una marca roja abajo a la izquierda y otra negra arriba a la derecha.
    let marks = "1 0 0 rg 0 0 10 10 re f 0 g 90 190 10 10 re f";
    let page = |attrs: &str| pdf(&format!("/MediaBox [0 0 100 200] {attrs}"), marks, &[]);
    let look = |attrs: &str, w, h| {
        let doc = page(attrs);
        assert_eq!(page_size(&doc.page(0).unwrap()), (w as f64, h as f64), "{attrs}");
        let img = draw_at(&doc, w, h, 1).unwrap();
        (img.find(RED), img.find(BLACK))
    };
    assert_eq!(look("", 100, 200), ((0, 190, 10, 200, 100), (90, 0, 100, 10, 100)));
    assert_eq!(look("/Rotate 90", 200, 100), ((0, 0, 10, 10, 100), (190, 90, 200, 100, 100)));
    assert_eq!(look("/Rotate 180", 100, 200), ((90, 0, 100, 10, 100), (0, 190, 10, 200, 100)));
    assert_eq!(look("/Rotate 270", 200, 100), ((190, 90, 200, 100, 100), (0, 0, 10, 10, 100)));
    assert_eq!(look("/Rotate 450", 200, 100).0, (0, 0, 10, 10, 100));
    // /UserUnit agranda la página en puntos, no cambia el dibujo.
    let doc = page("/UserUnit 3");
    assert_eq!(page_size(&doc.page(0).unwrap()), (300.0, 600.0));
    assert_eq!(draw_at(&doc, 100, 200, 1).unwrap().find(RED), (0, 190, 10, 200, 100));
    // /CropBox desplaza el origen: la marca negra pasa a ocupar la esquina entera.
    let doc = page("/CropBox [50 100 100 200]");
    assert_eq!(page_size(&doc.page(0).unwrap()), (50.0, 100.0));
    assert_eq!(draw_at(&doc, 50, 100, 1).unwrap().find(BLACK), (40, 0, 50, 10, 100));
    // Media escala: las marcas de 10 pasan a 5.
    assert_eq!(draw_at(&page(""), 50, 100, 1).unwrap().find(RED), (0, 95, 5, 100, 25));
}

#[test]
fn hostile_content_ends_cleanly() {
    let red = "1 0 0 rg 0 0 10 10 re f";
    // Basura alrededor: cierres sueltos, operadores inventados, operandos sin operador, imagen en línea.
    for junk in [
        "] >> ) } xyz 1 2 3 4 5 6 7 8 9 foo true null false",
        "q 1 0 0 1 50 50 cm BI /W 2 /H 1 /BPC 8 /CS /G ID \u{0}Q EI\u{1}f EI Q",
        "[ [ [ (sin cerrar",
        "/NoHay gs /NoHay Do /NoHay cs /NoHay scn /F9 12 Tf BT (x) Tj ET",
        "1 0 0 1 cm 5 w w J j d M 0 0 m l c h re",
    ] {
        let both = [format!("{red} {junk}"), format!("{junk} {red}")];
        for content in &both[..if junk.contains("sin cerrar") { 1 } else { 2 }] {
            let doc = pdf("/MediaBox [0 0 100 100]", content, &[]);
            assert_eq!(draw_at(&doc, 100, 100, 1).unwrap().find(RED).4, 100, "{content}");
        }
    }
    // Coordenadas y grosores desmesurados: se dibuje lo que se dibuje, acaba.
    let huge = format!("1{}", "0".repeat(40));
    let content = format!(
        "0 0 m {huge} 5 l {huge} {huge} l -{huge} 5 l f {huge} w 0 0 m 5 5 l S 0.{huge} w 0 0 m {huge} {huge} l S"
    );
    assert!(draw_at(&pdf("/MediaBox [0 0 100 100]", &content, &[]), 100, 100, 1).is_ok());
    // Miles de curvas con una pluma enorme: su contorno no cabe, y se sabe antes de hacerlo.
    let curves = format!("{huge} w 0 0 m {} S", "1 2 3 -4 5 6 c 6 5 -4 3 2 1 c ".repeat(600));
    let doc = pdf("/MediaBox [0 0 100 100]", &curves, &[]);
    assert_eq!(draw_at(&doc, 100, 100, 1).err(), Some(Error::Limit("memoria de la página")));
    // Un millón de corchetes abiertos: límite, no desbordamiento.
    let doc = pdf("/MediaBox [0 0 100 100]", &"[".repeat(1_000_000), &[]);
    assert_eq!(draw_at(&doc, 100, 100, 1).err(), Some(Error::Limit("anidamiento de objetos")));
    // Sin /Contents, o apuntando a nada, la página sale en blanco.
    let doc = pdf("/MediaBox [0 0 100 100] /Contents 99 0 R", "", &[]);
    assert!(draw_at(&doc, 100, 100, 1).unwrap().px.iter().all(|&v| v == 255));
    // Tamaños imposibles.
    for (w, h, k) in [(0, 10, 1), (10, 0, 1), (1 << 20, 10, 1), (10, 10, 3)] {
        assert!(draw_at(&doc, w, h, k).is_err());
    }
    // Varios flujos: los operandos pasan de uno al siguiente.
    let doc = pdf(
        "/MediaBox [0 0 100 100] /Contents [4 0 R 5 0 R 99 0 R 3 0 R]",
        "1 0 0 rg 0 0 10",
        &["<< /Length 7 >>\nstream\n10 re f\nendstream"],
    );
    assert_eq!(draw_at(&doc, 100, 100, 1).unwrap().find(RED).4, 100);
}

/// Las imágenes se leen juntas al final: ni medidas absurdas ni datos rotos se llevan por delante a las demás, y cada una
/// queda en su sitio.
#[test]
fn images_read_together() {
    let image = |size: &str, data: &str| {
        let kind = format!("/Type /XObject /Subtype /Image {size} /ColorSpace /DeviceRGB /BitsPerComponent 8");
        format!("<< {kind} /Filter /ASCIIHexDecode /Length {} >>\nstream\n{data}\nendstream", data.len())
    };
    let extra = [
        image("/Width 1 /Height 1", "FF0000>"),
        image("/Width 1e300 /Height 1e300", "00>"),
        image("/Width 9e18 /Height 3", "00>"),
        image("/Width 1 /Height 1", "000000>"),
    ];
    let mut content = String::new();
    for i in 0..100 {
        let name = ["R", "A", "B", "K"][i % 4];
        content += &format!("q 10 0 0 10 {} {} cm /{name} Do Q ", i % 10 * 10, i / 10 * 10);
    }
    let resources = "/XObject << /R 5 0 R /A 6 0 R /B 7 0 R /K 8 0 R >>";
    let out = draw(resources, &content, &extra.iter().map(|s| &s[..]).collect::<Vec<_>>());
    for i in 0..100 {
        let got = out.at(i % 10 * 10 + 5, 95 - i / 10 * 10);
        match i % 4 {
            0 => assert_eq!(got, RED, "{i}"),
            3 => assert_eq!(got, BLACK, "{i}"),
            _ => {}
        }
    }
}

/// Contenido mayor que una época, en dos flujos partidos dentro de una cadena, con un
/// grupo, un recorte y un `q` abiertos de una a otra. La respuesta se calcula a mano: franjas y un cuadro.
#[test]
fn epochs_keep_groups_clips_and_state() {
    let a = "0 0 1 rg q 10 0 80 100 re W n /F Do Q (rell";
    let b = "eno) nada 0 1 0 rg 0 0 10 100 re f";
    let mut inner = String::from("q 0 0 100 50 re W n 1 0 0 rg ");
    // 3 M de órdenes de 1 píxel que la última tapa.
    inner += &"5 5 1 1 re f ".repeat(1_000_000);
    inner += "0 0 100 100 re f Q 0 0 0 rg 40 60 10 10 re f";
    let extra = [
        format!("<< /Length {} >>\nstream\n{b}\nendstream", b.len()),
        form("/BBox [0 0 100 100] /Group << /S /Transparency /I true /K true >> /Resources << >>", &inner),
    ];
    let doc = pdf(
        "/MediaBox [0 0 100 100] /Contents [4 0 R 5 0 R] /Resources << /XObject << /F 6 0 R >> >>",
        a,
        &[&extra[0], &extra[1]],
    );
    let im = draw_at(&doc, 100, 100, 1).unwrap();
    assert_eq!(im.find(RED), (10, 50, 90, 100, 80 * 50));
    assert_eq!(im.find(BLACK), (40, 30, 50, 40, 100));
    assert_eq!(im.find([0, 255, 0]), (0, 0, 10, 100, 1000));
}

#[test]
fn font_after_text_in_batch() {
    let page = "/MediaBox [0 0 100 100] /Resources << /Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >>";
    let mut content = String::from("q Q\n");
    for i in 0..17 {
        content += &format!("BT /F 16 Tf {} {} Td (HI) Tj /F 1 Tf ET\n", i % 5 * 20, i / 5 * 20);
    }
    // Los mismos operadores por separado y en un flujo lo bastante largo para formar lotes.
    let draw = |s: &str| draw_at(&pdf(page, s, &[]), 100, 100, 1).unwrap();
    let expected = draw(&content);
    content.push_str(&" ".repeat(1 << 20));
    assert!(draw(&content).px == expected.px);
}

/// Un contenido largo se analiza por trozos en paralelo; el mismo, en flujos cortos, operador a operador.
#[test]
fn pieces_draw_the_same() {
    let units = [
        "q .1 0 0 .1 3 4 cm 1 0 0 rg % f l S h\n",
        "BI /W 8 /H 2 /BPC 8 /CS /G ID a f b l S\nQ h EI\n",
        "(ab \\) l S f ( h ) l ) pop [ 1 (f ) << /a (l ) >> ] ( m ) DP Q\n",
        "0.5 g 1e3 2 m 7 7 2 2 re f\n",
        "/DeviceRGB cs 0 .5 1 sc\n",
        "q 90 0 0 90 0 0 cm /DeviceCMYK CS 1 0 0 0 SCN Q 30. 40 m +33.25 -.5 l 60 70 l h f*\n",
    ];
    let mut content = Vec::new();
    let mut seed = 5u32;
    let mut rnd = |n: u32| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) % n
    };
    for i in 0..72 {
        content.push(units[i % units.len()].to_string());
        // Rachas de figuras diminutas y un trazado de muchos contornos.
        let mut s = String::from("0 0 1 RG 1 J .3 w ");
        if i % 6 == 5 {
            s += "q 40.1 0 .3 100 re W n "; // un recorte que contiene a todas y no llega al píxel
        }
        for _ in 0..700 {
            let (x, y) = (rnd(990) as f64 / 10., rnd(990) as f64 / 10.);
            match i % 6 {
                0 => s += &format!("{x} {y} m {x} {y}0 l S\n"),
                1 => s += &format!("{} g {x} {y} .4 .3 re f\n", rnd(9) as f64 / 8.),
                2 => s += &format!("{x} {y} m {x} {} {} {y} v h f %Q\n", y + 0.5, x + 0.5),
                3 => s += &format!("1 .5 0 rg {x} {y} m {} {y} l {x} {} l f\n", x + 0.7, y + 0.7),
                4 => s += &format!("{x} {y} m {} {y} l {x} {} l h\n", x + 3., y + 2.),
                _ => s += &format!("40.1 {y} .3 .2 re f\n"),
            }
        }
        if i % 6 == 5 {
            s += "Q\n";
        }
        content.push(s + "f*\n");
    }
    let page = |streams: Vec<String>| {
        let body = |s: &String| format!("<< /Length {} >>\nstream\n{s}\nendstream", s.len());
        let refs: String = (0..streams.len()).map(|i| format!("{} 0 R ", i + 4)).collect();
        let bodies: Vec<_> = streams.iter().map(body).collect();
        let bodies: Vec<&str> = bodies[1..].iter().map(String::as_str).collect();
        draw_at(&pdf(&format!("/MediaBox [0 0 100 100] /Contents [{refs}]"), &streams[0], &bodies), 100, 100, 1)
            .unwrap()
    };
    let whole = content.concat();
    assert!(whole.len() > 1 << 20, "{}", whole.len());
    let (a, b) = (page(vec![whole]), page(content));
    assert!(a.px == b.px);
    assert!(a.px.iter().filter(|&&v| v < 250).count() > 10_000);
}

#[test]
fn specks_outside_clip() {
    // Primer lote fuera en x, segundo con la misma tinta y recorte, dentro y fuera en y.
    let doc = pdf(
        "/MediaBox [0 0 100 100]",
        "5 80 10 10 re W n 60 81 .5 .5 re f
        6 81 .5 .5 re f* 6 2 .5 .5 re f*",
        &[],
    );
    let img = draw_at(&doc, 100, 100, 1).unwrap();
    assert_eq!(img.at(60, 18), [255; 3]);
    assert_eq!(img.at(6, 97), [255; 3]);
    assert_eq!(img.at(6, 18), [191; 3]);
}
