//! Color, sombreados e imágenes: páginas de 100 × 100 puntos a 100 píxeles.
use gr_doc::Doc;
use gr_render::{Options, render};

/// PDF de una página con `content` y los recursos dados; `extra`, más objetos, numerados desde 5.
fn pdf(resources: &str, content: &[u8], extra: &[Vec<u8>]) -> Doc {
    let mut objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!("<< /Type /Page /Parent 2 0 R /Contents 4 0 R /MediaBox [0 0 100 100] /Resources << {resources} >> >>")
            .into_bytes(),
        stream("", content),
    ];
    objs.extend_from_slice(extra);
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut xref = format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1);
    for (i, o) in objs.iter().enumerate() {
        xref += &format!("{:010} 00000 n \n", out.len());
        out.extend(format!("{} 0 obj\n", i + 1).bytes());
        out.extend(o);
        out.extend(b"\nendobj\n");
    }
    let end = format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n", objs.len() + 1, out.len());
    out.extend(xref.bytes().chain(end.bytes()));
    Doc::from_bytes(out).unwrap()
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut out = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    out.extend(data);
    out.extend(b"\nendstream");
    out
}

struct Page(Vec<u8>);

impl Page {
    /// Píxel (x, y), con `y` hacia abajo.
    fn at(&self, x: usize, y: usize) -> [u8; 3] {
        self.0[(y * 100 + x) * 3..][..3].try_into().unwrap()
    }
}

fn draw(resources: &str, content: impl AsRef<[u8]>, extra: &[Vec<u8>]) -> Page {
    let doc = pdf(resources, content.as_ref(), extra);
    let page = doc.page(0).unwrap();
    let px = render(&doc, &page, 100, 100, &Options { k: Some(1) }).unwrap();
    // Con otra escala de composición, el interior de las figuras no cambia.
    render(&doc, &page, 100, 100, &Options { k: Some(4) }).unwrap();
    Page(px)
}

fn near(a: [u8; 3], b: [u8; 3], tolerance: u8) -> bool {
    a.iter().zip(b).all(|(&a, b)| a.abs_diff(b) <= tolerance)
}

/// Color con el que `ops` deja la tinta de relleno.
fn ink(spaces: &str, ops: &str, extra: &[Vec<u8>]) -> [u8; 3] {
    draw(&format!("/ColorSpace << {spaces} >>"), format!("{ops} 0 0 100 100 re f"), extra).at(50, 50)
}

const WHITE: [u8; 3] = [255; 3];
const TINT: &str = "<< /FunctionType 2 /Domain [0 1] /N 1 /C0 [1 1 1] /C1 [1 0.2 0] >>";

#[test]
fn initial_colors() {
    // Tabla 74: tinta al máximo, índice 0 y negro; y no hereda el color anterior.
    let before = "0 0 1 rg";
    let sep = format!("/A [/Separation /Naranja /DeviceRGB {TINT}]");
    assert_eq!(ink(&sep, &format!("{before} /A cs"), &[]), [255, 51, 0]);
    assert_eq!(ink("/A [/Indexed /DeviceRGB 1 <0A141E FFFFFF>]", &format!("{before} /A cs"), &[]), [10, 20, 30]);
    assert_eq!(ink("", &format!("{before} /DeviceGray cs"), &[]), [0; 3]);
    assert!(ink("", &format!("{before} /DeviceCMYK cs"), &[]).iter().all(|&v| v < 40));
    // /None no deja marca, ni al principio ni con `scn`; /Pattern sin patrón, tampoco.
    let none = format!("/A [/Separation /None /DeviceRGB {TINT}]");
    assert_eq!(ink(&none, "/A cs", &[]), WHITE);
    assert_eq!(ink(&none, "/A cs 0.5 scn", &[]), WHITE);
    assert_eq!(ink("", "/Pattern cs", &[]), WHITE);
}

