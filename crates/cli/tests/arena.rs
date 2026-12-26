//! El adaptador de punta a punta, contra las imágenes que `tests/gen.py` calcula sin pasar por el motor.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// Directorio con los PDF y las imágenes esperadas, generados una sola vez.
fn corpus() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("arena");
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/gen.py");
        assert!(Command::new("python3").arg(script).arg(&dir).status().expect("python3").success());
        dir
    })
}

fn file(name: &str) -> String {
    corpus().join(name).to_str().unwrap().to_owned()
}

/// Líneas de la salida estándar y código de salida. Morir por una señal ya es un fallo.
fn run(threads: usize, args: &[&str]) -> (Vec<String>, i32) {
    let out = Command::new(env!("CARGO_BIN_EXE_graimito"))
        .args(args)
        .env("GRAIMITO_THREADS", threads.to_string())
        .output()
        .unwrap();
    let code = out.status.code().unwrap_or_else(|| panic!("{args:?} acabó con una señal: {:?}", out.status));
    let lines: Vec<String> = String::from_utf8(out.stdout).unwrap().lines().map(String::from).collect();
    assert!(lines.iter().all(|l| l.starts_with("{\"paso\":\"") && l.ends_with('}')), "{lines:?}");
    assert!(lines[0].starts_with("{\"paso\":\"motor\",\"nombre\":\"GraimitoPDF\",\"version\":\""), "{lines:?}");
    (lines, code)
}

fn same(a: &str, b: &str) {
    assert!(std::fs::read(a).unwrap() == std::fs::read(b).unwrap(), "{a} y {b} difieren");
}

/// El tiempo que declara una línea.
fn seconds(line: &str) -> f64 {
    line.split("\"s\":").nth(1).and_then(|s| s.split(',').next()).unwrap().parse().unwrap()
}

const NO_PAGE: &str = "\"error\":\"la página no existe\"}";

#[test]
fn pages_match_the_expected_images() {
    for pdf in ["base", "variante"] {
        for (side, sizes) in [(400, ["[400,200]", "[100,400]"]), (200, ["[200,100]", "[50,200]"])] {
            for threads in [1, 4, 8] {
                let prefix = file(&format!("sale_{pdf}_{side}_{threads}"));
                let (lines, code) = run(threads, &[&file(&format!("{pdf}.pdf")), &side.to_string(), &prefix, "2", "1"]);
                assert_eq!((lines.len(), code), (4, 0), "{lines:?}");
                assert!(lines[1].starts_with("{\"paso\":\"abrir\",\"s\":") && lines[1].ends_with(",\"paginas\":2}"));
                for (line, n, pt, px) in
                    [(&lines[2], 2, "[100.000,400.000]", sizes[1]), (&lines[3], 1, "[200.000,100.000]", sizes[0])]
                {
                    assert!(line.starts_with(&format!("{{\"paso\":\"pagina\",\"n\":{n},\"s\":")), "{line}");
                    assert!(line.ends_with(&format!(",\"pt\":{pt},\"px\":{px}}}")), "{line}");
                    assert!(seconds(line) > 0.0);
                    same(&format!("{prefix}_p{n}.ppm"), &file(&format!("esperado_{side}_p{n}.ppm")));
                }
            }
        }
    }
}

#[test]
fn pages_that_do_not_exist() {
    let (base, prefix) = (file("base.pdf"), file("sale_no"));
    let (lines, code) = run(4, &[&base, "200", &prefix, "3", "1", "0", "-7", "dos", ""]);
    assert_eq!((lines.len(), code), (8, 1), "{lines:?}");
    assert_eq!(lines[2], format!("{{\"paso\":\"pagina\",\"n\":3,{NO_PAGE}"));
    same(&format!("{prefix}_p1.ppm"), &file("esperado_200_p1.ppm"));
    assert!(lines[4..].iter().all(|l| *l == format!("{{\"paso\":\"pagina\",{NO_PAGE}")), "{lines:?}");
}

