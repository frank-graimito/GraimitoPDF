//! Casos dirigidos: cada operador del tipo 4, los tipos 0, 2 y 3, y entrada hostil. Todo pasa por los dos caminos.
use gr_base::Budget;
use gr_psfn::{FnSpec, Function, Interval};

const WIDE: Interval = [-1e300, 1e300];

fn type4(domain: &[Interval], outputs: usize, code: &str) -> FnSpec {
    FnSpec::PostScript { domain: domain.to_vec(), range: vec![WIDE; outputs], code: code.as_bytes().to_vec() }
}

/// Evalúa con el intérprete y con el compilador, y exige los mismos bits.
fn eval(spec: &FnSpec, input: &[f64]) -> Result<Vec<f64>, gr_base::Error> {
    let f = Function::parse(spec)?;
    let (mut one, mut many) = (vec![0.0; f.outputs()], vec![0.0; f.outputs() * 3]);
    let r = f.eval(input, &mut one);
    let columns: Vec<[f64; 3]> = input.iter().map(|&v| [v; 3]).collect();
    let columns: Vec<&[f64]> = columns.iter().map(|c| &c[..]).collect();
    let mut outs: Vec<&mut [f64]> = many.chunks_mut(3).collect();
    assert_eq!(f.compile().eval_batch(&columns, &mut outs), r);
    r?;
    for (v, c) in one.iter().zip(many.chunks(3)) {
        assert!(c.iter().all(|c| c.to_bits() == v.to_bits()), "{one:?} {many:?}");
    }
    Ok(one)
}

/// Resultado de `code`, con las constantes plegadas y también pasando la primera por una entrada.
fn ps(code: &str) -> Vec<f64> {
    let n = 1 + code.matches(';').count();
    let code = code.replace(';', "");
    let plain = eval(&type4(&[[0.0, 1.0]], n, &format!("{{ pop {code} }}")), &[0.5]).unwrap();
    // `x 0 mul cvi add` (con x = 0,5) no cambia el valor, pero el compilador no lo sabe.
    let words: Vec<&str> = code.split_whitespace().collect();
    let hidden = match words[0] {
        w if w.parse::<i32>().is_ok() => format!("0 mul cvi {w} add"),
        w if w.parse::<f64>().is_ok() => format!("0 mul {w} add"),
        w => format!("pop {w}"),
    };
    let hidden = eval(&type4(&[[0.0, 1.0]], n, &format!("{{ {hidden} {} }}", words[1..].join(" "))), &[0.5]).unwrap();
    assert_eq!(plain, hidden, "{code}");
    plain
}

fn fails(code: &str) {
    assert!(eval(&type4(&[[0.0, 1.0]], 1, &format!("{{ {code} }}")), &[0.5]).is_err(), "{code}");
}