#[test]
fn every_family() {
    let lab = "/A [/Lab << /WhitePoint [0.9505 1 1.089] /Range [-128 127 -128 127] >>]";
    assert!(near(ink(lab, "/A cs 60 0 0 sc", &[]), [145; 3], 1));
    let cal = "/A [/CalGray << /WhitePoint [0.9505 1 1.089] /Gamma 2.2 >>]";
    assert!(near(ink(cal, "/A cs 0.5 sc", &[]), [128; 3], 2));
    // Índice fuera de rango: se redondea y se recorta.
    let indexed = "/A [/Indexed /DeviceRGB 2 5 0 R]";
    let table = [stream("", &[1, 2, 3, 40, 50, 60, 200, 210, 220])];
    for (ops, color) in [("1 sc", [40, 50, 60]), ("-3 sc", [1, 2, 3]), ("17 sc", [200, 210, 220])] {
        assert_eq!(ink(indexed, &format!("/A cs {ops}"), &table), color);
    }
    // DeviceN con una función de tipo 4 en un flujo, y con otro espacio con nombre como alternativo.
    let two = "/B [/CalRGB << /WhitePoint [0.9505 1 1.089] >>] /A [/DeviceN [/X /Y] /DeviceRGB 5 0 R]";
    let code = [stream("/FunctionType 4 /Domain [0 1 0 1] /Range [0 1 0 1 0 1]", b"{ exch 0 }")];
    assert_eq!(ink(two, "/A cs 0.2 0.8 scn", &code), [204, 51, 0]);
    // ICC ilegible: el alternativo, o el de dispositivo por /N.
    let icc = |d: &str| [stream(d, b"esto no es un perfil")];
    assert_eq!(ink("/A [/ICCBased 5 0 R]", "/A cs 1 0 0 sc", &icc("/N 3")), [255, 0, 0]);
    let alternate = "/N 3 /Alternate [/Lab << /WhitePoint [0.9505 1 1.089] >>]";
    assert!(near(ink("/A [/ICCBased 5 0 R]", "/A cs 60 0 0 sc", &icc(alternate)), [145; 3], 1));
}

#[test]
fn defaults_cycles_and_junk() {
    // DefaultRGB sustituye a `rg` y a la base de un Indexed, pero solo donde esté en los recursos.
    let swap = "[/DeviceN [/R /G /B] /DeviceRGB 5 0 R]";
    let code = [stream("/FunctionType 4 /Domain [0 1 0 1 0 1] /Range [0 1 0 1 0 1]", b"{ 3 1 roll }")];
    assert_eq!(ink(&format!("/DefaultRGB {swap}"), "1 0 0 rg", &code), [0, 255, 0]);
    let both = format!("/DefaultRGB {swap} /A [/Indexed /DeviceRGB 0 <FF0000>]");
    assert_eq!(ink(&both, "/A cs", &code), [0, 255, 0]);
    let mut form = code.to_vec();
    form.push(stream("/Subtype /Form /BBox [0 0 50 100] /Resources << >>", b"1 0 0 rg 0 0 100 100 re f"));
    let page = draw(
        &format!("/ColorSpace << /DefaultRGB {swap} >> /XObject << /F 6 0 R >>"),
        "1 0 0 rg 50 0 50 100 re f /F Do",
        &form,
    );
    assert_eq!((page.at(20, 50), page.at(80, 50)), ([255, 0, 0], [0, 255, 0]));
    // Ciclos, objetos rotos y funciones que se contienen: se pinta por número de componentes.
    assert_eq!(ink("/A /B /B /A", "/A cs 1 0 0 sc", &[]), [255, 0, 0]);
    let knot = [b"[/Indexed 5 0 R 0 <00>]".to_vec()];
    assert_eq!(ink("/A 5 0 R", "/A cs 0 1 0 sc", &knot), [0, 255, 0]);
    let stitch = "<< /FunctionType 3 /Domain [0 1] /Bounds [.5 .6 .7] /Encode [0 1 0 1 0 1 0 1]";
    let knot = [format!("{stitch} /Functions [5 0 R 5 0 R 5 0 R 5 0 R] >>").into_bytes()];
    assert_eq!(ink("/A [/Separation /X /DeviceRGB 5 0 R]", "/A cs 0 0 1 sc", &knot), [0, 0, 255]);
    // Operandos de menos: el color se queda como estaba.
    assert_eq!(ink("", "1 0 0 rg 0 1 rg 0.3 k", &[]), [255, 0, 0]);
}

const RAMP: &str = "/Function << /FunctionType 2 /Domain [0 1] /N 1 /C0 [1 0 0] /C1 [0 0 1] >>";

#[test]
fn function_center_survives_cancelled_scales() {
    let res = "/Shading << /S << /ShadingType 1 /ColorSpace /DeviceGray /Domain [0 100 0 100] /Function 5 0 R >> >>";
    let function =
        stream("/FunctionType 4 /Domain [0 100 0 100] /Range [0 1]", b"{ 50 eq exch 50 eq and { 0 } { 1 } ifelse }");
    // Solo es negro el centro exacto. Una escala sin deshacer sí tiene que desplazarlo.
    for (cm, expected) in [("2 0 0 2 0 0 cm .5 0 0 .5 0 0 cm", 0), ("2 0 0 2 0 0 cm", 255)] {
        let doc = pdf(res, format!("{cm} /S sh").as_bytes(), std::slice::from_ref(&function));
        let pixels = render(&doc, &doc.page(0).unwrap(), 11, 11, &Options::default()).unwrap();
        assert_eq!(pixels[3 * (5 * 11 + 5)], expected);
    }
}

