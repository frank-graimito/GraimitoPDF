//! Medidas: `scripts/turno.py --medir -- cargo run -p gr-paint --release --example speed [malla|resto]`.
//! Un hilo salvo que se diga otra cosa; mejor de cinco.
use gr_base::{Budget, IRect, Matrix, Paint, pool};
use gr_paint::*;
use gr_psfn::{FnSpec, Function};
use std::hint::black_box;
use std::time::Instant;

const N: usize = 1008;
const AREA: IRect = IRect::new(0, 0, N as i32, N as i32);

fn best(mut f: impl FnMut()) -> f64 {
    let once = |f: &mut dyn FnMut()| {
        let t = Instant::now();
        f();
        t.elapsed().as_secs_f64()
    };
    (0..5).map(|_| once(&mut f)).fold(f64::MAX, f64::min)
}

fn rows(p: &dyn Paint) {
    let mut line = vec![[0.0; 4]; N];
    for y in 0..N as i32 {
        p.row(0, y, &mut line);
        black_box(&line);
    }
}

fn paint(name: &str, p: &dyn Paint) {
    println!("{name:44} {:8.1} Mpx/s", (N * N) as f64 / best(|| rows(p)) / 1e6);
}

fn space(s: ColorSpec) -> ColorSpace {
    ColorSpace::new(&s, &Defaults::default()).unwrap()
}

fn ramp(c0: [f64; 3], c1: [f64; 3]) -> FnSpec {
    FnSpec::Exponential { domain: vec![[0.0, 1.0]], range: vec![], c0: c0.to_vec(), c1: c1.to_vec(), n: 1.0 }
}

fn bytes(n: usize) -> Vec<u8> {
    let mut s = 88172645463325252u64;
    let mut v = Vec::with_capacity(n + 8);
    while v.len() < n {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        v.extend(s.to_le_bytes());
    }
    v.truncate(n);
    v
}

fn meshes() {
    // Como la mayor que se conoce: 3000 × 3000 vértices de 7 bytes, triángulos de un píxel y muchas capas.
    const V: usize = 3000;
    let noise = bytes(V * V * 4);
    let mut data = Vec::with_capacity(V * V * 7);
    for (i, r) in noise.as_chunks::<4>().0.iter().enumerate() {
        let (a, b) = ((i % V) as f64 / 90.0, (i / V) as f64 / 130.0);
        let (x, y) = (500.0 + 430.0 * (a + 0.3 * b.cos()).sin(), 500.0 + 430.0 * (b + 0.4 * a.sin()).cos());
        for (v, n) in [(x, r[0]), (y, r[1])] {
            let v = ((v + n as f64 / 250.0) / N as f64 * 65535.0) as u16;
            data.extend(v.to_be_bytes());
        }
        data.extend([r[2], r[3], r[2] ^ r[3]]);
    }
    let look = Look { space: space(ColorSpec::Rgb), functions: vec![], background: None, bbox: None };
    let decode = [0.0, N as f64, 0.0, N as f64, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0].to_vec();
    let spec = MeshSpec { kind: MeshKind::Lattice { columns: V }, coord_bits: 16, comp_bits: 8, decode, data };
    let budget = Budget::new(u64::MAX, u64::MAX);
    let t = Instant::now();
    let mesh = Mesh::new(&look, spec, &Matrix::IDENTITY, &Matrix::IDENTITY, &budget).unwrap();
    println!("malla de 18 M: índice {:.3} s", t.elapsed().as_secs_f64());
    let tris = 2.0 * ((V - 1) * (V - 1)) as f64;
    let s = best(|| drop(black_box(mesh.raster(AREA, &budget).unwrap())));
    println!("malla de 18 M con {} hilos: {s:.3} s, {:.0} M triángulos/s", pool::threads(), tris / s / 1e6);
}

