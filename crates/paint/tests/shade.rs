mod common;
use common::*;
use gr_base::{Matrix, Paint, Rect, Rgba};
use gr_paint::{ColorSpec, Geometry, Look, Shading};
use gr_psfn::Function;

const CLEAR: Rgba = [0.0; 4];
/// Lo que puede apartarse un degradado de un parámetro donde su función dobla: 0,008 niveles.
const TABLE: f32 = 2.0 / 65536.0;

fn look(functions: Vec<Function>) -> Look {
    Look { space: space(ColorSpec::Rgb), functions, background: None, bbox: None }
}
/// Rojo = parámetro, verde = 1 − parámetro.
fn plain() -> Look {
    look(vec![ramp([0.0, 1.0], &[0.0, 1.0, 0.5], &[1.0, 0.0, 0.5], 1.0)])
}
fn make(l: &Look, g: Geometry, m: &Matrix) -> Shading {
    Shading::new(l, &g, m, &Matrix::IDENTITY).unwrap()
}
fn near(a: Rgba, b: Rgba, tol: f32, what: &str) {
    assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() <= tol), "{what}: {a:?} {b:?}");
}
fn random_matrix(r: &mut Rng) -> Matrix {
    let (g, k) = (r.range(0.0, 6.3), r.range(0.5, 3.0));
    let flip = if r.below(2) == 0 { 1.0 } else { -1.0 };
    Matrix::new(
        k * g.cos(),
        k * g.sin(),
        -flip * k * g.sin(),
        flip * k * g.cos(),
        r.range(0.0, 60.0),
        r.range(0.0, 60.0),
    )
}

#[test]
fn axial_against_naive() {
    let mut r = Rng(1);
    for case in 0..400 {
        let c = [r.range(0.0, 40.0), r.range(0.0, 40.0), r.range(0.0, 40.0), r.range(0.0, 40.0)];
        let (domain, extend) = ([r.range(-1.0, 0.5), r.range(0.5, 2.0)], [case & 1 != 0, case & 2 != 0]);
        let m = random_matrix(&mut r);
        let inv = m.invert().unwrap();
        let n = 1.0 + (case % 3) as f64;
        let f = ramp([-1.0, 2.0], &[0.0, 1.0, 0.2], &[0.3, 0.6, 0.2], 1.0);
        let s = make(&look(vec![f]), Geometry::Axial { coords: c, domain, extend }, &m);
        assert_eq!(s.opaque(), extend == [true, true]);
        for y in [0, 17, 63] {
            for (x, got) in row(&s, 0, y, 64).into_iter().enumerate() {
                let p = inv.apply(gr_base::Point { x: x as f64 + 0.5, y: y as f64 + 0.5 });
                let (dx, dy) = (c[2] - c[0], c[3] - c[1]);
                let t = ((p.x - c[0]) * dx + (p.y - c[1]) * dy) / (dx * dx + dy * dy);
                if t.abs() < 1e-9 || (t - 1.0).abs() < 1e-9 {
                    continue;
                }
                let want = if (t < 0.0 && !extend[0]) || (t > 1.0 && !extend[1]) {
                    CLEAR
                } else {
                    let v = (domain[0] + (domain[1] - domain[0]) * t.clamp(0.0, 1.0)) as f32;
                    [(0.3 * v).clamp(0.0, 1.0), (1.0 - 0.4 * v).clamp(0.0, 1.0), 0.2, 1.0]
                };
                near(got, want, TABLE, &format!("{case} {n} {x},{y}"));
            }
        }
    }
}

/// Busca por fuerza bruta la mayor `s` permitida cuyo círculo pasa por el punto.
fn brute(p: (f64, f64), c: &[f64; 6], extend: [bool; 2]) -> Option<f64> {
    let radius = |s: f64| c[2] + s * (c[5] - c[2]);
    let gap = |s: f64| (p.0 - c[0] - s * (c[3] - c[0])).hypot(p.1 - c[1] - s * (c[4] - c[1])) - radius(s);
    // De arriba abajo: extensión final, tramo y extensión inicial, con el paso creciendo hacia los infinitos.
    let steps = 3000;
    let far = |i: usize| (1.004f64.powi(i as i32) - 1.0) * 0.5;
    let mut grid: Vec<f64> = if extend[1] { (1..steps).rev().map(|i| 1.0 + far(i)).collect() } else { vec![] };
    grid.extend((0..=1000).rev().map(|i| i as f64 / 1000.0));
    grid.extend(if extend[0] { (1..steps).map(|i| -far(i)).collect() } else { vec![] });
    grid.windows(2).find_map(|w| {
        let (mut a, mut b) = (w[0], w[1]);
        if gap(a) == 0.0 && radius(a) >= 0.0 {
            return Some(a);
        }
        if gap(a).signum() == gap(b).signum() {
            return None;
        }
        for _ in 0..60 {
            let m = 0.5 * (a + b);
            if gap(m).signum() == gap(a).signum() { a = m } else { b = m }
        }
        (radius(b) >= 0.0).then_some(b)
    })
}

