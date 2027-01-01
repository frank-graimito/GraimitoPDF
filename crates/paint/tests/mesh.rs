mod common;
use common::*;
use gr_base::{Budget, IRect, Matrix, Paint, Point, Rect, Rgba};
use gr_paint::{ColorSpec, Look, Mesh, MeshKind, MeshPaint, MeshSpec};

const CLEAR: Rgba = [0.0; 4];
const AREA: IRect = IRect::new(0, 0, 100, 100);

#[derive(Default)]
struct Bits(Vec<bool>);
impl Bits {
    fn put(&mut self, v: u64, n: u8) {
        self.0.extend((0..n).rev().map(|i| v >> i & 1 != 0));
    }
    fn align(&mut self) {
        while self.0.len() % 8 != 0 {
            self.0.push(true); // el relleno puede valer cualquier cosa
        }
    }
    fn bytes(&self) -> Vec<u8> {
        self.0.chunks(8).map(|c| c.iter().enumerate().map(|(i, &b)| (b as u8) << (7 - i)).sum()).collect()
    }
}

/// Escribe mallas con `/Decode [0 100 0 100 0 1 …]`.
struct Writer {
    bits: Bits,
    coord: u8,
    comp: u8,
    flag: u8,
}
impl Writer {
    fn new(flag: u8, coord: u8, comp: u8) -> Self {
        Writer { bits: Bits::default(), coord, comp, flag }
    }
    fn max(n: u8) -> f64 {
        ((1u64 << n) - 1) as f64
    }
    fn flag(&mut self, f: u64) {
        self.bits.put(f, self.flag);
    }
    /// Devuelve el punto tal como se leerá.
    fn point(&mut self, p: Point) -> Point {
        let m = Self::max(self.coord);
        let [x, y] = [p.x, p.y].map(|v| {
            let q = (v / 100.0 * m).round().clamp(0.0, m);
            self.bits.put(q as u64, self.coord);
            q * 100.0 / m
        });
        Point { x, y }
    }
    fn color(&mut self, c: &[f64]) -> Vec<f64> {
        let m = Self::max(self.comp);
        c.iter()
            .map(|v| {
                let q = (v * m).round();
                self.bits.put(q as u64, self.comp);
                q / m
            })
            .collect()
    }
    fn mesh(&self, look: &Look, kind: MeshKind) -> Mesh {
        let comps = if look.functions.is_empty() { look.space.comps() } else { 1 };
        let mut decode = vec![0.0, 100.0, 0.0, 100.0];
        decode.extend([0.0, 1.0].repeat(comps));
        let spec = MeshSpec { kind, coord_bits: self.coord, comp_bits: self.comp, decode, data: self.bits.bytes() };
        Mesh::new(look, spec, &Matrix::IDENTITY, &Matrix::IDENTITY, &Budget::new(u64::MAX, u64::MAX)).unwrap()
    }
}

fn rgb() -> Look {
    Look { space: space(ColorSpec::Rgb), functions: vec![], background: None, bbox: None }
}
fn draw(m: &Mesh, area: IRect) -> MeshPaint {
    m.raster(area, &Budget::new(u64::MAX, u64::MAX)).unwrap()
}
fn pixels(p: &MeshPaint) -> Vec<Rgba> {
    (0..100).flat_map(|y| row(p, 0, y, 100)).collect()
}
fn point(r: &mut Rng) -> Point {
    Point { x: r.range(0.0, 100.0), y: r.range(0.0, 100.0) }
}
fn color(r: &mut Rng) -> Vec<f64> {
    vec![r.unit(), r.unit(), r.unit()]
}

type Tri = [(Point, Vec<f64>); 3];

/// Todos los triángulos en cada píxel, en f64 y sin atajos. `None` si el centro roza alguna arista.
fn naive(tris: &[Tri]) -> Vec<Option<Rgba>> {
    (0..10_000)
        .map(|i| {
            let (x, y) = ((i % 100) as f64 + 0.5, (i / 100) as f64 + 0.5);
            let (mut out, mut clean) = (CLEAR, true);
            for [a, b, c] in tris {
                let e = |p: Point, q: Point| (q.x - p.x) * (y - p.y) - (q.y - p.y) * (x - p.x);
                let area = (b.0.x - a.0.x) * (c.0.y - a.0.y) - (b.0.y - a.0.y) * (c.0.x - a.0.x);
                let w = [e(b.0, c.0), e(c.0, a.0), e(a.0, b.0)].map(|v| v / area);
                let near = w.iter().any(|w| w.abs() * area.abs() < 0.2) && w.iter().all(|w| w * area.abs() > -0.2);
                clean &= !near;
                if w.iter().all(|&w| w >= 0.0) {
                    let c = [0, 1, 2].map(|k| (w[0] * a.1[k] + w[1] * b.1[k] + w[2] * c.1[k]) as f32);
                    (out, clean) = ([c[0], c[1], c[2], 1.0], !near);
                }
            }
            clean.then_some(out)
        })
        .collect()
}