#[test]
fn sh_fills_the_clip_and_patterns_keep_their_space() {
    let axial = |coords: &str, more: &str| {
        format!("<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [{coords}] {RAMP} {more} >>")
    };
    // `sh` llena el recorte y no usa /Background; /BBox recorta.
    let res = format!("/Shading << /S {} >>", axial("0 0 100 0", "/Background [0 1 0] /BBox [0 0 60 100]"));
    let page = draw(&res, "20 0 60 50 re W n /S sh", &[]);
    assert!(near(page.at(30, 80), [177, 0, 78], 2));
    assert_eq!((page.at(10, 80), page.at(70, 80), page.at(30, 20)), (WHITE, WHITE, WHITE));
    // Como patrón: el fondo sí, y el espacio es el de la página, no el de la CTM vigente.
    let pattern = |m: &str| {
        let s = axial("0 0 50 0", "/Background [0 1 0]");
        format!("/Pattern << /P << /PatternType 2 /Matrix [{m}] /Shading {s} >> >>")
    };
    let page = draw(&pattern("1 0 0 1 20 0"), "/Pattern cs /P scn 0.5 0 0 0.5 30 0 cm 0 0 140 200 re f", &[]);
    assert!(near(page.at(45, 50), [125, 0, 130], 2), "{:?}", page.at(45, 50));
    assert_eq!((page.at(90, 50), page.at(10, 50)), ([0, 255, 0], WHITE));
    // Dentro de un formulario, el espacio es el del formulario. Y vale para trazos.
    let form = [stream(
        &format!(
            "/Subtype /Form /BBox [0 0 100 100] /Matrix [1 0 0 1 40 0] /Resources << {} >>",
            pattern("1 0 0 1 0 0")
        ),
        b"/Pattern CS /P SCN 20 w 0 50 m 100 50 l S",
    )];
    let page = draw("/XObject << /F 5 0 R >>", "/F Do", &form);
    assert!(near(page.at(65, 50), [125, 0, 130], 2));
    assert_eq!((page.at(65, 20), page.at(95, 50)), (WHITE, [0, 255, 0]));
}

#[test]
fn shading_blends_inside_the_figure() {
    let mask = stream("/Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency >>", b"0 0 50 100 re f");
    let res = "/Pattern << /P << /PatternType 2 /ExtGState << /BM [/Unknown /Multiply] /ca .5
        /SMask << /S /Alpha /G 5 0 R >> >> /Shading << /ShadingType 2 /ColorSpace /DeviceRGB
        /Coords [0 0 1 0] /Extend [true true] /Function << /FunctionType 2 /Domain [0 1]
        /C0 [0 1 0] /C1 [0 1 0] /N 1 >> >> >> >> /ExtGState << /H << /ca .5 /CA .5 >> >>
        /Font << /F << /Subtype /Type1 /BaseFont /Helvetica >> >>";
    for op in [
        "/Pattern cs /P scn 0 0 100 100 re f",
        "/Pattern CS /P SCN 10 w 0 50 m 100 50 l S",
        "/Pattern cs /P scn BT /F 70 Tf 5 30 Td (HH) Tj ET",
        "/Pattern cs /P scn 100 0 0 100 0 0 cm BI /IM true /W 1 /H 1 /BPC 1 ID \0 EI",
    ] {
        let p = draw(res, format!("1 0 0 rg 0 0 100 100 re f /H gs {op}"), std::slice::from_ref(&mask));
        assert!((0..50).any(|x| near(p.at(x, 50), [191, 0, 0], 1)), "{op}");
        assert!((50..100).all(|x| p.at(x, 50) == [255, 0, 0]));
    }
    // Las letras pequeñas de una cadena larga van por otro camino: que sea larga no cambia nada.
    let line = |n: usize| {
        let text = format!("HHHHH{}", " ".repeat(n));
        draw(
            res,
            format!("1 0 0 rg 0 0 100 100 re f /Pattern cs /P scn BT /F 14 Tf 0 40 Td ({text}) Tj ET"),
            std::slice::from_ref(&mask),
        )
    };
    assert!(line(0).0 == line(64).0);
}