#[test]
fn radial_against_brute_force() {
    let mut r = Rng(5);
    let (mut seen, mut odd, mut per) = (0, 0, [0; 6]);
    for case in 0..260 {
        let mut c = [0.0; 6].map(|_| r.range(0.0, 30.0));
        match case % 6 {
            1 => c[2] = 0.0,                                                  // punto → círculo
            2 => c[5] = c[2],                                                 // cilindro
            3 => (c[3], c[4]) = (c[0], c[1]),                                 // concéntricos
            4 => (c[3], c[4], c[5]) = (c[0] + 9.0, c[1] + 12.0, c[2] + 15.0), // tangentes por dentro: a = 0
            _ => (),
        }
        let extend = [case & 8 != 0, case & 16 != 0];
        let s = make(&plain(), Geometry::Radial { coords: c, domain: [0.0, 1.0], extend }, &Matrix::IDENTITY);
        assert!(!s.opaque());
        for y in (-8..40).step_by(6) {
            for (i, got) in row(&s, -10, y, 48).into_iter().enumerate().step_by(3) {
                let p = (i as f64 - 9.5, y as f64 + 0.5);
                let want = brute(p, &c, extend);
                let want = want.map_or(CLEAR, |t| [t.clamp(0.0, 1.0) as f32, 1.0 - t.clamp(0.0, 1.0) as f32, 0.5, 1.0]);
                seen += 1;
                // Los puntos sobre un borde o una tangente se le escapan al muestreo, no a la fórmula.
                let bad = got.iter().zip(want).any(|(a, b)| (a - b).abs() > 1e-4) as usize;
                odd += bad;
                per[case % 6] += bad;
            }
        }
    }
    assert!(odd * 200 < seen, "{odd} de {seen}: {per:?}");
}

#[test]
fn radial_special_cases() {
    let g = |coords, extend| make(&plain(), Geometry::Radial { coords, domain: [0.0, 1.0], extend }, &Matrix::IDENTITY);
    // Dos veces el mismo círculo, y dos puntos: nada, ni extendidos.
    for c in [[5.0, 5.0, 3.0, 5.0, 5.0, 3.0], [1.0, 1.0, 0.0, 9.0, 9.0, 0.0]] {
        assert!(row(&g(c, [true; 2]), 0, 5, 20).iter().all(|&p| p == CLEAR));
    }
    // Concéntricos hacia dentro (r1 < r0), extendidos: el interior es el final y el exterior, el principio.
    let s = g([10.5, 10.5, 8.0, 10.5, 10.5, 2.0], [true; 2]);
    let line = row(&s, 0, 10, 40);
    assert_eq!((line[10], line[39]), ([1.0, 0.0, 0.5, 1.0], [0.0, 1.0, 0.5, 1.0]));
    near(line[15], [0.5, 0.5, 0.5, 1.0], 1e-6, "mitad");
    // Cono: fuera de él no hay solución aunque se extienda por los dos lados.
    let s = g([0.0, 20.5, 0.0, 20.0, 20.5, 5.0], [true; 2]);
    assert_eq!(row(&s, 10, 0, 1)[0], CLEAR);
    assert_eq!(row(&s, -30, 20, 1)[0], CLEAR); // s < 0 daría radio negativo
    assert_eq!(row(&s, 60, 20, 1)[0], [1.0, 0.0, 0.5, 1.0]);
    let bad = Geometry::Radial { coords: [0.0, 0.0, -1.0, 0.0, 0.0, 2.0], domain: [0.0, 1.0], extend: [true; 2] };
    assert!(Shading::new(&plain(), &bad, &Matrix::IDENTITY, &Matrix::IDENTITY).is_err());
}

