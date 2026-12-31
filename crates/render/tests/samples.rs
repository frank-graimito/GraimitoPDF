//! Píxeles donde coinciden bordes de varias figuras: error contra una verdad propia de 32 × 32 muestras por
//! píxel, antes (escala 1 sin repaso, `Options { k: Some(1) }`) y después (lo que sale por defecto).
//! Páginas de 100 × 100 puntos a 100 píxeles; las escenas se escriben en píxeles, con `y` hacia abajo. Las figuras
//! van con sombreados de color constante: entre colores lisos no hay repaso.
//!
//! Errores medios en niveles (0..255), antes → después, tal como los imprime cada prueba (`--nocapture`):
//! mitades 0,533 → 0,046 · estrella 1,921 → 0,089 · recorte igual al relleno 0,917 → 0,039 ·
//! paralelas finas 32,585 → 0,939 · grupo con opacidad 0,382 → 0,088. Lo que queda es el grano de 8 × 8
//! muestras frente a 32 × 32: hasta 1/16 de píxel por borde en los píxeles repasados. En las paralelas, además, el
//! contorno del bloque: allí las tiras no llenan el píxel entre todas, nada delata que comparten borde y se
//! quedan como a escala 1.
use gr_doc::Doc;
use gr_render::{Options, render};

type Poly = Vec<(f64, f64)>;

/// Una figura opaca, con su recorte si lo tiene.
struct Item {
    poly: Poly,
    rgb: [f64; 3],
    clip: Option<Poly>,
}

fn item(poly: &[(f64, f64)], rgb: [f64; 3]) -> Item {
    Item { poly: poly.to_vec(), rgb, clip: None }
}

/// Lo que se compone junto: sus figuras, opacas entre sí, y la opacidad con la que el conjunto va al fondo.
struct Part {
    items: Vec<Item>,
    alpha: f64,
}

fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Poly {
    vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
}

fn turn(p: &[(f64, f64)], degrees: f64, (cx, cy): (f64, f64)) -> Poly {
    let (s, c) = degrees.to_radians().sin_cos();
    p.iter().map(|&(x, y)| (cx + c * (x - cx) - s * (y - cy), cy + s * (x - cx) + c * (y - cy))).collect()
}

fn path(p: &[(f64, f64)]) -> String {
    let mut s = format!("{} {} m", p[0].0, p[0].1);
    p[1..].iter().for_each(|(x, y)| s += &format!(" {x} {y} l"));
    s + " h"
}

/// Con `flat`, de color liso; si no, con un sombreado que da ese mismo color en todas partes.
fn draw_items(items: &[Item], flat: bool) -> String {
    let one = |i: &Item| {
        let clip = i.clip.as_ref().map_or(String::new(), |c| format!("{} W n ", path(c)));
        let paint = match flat {
            true => format!("{} {} {} rg", i.rgb[0], i.rgb[1], i.rgb[2]),
            false => format!("/Pattern cs /P{} scn", COLORS.iter().position(|c| *c == i.rgb).unwrap()),
        };
        format!("q {clip}{paint} {} f Q\n", path(&i.poly))
    };
    items.iter().map(one).collect()
}

/// Los sombreados de `draw_items`: `/P0`, `/P1`…, uno por color.
fn shadings() -> String {
    let one = |(n, [r, g, b]): (usize, &[f64; 3])| {
        let f = format!("<< /FunctionType 2 /Domain [0 1] /C0 [{r} {g} {b}] /C1 [{r} {g} {b}] /N 1 >>");
        let axial = "/ShadingType 2 /ColorSpace /DeviceRGB /Coords [0 0 1 0] /Extend [true true]";
        format!("/P{n} << /PatternType 2 /Shading << {axial} /Function {f} >> >> ")
    };
    format!("/Pattern << {}>>", COLORS.iter().enumerate().map(one).collect::<String>())
}