#[test]
fn arithmetic() {
    // Los ejemplos de PLRM §8.2 y sus bordes.
    for (code, want) in [
        ("3 4 add", 7.0),
        ("9.9 1.1 add", 11.0),
        ("2147483647 1 add", 2147483648.0),
        ("-2147483648 1 sub", -2147483649.0),
        ("100000 100000 mul", 1e10),
        ("100000.0 100000.0 mul 25.0 mul 500000.0 div 500000.0 div 60 mul", 60.0),
        ("3 2 div", 1.5),
        ("4 2 div", 2.0),
        ("3 2 idiv", 1.0),
        ("4 2 idiv", 2.0),
        ("-5 2 idiv", -2.0),
        ("-2147483648 -1 idiv", 2147483647.0),
        ("5 3 mod", 2.0),
        ("5 2 mod", 1.0),
        ("-5 3 mod", -2.0),
        ("5 -3 mod", 2.0),
        ("-2147483648 -1 mod", 0.0),
        ("4.5 neg", -4.5),
        ("-3 neg", 3.0),
        ("-2147483648 neg", 2147483648.0),
        ("4.5 abs", 4.5),
        ("-3 abs", 3.0),
        ("-2147483648 abs", 2147483648.0),
        ("3.2 ceiling", 4.0),
        ("-4.8 ceiling", -4.0),
        ("99 ceiling", 99.0),
        ("3.2 floor", 3.0),
        ("-4.8 floor", -5.0),
        ("3.2 round", 3.0),
        ("6.5 round", 7.0),
        ("-4.8 round", -5.0),
        ("-6.5 round", -6.0),
        ("-0.5 round", 0.0),
        ("0.49999999999999994 round", 0.0),
        ("4503599627370497.0 round", 4503599627370497.0),
        ("3.2 truncate", 3.0),
        ("-4.8 truncate", -4.0),
        ("99 truncate", 99.0),
        ("9 3 exp", 729.0),
        ("9 0.5 exp", 3.0),
        ("-9 -1 exp", 1.0 / -9.0),
        ("16 sqrt", 4.0),
        ("100 log", 2.0),
        ("1 ln", 0.0),
        ("3.7 cvi", 3.0),
        ("-3.7 cvi", -3.0),
        ("1e10 cvi", 2147483647.0),
        ("-47.8 cvi", -47.0),
        ("520.9 cvi", 520.0),
        ("7 cvr", 7.0),
        ("7 cvr 2 div", 3.5),
        // Trigonometría en grados, exacta en los múltiplos de 90.
        ("0 sin", 0.0),
        ("90 sin", 1.0),
        ("180 sin", 0.0),
        ("270 sin", -1.0),
        ("-90 sin", -1.0),
        ("0 cos", 1.0),
        ("90 cos", 0.0),
        ("180 cos", -1.0),
        ("360000000090 sin", 1.0),
        ("0 1 atan", 0.0),
        ("1 0 atan", 90.0),
        ("-100 0 atan", 270.0),
        ("4 4 atan", 45.0),
        ("0 -1 atan", 180.0),
        ("-1e-30 1 atan", 0.0),
        ("0 0 atan", 0.0),
        // Errores de valor: lo que dice la cabecera de la biblioteca.
        ("5 0 idiv", 0.0),
        ("5 0 mod", 0.0),
        ("5 0 div", 1e300),
        ("-5 0 div", -1e300),
        ("5 0 neg div", 1e300),
        ("0 0 div", -1e300),
        ("-1 sqrt", -1e300),
        ("0 ln", -1e300),
        ("-1 sqrt cvi", 0.0),
    ] {
        assert_eq!(ps(code), [want], "{code}");
    }
    let near = |code: &str, want: f64| assert!((ps(code)[0] - want).abs() < 4e-16 * want.abs().max(1.0), "{code}");
    near("30 sin", 0.5);
    near("60 cos", 0.5);
    near("45 sin", std::f64::consts::FRAC_1_SQRT_2);
    near("33952.5 sin", (33952.5f64 % 360.0).to_radians().sin());
    near("1e18 sin", (1e18f64 % 360.0).to_radians().sin());
    near("10 ln", std::f64::consts::LN_10);
}

#[test]
fn sine_is_accurate() {
    for i in 0..20_000 {
        let x = i as f64 * 0.0371 - 370.0;
        let v = eval(&type4(&[[-1e3, 1e3]], 2, "{ dup sin exch cos }"), &[x]).unwrap();
        // La referencia también redondea al pasar a radianes.
        assert!((v[0] - x.to_radians().sin()).abs() < 1.2e-15, "sin {x}");
        assert!((v[1] - x.to_radians().cos()).abs() < 1.2e-15, "cos {x}");
    }
    // Los cuartos de vuelta salen exactos y nada pasa de 1.
    let f = Function::parse(&type4(&[[-1e6, 1e6]], 2, "{ dup sin exch cos }")).unwrap();
    let at = |x: f64| {
        let mut v = [0.0; 2];
        f.eval(&[x], &mut v).unwrap();
        v
    };
    for (i, want) in [[0.0, 1.0], [1.0, 0.0], [0.0, -1.0], [-1.0, 0.0]].into_iter().enumerate() {
        for turn in [-9.0, -1.0, 0.0, 1.0, 1000.0] {
            assert_eq!(at(i as f64 * 90.0 + turn * 360.0), want, "{i} {turn}");
        }
    }
    for i in 0..200_000 {
        assert!(at(f64::from_bits(90f64.to_bits() - i))[0] <= 1.0, "{i}");
    }
}