/// La caja de una malla recorta su fondo, que sí llena lo que deja libre dentro de ella.
#[test]
fn mesh_background_stays_in_its_box() {
    let corners = [[102u8, 102], [153, 102], [102, 153], [153, 153]].map(|[x, y]| [x, y, 0, 0, 255]).concat();
    let mesh = stream(
        "/ShadingType 5 /ColorSpace /DeviceRGB /BitsPerCoordinate 8 /BitsPerComponent 8 /VerticesPerRow 2
         /Decode [0 100 0 100 0 1 0 1 0 1] /BBox [20 20 80 80] /Background [0 1 0]",
        &corners,
    );
    let res = "/Pattern << /P << /PatternType 2 /Shading 5 0 R >> >>";
    let p = draw(res, "1 0 0 rg 0 0 100 100 re f /Pattern cs /P scn 0 0 100 100 re f", &[mesh]);
    assert_eq!(
        [p.at(10, 50), p.at(30, 50), p.at(50, 50), p.at(90, 50)],
        [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 0, 0]]
    );
}

#[test]
fn seven_kinds() {
    let bits = "/BitsPerCoordinate 8 /BitsPerComponent 8 /BitsPerFlag 8 /Decode [0 100 0 100 0 1 0 1 0 1]";
    let vertex = |x: u8, y: u8, c: [u8; 3]| [&[(x as f64 * 2.55) as u8, (y as f64 * 2.55) as u8][..], &c].concat();
    let red = [255, 0, 0];
    let flagged =
        |p: [(u8, u8); 3]| p.iter().flat_map(|&(x, y)| [vec![0], vertex(x, y, red)].concat()).collect::<Vec<_>>();
    let free = flagged([(0, 0), (100, 0), (0, 100)]);
    let lattice: Vec<u8> =
        [(0, 0), (100, 0), (0, 100), (100, 100)].iter().flat_map(|&(x, y)| vertex(x, y, red)).collect();
    // Parche cuadrado de 100 de lado: 12 puntos de borde, y los 4 de dentro en el tipo 7.
    let edge = [(0, 0), (0, 33), (0, 66), (0, 100), (33, 100), (66, 100), (100, 100), (100, 66), (100, 33), (100, 0)];
    let edge = [&edge[..], &[(66, 0), (33, 0)]].concat();
    let patch = |points: &[(u8, u8)]| {
        let xy = points.iter().flat_map(|&(x, y)| [(x as f64 * 2.55) as u8, (y as f64 * 2.55) as u8]);
        [0].into_iter().chain(xy).chain(red.repeat(4)).collect::<Vec<u8>>()
    };
    let tensor = [&edge[..], &[(33, 33), (33, 66), (66, 66), (66, 33)]].concat();
    let code = "/Function 6 0 R";
    let flat = "/Function << /FunctionType 2 /Domain [0 1] /N 1 /C0 [1 0 0] /C1 [1 0 0] >>";
    let cases = [
        (1, format!("/Domain [0 100 0 100] {code}"), vec![]),
        (2, format!("/Coords [0 0 100 0] {flat}"), vec![]),
        (3, format!("/Coords [50 50 0 50 50 100] {flat}"), vec![]),
        (4, bits.to_string(), free),
        (5, format!("{bits} /VerticesPerRow 2"), lattice),
        (6, bits.to_string(), patch(&edge)),
        (7, bits.to_string(), patch(&tensor)),
    ];
    let program = stream("/FunctionType 4 /Domain [0 100 0 100] /Range [0 1 0 1 0 1]", b"{ pop pop 1 0 0 }");
    for (kind, dict, data) in cases {
        let s = stream(&format!("/ShadingType {kind} /ColorSpace /DeviceRGB {dict}"), &data);
        let page = draw("/Shading << /S 5 0 R >>", "/S sh", &[s.clone(), program.clone()]);
        assert_eq!(page.at(20, 70), red, "tipo {kind}");
        // Cortado por la mitad o con las claves que le faltan, no se cae.
        for broken in [stream(&format!("/ShadingType {kind} /ColorSpace /DeviceRGB"), &data), s[..s.len() / 2].to_vec()]
        {
            let doc = pdf("/Shading << /S 5 0 R >>", b"/S sh", &[broken, program.clone()]);
            render(&doc, &doc.page(0).unwrap(), 100, 100, &Options::default()).unwrap();
        }
    }
}

/// Página con la imagen 5 estirada a toda ella, sobre un fondo verde.
fn show(images: &[Vec<u8>]) -> Page {
    draw("/XObject << /I 5 0 R >>", "0 1 0 rg 0 0 100 100 re f 1 0 0 rg 100 0 0 100 0 0 cm /I Do", images)
}

/// Centros de los cuatro cuadrantes: arriba a la izquierda, a la derecha, abajo a la izquierda, a la derecha.
fn quads(p: &Page) -> [[u8; 3]; 4] {
    [p.at(25, 25), p.at(75, 25), p.at(25, 75), p.at(75, 75)]
}