fn rest() {
    let turned = Matrix::new(0.8, 0.6, -0.6, 0.8, 200.0, 0.0);
    let shade = |f: FnSpec, g: Geometry, m: &Matrix| {
        let look = Look {
            space: space(ColorSpec::Rgb),
            functions: vec![Function::parse(&f).unwrap()],
            background: None,
            bbox: None,
        };
        Shading::new(&look, &g, m, &Matrix::IDENTITY).unwrap()
    };
    let (red, blue) = ([1.0, 0.2, 0.0], [0.0, 0.3, 1.0]);
    let axial = Geometry::Axial { coords: [0.0, 0.0, 700.0, 300.0], domain: [0.0, 1.0], extend: [true; 2] };
    let radial =
        Geometry::Radial { coords: [300.0, 300.0, 20.0, 400.0, 420.0, 600.0], domain: [0.0, 1.0], extend: [true; 2] };
    paint("axial, tipo 2", &shade(ramp(red, blue), axial, &turned));
    let vertical = Geometry::Axial { coords: [0.0, 0.0, 0.0, 700.0], domain: [0.0, 1.0], extend: [true; 2] };
    paint("axial vertical, tipo 2", &shade(ramp(red, blue), vertical, &Matrix::IDENTITY));
    let stitched = FnSpec::Stitching {
        domain: vec![[0.0, 1.0]],
        range: vec![],
        functions: (0..8).map(|i| if i % 2 == 0 { ramp(red, blue) } else { ramp(blue, red) }).collect(),
        bounds: (1..8).map(|i| i as f64 / 8.0).collect(),
        encode: vec![[0.0, 1.0]; 8],
    };
    paint("axial, tipo 3 de 8 tramos", &shade(stitched, axial, &turned));
    paint("radial, tipo 2", &shade(ramp(red, blue), radial, &turned));

    let image = |w: usize, h: usize, bits: u8, cs: ColorSpec, m: Matrix, data: &[u8]| {
        let spec = ImageSpec { width: w, height: h, bits, decode: None, interpolate: false };
        let mut r = Rows::color(&spec, &space(cs), None, &Place { ctm: m, area: AREA }).unwrap();
        r.push(data).unwrap();
        Image::new(r.finish(), None, None)
    };
    let full = Matrix::new(N as f64, 0.0, 0.0, -(N as f64), 0.0, N as f64);
    let turned = Matrix::new(700.0, 400.0, -400.0, 700.0, 350.0, -50.0);
    let small = bytes(400 * 400 * 3);
    paint("imagen ampliada 2,5× (bilineal)", &image(400, 400, 8, ColorSpec::Rgb, full, &small));
    paint("imagen ampliada 10× (cuadros)", &image(100, 100, 8, ColorSpec::Rgb, full, &small));
    paint("imagen ampliada y girada", &image(400, 400, 8, ColorSpec::Rgb, turned, &small));
    const S: usize = 6000;
    let data = bytes(S * S * 4);
    paint("imagen reducida 6× y girada (muestreo)", &image(S, S, 8, ColorSpec::Rgb, turned, &data));
    let icc = ColorSpec::CalRgb {
        white: [0.95, 1.0, 1.09],
        gamma: [1.8; 3],
        matrix: [0.4, 0.2, 0.0, 0.4, 0.7, 0.1, 0.2, 0.1, 1.0],
    };
    let palette = ColorSpec::Indexed { base: Box::new(ColorSpec::Rgb), hival: 255, table: small[..768].to_vec() };
    println!("reducir {S}×{S} a {N}, en Mpx de entrada por segundo, con {} hilos:", pool::threads());
    for (name, bits, cs, m) in [
        ("  RGB de 8 bits", 8, ColorSpec::Rgb, full),
        ("  RGB de 8 bits, girada", 8, ColorSpec::Rgb, turned),
        ("  gris de 8 bits", 8, ColorSpec::Gray, full),
        ("  1 bit", 1, ColorSpec::Gray, full),
        ("  Indexed de 8 bits", 8, palette, full),
        ("  CMYK de 8 bits", 8, ColorSpec::Cmyk, full),
        ("  CalRGB de 8 bits", 8, icc, full),
    ] {
        let s = best(|| drop(black_box(image(S, S, bits, cs.clone(), m, &data))));
        println!("{name:44} {:8.0} Mpx/s", (S * S) as f64 / s / 1e6);
    }
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("malla") => meshes(),
        Some("resto") => rest(),
        _ => {
            rest();
            meshes();
        }
    }
}