#[test]
fn bits_and_booleans() {
    for (code, want) in [
        ("99 1 and", 1.0),
        ("52 7 and", 4.0),
        ("17 5 or", 21.0),
        ("7 3 xor", 4.0),
        ("12 3 xor", 15.0),
        ("52 not", -53.0),
        ("-1 255 and", 255.0),
        ("7 3 bitshift", 56.0),
        ("142 -3 bitshift", 17.0),
        ("200 -3 bitshift 3 bitshift", 200.0),
        ("1 31 bitshift", -2147483648.0),
        ("1 32 bitshift", 0.0),
        ("-1 -28 bitshift", 15.0),
        ("-1 -32 bitshift", 0.0),
        ("5 -2147483648 bitshift", 0.0),
    ] {
        assert_eq!(ps(code), [want], "{code}");
    }
    for (code, want) in [
        ("true false and", false),
        ("true false or", true),
        ("true true xor", false),
        ("true not", false),
        ("true true eq", true),
        ("true false ne", true),
        ("true 1 eq", false),
        ("1 true ne", true),
        ("4.0 4 eq", true),
        ("4 5 eq", false),
        ("4 5 ne", true),
        ("4.2 4 gt", true),
        ("4 4 gt", false),
        ("4 4 ge", true),
        ("4 4 lt", false),
        ("3 4 lt", true),
        ("4 4 le", true),
        ("5 4 le", false),
        ("0.0 -0.0 eq", true),
    ] {
        assert_eq!(ps(&format!("{code} {{ 1 }} {{ 0 }} ifelse")), [want as u8 as f64], "{code}");
    }
}

#[test]
fn stack_operators() {
    for (code, want) in [
        ("1 2 exch ;", vec![2.0, 1.0]),
        ("1 2 pop", vec![1.0]),
        ("3 dup ;", vec![3.0, 3.0]),
        ("1 2 3 2 copy ;;;;", vec![1.0, 2.0, 3.0, 2.0, 3.0]),
        ("1 2 0 copy ;", vec![1.0, 2.0]),
        ("1 2 3 0 index ;;;", vec![1.0, 2.0, 3.0, 3.0]),
        ("1 2 3 2 index ;;;", vec![1.0, 2.0, 3.0, 1.0]),
        ("1 2 3 3 -1 roll ;;", vec![2.0, 3.0, 1.0]),
        ("1 2 3 3 1 roll ;;", vec![3.0, 1.0, 2.0]),
        ("1 2 3 3 0 roll ;;", vec![1.0, 2.0, 3.0]),
        ("1 2 3 3 -100 roll ;;", vec![2.0, 3.0, 1.0]),
        ("1 2 3 2 2147483647 roll ;;", vec![1.0, 3.0, 2.0]),
        ("1 2 3 0 5 roll ;;", vec![1.0, 2.0, 3.0]),
        ("1 true { 2 } if ;", vec![1.0, 2.0]),
        ("1 false { pop 2 } if", vec![1.0]),
        ("4 dup 3 gt { dup 5 gt { pop 1 } { pop 2 } ifelse } { pop 3 } ifelse", vec![2.0]),
        ("1 true { } { pop 7 } ifelse", vec![1.0]),
    ] {
        assert_eq!(ps(code), want, "{code}");
    }
    // Sobran valores: cuentan los de arriba.
    assert_eq!(eval(&type4(&[[0.0, 9.0]], 1, "{ 5 7 }"), &[1.0]).unwrap(), [7.0]);
    // Alturas distintas según el camino: el compilador se retira y manda el intérprete.
    let odd = type4(&[[0.0, 9.0]], 1, "{ 8 exch 4 gt { pop 1 2 3 } if }");
    assert_eq!((eval(&odd, &[5.0]).unwrap(), eval(&odd, &[1.0]).unwrap()), (vec![3.0], vec![8.0]));
}