const GREEN: [u8; 3] = [0, 255, 0];
const RED: [u8; 3] = [255, 0, 0];

#[test]
fn image_dictionaries() {
    let image = |d: &str, data: &[u8]| stream(&format!("/Subtype /Image /Width 2 /Height 2 {d}"), data);
    let gray = |d: &str, data: &[u8]| image(&format!("/ColorSpace /DeviceGray /BitsPerComponent 8 {d}"), data);
    let grays = |v: [u8; 4]| v.map(|v| [v; 3]);
    let four = [10, 90, 160, 250];
    assert_eq!(quads(&show(&[gray("", &four)])), grays(four));
    assert_eq!(quads(&show(&[gray("/Decode [1 0]", &four)])), grays(four.map(|v| 255 - v)));
    // 16 bits, 1 bit con relleno de fila, y paleta.
    let wide = image("/ColorSpace /DeviceGray /BitsPerComponent 16", &[10, 10, 90, 90, 160, 160, 250, 250]);
    assert_eq!(quads(&show(&[wide])), grays(four));
    let bits = image("/ColorSpace /DeviceGray /BitsPerComponent 1", &[0b1011_1111, 0b0100_0000]);
    assert_eq!(quads(&show(&[bits])), grays([255, 0, 0, 255]));
    let palette = "/ColorSpace [/Indexed /DeviceRGB 2 <FF0000 0A141E 00FF00>] /BitsPerComponent 2";
    assert_eq!(quads(&show(&[image(palette, &[0b0001_0000, 0b1000_0000])])), [RED, [10, 20, 30], GREEN, RED]);
    // El estarcido pinta el 0 con el color de relleno, o el 1 con /Decode [1 0].
    let stencil = |d: &str| image(&format!("/ImageMask true {d}"), &[0b0100_0000, 0b1000_0000]);
    assert_eq!(quads(&show(&[stencil("")])), [RED, GREEN, GREEN, RED]);
    assert_eq!(quads(&show(&[stencil("/Decode [1 0]")])), [GREEN, RED, RED, GREEN]);
    // Máscara por color, estarcido (el 1 tapa) y opacidad.
    let expected = [[10; 3], GREEN, [160; 3], [250; 3]];
    assert_eq!(quads(&show(&[gray("/Mask [80 100]", &four)])), expected);
    let mask = image("/ImageMask true", &[0b0100_0000, 0]);
    assert_eq!(quads(&show(&[gray("/Mask 6 0 R", &four), mask])), expected);
    let soft = |d: &str| gray(d, &[255, 0, 255, 255]);
    assert_eq!(quads(&show(&[gray("/SMask 6 0 R", &four), soft("")])), expected);
    // Una máscara rota no se lleva la imagen.
    assert_eq!(quads(&show(&[gray("/SMask 6 0 R", &four), stream("/Width 0", b"")])), grays(four));
    // Mezclada con /Matte negro: el color guardado es c·α.
    let half = gray("", &[128; 4]);
    let matte = stream("/Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8 /Matte [0]", &[128; 4]);
    let p = show(&[gray("/SMask 6 0 R", &[100; 4]), matte]).at(25, 25);
    assert!(near(p, [100, 227, 100], 2), "{p:?}");
    let p = show(&[gray("/SMask 6 0 R", &[100; 4]), half]).at(25, 25);
    assert!(near(p, [50, 177, 50], 2), "{p:?}");
}

#[test]
fn jpeg_cache_keeps_each_scale() {
    // JPEG propio de 8 × 8, columnas negras y blancas alternas. Una tinta no lineal distingue
    // reducir al leer el JPEG de reducir después de pasar cada columna a RGB.
    let data = format!(
        "ffd8ffe000104a46494600010100000100010000ffdb004300{}\
         ffc0000b080008000801011100ffc40014000100000000000000000000000000000003\
         ffc40018100002030000000000000000000000000000084889caffda0008010100003f00351e1355d618cfffd9>",
        "01".repeat(64)
    );
    let image = stream(
        "/Type /XObject /Subtype /Image /Width 8 /Height 8 /BitsPerComponent 8
         /ColorSpace [/Separation /Tinta /DeviceRGB << /FunctionType 2 /Domain [0 1] /C0 [1 1 1] /C1 [1 0 0] /N 8 >>]
         /Filter [/ASCIIHexDecode /DCTDecode]",
        data.as_bytes(),
    );
    let p = draw(
        "/XObject << /I 5 0 R >>",
        "q 2 0 0 2 0 0 cm /I Do Q q 8 0 0 8 10 0 cm /I Do Q q 2 0 0 2 4 0 cm /I Do Q",
        &[image],
    );
    assert_ne!(p.at(10, 99), p.at(11, 99));
    assert_eq!(p.at(0, 99), p.at(4, 99));
}