fn compare(got: &[Rgba], want: &[Option<Rgba>], tol: f32, what: &str) {
    let mut seen = 0;
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        if let Some(w) = w {
            seen += 1;
            assert!(g.iter().zip(w).all(|(a, b)| (a - b).abs() <= tol), "{what} {},{}: {g:?} {w:?}", i % 100, i / 100);
        }
    }
    assert!(seen > 7000, "{what}: solo {seen} comparados");
}

#[test]
fn free_triangles_and_strips() {
    let mut r = Rng(1);
    for case in 0..60 {
        let (flag, coord, comp) =
            ([2, 4, 8][case % 3], [8, 12, 16, 24, 32][r.below(5)], [1, 2, 4, 8, 12, 16][r.below(6)]);
        let mut w = Writer::new(flag, coord, comp);
        let mut tris: Vec<Tri> = Vec::new();
        for _ in 0..3 + r.below(6) {
            // La marca del primer vértice del flujo no tiene a qué referirse.
            let f = if tris.is_empty() { r.below(3) } else { [0, 1, 2][r.below(3)] };
            let mut vertex = |f: usize| {
                w.flag(f as u64);
                let v = (w.point(point(&mut r)), w.color(&color(&mut r)));
                w.bits.align();
                v
            };
            let last = tris.last().cloned();
            tris.push(match (f, last) {
                (1, Some([_, b, c])) => [b, c, vertex(1)],
                (2, Some([a, _, c])) => [a, c, vertex(2)],
                _ => [vertex(f), vertex(2), vertex(1)],
            });
        }
        let m = w.mesh(&rgb(), MeshKind::Free { flag_bits: flag });
        compare(&pixels(&draw(&m, AREA)), &naive(&tris), 2e-3, &format!("tipo 4, {case}"));
    }
}

fn lattice(r: &mut Rng, columns: usize, rows: usize) -> (Writer, Vec<Tri>) {
    let mut w = Writer::new(0, 16, 8);
    let v: Vec<_> = (0..columns * rows)
        .map(|i| {
            let at = |k: usize, n: usize| k as f64 * 100.0 / (n - 1) as f64;
            let p = Point { x: at(i % columns, columns), y: at(i / columns, rows) };
            let mut j = || r.range(-6.0, 6.0);
            let p = Point { x: p.x + j(), y: p.y + j() };
            let v = (w.point(p), w.color(&color(r)));
            w.bits.align();
            v
        })
        .collect();
    let mut tris = Vec::new();
    for k in (0..columns * (rows - 1)).filter(|k| k % columns < columns - 1) {
        let q = [k, k + 1, k + columns, k + columns + 1].map(|i| v[i].clone());
        let [a, b, c, d] = q;
        tris.extend([[a, b.clone(), c.clone()], [b, c, d]]);
    }
    (w, tris)
}

#[test]
fn lattices_and_areas() {
    let mut r = Rng(2);
    for (columns, rows) in [(2, 2), (2, 9), (7, 5), (4, 4), (12, 3)] {
        let (w, tris) = lattice(&mut r, columns, rows);
        let mesh = w.mesh(&rgb(), MeshKind::Lattice { columns });
        compare(&pixels(&draw(&mesh, AREA)), &naive(&tris), 2e-3, "tipo 5");
    }
    // Retícula fina (miles de triángulos por trozo): los mismos bits por áreas sueltas y a trozos de fila.
    let (w, _) = lattice(&mut r, 90, 70);
    let mesh = w.mesh(&rgb(), MeshKind::Lattice { columns: 90 });
    let whole = pixels(&draw(&mesh, AREA));
    for a in
        [IRect::new(0, 0, 100, 7), IRect::new(13, 41, 77, 99), IRect::new(-50, -20, 30, 300), IRect::new(5, 5, 6, 6)]
    {
        let part = draw(&mesh, a);
        for y in a.y0.max(0)..a.y1.min(100) {
            let (x0, x1) = (a.x0.max(0), a.x1.min(100));
            let got = row(&part, x0, y, (x1 - x0) as usize);
            assert_eq!(got, whole[(y * 100 + x0) as usize..(y * 100 + x1) as usize]);
        }
    }
    split_rows(&draw(&mesh, AREA), 200, -3..110, &mut r);
    assert!(mesh.raster(AREA, &Budget::new(u64::MAX, 5000)).is_err());
    assert_eq!(row(&draw(&mesh, IRect::new(9, 9, 9, 20)), 0, 10, 20), vec![CLEAR; 20]);
}