#[test]
fn sizes_and_arguments_that_make_no_sense() {
    let (base, prefix) = (file("base.pdf"), file("sale_lado"));
    for side in ["0", "-1", "abc", "", "1e3", "99999999999999999999"] {
        let (lines, code) = run(1, &[&base, side, &prefix, "1"]);
        assert_eq!((lines.len(), code), (2, 1), "{side}: {lines:?}");
        assert!(lines[1].starts_with("{\"paso\":\"abrir\",\"error\":\""), "{lines:?}");
    }
    // Un lado enorme es un límite de la página, no del documento.
    let (lines, code) = run(1, &[&base, "99999999", &prefix, "1"]);
    assert_eq!((lines.len(), code), (3, 1), "{lines:?}");
    assert!(lines[2].starts_with("{\"paso\":\"pagina\",\"n\":1,\"error\":\""), "{lines:?}");
    // El fichero no existe, o no se puede escribir la imagen.
    let (lines, code) = run(1, &[&file("nadie.pdf"), "100", &prefix, "1"]);
    assert_eq!((lines.len(), code), (2, 1), "{lines:?}");
    assert!(lines[1].starts_with("{\"paso\":\"abrir\",\"error\":\""), "{lines:?}");
    assert_eq!(run(1, &[&base, "100", &file("no/hay/tal/sitio"), "1"]).1, 1);
    // Faltan argumentos: ni una línea, salida 2.
    let out = Command::new(env!("CARGO_BIN_EXE_graimito")).args([&base, "100", &prefix]).output().unwrap();
    assert_eq!((out.status.code(), out.stdout.len()), (Some(2), 0));
}

#[test]
fn broken_files_end_cleanly() {
    let prefix = file("sale_roto");
    // La segunda página es una referencia a un objeto que no existe; la primera sigue saliendo bien.
    let (lines, code) = run(4, &[&file("referencia.pdf"), "200", &prefix, "2", "1"]);
    assert_eq!((lines.len(), code), (4, 1), "{lines:?}");
    assert!(lines[2].starts_with("{\"paso\":\"pagina\",\"n\":2,\"error\":\""), "{lines:?}");
    same(&format!("{prefix}_p1.ppm"), &file("esperado_200_p1.ppm"));
    // Un árbol que solo se contiene a sí mismo: promete dos páginas y no tiene ninguna.
    let (lines, code) = run(4, &[&file("ciclo.pdf"), "200", &prefix, "1", "2"]);
    assert_eq!((lines.len(), code), (4, 1), "{lines:?}");
    assert!(lines[2..].iter().all(|l| l.contains("\"error\":")), "{lines:?}");
    // Truncado por cualquier sitio: se abra o no, nunca una señal ni una línea a medias (lo mira `run`).
    let whole = std::fs::read(file("base.pdf")).unwrap();
    let cut = file("truncado.pdf");
    for len in (0..whole.len()).step_by(53) {
        std::fs::write(&cut, &whole[..len]).unwrap();
        let (lines, code) = run(1, &[&cut, "100", &prefix, "2", "1"]);
        let failed = lines.iter().any(|l| l.contains("\"error\":"));
        assert_eq!(code, failed as i32, "cortado en {len}: {lines:?}");
        assert!(len > 200 || code == 1, "cortado en {len}: {lines:?}");
    }
}

#[test]
fn a_tree_200_000_levels_deep() {
    let (lines, code) = run(4, &[&file("profundo.pdf"), "20", &file("sale_hondo"), "1"]);
    assert_eq!((lines.len(), code), (3, 0), "{lines:?}");
    assert!(
        lines[1].ends_with(",\"paginas\":1}") && lines[2].ends_with(",\"pt\":[20.000,10.000],\"px\":[20,10]}"),
        "{lines:?}"
    );
    let total = seconds(&lines[1]) + seconds(&lines[2]);
    assert!(total < 1.0, "abrir y saltar al fondo: {total} s");
}