#[test]
fn broken_images() {
    let image = |d: &str, data: &[u8]| stream(&format!("/Subtype /Image /Width 2 /Height 2 {d}"), data);
    // Cortada: queda lo que haya. Aquí, la primera fila.
    let q = quads(&show(&[image("/ColorSpace /DeviceGray /BitsPerComponent 8", &[10, 90])]));
    assert_eq!(q[..2], [[10; 3], [90; 3]]);
    // Un códec que no existe, basura en uno que sí, medidas absurdas o nulas: se omite y la página sigue.
    for bad in [
        image("/Filter /Nada /ColorSpace /DeviceGray /BitsPerComponent 8", &[0; 4]),
        image("/Filter /DCTDecode /ColorSpace /DeviceRGB /BitsPerComponent 8", b"no es un jpeg"),
        image("/Filter /JPXDecode", b"ni esto"),
        image("/Filter /JBIG2Decode /ImageMask true /DecodeParms << /JBIG2Globals 5 0 R >>", b"\0\0\0\0"),
        stream("/Subtype /Image /Width 0 /Height -3 /ColorSpace /DeviceGray", b""),
        stream("/Subtype /Image", b"x"),
    ] {
        let content = "/I Do q 100 0 0 100 0 0 cm /I Do Q 1 0 0 rg 0 0 50 100 re f";
        let p = draw("/XObject << /I 5 0 R >>", content, &[bad]);
        assert_eq!((p.at(25, 50), p.at(75, 50)), (RED, WHITE));
    }
    // Enorme y sin datos: acaba, bien o mal, pero sin reservarla entera.
    let huge = "/Subtype /Image /Width 2000000000 /Height 2000000000 /ColorSpace /DeviceCMYK /BitsPerComponent 16";
    let doc = pdf("/XObject << /I 5 0 R >>", b"100 0 0 100 0 0 cm /I Do", &[stream(huge, b"x")]);
    let _ = render(&doc, &doc.page(0).unwrap(), 100, 100, &Options { k: Some(1) });
}

#[test]
fn inline_images() {
    let inline = |head: &str, data: &[u8]| {
        let mut c = format!("q 100 0 0 100 0 0 cm BI {head} ID ").into_bytes();
        c.extend(data);
        c.extend(b"\nEI Q 1 0 0 rg 40 40 20 20 re f");
        let p = draw("/ColorSpace << /P [/Indexed /DeviceGray 1 <14C8>] >>", c, &[]);
        assert_eq!(p.at(50, 50), RED, "{head}: no sigue el contenido");
        quads(&p)
    };
    let short = "/W 2 /H 2 /BPC 8 /CS";
    // Sin filtro la longitud se calcula, y los datos pueden parecer un final.
    let tricky = [[10, 69, 73], [32, 49, 32], [48, 32, 48], [32, 114, 103]];
    assert_eq!(inline(&format!("{short} /RGB"), tricky.as_flattened()), tricky);
    let grays = [[10; 3], [90; 3], [160; 3], [250; 3]];
    assert_eq!(inline(&format!("{short} /G /F /AHx"), b"0A5AA0FA>"), grays);
    assert_eq!(inline(&format!("{short} /G /F [/AHx /RL]"), b"03 0A5AA0FA 80>"), grays);
    assert_eq!(inline("/Width 2 /Height 2 /BitsPerComponent 8 /ColorSpace /DeviceGray", &[10, 90, 160, 250]), grays);
    assert_eq!(inline("/W 2 /H 2 /BPC 1 /CS /P", &[0x40, 0x80]), [[20; 3], [200; 3], [200; 3], [20; 3]]);
    assert_eq!(inline("/W 2 /H 2 /IM true /D [1 0]", &[0x40, 0x80]), [WHITE, [0; 3], [0; 3], WHITE]);
}

/// Tiras de imagen de menos de un píxel: llenan los que tocan, derechas o giradas un cuarto de vuelta.
#[test]
fn thin_images_fill_their_pixels() {
    for (cm, at, clear) in [
        ("40 0 0 .12 30 49.3", (50, 50), (50, 49)),
        ("40 0 0 -.12 30 49.3", (50, 50), (50, 49)),
        ("0 40 -.12 0 50.6 30", (50, 50), (49, 50)),
        (".2 0 0 .2 50.3 49.3", (50, 50), (51, 50)),
    ] {
        let p = draw("", format!("q {cm} cm BI /W 1 /H 1 /BPC 8 /CS /G /F /AHx ID 00> EI Q"), &[]);
        assert_eq!((p.at(at.0, at.1), p.at(clear.0, clear.1)), ([0; 3], WHITE), "{cm}");
    }
}

