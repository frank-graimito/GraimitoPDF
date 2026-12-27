//! Dónde acaban las palabras de un trozo de contenido: una pasada clasifica los bytes de 64 en 64 y deja un bit por
//! byte. Con eso, lo que mide un número, dónde tiene el punto y dónde está su operador salen de contar ceros, sin una
//! bifurcación por carácter, que en datos sin patrón se predice mal.

/// 1, blanco; 2, delimitador, `\` o `#`; 4, punto; 8, de `@` en adelante: una letra, si no es de lo anterior.
#[cfg(any(test, not(all(target_arch = "aarch64", target_feature = "neon"))))]
const KIND: [u8; 256] = {
    let mut t = [0; 256];
    let (s, d) = (b"\0\t\n\x0c\r ", b"()<>[]{}/%\\#");
    let mut i = 0;
    while i < 256 {
        t[i] = if i & 0x40 != 0 { 8 } else { 0 };
        i += 1;
    }
    i = 0;
    while i < s.len() {
        t[s[i] as usize] |= 1;
        i += 1;
    }
    i = 0;
    while i < d.len() {
        t[d[i] as usize] |= 2;
        i += 1;
    }
    t[b'.' as usize] |= 4;
    t
};

/// Un bit por byte de `text` y clase, y sitio de más para poder leer 64 desde cualquiera.
#[derive(Default)]
pub(crate) struct Marks {
    /// Las cuatro clases, una tras otra, de `size` bytes cada una.
    bits: Vec<u8>,
    size: usize,
}

/// Un texto y sus marcas.
#[derive(Clone, Copy)]
pub(crate) struct View<'a> {
    text: &'a [u8],
    bits: *const u8,
    size: usize,
}

/// Máximo de cifras a cada lado del punto de un número normal.
const DIGITS: u32 = 7;
/// Bytes que [`View::quick`] puede mirar desde donde empieza: seis números y lo que haya hasta el operador.
const ROOM: usize = 1024;

/// De los 16 bytes con los que empieza un número de `i / 8` cifras, un punto e `i % 8` cifras más, dónde está cada
/// cifra, pegadas al final. Sin ninguna, el primer byte, que no lo es.
const PICK: [[u8; 16]; 64] = {
    let mut t = [[255; 16]; 64];
    let mut i = 0;
    while i < 64 {
        let (int, n) = (i / 8, i / 8 + i % 8);
        let mut k = 0;
        while k < n {
            t[i][16 - n + k] = if k < int { k } else { k + 1 } as u8;
            k += 1;
        }
        i += 1;
    }
    t[0][0] = 0;
    t
};
const TEN: [f64; 8] = [1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7];

impl Marks {
    /// Devuelve lo que cuesta: [`price`] detrás de un blanco.
    fn set(&mut self, d: &[u8]) -> u64 {
        self.size = 8 * (d.len() / 64 + 4);
        self.bits.resize(4 * self.size, 0);
        let (blocks, tail) = d.as_chunks::<64>();
        let mut last = [0; 64];
        last[..tail.len()].copy_from_slice(tail);
        let (one, rest) = self.bits.split_at_mut(self.size);
        let (two, rest) = rest.split_at_mut(self.size);
        let (three, four) = rest.split_at_mut(self.size);
        // Lo que sobra puede ser de otro texto.
        let used = 8 * blocks.len() + 8;
        for class in [&mut *one, &mut *two, &mut *three, &mut *four] {
            class[used..].fill(0);
        }
        let out = one.as_chunks_mut().0.iter_mut().zip(two.as_chunks_mut().0);
        let mut out = out.zip(three.as_chunks_mut().0.iter_mut().zip(four.as_chunks_mut().0));
        let mut tally = Tally::after(b' ');
        // El último, aparte: encadenarlo a los demás se paga en cada bloque.
        for blocks in [blocks, &[last]] {
            for (b, ((o, p), (q, r))) in blocks.iter().zip(&mut out) {
                let m = masks(b);
                tally.add(&m);
                [*o, *p, *q, *r] = m.map(u64::to_le_bytes);
            }
        }
        tally.price(d.len())
    }

    /// Las marcas de `text` y su [`price`] detrás de un blanco.
    pub(crate) fn view<'a>(&'a mut self, text: &'a [u8]) -> (View<'a>, u64) {
        let cost = self.set(text);
        (View { text, bits: self.bits.as_ptr(), size: self.size }, cost)
    }
}

/// Trabajo de leer y ejecutar en serie una palabra que no es un número, un número y un delimitador (`crate::MAX_WORK`).
pub(crate) const WORD: u64 = 19;
const NUMBER: u64 = 6;
/// Detrás viene un recurso que buscar, una cadena o una lista.
const DELIMITER: u64 = 64;