#[test]
fn functions_frame_and_other_spaces() {
    let mut w = Writer::new(8, 16, 8);
    for (x, y, t) in [(0.0, 0.0, 0.0), (100.0, 0.0, 1.0), (0.0, 100.0, 0.0), (100.0, 100.0, 1.0)] {
        w.flag((x * y > 0.0) as u64);
        w.point(Point { x, y });
        w.color(&[t]);
    }
    let kind = MeshKind::Free { flag_bits: 8 };
    // La función se aplica después de interpolar.
    let square = ramp([0.0, 1.0], &[0.0, 1.0, 0.5], &[1.0, 0.0, 0.5], 2.0);
    let mut l = Look { functions: vec![square], ..rgb() };
    let got = pixels(&draw(&w.mesh(&l, kind), AREA));
    for (i, g) in got.iter().enumerate() {
        let t = (((i % 100) as f32 + 0.5) / 100.0).powi(2);
        assert!((g[0] - t).abs() < 1e-3 && (g[1] - 1.0 + t).abs() < 1e-3 && g[3] == 1.0, "{i} {g:?}");
    }
    l.bbox = Some(Rect { x0: 20.0, y0: 0.0, x1: 60.0, y1: 50.0 });
    l.background = Some(vec![0.2, 0.4, 0.6]);
    let p = draw(&w.mesh(&l, kind), AREA);
    assert!(!p.opaque());
    assert_eq!(row(&p, 500, 3, 1)[0], [0.0; 4]);
    let (a, b) = (row(&p, 0, 49, 100), row(&p, 0, 50, 100));
    assert!((0..100).all(|x| (a[x][2] == 0.5019608 || (a[x][2] - 0.5).abs() < 1e-3) == (20..60).contains(&x)));
    assert!(b.iter().all(|&c| c == [0.0; 4])); // la caja también recorta el fondo
    l.bbox = None;
    let p = draw(&w.mesh(&l, kind), AREA);
    assert!(p.opaque());
    assert_eq!(row(&p, 500, 3, 1)[0], [0.2, 0.4, 0.6, 1.0]);
    // Sin función, en DeviceCMYK y en gris.
    for (spec, n) in [(ColorSpec::Cmyk, 4), (ColorSpec::Gray, 1)] {
        let mut w = Writer::new(8, 16, 8);
        let c = [0.2, 0.4, 0.6, 0.0];
        let mut read = vec![];
        for (x, y) in [(0.0, 0.0), (100.0, 0.0), (0.0, 100.0)] {
            w.flag(0);
            w.point(Point { x, y });
            read = w.color(&c[..n]);
        }
        let l = Look { space: space(spec), ..rgb() };
        let (want, got) = (l.space.to_rgb(&read), row(&draw(&w.mesh(&l, kind), AREA), 20, 20, 1)[0]);
        assert!((0..3).all(|i| (got[i] - want[i]).abs() < 2e-5), "{got:?} {want:?}");
    }
}

/// Orden del flujo: el borde y los cuatro de dentro.
const ORDER: [(usize, usize); 16] = [
    (0, 0),
    (0, 1),
    (0, 2),
    (0, 3),
    (1, 3),
    (2, 3),
    (3, 3),
    (3, 2),
    (3, 1),
    (3, 0),
    (2, 0),
    (1, 0),
    (1, 1),
    (1, 2),
    (2, 2),
    (2, 1),
];

#[derive(Clone)]
struct Quad {
    p: [[Point; 4]; 4],
    /// Esquinas (0,0), (0,3), (3,3), (3,0).
    c: [Vec<f64>; 4],
}