/// Una imagen grande con Flate se lee en flujo; tiene que dar lo mismo que sin comprimir, con cualquier predictor.
#[test]
fn streamed_equals_whole() {
    const W: usize = 6000;
    const H: usize = 3000;
    let mut state = 1u32;
    let mut raw = vec![0u8; W * H];
    for (i, v) in raw.iter_mut().enumerate() {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *v = ((i % W / 40 * 7 + i / W / 30 * 11) % 200) as u8 + (state >> 27) as u8;
    }
    // zlib con bloques sin comprimir.
    let store = |data: &[u8]| {
        let mut out = vec![0x78, 1];
        let mut blocks = data.chunks(65535).peekable();
        while let Some(b) = blocks.next() {
            out.push(blocks.peek().is_none() as u8);
            out.extend((b.len() as u16).to_le_bytes());
            out.extend((!(b.len() as u16)).to_le_bytes());
            out.extend(b);
        }
        let (a, b) = data.iter().fold((1u32, 0u32), |(a, b), &v| ((a + v as u32) % 65521, (a + v as u32 + b) % 65521));
        out.extend((b << 16 | a).to_be_bytes());
        out
    };
    let (mut up, mut tiff) = (Vec::with_capacity(W * H + H), raw.clone());
    for (y, row) in raw.chunks(W).enumerate() {
        // Alterna Up y Sub.
        up.push(if y % 2 == 0 { 2 } else { 1 });
        up.extend((0..W).map(|x| {
            let before =
                if y % 2 == 0 { y.checked_sub(1).map(|p| raw[p * W + x]) } else { x.checked_sub(1).map(|p| row[p]) };
            row[x].wrapping_sub(before.unwrap_or(0))
        }));
    }
    for row in tiff.chunks_mut(W) {
        (1..W).rev().for_each(|x| row[x] = row[x].wrapping_sub(row[x - 1]));
    }
    let image = |d: &str, data: &[u8]| {
        let head = format!("/Subtype /Image /Width {W} /Height {H} /ColorSpace /DeviceGray /BitsPerComponent 8 {d}");
        show(&[stream(&head, data)]).0
    };
    let whole = image("", &raw);
    let flate = |p: u8| format!("/Filter /FlateDecode /DecodeParms << /Predictor {p} /Columns {W} >>");
    assert!(whole == image(&flate(1), &store(&raw)), "sin predictor");
    assert!(whole == image(&flate(15), &store(&up)), "PNG");
    assert!(whole == image(&flate(2), &store(&tiff)), "TIFF");
    // Cortada a la mitad pinta la mitad de arriba.
    let cut = image(&flate(1), &store(&raw)[..W * H / 2]);
    assert!(whole[..100 * 3 * 48] == cut[..100 * 3 * 48], "cortada");
}

/// Mosaicos y grupos con pinturas de este carril: imagen y sombreado en la celda, estarcido con mosaico de tinta y
/// celda fuera de la página que una copia mete dentro.
#[test]
fn paints_inside_tilings() {
    let bitmap = stream("/Subtype /Image /Width 2 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8", &[10, 200]);
    let cell = |d: &str| {
        let d = format!(
            "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 20 20] /Resources << /XObject << /I 5 0 R >> >> {d}"
        );
        stream(&d, b"20 0 0 20 0 0 cm /I Do")
    };
    let page = |ops: &str, d: &str| {
        let stencil = stream("/Subtype /Image /Width 2 /Height 1 /ImageMask true", &[0b0100_0000]);
        draw(
            "/Pattern << /P 6 0 R >> /XObject << /M 7 0 R >>",
            format!("/Pattern cs /P scn {ops}"),
            &[bitmap.clone(), cell(d), stencil],
        )
    };
    let row = |p: &Page| [5, 15, 25, 35, 65].map(|x| p.at(x, 95)[0]);
    let near_origin = "/XStep 20 /YStep 20";
    assert_eq!(row(&page("0 0 100 100 re f", near_origin)), [10, 200, 10, 200, 10]);
    // La celda de origen cae a 1000 puntos de la página.
    let far = "/XStep 20 /YStep 20 /Matrix [1 0 0 1 1000 1000]";
    assert_eq!(row(&page("0 0 100 100 re f", far)), [10, 200, 10, 200, 10]);
    // El estarcido deja ver la mitad izquierda; con un paso enorme solo hay una casilla.
    assert_eq!(row(&page("100 0 0 100 0 0 cm /M Do", near_origin)), [10, 200, 10, 200, 255]);
    assert_eq!(row(&page("100 0 0 100 0 0 cm /M Do", "/XStep 1000000 /YStep 1000000")), [10, 200, 255, 255, 255]);
    // Sin color propio: el color va en el espacio que acompaña a /Pattern.
    let tint = stream(
        "/PatternType 1 /PaintType 2 /TilingType 1 /BBox [0 0 9 9] /XStep 9 /YStep 9 /Resources << >>",
        b"0 0 9 9 re f",
    );
    let spaces = format!("/Pattern << /P 5 0 R >> /ColorSpace << /C [/Pattern [/Separation /N /DeviceRGB {TINT}]] >>");
    let p = draw(&spaces, "/C cs 1 /P scn 0 0 100 100 re f", &[tint]);
    assert!(near(p.at(50, 50), [255, 51, 0], 1), "{:?}", p.at(50, 50));
}