#[test]
fn function_shading() {
    let f = calc(&[0.0, 1.0, 0.0, 1.0], 3, "{ 2 copy mul 3 1 roll 0.25 gt { 1 } { 0 } ifelse exch }");
    let mut r = Rng(9);
    for case in 0..60 {
        let own =
            Matrix::new(r.range(5.0, 40.0), 0.0, 0.0, -r.range(5.0, 40.0), r.range(0.0, 20.0), r.range(20.0, 60.0));
        let own = if case % 2 == 0 { own } else { own.then(&random_matrix(&mut r)) };
        let domain = [0.1, 0.9, 0.0, if case % 3 == 0 { 1.0 } else { 0.5 }];
        let base = Matrix::new(1.5, 0.0, 0.0, -1.5, 0.0, 64.0);
        let s =
            Shading::new(&look(vec![f.clone()]), &Geometry::Function { domain, matrix: own }, &Matrix::IDENTITY, &base)
                .unwrap();
        let inv = own.then(&base).invert().unwrap();
        for y in 0..64 {
            for (x, got) in row(&s, 0, y, 64).into_iter().enumerate() {
                let p = inv.apply(gr_base::Point { x: x as f64 + 0.5, y: y as f64 + 0.5 });
                let edge = [p.x - domain[0], p.x - domain[1], p.y - domain[2], p.y - domain[3], p.y - 0.25];
                if edge.iter().any(|e| e.abs() < 1e-9) {
                    continue;
                }
                let inside = p.x > domain[0] && p.x < domain[1] && p.y > domain[2] && p.y < domain[3];
                // La pila acaba en x·y, (y > 0,25), x.
                let want =
                    if inside { [(p.x * p.y) as f32, (p.y > 0.25) as i32 as f32, p.x as f32, 1.0] } else { CLEAR };
                near(got, want, 1e-6, "tipo 1");
            }
        }
    }
}

#[test]
fn frame_functions_and_tints() {
    let g = Geometry::Axial { coords: [0.0, 0.0, 40.0, 0.0], domain: [0.0, 1.0], extend: [false; 2] };
    let mut l = plain();
    l.background = Some(vec![0.2, 0.4, 0.6]);
    l.bbox = Some(Rect { x0: 10.5, y0: 0.0, x1: 30.5, y1: 5.0 });
    let s = make(&l, g, &Matrix::IDENTITY);
    assert!(!s.opaque());
    let (line, none) = (row(&s, 0, 2, 60), [0.0; 4]); // la caja también recorta el fondo
    assert_eq!((line[9], line[31], line[50]), (none, none, none));
    assert_eq!((line[10][2], line[30][2]), (0.5, 0.5)); // el borde de la caja entra
    assert_eq!(row(&s, 20, 9, 1)[0], none);
    l.bbox = None;
    let s = make(&l, g, &Matrix::IDENTITY);
    assert!(s.opaque());
    assert_eq!(row(&s, 50, 2, 1)[0], [0.2, 0.4, 0.6, 1.0]);
    // Una función por componente da lo mismo que una sola.
    let one = |a: f64, b: f64| ramp([0.0, 1.0], &[a], &[b], 1.0);
    let split = make(&look(vec![one(0.0, 1.0), one(1.0, 0.0), one(0.5, 0.5)]), g, &Matrix::IDENTITY);
    assert_eq!(row(&split, 0, 0, 60), row(&make(&plain(), g, &Matrix::IDENTITY), 0, 0, 60));
    assert!(Shading::new(&look(vec![one(0.0, 1.0); 2]), &g, &Matrix::IDENTITY, &Matrix::IDENTITY).is_err());
    assert!(Shading::new(&look(vec![]), &g, &Matrix::IDENTITY, &Matrix::IDENTITY).is_err());
    // Tinta: se interpola el tinte y cada valor pasa por su función (cuadrática), no los extremos.
    let mut l = look(vec![one(0.0, 1.0)]);
    let tint = ramp([0.0, 1.0], &[1.0; 3], &[0.0, 0.5, 1.0], 2.0);
    l.space = space(ColorSpec::Separation { name: b"T".to_vec(), alternate: Box::new(ColorSpec::Rgb), tint });
    near(
        row(&make(&l, g, &Matrix::IDENTITY), 19, 0, 1)[0],
        [1.0 - 0.4875f32.powi(2), 1.0 - 0.5 * 0.4875f32.powi(2), 1.0, 1.0],
        1e-6,
        "tinta",
    );
    // Matriz singular: solo el fondo.
    let s = make(&plain(), g, &Matrix::new(1.0, 1.0, 1.0, 1.0, 0.0, 0.0));
    assert!(!s.opaque() && row(&s, 0, 0, 9).iter().all(|&p| p == CLEAR));
}