#[test]
fn errors_are_clean() {
    for code in [
        "add",
        "pop pop",
        "5.0 2 idiv",
        "5 2.0 mod",
        "1.5 not",
        "1 true and",
        "true 1 add",
        "true neg",
        "1 { 2 } if",
        "-1 copy",
        "200 copy",
        "2.0 copy",
        "1 -1 index",
        "9 index",
        "1 5 1 roll",
        "1 -1 1 roll",
        "1 1 1.0 roll",
        "true",
        "100000 100000 mul 3 mod",
        "false { 1 add add } if 2 3.5 bitshift",
        "true { pop } if",
    ] {
        fails(code);
    }
    // La rama que no se toma no da error.
    assert_eq!(ps("3 false { true add } if"), [3.0]);
    let deep = "dup ".repeat(101);
    fails(&deep);
    for code in [
        "",
        "{",
        "}",
        "{ 1",
        "{ { 1 } }",
        "{ true { 1 } }",
        "{ foo }",
        "{ 1x }",
        "{ inf }",
        "{ nan }",
        "{ - }",
        "{ true { 1 } { 2 } { 3 } ifelse }",
        "{ true { 1 } { 2 } if }",
        "{ true { 1 } ifelse }",
        "{ if }",
        "{ + }",
    ] {
        assert!(Function::parse(&type4(&[[0.0, 1.0]], 1, code)).is_err(), "{code}");
    }
    assert!(eval(&type4(&[[0.0, 1.0]], 1, "%c\n{%{\r pop 1%}\n}"), &[0.0]).unwrap() == [1.0]);
    let f = Function::parse(&type4(&[[0.0, 1.0]], 1, "{ }")).unwrap();
    assert!(f.eval(&[], &mut [0.0]).is_err() && f.eval(&[0.0], &mut []).is_err());
    assert!(f.compile().eval_batch(&[&[0.0, 1.0]], &mut [&mut [0.0]]).is_err());
    assert!(f.compile().eval_batch(&[&[]], &mut [&mut []]).is_ok());
}

#[test]
fn hostile_programs() {
    let time = std::time::Instant::now();
    // Anidado de miles, millones de operadores rectos, millones de `if` y bucles que no lo son del todo.
    let n = 20_000;
    let nested = format!("{{ {} 1 add {} }}", "dup 0 gt { ".repeat(n), "} if ".repeat(n));
    assert_eq!(eval(&type4(&[[0.0, 9.0]], 1, &nested), &[2.0]).unwrap(), [3.0]);
    let open = "{ 1 { ".repeat(1 << 20);
    assert!(Function::parse(&type4(&[[0.0, 1.0]], 1, &open)).is_err());
    let line = format!("{{ {} }}", "1 add 0.5 mul dup sin add ".repeat(400_000));
    assert!(eval(&type4(&[[0.0, 9.0]], 1, &line), &[2.0]).unwrap()[0].is_finite());
    let ifs = format!("{{ {} }}", "dup 5 lt { 1.25 add } if ".repeat(300_000));
    assert_eq!(eval(&type4(&[[0.0, 9.0]], 1, &ifs), &[2.0]).unwrap(), [5.75]);
    let varied: String = (0..100_000).map(|i| format!("dup {i} lt {{ 1.5 add }} if ")).collect();
    assert_eq!(eval(&type4(&[[0.0, 9.0]], 1, &format!("{{ {varied} }}")), &[2.0]).unwrap(), [99_999.5]);
    let deep =
        format!("{{ {} {} {} }}", "dup ".repeat(97), "dup 5 lt { 1.25 add } if ".repeat(50_000), "pop ".repeat(97));
    assert_eq!(eval(&type4(&[[0.0, 9.0]], 1, &deep), &[2.0]).unwrap(), [2.0]);
    // Muchos valores distintos que se vuelven a pedir mucho después.
    let far: String = (0..200_000).map(|i| format!("dup {} mul add 0.5 mul ", i % 3000)).collect();
    assert!(eval(&type4(&[[0.0, 9.0]], 1, &format!("{{ {far} }}")), &[2.0]).is_ok());
    // Muchísimos módulos distintos.
    let moduli: String = (0..60_000).map(|i| format!("dup mul 7 add {} mod ", 2 + i % 18_000)).collect();
    assert!(eval(&type4(&[[0.0, 9.0]], 1, &format!("{{ cvi {moduli} }}")), &[3.0]).is_ok());
    // Doscientos mil restos en cadena: cada uno se queda en el registro del anterior y la pila no lo nota.
    for tail in ["65535 and", "65536 mod"] {
        let chain: String =
            (0..200_000).map(|i| format!("{} mul {} add {tail} ", 3 + 2 * (i % 16_000), 1 + i % 60_000)).collect();
        assert!(eval(&type4(&[[0.0, 1.0]], 1, &format!("{{ 65535 mul cvi 65535 and {chain} }}")), &[0.37]).is_ok());
    }
    // Sin optimizar tarda más; lo que se vigila es que no sea cuadrático.
    assert!(time.elapsed().as_secs() < 60, "{:?}", time.elapsed());
}