/// Un lote ya masticado se cobra como figura a figura: si no, la época se cortaría en otro sitio según en cuántos trozos
/// se infle el contenido, que depende de los hilos.
#[test]
fn batch_epochs_do_not_depend_on_threads() {
    let mut content = String::new();
    for i in 0..120 {
        let (x, y) = ((i % 10) as f64 * 50.0 + 5.37, (i / 10) as f64 * 40.0 + 5.21);
        content += &format!("0 .5 0 rg {x} {y} 20.111 30 re f {} {y} 15 30 re f\n", x + 20.111);
        for j in 0..700 {
            content += &format!("{} {} .4 .3 re f\n", (i * 7 + j) % 500, (i + j * 3) % 500);
        }
        content += &format!("{x} {y} m {}{} {y} l f\n", format!("{x} {} l ", y + 9.3).repeat(40), x + 20.3);
    }
    // En bloques sin comprimir, que también se inflan por trozos.
    let mut data = b"\x78\x01".to_vec();
    for part in content.as_bytes().chunks(65535) {
        let n = part.len() as u16;
        data.extend([&[0][..], &n.to_le_bytes(), &(!n).to_le_bytes(), part].concat());
    }
    data.extend(b"\x01\0\0\xff\xff");
    let head = "%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj 2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 500 500] /Contents 4 0 R /Resources << >> >> endobj\n";
    let stream = format!("4 0 obj << /Filter /FlateDecode /Length {} >> stream\n", data.len());
    let end = b"\nendstream endobj\ntrailer << /Root 1 0 R >>";
    let pdf = file("lotes.pdf");
    std::fs::write(&pdf, [head.as_bytes(), stream.as_bytes(), &data, end].concat()).unwrap();
    for threads in ["1", "2", "8"] {
        let mut c = Command::new(env!("CARGO_BIN_EXE_graimito"));
        c.args([&pdf, "1000", &file(&format!("lotes_{threads}")), "1"]);
        assert!(c.env("GRAIMITO_THREADS", threads).env("GRAIMITO_EPOCH", "1000000").output().unwrap().status.success());
    }
    same(&file("lotes_1_p1.ppm"), &file("lotes_2_p1.ppm"));
    same(&file("lotes_1_p1.ppm"), &file("lotes_8_p1.ppm"));
}

/// Escribe `name` con estos objetos, del 1 en adelante. `<<…>>|datos` es un flujo.
fn write_pdf(name: &str, objects: &[String]) -> String {
    let body = objects.iter().enumerate().map(|(i, o)| match o.split_once('|') {
        Some((d, data)) => {
            format!("{} 0 obj << /Length {} {d} >> stream\n{data}\nendstream endobj\n", i + 1, data.len())
        }
        None => format!("{} 0 obj << {o} >> endobj\n", i + 1),
    });
    std::fs::write(file(name), format!("%PDF-1.7\n{}trailer << /Root 1 0 R >>", body.collect::<String>())).unwrap();
    file(name)
}

/// Dibuja con épocas de `epoch` bytes. ¿Ha salido bien?
fn with_epoch(epoch: u32, args: &[&str]) -> bool {
    let mut c = Command::new(env!("CARGO_BIN_EXE_graimito"));
    c.args(args).env("GRAIMITO_EPOCH", epoch.to_string()).output().unwrap().status.success()
}

/// Un formulario que empieza por una figura diminuta que no sirve de mota: guardarlo no puede cambiar lo que cuesta.
#[test]
fn epochs_do_not_depend_on_earlier_pages() {
    let pair = |i: usize| {
        let (x, y) = ((i * 7 % 450) as f64 + 0.37, (i * 13 % 450) as f64 + 0.21);
        format!(".{} .5 0 rg {x} {y} 20.111 20 re f {} {y} 15 20 re f 0 0 1 rg /X Do\n", i % 10, x + 20.111)
    };
    let page = |c: usize| {
        format!(
            "/Type /Page /Parent 2 0 R /MediaBox [0 0 500 500] /Contents {c} 0 R /Resources << /XObject << /X 7 0 R >> >>"
        )
    };
    let pdf = write_pdf(
        "paginas.pdf",
        &[
            "/Type /Catalog /Pages 2 0 R".into(),
            "/Type /Pages /Count 2 /Kids [3 0 R 4 0 R]".into(),
            page(5),
            page(6),
            format!("|{}", "0 0 1 rg 9 9 .4 .3 re f 0 0 1 rg /X Do ".repeat(3)),
            format!("|{}", (0..4000).map(pair).collect::<String>()),
            "/Type /XObject /Subtype /Form /BBox [-9 -9 999 999] /Resources << >>|0 1 0 rg 10 10 .2 .2 re 10.4 10.4 .2 .2 re f 20 20 5 5 re f".into(),
        ],
    );
    assert!(with_epoch(600_000, &[&pdf, "700", &file("sola"), "2"]));
    assert!(with_epoch(600_000, &[&pdf, "700", &file("detras"), "1", "2"]));
    same(&file("sola_p2.ppm"), &file("detras_p2.ppm"));
}