/// Lo que cuesta ejecutar el contenido `d`, en octavos de unidad, si detrás del byte `before`. Se cobra lo que hay
/// escrito y no lo que se hace con ello: así vale lo mismo de una vez que por trozos, operador a operador que por lotes.
pub(crate) fn price(before: u8, d: &[u8]) -> u64 {
    let (blocks, tail) = d.as_chunks::<64>();
    let mut last = [b' '; 64];
    last[..tail.len()].copy_from_slice(tail);
    let mut tally = Tally::after(before);
    blocks.iter().chain([&last]).for_each(|b| tally.add(&masks(b)));
    tally.price(d.len())
}

/// Palabras, números y delimitadores, y si lo último acababa palabra.
struct Tally([u64; 3], u64);

impl Tally {
    fn after(before: u8) -> Tally {
        let mut first = [b' '; 64];
        first[63] = before;
        Tally([0; 3], masks(&first)[1] >> 63)
    }

    #[inline(always)]
    fn add(&mut self, &[blank, stop, _, letter]: &[u64; 4]) {
        let start = !stop & (stop << 1 | self.1);
        self.1 = stop >> 63;
        let new = [start & letter, start & !letter, stop & !blank];
        self.0.iter_mut().zip(new).for_each(|(n, b)| *n += b.count_ones() as u64);
    }

    fn price(&self, len: usize) -> u64 {
        4 * len as u64 + 8 * (WORD * self.0[0] + NUMBER * self.0[1] + DELIMITER * self.0[2])
    }
}

/// Un operador que solo lleva números normales.
pub(crate) struct Quick {
    /// Sus letras: ver `pieces::op`.
    pub code: u32,
    pub end: usize,
    /// Cuántos números.
    pub n: usize,
}

impl View<'_> {
    /// Los bits de la clase `k`, de las cuatro, desde el byte `i`. Valen los 57 primeros.
    ///
    /// # Safety
    /// `i` no puede pasar del final del texto.
    #[inline(always)]
    unsafe fn at(&self, k: usize, i: usize) -> u64 {
        // SAFETY: `set` deja en cada clase un bit por byte del texto y más de 16 bytes detrás.
        u64::from_le(unsafe { self.bits.add(k * self.size + i / 8).cast::<u64>().read_unaligned() }) >> (i % 8)
    }

    /// Primer byte desde `i` que no es blanco, o un blanco si hay demasiados.
    #[inline(always)]
    pub(crate) fn skip(&self, i: usize) -> usize {
        if i > self.text.len() {
            return i;
        }
        // SAFETY: recién comprobado.
        i + unsafe { !self.at(0, i) }.trailing_zeros() as usize
    }

    /// Bytes desde `i` hasta el primer blanco, delimitador, `\` o `#`; 64, si son más de 56 o se acaba el texto.
    #[inline(always)]
    pub(crate) fn word(&self, i: usize) -> usize {
        if i > self.text.len() {
            return 64;
        }
        // SAFETY: recién comprobado.
        unsafe { self.at(1, i) }.trailing_zeros() as usize
    }

    /// El operador que hay a partir de `i`, si solo lleva números normales, que van a `v`: signo, hasta 7 cifras,
    /// punto y hasta 7 más. Se busca él primero, y así ya se sabe cuántos lleva. `count` da los de cada código: seis como
    /// mucho.
    #[inline(always)]
    pub(crate) fn quick(&self, i: usize, v: &mut [f64; 6], count: impl Fn(u32) -> Option<usize>) -> Option<Quick> {
        if self.text.len() < ROOM || i > self.text.len() - ROOM {
            return None;
        }
        // SAFETY: el operador está a menos de 512 bytes de `i`, y cada par de números, a menos de 200 del anterior:
        // todo lo que se lee cabe en `ROOM`.
        unsafe {
            let mut p = i + self.at(3, i).trailing_zeros() as usize;
            if p == i + 64 {
                p = (1..8).map(|k| i + 57 * k).find_map(|q| {
                    let bits = self.at(3, q);
                    (bits != 0).then_some(q + bits.trailing_zeros() as usize)
                })?;
            }
            let len = self.at(1, p).trailing_zeros();
            let end = p + len as usize;
            let code =
                u32::from_be(self.text.as_ptr().add(p).cast::<u32>().read_unaligned()).wrapping_shr(32 - 8 * (len & 3));
            if len.wrapping_sub(1) > 2 || matches!(*self.text.get_unchecked(end), b'\\' | b'#') {
                return None;
            }
            let n = count(code)?;
            let (mut at, mut ok) = (i, true);
            for (k, out) in v.as_chunks_mut::<2>().0.iter_mut().enumerate().take(n.div_ceil(2)) {
                let sure;
                (*out, at, sure) = self.pair(at, 2 * k + 1 < n);
                ok &= sure;
            }
            (ok && at + (!self.at(0, at)).trailing_zeros() as usize == p).then_some(Quick { code, end, n })
        }
    }

    /// Un número normal que empieza en `i`, y dónde acaba.
    #[inline(always)]
    pub(crate) fn number(&self, i: usize) -> Option<(f64, usize)> {
        if self.text.len() < ROOM || i > self.text.len() - ROOM {
            return None;
        }
        // SAFETY: recién comprobado.
        let ([v, _], end, ok) = unsafe { self.pair(i, false) };
        ok.then_some((v, end))
    }

    /// Dos números, o el mismo repetido si no es `both`, con los blancos que lleven delante, dónde acaban y si son normales. Mantisa y potencia de diez son
    /// exactas, y la división redondea una vez.
    ///
    /// # Safety
    /// Tienen que quedar 256 bytes de texto desde `from`.
    #[inline(always)]
    unsafe fn pair(&self, from: usize, both: bool) -> ([f64; 2], usize, bool) {
        // SAFETY: `at` avanza como mucho 64 + 1 + 64 por número y se leen 16 bytes desde él.
        unsafe {
            let (mut blank, mut stop, mut dot) = (self.at(0, from), self.at(1, from), self.at(2, from));
            let mut at = from;
            let mut next = || {
                let n = (!blank).trailing_zeros();
                at += n as usize;
                let c = *self.text.get_unchecked(at);
                let neg = (c == b'-') as u32;
                let sign = neg | (c == b'+') as u32;
                at += sign as usize;
                let n = n + sign;
                // Con 64 no queda nada que mirar, y `len` sale demasiado largo.
                (stop, dot) = (stop.checked_shr(n).unwrap_or(0), dot.checked_shr(n).unwrap_or(0));
                let len = stop.trailing_zeros();
                let int = dot.trailing_zeros().min(len);
                let word = Word { digits: self.text.as_ptr().add(at), int, frac: len - int - (int < len) as u32, neg };
                at += len as usize;
                (blank, stop, dot) = (blank.wrapping_shr(n + len), stop.wrapping_shr(len), dot.wrapping_shr(len));
                word
            };
            let a = next();
            let b = if both { next() } else { a };
            let (v, digits) = values([a, b]);
            (v, at, digits && a.int | a.frac | b.int | b.frac <= DIGITS)
        }
    }
}