#[test]
fn sampled() {
    let table = |bits: u8, size: Vec<u32>, samples: Vec<u8>, outputs: usize| FnSpec::Sampled {
        domain: vec![[0.0, 1.0]; size.len()],
        range: vec![[0.0, 1.0]; outputs],
        size,
        bits,
        encode: vec![],
        decode: vec![],
        samples,
    };
    let at = |s: &FnSpec, x: &[f64]| eval(s, x).unwrap();
    // Rampa 0, máximo en todas las profundidades.
    for bits in [1u8, 2, 4, 8, 12, 16, 24, 32] {
        let ones = (((1u128 << bits) - 1) << (128 - 2 * bits as u32)).to_be_bytes().to_vec();
        let f = table(bits, vec![2], ones, 1);
        assert_eq!((at(&f, &[0.0]), at(&f, &[0.25]), at(&f, &[1.0])), (vec![0.0], vec![0.25], vec![1.0]), "{bits}");
    }
    // La primera dimensión es la que varía más deprisa; dos salidas intercaladas.
    let f = table(8, vec![2, 2], vec![0, 255, 255, 255, 0, 0, 255, 0], 2);
    assert_eq!(at(&f, &[0.0, 0.0]), [0.0, 1.0]);
    assert_eq!(at(&f, &[1.0, 0.0]), [1.0, 1.0]);
    assert_eq!(at(&f, &[0.0, 1.0]), [0.0, 0.0]);
    assert_eq!(at(&f, &[0.5, 0.25]), [0.5, 0.75]);
    // Encode al revés, Decode, recorte del dominio y muestras que faltan.
    let FnSpec::Sampled { range, size, bits, samples, .. } = table(8, vec![3], vec![0, 51, 255], 1) else { panic!() };
    let f = FnSpec::Sampled {
        domain: vec![[-1.0, 1.0]],
        encode: vec![[2.0, 0.0]],
        decode: vec![[0.0, 2.0]],
        range,
        size,
        bits,
        samples,
    };
    assert_eq!(
        (at(&f, &[0.0]), at(&f, &[-5.0]), at(&f, &[f64::NAN]), at(&f, &[9.0])),
        (vec![0.4], vec![1.0], vec![1.0], vec![0.0])
    );
    assert_eq!(at(&table(8, vec![4], vec![255], 1), &[1.0]), [0.0]);
    assert_eq!(at(&table(8, vec![1], vec![255], 1), &[0.7]), [1.0]);
    for bad in [
        table(0, vec![2], vec![], 1),
        table(33, vec![2], vec![], 1),
        table(8, vec![0], vec![], 1),
        table(8, vec![u32::MAX; 3], vec![], 1),
        table(8, vec![2; 17], vec![], 1),
        table(8, vec![2], vec![], 0),
    ] {
        assert!(Function::parse(&bad).is_err());
    }
}