impl Quad {
    /// Rejilla regular con ruido.
    fn new(r: &mut Rng, at: Rect, noise: f64) -> Quad {
        let mut p = [[Point::default(); 4]; 4];
        for (i, line) in p.iter_mut().enumerate() {
            for (j, q) in line.iter_mut().enumerate() {
                let mix = |a: f64, b: f64, k: usize| a + (b - a) * k as f64 / 3.0;
                *q = Point {
                    x: mix(at.x0, at.x1, i) + r.range(-noise, noise),
                    y: mix(at.y0, at.y1, j) + r.range(-noise, noise),
                };
            }
        }
        Quad { p, c: [color(r), color(r), color(r), color(r)] }
    }
    fn write(&mut self, w: &mut Writer, flag: u64, points: usize) {
        let (from, corner) = if flag == 0 { (0, 0) } else { (4, 2) };
        w.flag(flag);
        for &(i, j) in &ORDER[from..points] {
            self.p[i][j] = w.point(self.p[i][j]);
        }
        for c in &mut self.c[corner..] {
            *c = w.color(c);
        }
        w.bits.align();
        if points == 12 {
            let p = self.p;
            let f = |k: [(usize, usize); 8]| {
                let w = [-4.0, 6.0, 6.0, -2.0, -2.0, 3.0, 3.0, -1.0];
                let sum = |g: fn(Point) -> f64| k.iter().zip(w).map(|(&(i, j), w)| w * g(p[i][j])).sum::<f64>() / 9.0;
                Point { x: sum(|p| p.x), y: sum(|p| p.y) }
            };
            // Copiadas de la norma.
            self.p[1][1] = f([(0, 0), (0, 1), (1, 0), (0, 3), (3, 0), (3, 1), (1, 3), (3, 3)]);
            self.p[1][2] = f([(0, 3), (0, 2), (1, 3), (0, 0), (3, 3), (3, 2), (1, 0), (3, 0)]);
            self.p[2][1] = f([(3, 0), (3, 1), (2, 0), (3, 3), (0, 0), (0, 1), (2, 3), (0, 3)]);
            self.p[2][2] = f([(3, 3), (3, 2), (2, 3), (3, 0), (0, 3), (0, 2), (2, 0), (0, 0)]);
        }
    }
    fn at(&self, u: f64, v: f64) -> (Point, [f64; 3]) {
        let b = |t: f64| [(1.0 - t).powi(3), 3.0 * t * (1.0 - t).powi(2), 3.0 * t * t * (1.0 - t), t.powi(3)];
        let (bu, bv) = (b(u), b(v));
        let mut p = Point::default();
        for (i, line) in self.p.iter().enumerate() {
            for (j, q) in line.iter().enumerate() {
                p.x += bu[i] * bv[j] * q.x;
                p.y += bu[i] * bv[j] * q.y;
            }
        }
        let c = |k: usize| {
            (1.0 - u) * (1.0 - v) * self.c[0][k]
                + (1.0 - u) * v * self.c[1][k]
                + u * v * self.c[2][k]
                + u * (1.0 - v) * self.c[3][k]
        };
        (p, [c(0), c(1), c(2)])
    }
}

/// Puntea la superficie muy fina: por píxel, el color del punto más cercano a su centro. Compara donde haya
/// uno a menos de 0,1 píxeles; y donde no llega ningún punto en el píxel, no puede haber pintura.
fn against_surface(got: &[Rgba], quads: &[Quad], what: &str) {
    let mut best: Vec<(f64, [f64; 3])> = vec![(f64::MAX, [0.0; 3]); 10_000];
    // Cuadrantes del píxel, alrededor de su centro, a los que llega la superficie: con los cuatro, el centro está
    // dentro.
    let mut near = vec![0u8; 10_000];
    for q in quads {
        const N: usize = 900;
        for k in 0..=N * N {
            let (p, c) = q.at((k % N) as f64 / (N - 1) as f64, (k / N) as f64 / N as f64);
            let (i, j) = (p.x.floor(), p.y.floor());
            if (0.0..100.0).contains(&i) && (0.0..100.0).contains(&j) {
                let at = j as usize * 100 + i as usize;
                near[at] |= 1 << ((p.x - i > 0.5) as u8 + 2 * (p.y - j > 0.5) as u8);
                let d = (p.x - i - 0.5).hypot(p.y - j - 0.5);
                if d < best[at].0 {
                    best[at] = (d, c);
                }
            }
        }
    }
    let (mut seen, mut missing) = (0, 0);
    for (i, g) in got.iter().enumerate() {
        assert!(near[i] != 0 || g[3] == 0.0, "{what}: pinta fuera en {},{}", i % 100, i / 100);
        if best[i].0 < 0.1 {
            seen += 1;
            missing += (g[3] == 0.0 && near[i] == 15) as usize;
            let off = (0..3).map(|k| (g[k] as f64 - best[i].1[k]).abs()).fold(0.0, f64::max);
            assert!(g[3] == 0.0 || off < 0.012, "{what} {},{}: {g:?} {:?}", i % 100, i / 100, best[i]);
        }
    }
    assert!(seen > 1000 && missing <= seen / 1000, "{what}: faltan {missing} de {seen}");
}