/// PDF de una página con el contenido `content` (en píxeles, `y` hacia abajo) y los objetos `extra`, desde el 5.
fn pdf(resources: &str, content: &str, extra: &[String]) -> Doc {
    let content = format!("1 0 0 -1 0 100 cm\n{content}");
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!("<< /Type /Page /Parent 2 0 R /Contents 4 0 R /MediaBox [0 0 100 100] /Resources << {resources} >> >>"),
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

/// Cada parte con opacidad es un grupo aislado (un Form con /Group) pintado con su `ca`.
fn scene(parts: &[Part]) -> Doc {
    let (mut content, mut names, mut extra) = (String::new(), String::new(), Vec::new());
    for p in parts {
        if p.alpha == 1.0 {
            content += &draw_items(&p.items, false);
            continue;
        }
        let (n, body) = (extra.len(), draw_items(&p.items, false));
        extra.push(format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency /I true >> /Resources << {} >> /Length {} >>\nstream\n{body}\nendstream",
            shadings(),
            body.len()
        ));
        names += &format!("/F{n} {} 0 R ", 5 + n);
        content += &format!("q /A{n} gs /F{n} Do Q\n");
    }
    let states: String = parts
        .iter()
        .filter(|p| p.alpha != 1.0)
        .enumerate()
        .map(|(n, p)| format!("/A{n} << /ca {} >> ", p.alpha))
        .collect();
    pdf(&format!("{} /XObject << {names}>> /ExtGState << {states}>>", shadings()), &content, &extra)
}

fn inside(p: &[(f64, f64)], x: f64, y: f64) -> bool {
    let mut turns = 0;
    for (i, &(x0, y0)) in p.iter().enumerate() {
        let (x1, y1) = p[(i + 1) % p.len()];
        if (y0 <= y) != (y1 <= y) && x0 + (y - y0) * (x1 - x0) / (y1 - y0) <= x {
            turns += if y1 > y0 { 1 } else { -1 };
        }
    }
    turns != 0
}

/// La página con 32 × 32 muestras por píxel, compuestas una a una y promediadas.
fn truth(parts: &[Part]) -> Vec<u8> {
    const S: usize = 32;
    let reach = |p: &[(f64, f64)]| {
        p.iter().fold((f64::MAX, f64::MAX, f64::MIN, f64::MIN), |b, q| {
            (b.0.min(q.0), b.1.min(q.1), b.2.max(q.0), b.3.max(q.1))
        })
    };
    let boxes: Vec<Vec<_>> = parts.iter().map(|p| p.items.iter().map(|i| reach(&i.poly)).collect()).collect();
    let mut out = Vec::with_capacity(100 * 100 * 3);
    for py in 0..100 {
        for px in 0..100 {
            let (fx, fy) = (px as f64, py as f64);
            let near = |b: &(f64, f64, f64, f64)| b.0 < fx + 1.0 && b.2 > fx && b.1 < fy + 1.0 && b.3 > fy;
            let mut sum = [0.0; 3];
            for s in 0..S * S {
                let (x, y) = (fx + ((s % S) as f64 + 0.5) / S as f64, fy + ((s / S) as f64 + 0.5) / S as f64);
                let mut c = [1.0; 3];
                for (p, boxes) in parts.iter().zip(&boxes) {
                    let hit =
                        |(i, _): &(&Item, _)| inside(&i.poly, x, y) && i.clip.as_ref().is_none_or(|k| inside(k, x, y));
                    if let Some((top, _)) = p.items.iter().zip(boxes).rev().filter(|(_, b)| near(b)).find(hit) {
                        c = std::array::from_fn(|k| p.alpha * top.rgb[k] + (1.0 - p.alpha) * c[k]);
                    }
                }
                (0..3).for_each(|k| sum[k] += c[k]);
            }
            out.extend(sum.map(|v| (255.0 * v / (S * S) as f64 + 0.5).floor() as u8));
        }
    }
    out
}

fn draw(doc: &Doc, fine: bool) -> Vec<u8> {
    let opts = if fine { Options::default() } else { Options { k: Some(1) } };
    render(doc, &doc.page(0).unwrap(), 100, 100, &opts).unwrap()
}