/// Un número: dónde empiezan sus cifras, cuántas hay a cada lado del punto y si es negativo.
#[derive(Clone, Copy)]
struct Word {
    digits: *const u8,
    int: u32,
    frac: u32,
    neg: u32,
}

/// Los valores de dos números, y si todas sus cifras lo eran.
///
/// # Safety
/// Se tienen que poder leer 16 bytes desde cada `digits`.
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline(always)]
unsafe fn values(words: [Word; 2]) -> ([f64; 2], bool) {
    use std::arch::aarch64::*;
    const TENS: [u8; 16] = [10, 1, 10, 1, 10, 1, 10, 1, 10, 1, 10, 1, 10, 1, 10, 1];
    // SAFETY: hay NEON; las cifras las garantiza quien llama, y las demás cargas son de tablas con índices acotados.
    unsafe {
        let [(a, x), (b, y)] = words.map(|w| {
            let pick = vld1q_u8(PICK[((w.int & 7) * 8 + (w.frac & 7)) as usize].as_ptr());
            let v = vsubq_u8(vld1q_u8(w.digits), vdupq_n_u8(b'0'));
            let v = vqtbl1q_u8(v, pick);
            // De dos en dos cifras y luego de cuatro en cuatro.
            let two = vpaddlq_u8(vmulq_u8(v, vld1q_u8(TENS.as_ptr())));
            let four = vpaddlq_u16(vmulq_u16(two, vreinterpretq_u16_u32(vdupq_n_u32(1 << 16 | 100))));
            (four, vcgtq_u8(v, vdupq_n_u8(9)))
        });
        let odd = vorrq_u8(x, y);
        // Las cuatro mitades de ocho cifras: alta y baja de cada uno.
        let four = vuzp1q_u16(vreinterpretq_u16_u32(a), vreinterpretq_u16_u32(b));
        let tens = vreinterpretq_u16_u32(vdupq_n_u32(1 << 16 | 10000));
        let eight = vpaddq_u32(vmull_u16(vget_low_u16(four), vget_low_u16(tens)), vmull_high_u16(four, tens));
        let eight = vreinterpretq_u64_u32(eight);
        let m = vaddw_u32(vmull_n_u32(vmovn_u64(eight), 100_000_000), vshrn_n_u64::<32>(eight));
        let [p, q] = words.map(|w| vld1_f64(&TEN[(w.frac & 7) as usize]));
        let [s, t] = words.map(|w| vcreate_u64((w.neg as u64) << 63));
        let v = vdivq_f64(vcvtq_f64_u64(m), vcombine_f64(p, q));
        let v = vreinterpretq_f64_u64(veorq_u64(vreinterpretq_u64_f64(v), vcombine_u64(s, t)));
        let mut out = [0.0; 2];
        vst1q_f64(out.as_mut_ptr(), v);
        let odd = vreinterpret_u64_u8(vshrn_n_u16::<4>(vreinterpretq_u16_u8(odd)));
        (out, vget_lane_u64::<0>(odd) == 0)
    }
}