#[test]
fn patches_against_the_surface() {
    let mut r = Rng(3);
    for case in 0..8 {
        let (points, kind) = if case % 2 == 0 {
            (12, MeshKind::Coons { flag_bits: 8 })
        } else {
            (16, MeshKind::Tensor { flag_bits: 2 })
        };
        let mut w = Writer::new(if case % 2 == 0 { 8 } else { 2 }, 16, 8);
        let mut q = Quad::new(&mut r, Rect { x0: 12.0, y0: 12.0, x1: 88.0, y1: 88.0 }, 7.0);
        q.write(&mut w, 0, points);
        against_surface(&pixels(&draw(&w.mesh(&rgb(), kind), AREA)), &[q], &format!("parche {case}"));
    }
}

#[test]
fn patch_flags_share_edges() {
    let mut r = Rng(4);
    for points in [12, 16] {
        let kind = if points == 12 { MeshKind::Coons { flag_bits: 4 } } else { MeshKind::Tensor { flag_bits: 4 } };
        for flag in 1..=3u64 {
            let mut w = Writer::new(4, 24, 16);
            let mut a = Quad::new(&mut r, Rect { x0: 35.0, y0: 35.0, x1: 65.0, y1: 65.0 }, 3.0);
            a.write(&mut w, 0, points);
            // El segundo se pega al lado que dice la marca: v = 1, u = 1 o v = 0.
            let (edge, ends): ([(usize, usize); 4], _) = [
                ([(0, 3), (1, 3), (2, 3), (3, 3)], (1, 2)),
                ([(3, 3), (3, 2), (3, 1), (3, 0)], (2, 3)),
                ([(3, 0), (2, 0), (1, 0), (0, 0)], (3, 0)),
            ][flag as usize - 1];
            let away = [(0.0, 9.0), (9.0, 0.0), (0.0, -9.0)][flag as usize - 1];
            let mut b = Quad::new(&mut r, Rect { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 }, 0.0);
            for (j, &(p, q)) in edge.iter().enumerate() {
                let from = a.p[p][q];
                for (i, line) in b.p.iter_mut().enumerate() {
                    line[j] = Point { x: from.x + away.0 * i as f64, y: from.y + away.1 * i as f64 };
                }
            }
            (b.c[0], b.c[1]) = (a.c[ends.0].clone(), a.c[ends.1].clone());
            b.write(&mut w, flag, points);
            against_surface(
                &pixels(&draw(&w.mesh(&rgb(), kind), AREA)),
                &[a, b],
                &format!("{points} puntos, marca {flag}"),
            );
        }
    }
}