fn dif(a: &[u8], b: &[u8]) -> f64 {
    a.iter().zip(b).map(|(a, b)| a.abs_diff(*b) as f64).sum::<f64>() / a.len() as f64
}

/// Error medio contra la verdad, antes y después del repaso.
fn errors(name: &str, parts: &[Part]) -> (f64, f64) {
    let (doc, truth) = (scene(parts), truth(parts));
    let (before, after) = (dif(&draw(&doc, false), &truth), dif(&draw(&doc, true), &truth));
    println!("{name}: antes {before:.3}, después {after:.3}");
    (before, after)
}

fn plain(items: Vec<Item>) -> Vec<Part> {
    vec![Part { items, alpha: 1.0 }]
}

const BLACK: [f64; 3] = [0.0; 3];
const RED: [f64; 3] = [1.0, 0.0, 0.0];
const BLUE: [f64; 3] = [0.0, 0.0, 1.0];
const GREEN: [f64; 3] = [0.0, 0.6, 0.2];
const COLORS: [[f64; 3]; 4] = [RED, BLUE, GREEN, BLACK];

#[test]
fn complementary_halves_leave_no_seam() {
    // Dos rectángulos negros que se reparten la columna 50 y dos triángulos de color que comparten una diagonal.
    let items = vec![
        item(&rect(10.0, 5.0, 50.5, 45.0), BLACK),
        item(&rect(50.5, 5.0, 90.0, 45.0), BLACK),
        item(&[(10.0, 55.0), (90.3, 55.0), (10.0, 95.7)], RED),
        item(&[(90.3, 55.0), (90.3, 95.7), (10.0, 95.7)], BLUE),
    ];
    let doc = scene(&plain(items));
    let column = |img: &[u8]| (6..44).map(|y| img[(y * 100 + 50) * 3]).max().unwrap();
    assert_eq!(column(&draw(&doc, false)), 64, "sin repaso, un cuarto de blanco en la unión");
    assert_eq!(column(&draw(&doc, true)), 0);
    let items = vec![
        item(&rect(10.0, 5.0, 50.5, 45.0), BLACK),
        item(&rect(50.5, 5.0, 90.0, 45.0), BLACK),
        item(&[(10.0, 55.0), (90.3, 55.0), (10.0, 95.7)], RED),
        item(&[(90.3, 55.0), (90.3, 95.7), (10.0, 95.7)], BLUE),
    ];
    let (before, after) = errors("mitades", &plain(items));
    assert!(before > 0.4 && after < 0.06, "{before} {after}");
}

/// Entre colores lisos se queda la raya que deja multiplicar coberturas: la enseñan todos los lectores.
#[test]
fn flat_colours_keep_their_seam() {
    let halves = [item(&rect(10.0, 5.0, 50.5, 45.0), BLACK), item(&rect(50.5, 5.0, 90.0, 45.0), BLACK)];
    let doc = pdf("", &draw_items(&halves, true), &[]);
    assert_eq!(draw(&doc, true), draw(&doc, false));
    assert_eq!(draw(&doc, true)[(20 * 100 + 50) * 3], 64);
}

#[test]
fn sectors_sharing_a_vertex() {
    let (cx, cy, r, n) = (50.3, 49.6, 44.0, 14);
    let at = |i: usize| {
        let a = (i as f64 + 0.31) * std::f64::consts::TAU / n as f64;
        (cx + r * a.cos(), cy + r * a.sin())
    };
    let items = (0..n).map(|i| item(&[(cx, cy), at(i), at(i + 1)], COLORS[i % COLORS.len()])).collect();
    let (before, after) = errors("estrella", &plain(items));
    assert!(before > 1.5 && after < 0.1, "{before} {after}");
}

