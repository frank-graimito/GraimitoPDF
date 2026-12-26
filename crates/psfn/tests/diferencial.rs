//! 100.000 programas de tipo 4 al azar, con semilla: el código compilado y el intérprete dan los mismos bits.
use gr_base::pool;
use gr_psfn::{FnSpec, Function};
use std::fmt::Write;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let z = (self.0 ^ self.0 >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let z = (z ^ z >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ z >> 31
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a>(&mut self, s: &[&'a str]) -> &'a str {
        s[self.below(s.len())]
    }
    fn unit(&mut self) -> f64 {
        self.next() as f64 / u64::MAX as f64
    }
}

/// Programa en construcción y tipo de cada valor de la pila: `i`, `r` o `b`.
struct Gen {
    r: Rng,
    s: String,
    t: Vec<u8>,
}

impl Gen {
    fn op(&mut self, s: &str, pop: usize, push: &[u8]) {
        self.s.push_str(s);
        self.s.push(' ');
        self.t.truncate(self.t.len() - pop);
        self.t.extend(push);
    }

    fn constant(&mut self, t: u8) {
        let v = match t {
            b'b' => self.r.pick(&["true", "false"]).to_string(),
            b'i' => match self.r.below(6) {
                0 => {
                    self.r.pick(&["2147483647", "-2147483648", "65536", "-1", "0", "46341", "4095", "255"]).to_string()
                }
                1 => (self.r.next() as i32).to_string(),
                _ => (self.r.below(40) as i32 - 12).to_string(),
            },
            _ => match self.r.below(8) {
                0 => self
                    .r
                    .pick(&["1e300", "-1e-300", "0.0", "-0.0", "3000000000", ".5", "-90.", "4.9e-324"])
                    .to_string(),
                1 => format!("{:.3}", self.r.unit() * 1e6 - 5e5),
                _ => format!("{:.4}", self.r.unit() * 6.0 - 3.0),
            },
        };
        self.op(&v, 0, &[t]);
    }

    /// Deja arriba un valor del tipo pedido.
    fn want(&mut self, t: u8) {
        let n = self.t.len();
        match (0..n.min(6)).find(|&k| self.t[n - 1 - k] == t && self.r.below(3) > 0) {
            Some(0) => self.op("dup", 0, &[t]),
            Some(k) => self.op(&format!("{k} index"), 0, &[t]),
            None => self.constant(t),
        }
    }

    fn step(&mut self, depth: usize) {
        if self.t.len() > 14 {
            return self.op("pop pop", 2, &[]);
        }
        let num = |g: &mut Gen| if g.r.below(2) == 0 { b'i' } else { b'r' };
        match self.r.below(20) {
            0..=4 => {
                let (a, b) = (num(self), num(self));
                self.want(a);
                self.want(b);
                let op = self.r.pick(&["add", "sub", "mul", "add", "sub", "mul", "div", "atan", "exp"]);
                // Dos enteros dan entero salvo que se pasen; con números pequeños no se pasan casi nunca.
                let exact = a == b'i' && b == b'i' && matches!(op, "add" | "sub" | "mul");
                self.op(op, 2, if exact { b"i" } else { b"r" });
            }
            5 | 6 => {
                self.want(b'i');
                self.want(b'i');
                let op = self.r.pick(&["idiv", "mod", "and", "or", "xor", "bitshift", "mod"]);
                self.op(op, 2, b"i");
            }
            7 | 8 => {
                let t = num(self);
                self.want(t);
                let op = self.r.pick(&["abs", "neg", "ceiling", "floor", "round", "truncate"]);
                self.op(op, 1, &[t]);
            }
            9 => {
                let t = num(self);
                self.want(t);
                let op = self.r.pick(&["sqrt", "sin", "cos", "ln", "log", "cvr"]);
                self.op(op, 1, b"r");
            }
            10 | 11 => {
                self.want(b'r');
                self.op("cvi", 1, b"i");
            }
            12 | 13 => {
                let (a, b) = (num(self), num(self));
                self.want(a);
                self.want(b);
                let op = self.r.pick(&["eq", "ne", "lt", "le", "gt", "ge"]);
                self.op(op, 2, b"b");
            }
            14 => {
                self.want(b'b');
                if self.r.below(2) == 0 {
                    self.op("not", 1, b"b");
                } else {
                    self.want(b'b');
                    let op = self.r.pick(&["and", "or", "xor", "eq", "ne"]);
                    self.op(op, 2, b"b");
                }
            }
            15 | 16 if self.t.len() >= 2 => {
                let n = 2 + self.r.below(self.t.len().min(5) - 1);
                let j = self.r.below(9) as i32 - 4;
                write!(self.s, "{n} {j} roll ").unwrap();
                let at = self.t.len() - n;
                self.t[at..].rotate_right(j.rem_euclid(n as i32) as usize);
            }
            17 if !self.t.is_empty() => {
                let n = self.r.below(self.t.len().min(4)) + 1;
                let top = self.t[self.t.len() - n..].to_vec();
                self.op(&format!("{n} copy"), 0, &top);
            }
            18 if self.t.len() > 3 => self.op("pop", 1, &[]),
            _ if depth > 0 => {
                self.want(b'b');
                self.t.pop();
                self.s.push_str("{ ");
                self.balanced(depth - 1);
                if self.r.below(2) == 0 {
                    self.s.push_str("} if ");
                } else {
                    self.s.push_str("} { ");
                    self.balanced(depth - 1);
                    self.s.push_str("} ifelse ");
                }
            }
            _ => {
                let t = self.r.pick(&["i", "r", "b"]).as_bytes()[0];
                self.constant(t);
            }
        }
    }

    /// Unos cuantos pasos que dejan la pila con los mismos tipos.
    fn balanced(&mut self, depth: usize) {
        let before = self.t.clone();
        for _ in 0..1 + self.r.below(6) {
            self.step(depth);
        }
        // Lo que sobra se quita, y lo que falta o ha cambiado de tipo se repone.
        let same = before.iter().zip(&self.t).take_while(|(a, b)| a == b).count();
        while self.t.len() > same {
            // A veces lo calculado se queda en el sitio de antes en vez de tirarse.
            let n = self.t.len();
            if n == before.len() + 1 && same + 1 == n && self.t[n - 1] == self.t[n - 2] {
                self.op("exch pop", 1, &[]);
            } else {
                self.op("pop", 1, &[]);
            }
        }
        for &t in &before[same..] {
            self.want(t);
        }
        self.t.clone_from(&before);
    }

    /// Una vuelta que se repite, con y sin condición de salida.
    fn unrolled(&mut self) {
        let turns = 33 + self.r.below(60);
        let start = self.s.len();
        self.want(b'r');
        self.constant(b'r');
        let op = self.r.pick(&["lt", "gt", "le", "ge"]);
        self.op(op, 2, b"b");
        self.t.pop();
        self.s.push_str("{ ");
        self.balanced(1);
        self.s.push_str("} if ");
        let body = self.s[start..].to_string();
        for _ in 1..turns {
            self.s.push_str(&body);
        }
    }

    /// El bucle de una recurrencia con contador: los carriles se escapan, caen en ciclos o llegan al final.
    fn orbit(&mut self) {
        let (a, b, k) = (self.r.unit() * 3.0 - 2.0, self.r.unit() * 2.0 - 1.0, self.r.unit() * 2.0);
        let gain = self.r.below(5) as i32 - 2;
        let sum = ["dup mul exch dup mul add", "dup mul exch dup mul exch add"];
        let test = ["4 lt", "4 ge not", "4 exch gt"];
        let count = ["1 roll", "-2 roll"];
        write!(self.s, "0 {a:.3} {b:.3} ").unwrap();
        for _ in 0..40 + self.r.below(400) {
            let (sum, test, count) = (self.r.pick(&sum), self.r.pick(&test), self.r.pick(&count));
            write!(
                self.s,
                "2 copy {sum} {test} {{ 2 copy mul {k:.3} mul 3 {count} dup mul exch dup mul sub neg {a:.3} add exch \
                 {b:.3} add 3 -1 roll {gain} add 3 1 roll }} if "
            )
            .unwrap();
        }
        self.t.extend(b"irr");
    }

    /// Rondas de aritmética modular sobre dos enteros.
    fn rounds(&mut self) {
        self.s.push_str("cvi exch cvi exch ");
        for _ in 0..1 + self.r.below(3) {
            let modulus = match self.r.below(4) {
                0 => 1 << (1 + self.r.below(17)),
                1 => 2 + self.r.below(20),
                2 => [3137, 4093, 7919, 18899, 18911, 1000][self.r.below(6)],
                _ => 2 + self.r.below(4096),
            };
            for _ in 0..1 + self.r.below(12) {
                let (c, k) = (self.r.below(modulus), self.r.below(modulus));
                let mul = self.r.pick(&["dup mul", "C mul", "C mul", "2 index mul", "neg 60000 add", ""]);
                let mul = mul.replace('C', &c.to_string());
                let back = self.r.pick(&["3 2 roll", "3 -1 roll", "exch 3 1 roll", "2 index"]);
                let join = self.r.pick(&["add", "add", "add", "xor", "or", "mul"]);
                let last = match self.r.below(5) {
                    0 if modulus.is_power_of_two() => format!("{} and", modulus - 1),
                    1 => format!("{modulus} mod dup 7 mul 3 add {modulus} mod exch pop"),
                    _ => format!("{modulus} mod"),
                };
                write!(self.s, "dup {mul} {k} add {back} {join} {last} ").unwrap();
                if back == "2 index" {
                    self.s.push_str("3 -1 roll pop ");
                }
            }
        }
        self.t.clear();
        self.t.extend(b"ii");
    }
}

/// Texto del programa `n`. Siempre 2 entradas y 3 salidas.
fn program(n: u64) -> String {
    let mut g = Gen { r: Rng(n), s: "{ ".into(), t: b"rr".to_vec() };
    match g.r.below(10) {
        0 => g.unrolled(),
        1 => g.orbit(),
        2 | 3 => g.rounds(),
        _ => {}
    }
    for _ in 0..g.r.below(30) {
        g.step(3);
    }
    if g.r.below(12) == 0 {
        g.unrolled();
    }
    while g.t.last() == Some(&b'b') {
        g.op("pop", 1, &[]);
    }
    for _ in 0..3 {
        g.want(b'r');
    }
    g.s.push('}');
    // De vez en cuando se quita una palabra: tienen que coincidir también en los errores.
    if g.r.below(16) == 0 {
        let mut words: Vec<&str> = g.s.split_whitespace().collect();
        let at = 1 + g.r.below(words.len() - 1);
        if !words[at].contains(['{', '}']) && !words[at].starts_with("if") {
            words.remove(at);
        }
        return words.join(" ");
    }
    g.s
}

/// Los tres recuentos: compilados, con error en algún punto y con diferencias.
fn check(n: u64) -> (bool, bool, bool) {
    let code = program(n);
    let mut r = Rng(!n);
    let wide = [1.5, 3.0, 1000.0, 70000.0][r.below(4)];
    let domain = vec![[if r.below(2) == 0 { 0.0 } else { -wide }, wide]; 2];
    let range = vec![[-1e30, 1e30]; 3];
    let spec = FnSpec::PostScript { domain: domain.clone(), range, code: code.clone().into_bytes() };
    let f = Function::parse(&spec).unwrap_or_else(|e| panic!("{e}: {code}"));
    let c = f.compile();
    // Casi siempre un lote pequeño; a veces, más carriles de los que lleva un bucle a la vez.
    let points = [7, 40, 40, 40, 600][r.below(5)];
    let column = |r: &mut Rng, d: [f64; 2]| -> Vec<f64> {
        let v = |r: &mut Rng| d[0] + r.unit() * (d[1] - d[0]);
        (0..points).map(|_| if r.below(4) == 0 { v(r).round() } else { v(r) }).collect()
    };
    let (x, y) = (column(&mut r, domain[0]), column(&mut r, domain[1]));
    let mut out = vec![0.0; 3 * points];
    let mut cols: Vec<&mut [f64]> = out.chunks_mut(points).collect();
    let batch = c.eval_batch(&[&x, &y], &mut cols);
    let (mut error, mut differs) = (false, false);
    for i in 0..points {
        let mut one = [0.0; 3];
        match f.eval(&[x[i], y[i]], &mut one) {
            Ok(()) => differs |= batch.is_ok() && (0..3).any(|k| one[k].to_bits() != out[k * points + i].to_bits()),
            Err(_) => error = true,
        }
    }
    differs |= batch.is_err() != error;
    if differs {
        eprintln!("programa {n}: {code}");
    }
    (c.is_vector(), error, differs)
}

#[test]
fn compiled_equals_interpreter() {
    let count = std::env::var("PROGRAMAS").map_or(100_000, |v| v.parse().unwrap());
    let totals = [const { AtomicUsize::new(0) }; 3];
    pool::run(count, |n| {
        let (vector, error, differs) = check(n as u64);
        for (t, v) in totals.iter().zip([vector, error, differs]) {
            t.fetch_add(v as usize, Relaxed);
        }
    });
    let [vector, error, differs] = totals.map(|t| t.into_inner());
    println!("{count} programas: {vector} compilados, {error} con error, {differs} con diferencias");
    assert_eq!(differs, 0);
    // Que la prueba siga probando el compilador y no solo el respaldo.
    assert!(vector > count * 7 / 10 && error < count / 4);
}