/// Una colcha de 5×5 parches que comparten bordes curvos, con curvaturas muy distintas a cada lado: ni un
/// píxel sin pintar por dentro.
#[test]
fn no_cracks_between_patches() {
    let mut r = Rng(6);
    for case in 0..12 {
        const N: usize = 5;
        let mut knot = vec![[Point::default(); N + 1]; N + 1];
        for (i, line) in knot.iter_mut().enumerate() {
            for (j, p) in line.iter_mut().enumerate() {
                let side = |k: usize, r: f64| {
                    if k == 0 {
                        0.0
                    } else if k == N {
                        100.0
                    } else {
                        k as f64 * 20.0 + r
                    }
                };
                *p = Point { x: side(i, r.range(-4.0, 4.0)), y: side(j, r.range(-4.0, 4.0)) };
            }
        }
        // Borde entre dos nudos, curvo salvo en el marco.
        let mut bow = |a: Point, b: Point, bend: f64| {
            let mut mid = |t: f64| {
                let mut e = || if bend == 0.0 { 0.0 } else { r.range(-bend, bend) };
                Point { x: a.x + (b.x - a.x) * t + e(), y: a.y + (b.y - a.y) * t + e() }
            };
            [a, mid(1.0 / 3.0), mid(2.0 / 3.0), b]
        };
        let bend = |frame: bool, k: usize| if frame { 0.0 } else { [0.0, 1.0, 5.0][k % 3] };
        let mut along = vec![vec![[Point::default(); 4]; N + 1]; N + 1];
        let mut up = along.clone();
        for i in 0..=N {
            for j in 0..=N {
                if i < N {
                    along[i][j] = bow(knot[i][j], knot[i + 1][j], bend(j == 0 || j == N, i + j));
                }
                if j < N {
                    up[i][j] = bow(knot[i][j], knot[i][j + 1], bend(i == 0 || i == N, i + 2 * j));
                }
            }
        }
        let mut w = Writer::new(8, if case % 2 == 0 { 16 } else { 32 }, 8);
        for i in 0..N {
            for j in 0..N {
                w.flag(0);
                let (l, t, b, d) = (up[i][j], along[i][j + 1], up[i + 1][j], along[i][j]);
                let mut ring = vec![l[0], l[1], l[2], l[3], t[1], t[2], t[3], b[2], b[1], b[0], d[2], d[1]];
                if (i + j) % 2 == 1 {
                    // Recorrido al revés: el borde común se lee en sentido contrario.
                    ring[1..].reverse();
                }
                for &p in &ring {
                    w.point(p);
                }
                for _ in 0..4 {
                    w.color(&[1.0, 0.5, 0.25]);
                }
            }
        }
        let got = pixels(&draw(&w.mesh(&rgb(), MeshKind::Coons { flag_bits: 8 }), AREA));
        assert_eq!(got.iter().position(|p| p[3] != 1.0), None, "{case}");
        assert!(got.iter().all(|p| (p[1] - 128.0 / 255.0).abs() < 1e-4));
    }
}

/// Lo que cuesta una malla no son solo sus píxeles: el índice de unos parches diminutos, y las filas que cruza una astilla
/// que no toca el centro de ninguno.
#[test]
fn index_and_slivers_are_paid() {
    let mut w = Writer::new(8, 16, 8);
    w.bits.0.resize(8 * 20_000 * 61, false);
    let spec = |kind, data| MeshSpec {
        kind,
        coord_bits: 16,
        comp_bits: 8,
        decode: [0.0, 100.0, 0.0, 100.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0].into(),
        data,
    };
    let new = |spec, budget: &Budget| Mesh::new(&rgb(), spec, &Matrix::IDENTITY, &Matrix::IDENTITY, budget);
    let patches = || spec(MeshKind::Coons { flag_bits: 8 }, w.bits.bytes());
    let budget = Budget::new(u64::MAX, u64::MAX);
    let mesh = new(patches(), &budget).unwrap();
    assert!(mesh.held() > 100_000 && budget.used().0 == mesh.held() && budget.used().1 > 20_000 * 80);
    assert!(new(patches(), &Budget::new(mesh.held() / 2, u64::MAX)).is_err());
    // Y el de los triángulos sueltos: son 152.500 vértices.
    let budget = Budget::new(u64::MAX, u64::MAX);
    new(spec(MeshKind::Free { flag_bits: 8 }, w.bits.bytes()), &budget).unwrap();
    assert!(budget.used().1 > 152_500 * 4, "{}", budget.used().1);

    let mut w = Writer::new(0, 16, 8);
    for i in 0..2000 {
        for (x, y) in [(0.0, 0.0), (100.0, 100.0)] {
            w.point(Point { x: x + (i % 2) as f64 / 1000.0, y });
            w.color(&[0.5; 3]);
        }
    }
    let budget = Budget::new(u64::MAX, u64::MAX);
    let mesh = new(spec(MeshKind::Lattice { columns: 2 }, w.bits.bytes()), &budget).unwrap();
    let before = budget.used().1;
    assert!(before >= 1999 * 2, "{before}");
    mesh.raster(AREA, &budget).unwrap();
    assert!(budget.used().1 - before > 2 * 1999 * 100, "{}", budget.used().1 - before);
}