/// Lo que no es de la cinta se devuelve una sola vez, aunque la época se corte dentro o se deshaga lo pintado: si no, la
/// cuenta quedaba por debajo de cero y se cortaba tras cada operador hasta perder la página.
#[test]
fn memory_outside_the_tape_is_returned_once() {
    let form = "/Type /XObject /Subtype /Form /BBox [-9 -9 999 999]";
    let page =
        |res: &str| format!("/Type /Page /Parent 2 0 R /MediaBox [0 0 500 500] /Contents 4 0 R /Resources << {res} >>");
    let head = |res: &str| {
        ["/Type /Catalog /Pages 2 0 R".to_string(), "/Type /Pages /Count 1 /Kids [3 0 R]".into(), page(res)]
    };
    let rects = |n: usize| (0..n).map(|i| format!("{} {} 5 5 re f ", i % 490, i * 7 % 490)).collect::<String>();
    // Tan anidados que el último va en otra pila.
    let mut nested = head("/XObject << /X 5 0 R >>").to_vec();
    nested.push(format!("|0 1 0 rg /X Do 1 0 0 rg {}", rects(20_000)));
    nested.extend((6..405).map(|n| format!("{form} /Resources << /XObject << /X {n} 0 R >> >>|/X Do")));
    nested.push(format!("{form}|{}", rects(8000)));
    assert!(with_epoch(1_000_000, &[&write_pdf("hondos.pdf", &nested), "700", &file("hondos"), "1"]));
    // Una casilla que se deshace, con un formulario que ocupa mucho y pinta poco.
    let mut tiles = head("/Pattern << /P 5 0 R >>").to_vec();
    tiles.push(format!("|/Pattern cs /P scn 0 0 500 500 re f 0 0 1 rg {}", rects(10_000)));
    tiles.push("/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 10 10] /XStep 10 /YStep 10 /Resources << /XObject << /X 6 0 R >> >>|1 .8 .5 rg /X Do /X Do".into());
    tiles.push(format!(
        "/Type /XObject /Subtype /Form /BBox [0 0 8 8]|{}{}",
        "1 1 1 1 re f ".repeat(20),
        " ".repeat(1_000_000)
    ));
    assert!(with_epoch(96 << 20, &[&write_pdf("casillas.pdf", &tiles), "700", &file("casillas"), "1"]));
}

/// Lo que se cobra por las imágenes, y con ello dónde se cortan las épocas, no depende de los hilos: si dependiera, los
/// bordes que comparten dos figuras a los dos lados de un corte saldrían distintos.
#[test]
fn image_epochs_do_not_depend_on_threads() {
    let mut content = String::new();
    for i in 0..100 {
        let (x, y) = ((i % 10) as f64 * 50.0 + 5.37, (i / 10) as f64 * 50.0 + 5.21);
        content += &format!("{x} {y} 20.111 30 re f q 500 0 0 500 0 0 cm /X Do Q {} {y} 15 30 re f\n", x + 20.111);
    }
    let blank = "81FF".repeat(2000 / 8 * 2000 / 128 + 1);
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 500] /Contents 4 0 R /Resources << /XObject << /X 5 0 R >> >> >>"
            .to_string(),
        format!("<< /Length {} >> stream\n{content}\nendstream", content.len()),
        format!(
            "<< /Subtype /Image /Width 2000 /Height 2000 /ImageMask true /Filter [/AHx /RL] /Length {} >> stream\n{blank}>\nendstream",
            blank.len() + 1
        ),
    ];
    let body: String = objects.iter().enumerate().map(|(i, o)| format!("{} 0 obj {o} endobj\n", i + 1)).collect();
    let pdf = file("epocas.pdf");
    std::fs::write(&pdf, format!("%PDF-1.7\n{body}trailer << /Root 1 0 R >>")).unwrap();
    for threads in [1, 4, 8] {
        assert_eq!(run(threads, &[&pdf, "1000", &file(&format!("epocas_{threads}")), "1"]).1, 0);
    }
    same(&file("epocas_1_p1.ppm"), &file("epocas_4_p1.ppm"));
    same(&file("epocas_1_p1.ppm"), &file("epocas_8_p1.ppm"));
}