/// Un salto, un pico y una curva: la tabla de colores no los suaviza.
#[test]
fn color_tracts_keep_jumps_and_kinks() {
    let f = calc(&[0.0, 1.0], 3, "{ dup 0.30001 gt { 1 } { 0 } ifelse exch dup 0.6003 sub abs exch dup mul dup mul }");
    let g = Geometry::Axial { coords: [0.0, 0.0, 3000.0, 0.0], domain: [0.0, 1.0], extend: [false; 2] };
    for (x, got) in row(&make(&look(vec![f]), g, &Matrix::IDENTITY), 0, 0, 3000).into_iter().enumerate() {
        let t = (x as f64 + 0.5) / 3000.0;
        let want = [if t > 0.30001 { 1.0 } else { 0.0 }, (t - 0.6003).abs() as f32, t.powi(4) as f32, 1.0];
        near(got, want, TABLE, &format!("{x}"));
    }
}

#[test]
fn same_bits_however_rows_are_cut() {
    let mut r = Rng(21);
    let m = random_matrix(&mut r);
    let f = calc(&[0.0, 30.0, 0.0, 30.0], 3, "{ 2 copy mul sin 3 1 roll add cos 2 copy mul }");
    let domain = [0.0, 1.0];
    split_rows(
        &make(&look(vec![f]), Geometry::Function { domain: [0.0, 30.0, 0.0, 30.0], matrix: Matrix::IDENTITY }, &m),
        700,
        0..40,
        &mut r,
    );
    split_rows(
        &make(&plain(), Geometry::Axial { coords: [3.0, 4.0, 90.0, 20.0], domain, extend: [true, false] }, &m),
        700,
        0..40,
        &mut r,
    );
    split_rows(
        &make(
            &plain(),
            Geometry::Radial { coords: [3.0, 4.0, 5.0, 90.0, 20.0, 30.0], domain, extend: [true, false] },
            &m,
        ),
        700,
        0..40,
        &mut r,
    );
}

/// Los tramos de un degradado se calculan varios a la vez, los que falten en la fila y sus vecinos: sale lo mismo que
/// pidiéndolos uno a uno y en otro orden. Los que repiten función usan los mismos, y solo los paga el primero.
#[test]
fn tracts_are_shared_and_do_not_depend_on_the_order() {
    use gr_psfn::FnSpec;
    let code = b"{ dup 40 mul sin abs exch dup 0.5 gt { pop 1 } { 2 mul } ifelse 1 index }".to_vec();
    let spec = FnSpec::PostScript { domain: vec![[0.0, 1.0]], range: vec![[0.0, 1.0]; 3], code };
    let new = || look(vec![Function::parse(&spec).unwrap()]);
    let (one, other) = (new(), new());
    assert!(one.functions[0].compile().is_vector());
    for coords in [[0.0, 0.0, 0.0, 64.0], [0.0, 0.0, 64.0, 0.0], [3.0, 9.0, 50.0, 60.0]] {
        let axial = |domain| Geometry::Axial { coords, domain, extend: [true; 2] };
        let g = axial([0.0, 1.0]);
        let (whole, single) = (make(&one, g, &Matrix::IDENTITY), make(&other, g, &Matrix::IDENTITY));
        for y in (0..64).rev() {
            for x in (0..64).rev() {
                single.row(x, y, &mut [CLEAR]);
            }
        }
        let again = make(&other, g, &Matrix::IDENTITY);
        for y in 0..64 {
            let all = row(&whole, 0, y, 64);
            for paint in [&single, &again] {
                let loose = (0..64).map(|x| row(paint, x, y, 1)[0]);
                assert!(
                    all.iter().zip(loose).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)),
                    "{coords:?} {y}"
                );
            }
        }
        let half = make(&other, axial([0.0, 0.5]), &Matrix::IDENTITY);
        assert!(again.bytes() < 1024 && single.bytes() > 1024 * 28 && half.bytes() == single.bytes());
        assert_ne!(row(&half, 0, 60, 64), row(&whole, 0, 60, 64));
    }
}