#[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
unsafe fn values(words: [Word; 2]) -> ([f64; 2], bool) {
    // SAFETY: lo garantiza quien llama.
    unsafe { scalar(words) }
}

#[cfg(any(test, not(all(target_arch = "aarch64", target_feature = "neon"))))]
unsafe fn scalar(words: [Word; 2]) -> ([f64; 2], bool) {
    let mut ok = true;
    let v = words.map(|w| {
        let digits = PICK[((w.int & 7) * 8 + (w.frac & 7)) as usize].iter().filter(|&&i| i < 16);
        let m = digits.fold(0, |m, &i| {
            // SAFETY: `i` es menor que 16.
            let c = unsafe { *w.digits.add(i as usize) }.wrapping_sub(b'0');
            ok &= c < 10;
            m * 10 + c as u64
        });
        let v = m as f64 / TEN[(w.frac & 7) as usize];
        if w.neg == 1 { -v } else { v }
    });
    (v, ok)
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline(always)]
fn masks(b: &[u8; 64]) -> [u64; 4] {
    use std::arch::aarch64::*;
    // Una clase es una fila de la tabla ASCII (la mitad alta) y unas cuantas columnas: un bit por fila con algo.
    const HIGH: [u8; 16] = [1, 0, 2 | 4, 8, 0, 16 | 32, 0, 16, 0, 0, 0, 0, 0, 0, 0, 0];
    const LOW: [u8; 16] = [1 | 2, 0, 0, 4, 0, 4, 0, 0, 4, 1 | 4, 1, 16, 1 | 8 | 32, 1 | 16, 8, 4];
    const BIT: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
    // SAFETY: hay NEON, y las cargas son de 16 bytes dentro de `b` y de las tablas.
    unsafe {
        let (high, low, bit) = (vld1q_u8(HIGH.as_ptr()), vld1q_u8(LOW.as_ptr()), vld1q_u8(BIT.as_ptr()));
        let v: [uint8x16_t; 4] = std::array::from_fn(|i| vld1q_u8(b.as_ptr().add(16 * i)));
        let class =
            v.map(|v| vandq_u8(vqtbl1q_u8(high, vshrq_n_u8::<4>(v)), vqtbl1q_u8(low, vandq_u8(v, vdupq_n_u8(15)))));
        // De cuatro vectores con todo unos o todo ceros por byte, 64 bits.
        let pack = |m: [uint8x16_t; 4]| {
            let [a, b, c, d] = m.map(|m| vandq_u8(m, bit));
            let v = vpaddq_u8(vpaddq_u8(a, b), vpaddq_u8(c, d));
            vgetq_lane_u64::<0>(vreinterpretq_u64_u8(vpaddq_u8(v, v)))
        };
        [
            pack(class.map(|c| vtstq_u8(c, vdupq_n_u8(1 | 2)))),
            pack(class.map(|c| vtstq_u8(c, c))),
            pack(v.map(|v| vceqq_u8(v, vdupq_n_u8(b'.')))),
            pack(v.map(|v| vtstq_u8(v, vdupq_n_u8(0x40)))),
        ]
    }
}

#[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
fn masks(b: &[u8; 64]) -> [u64; 4] {
    slow(b)
}