#[test]
fn none_leaves_no_mark() {
    let none = "[/Separation /None /DeviceGray << /FunctionType 2 /Domain [0 1] /N 1 >>]";
    for cs in [none.to_string(), format!("[/Indexed {none} 1 <00FF>]")] {
        let dict = format!("/Subtype /Image /Width 1 /Height 1 /BitsPerComponent 8 /ColorSpace {cs}");
        assert_eq!(show(&[stream(&dict, &[1])]).at(50, 50), GREEN);
    }
    let sh = format!(
        "/Shading << /S << /ShadingType 2 /ColorSpace {none} /Coords [0 0 100 0]
        /Function << /FunctionType 2 /Domain [0 1] /N 1 >> >> >>"
    );
    assert_eq!(draw(&sh, "0 1 0 rg 0 0 100 100 re f /S sh", &[]).at(50, 50), GREEN);
}

#[test]
fn one_byte_predictor_rows() {
    // Más de 4 MiB antes de deshacer el predictor, menos después.
    let z = std::process::Command::new("python3")
        .args(["-c", "import sys,zlib;sys.stdout.buffer.write(zlib.compress(bytes([0,80])*2250000))"])
        .output()
        .unwrap();
    assert!(z.status.success());
    let dict = "/Width 1500 /Height 1500 /BitsPerComponent 8 /ColorSpace /DeviceGray
        /Filter /FlateDecode /DecodeParms << /Predictor 15 /Columns 1 >>";
    let image = stream(&format!("/Subtype /Image {dict}"), &z.stdout);
    assert_eq!(show(&[image]).at(50, 98), [80; 3]);
    let mut content = format!("100 0 0 100 0 0 cm BI {dict} ID ").into_bytes();
    content.extend(z.stdout);
    content.extend(b" EI");
    let doc = pdf("", &content, &[]);
    let img = Page(render(&doc, &doc.page(0).unwrap(), 100, 100, &Options::default()).unwrap());
    assert_eq!(img.at(50, 98), [80; 3]);
}

/// Una imagen que además es la máscara de otra se lee de dos maneras, y ninguna le vale a la otra.
#[test]
fn image_that_is_also_a_mask() {
    let image = |d: &str, data: &[u8]| {
        let head = "/Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8";
        stream(&format!("{head} {d}"), data)
    };
    let four = [255, 0, 0, 10, 20, 30, 0, 255, 0, 255, 0, 0];
    let images = [image("", &four), image("/SMask 5 0 R", &four)];
    let at = |ops: &str| quads(&draw("/XObject << /I 5 0 R /M 6 0 R >>", ops, &images));
    let expected = [RED, [10, 20, 30], GREEN, RED];
    assert_eq!(at("q 100 0 0 100 0 0 cm /M Do /I Do Q"), expected);
    let content = "100 0 0 100 0 0 cm /I Do 1 0 0 1 5 0 cm /M Do";
    assert_eq!(at(content), at(&content.replace("/I Do", "/M Do /I Do")));
}

/// Una imagen que no se puede leer no deja nada: tampoco sus bordes, que repasarían los de la figura de debajo.
#[test]
fn broken_images_leave_no_edges() {
    let bad = stream("/Subtype /Image /Width 2 /Height 2 /Filter /DCTDecode /ColorSpace /DeviceRGB", b"nada");
    let draw = |ops: &str| {
        let doc = pdf(
            "/XObject << /I 5 0 R >>",
            format!("20.3 0 0 30.7 10.6 9.4 cm {ops}").as_bytes(),
            std::slice::from_ref(&bad),
        );
        render(&doc, &doc.page(0).unwrap(), 100, 100, &Options::default()).unwrap()
    };
    assert!(draw("0 0 1 1 re f /I Do") == draw("0 0 1 1 re f"));
}