#[test]
fn clip_equal_to_fill() {
    let shape = vec![(20.3, 15.2), (85.6, 40.9), (30.1, 88.4)];
    let items = vec![Item { poly: shape.clone(), rgb: BLACK, clip: Some(shape) }];
    let (before, after) = errors("recorte igual al relleno", &plain(items));
    assert!(before > 0.7 && after < 0.05, "{before} {after}");
}

#[test]
fn thin_parallel_strips() {
    // 220 tiras contiguas de 0,37 px, rojas y azules, giradas 9°: nada de blanco entre ellas.
    let strip = |i: usize| rect(8.0 + 0.37 * i as f64, 10.0, 8.0 + 0.37 * (i + 1) as f64, 90.0);
    let items = (0..220).map(|i| item(&turn(&strip(i), 9.0, (50.0, 50.0)), [RED, BLUE][i % 2])).collect();
    let (before, after) = errors("paralelas finas", &plain(items));
    assert!(before > 25.0 && after < 1.0, "{before} {after}");
}

#[test]
fn group_with_opacity() {
    // Dos mitades opacas dentro de un grupo al 50 % sobre un fondo que también comparte borde con otro.
    let back = vec![item(&rect(5.0, 5.0, 48.4, 95.0), GREEN), item(&rect(48.4, 5.0, 95.0, 95.0), BLACK)];
    let group = vec![
        item(&[(15.0, 15.0), (61.7, 15.0), (40.2, 85.0), (15.0, 85.0)], RED),
        item(&[(61.7, 15.0), (85.0, 15.0), (85.0, 85.0), (40.2, 85.0)], BLUE),
    ];
    let parts = vec![Part { items: back, alpha: 1.0 }, Part { items: group, alpha: 0.5 }];
    let (before, after) = errors("grupo con opacidad", &parts);
    assert!(before > 0.3 && after < 0.11, "{before} {after}");
}

/// Una imagen negra cortada en `n` tiras contiguas que ocupan 20..120 de una página de 160 px, giradas
/// `degrees`: lo más claro de su interior. Con `clip`, cada una recortada dos veces a su sitio.
fn strips(n: usize, degrees: f64, clip: bool) -> u8 {
    let (s, c) = degrees.to_radians().sin_cos();
    let h = 100.0 / n as f64;
    let mut content = format!("0.625 0 0 0.625 0 0 cm 1 0 0 1 80 80 cm {c} {s} {} {c} 0 0 cm 1 0 0 1 -80 -80 cm\n", -s);
    for i in 0..n {
        let y = 20.0 + h * i as f64;
        let own = if clip { format!("30 {y} 99.8 {h} re W* n 30 {y} 100 {h} re W* n") } else { String::new() };
        content += &format!("q {own} 100 0 0 {h} 30 {y} cm /I Do Q\n");
    }
    let dict = "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8";
    let extra = [format!("<< {dict} /Length 1 >>\nstream\n\0\nendstream")];
    let doc = pdf("/XObject << /I 5 0 R >>", &content, &extra);
    let img = render(&doc, &doc.page(0).unwrap(), 160, 160, &Options::default()).unwrap();
    // Dos píxeles hacia dentro de cada borde de la imagen, girada alrededor del centro de la página.
    let mut worst = 0;
    for (y, x) in (0..160).flat_map(|y| (0..160).map(move |x| (y, x))) {
        let (dx, dy) = (x as f64 + 0.5 - 80.0, y as f64 + 0.5 - 80.0);
        let (u, v) = (80.0 + c * dx + s * dy, 80.0 - s * dx + c * dy);
        if u > 33.0 && u < 127.0 && v > 23.0 && v < 117.0 {
            worst = worst.max(img[(y * 160 + x) * 3]);
        }
    }
    worst
}

#[test]
fn image_cut_in_strips_shows_no_background() {
    for n in [7, 60, 300] {
        for degrees in [0.0, 90.0, 23.0] {
            assert_eq!(strips(n, degrees, false), 0, "{n} tiras a {degrees}°");
            assert!(degrees == 23.0 || strips(n, degrees, true) == 0, "{n} tiras recortadas a {degrees}°");
        }
    }
}