#[cfg(any(test, not(all(target_arch = "aarch64", target_feature = "neon"))))]
fn slow(b: &[u8; 64]) -> [u64; 4] {
    [1, 3, 4, 8].map(|k| b.iter().rev().fold(0, |m, &c| m << 1 | (KIND[c as usize] & k != 0) as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_byte_has_its_class() {
        for c in 0..=255u8 {
            let mut b = [b'5'; 64];
            (b[c as usize % 64], b[63]) = (c, c.wrapping_mul(37));
            assert_eq!(masks(&b), slow(&b), "{c}");
        }
        let mut m = Marks::default();
        let text = format!("{}12.5 l", " ".repeat(60));
        // Las de antes, de un texto más largo, no se quedan.
        m.view(&[b'('; 999]);
        let (v, cost) = m.view(text.as_bytes());
        assert_eq!(cost, price(b' ', text.as_bytes()));
        assert_eq!((v.skip(9), v.word(60), v.skip(1000), v.word(1000)), (60, 4, 1000, 64));
    }

    /// El contenido cuesta lo mismo entero que cortado por cualquier sitio, y los blancos, casi nada.
    #[test]
    fn price_does_not_depend_on_the_cut() {
        let text = b"q 1 0 0 1 12.5 -3 cm /F1 9 Tf[(ab c)-20(d)]TJ\n0 g 0 0 m 5 5 l S Q % fin\r".repeat(3);
        let whole = price(b' ', &text);
        for i in 1..text.len() {
            assert_eq!(price(b' ', &text[..i]) + price(text[i - 1], &text[i..]), whole, "{i}");
        }
        assert_eq!(price(b' ', b"q 10 w"), 24 + 8 * (2 * WORD + NUMBER));
        assert_eq!((price(b' ', &[b' '; 1000]), price(b' ', b"/A[]")), (4000, 16 + 8 * (WORD + 3 * DELIMITER)));
    }

    /// Dos números de golpe son los mismos, bit a bit, que leídos por la biblioteca, y solo se renuncia a los raros.
    #[test]
    fn pairs_are_exact() {
        let sides =
            ["", "0", "7", "42", "00", "1234", "1234567", "12345678", "9999999", "123456789", "3x", "1-", "2\u{e9}"];
        let mut words = Vec::new();
        for sign in ["", "-", "+"] {
            for a in sides {
                words.push(format!("{sign}{a}"));
                words.extend(sides.map(|b| format!("{sign}{a}.{b}")));
            }
        }
        words.push("1.2.3".into());
        let mut n = 0;
        for (i, a) in words.iter().enumerate() {
            let b = &words[(i * 31 + 7) % words.len()];
            for (before, gap, end) in [("", " ", " l"), ("\r\n ", "\t\0", "/"), (" ", "   ", "\\"), ("", "%", "(")] {
                let t = format!("{before}{a}{gap}{b}{end}{}", " ".repeat(ROOM));
                let mut m = Marks::default();
                // SAFETY: detrás hay blancos de sobra.
                let (v, to, ok) = unsafe { m.view(t.as_bytes()).0.pair(0, true) };
                let near = |w: &str| {
                    let side = |s: &str| s.len() <= 7 && s.bytes().all(|c| c.is_ascii_digit());
                    let bare = w.strip_prefix(['-', '+']).unwrap_or(w);
                    let (i, f) = bare.split_once('.').unwrap_or((bare, ""));
                    (side(i) && side(f) && i.len() + f.len() > 0).then(|| w.parse::<f64>().unwrap().to_bits())
                };
                let want = (near(a), near(b));
                assert_eq!(ok, gap != "%" && want.0.is_some() && want.1.is_some(), "{t}");
                if ok {
                    n += 1;
                    assert_eq!((Some(v[0].to_bits()), Some(v[1].to_bits())), want, "{t}");
                    assert_eq!(to, t.trim_end().len() - end.trim().len() - (end == " l") as usize, "{t}");
                }
                let long = Word { digits: t.as_bytes()[3..].as_ptr(), int: 5, frac: 2, neg: 1 };
                // SAFETY: lo mismo.
                unsafe { assert_eq!(values([long; 2]).1, scalar([long; 2]).1) };
            }
        }
        assert!(n > 60, "{n}");
        // Blancos hasta el final de lo que se mira de una vez.
        for (blanks, sign) in [(62, "-"), (63, "+"), (63, "-"), (64, "")] {
            let t = format!("{}{sign}5{}1 7 3{}", " ".repeat(blanks), " ".repeat(62), " ".repeat(ROOM));
            let mut m = Marks::default();
            // SAFETY: detrás hay blancos de sobra.
            let (v, _, ok) = unsafe { m.view(t.as_bytes()).0.pair(0, true) };
            assert!(!ok || v == [format!("{sign}5").parse().unwrap(), 1.0], "{blanks} {sign} {v:?}");
        }
    }
}