#[test]
fn exponential_and_stitching() {
    let power =
        |c0: Vec<f64>, c1: Vec<f64>, n: f64| FnSpec::Exponential { domain: vec![[0.0, 1.0]], range: vec![], c0, c1, n };
    assert_eq!(eval(&power(vec![], vec![], 1.0), &[0.3]).unwrap(), [0.3]);
    assert_eq!(eval(&power(vec![1.0, 0.0], vec![0.0, 0.5], 2.0), &[0.5]).unwrap(), [0.75, 0.125]);
    assert_eq!(eval(&power(vec![], vec![], 2.0), &[7.0]).unwrap(), [1.0]);
    assert!(Function::parse(&power(vec![0.0], vec![1.0, 1.0], 1.0)).is_err());

    let step = |v: f64| power(vec![v], vec![v + 0.5], 1.0);
    let stitch = |domain: Interval, functions: Vec<FnSpec>, bounds: Vec<f64>| FnSpec::Stitching {
        domain: vec![domain],
        range: vec![],
        encode: vec![[0.0, 1.0]; functions.len()],
        functions,
        bounds,
    };
    let f = stitch([0.0, 3.0], vec![step(0.0), step(1.0), step(2.0)], vec![1.0, 2.0]);
    for (x, want) in [(0.0, 0.0), (0.5, 0.25), (1.0, 1.0), (1.5, 1.25), (2.0, 2.0), (3.0, 2.5), (9.0, 2.5), (-1.0, 0.0)]
    {
        assert_eq!(eval(&f, &[x]).unwrap(), [want], "{x}");
    }
    // Límites repetidos, dominio de un punto y límite igual al final del dominio.
    let f = stitch([0.0, 2.0], vec![step(0.0), step(1.0), step(2.0)], vec![1.0, 1.0]);
    assert_eq!((eval(&f, &[1.0]).unwrap(), eval(&f, &[0.5]).unwrap()), (vec![2.0], vec![0.25]));
    assert_eq!(eval(&stitch([1.0, 1.0], vec![step(3.0)], vec![]), &[1.0]).unwrap(), [3.0]);
    assert_eq!(eval(&stitch([0.0, 1.0], vec![step(0.0), step(1.0)], vec![1.0]), &[1.0]).unwrap(), [1.0]);
    // Miles de tramos.
    let many = stitch([0.0, 5000.0], (0..5000).map(|i| step(i as f64)).collect(), (1..5000).map(f64::from).collect());
    assert_eq!(eval(&many, &[4321.5]).unwrap(), [4321.25]);
    assert!(Function::parse(&stitch([0.0, 1.0], vec![step(0.0)], vec![0.5])).is_err());
    assert!(Function::parse(&stitch([0.0, 1.0], vec![], vec![])).is_err());
    let nested = (0..40).fold(step(0.0), |f, _| stitch([0.0, 1.0], vec![f], vec![]));
    assert!(Function::parse(&nested).is_err());
}

#[test]
fn threads_and_lots_do_not_matter() {
    fn shared<T: Send + Sync>() {}
    shared::<(Function, gr_psfn::Compiled)>();
    // El mismo punto en cualquier lote y posición: los carriles de un bucle se reparten según lo que duran.
    let turn = "2 copy dup mul exch dup mul add 4 lt { 2 copy mul 2 mul 3 1 roll dup mul exch dup mul exch sub 4 index \
                add exch 3 index add 3 -1 roll 1 add 3 1 roll } if ";
    let code = format!("{{ 0 0 0 {} pop pop 3 1 roll pop pop }}", turn.repeat(3000));
    let f = Function::parse(&type4(&[[-2.0, 1.0], [-1.2, 1.2]], 1, &code)).unwrap().compile();
    let n = 9000;
    let x: Vec<f64> = (0..n).map(|i| (i % 97) as f64 / 33.0 - 2.0).collect();
    let y: Vec<f64> = (0..n).map(|i| (i % 89) as f64 / 38.0 - 1.2).collect();
    let run = |size: usize| {
        let mut out = vec![0.0; n];
        for ((o, x), y) in out.chunks_mut(size).zip(x.chunks(size)).zip(y.chunks(size)) {
            f.eval_batch(&[x, y], &mut [o]).unwrap();
        }
        out
    };
    let whole = run(n);
    assert!(f.is_vector() && whole.contains(&3000.0));
    assert!([1000, 257, 31].iter().all(|&s| run(s) == whole));
}

/// Con muchas entradas, las esquinas van por grupos: una tabla afín tiene que dar la misma función afín.
#[test]
fn many_inputs_reach_every_corner() {
    let (size, slope) = ([3u32, 1, 2, 4, 2, 3], [7u32, 0, 11, 13, 17, 19]);
    for inputs in 1..=6 {
        let count = size[..inputs].iter().product::<u32>();
        let value = |mut i: u32| {
            let mut v = 0;
            for k in 0..inputs {
                v += slope[k] * (i % size[k]);
                i /= size[k];
            }
            v as u8
        };
        let f = FnSpec::Sampled {
            domain: vec![[0.0, 1.0]; inputs],
            range: vec![[0.0, 255.0]; 2],
            size: size[..inputs].to_vec(),
            bits: 8,
            encode: vec![],
            decode: vec![],
            samples: (0..count).flat_map(|i| [value(i), 255 - value(i)]).collect(),
        };
        for n in 0..200 {
            let x: Vec<f64> = (0..inputs).map(|k| (n as f64 * (k as f64 + 2.0).sqrt()) % 1.0).collect();
            let want: f64 = (0..inputs).map(|k| slope[k] as f64 * x[k] * (size[k] - 1) as f64).sum();
            let got = eval(&f, &x).unwrap();
            assert!((got[0] - want).abs() < 1e-9 && (got[1] - 255.0 + want).abs() < 1e-9, "{x:?} {got:?} {want}");
        }
    }
}

/// Una entrada va por su camino: con otra de un solo valor se va por el general, y tiene que dar los mismos bits.
#[test]
fn one_input_table_matches_the_general_one() {
    let bytes: Vec<u8> = (0..97u32).map(|i| (i * i * 31 + 7 * i) as u8).collect();
    for bits in [1, 2, 4, 8, 12, 16, 24, 32] {
        let make = |inputs: usize| {
            Function::parse(&FnSpec::Sampled {
                domain: vec![[-1.0, 2.5]; inputs],
                range: vec![[0.0, 1.0], [-3.0, 5.0], [0.0, 0.1]],
                size: if inputs == 1 { vec![9] } else { vec![9, 1] },
                bits,
                encode: vec![[7.5, 0.3]; inputs],
                decode: vec![],
                samples: bytes.clone(),
            })
            .unwrap()
        };
        let (one, two) = (make(1), make(2));
        for i in 0..2000 {
            let x = -1.5 + i as f64 * 0.0025;
            let (mut a, mut b) = ([0.0; 3], [0.0; 3]);
            one.eval(&[x], &mut a).unwrap();
            two.eval(&[x, 0.0], &mut b).unwrap();
            assert_eq!(a.map(f64::to_bits), b.map(f64::to_bits), "{bits} {x}");
        }
    }
}

/// Un bucle que enseguida deja de moverse no cuesta sus mil vueltas; uno que no para, sí. Y medirlo se paga.
#[test]
fn loops_weigh_what_they_run() {
    let cost = |turn: &str| {
        let code = format!("{{ {} }}", turn.repeat(1000)).into_bytes();
        let (domain, range) = (vec![[0.0, 1.0]], vec![[0.0, 1.0]]);
        let f = Function::parse(&FnSpec::PostScript { domain, range, code }).unwrap();
        let (full, budget) = (f.compile().cost(), Budget::new(1 << 40, 1 << 40));
        f.weigh(&budget).unwrap();
        assert!(budget.used().1 >= full && f.weigh(&Budget::new(0, 0)).is_ok());
        (full, f.compile().cost())
    };
    let (full, still) = cost("dup 0.5 gt { pop 1 } { pop 0 } ifelse ");
    assert_eq!(still, full / 16);
    // El código compilado se queda con la función: se paga su memoria, y una vez.
    let (domain, range) = (vec![[0.0, 1.0]], vec![[0.0, 1.0]]);
    let f = Function::parse(&FnSpec::PostScript { domain, range, code: b"{ sin 2 mul cos }".to_vec() }).unwrap();
    let budget = Budget::new(1 << 40, 1 << 40);
    (0..3).for_each(|_| f.weigh(&budget).unwrap());
    assert!(budget.used().0 > 0 && budget.used().0 == f.compile().bytes());
    let (full, moving) = cost("1.37 mul dup truncate sub 7.3 mul 7.3 div 0.1 add ");
    assert!(moving > full / 2, "{moving} de {full}");
}
