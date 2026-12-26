//! Lexer y parser de objetos. Sirve igual para el fichero que para un flujo de contenido.
use crate::obj::{Bytes, Dict, Obj, Ref};
use gr_base::{Error, Result};

/// Anidamiento máximo de `[` y `<<`. Con tope, soltar un objeto tampoco desborda la pila.
pub const MAX_DEPTH: usize = 256;
/// Valores por objeto: una lista de 100 MB de ceros no puede convertirse en gigas de `Obj`.
const MAX_VALUES: usize = 1 << 24;
/// Y lo que pesan (ver `Lexer::weight`), que con millones de diccionarios vacíos es varias veces más.
const MAX_WEIGHT: usize = 1 << 25;

#[derive(Debug, Clone, PartialEq)]
pub enum Token<'a> {
    Eof,
    /// Número, nombre o cadena.
    Value(Obj),
    ArrayOpen,
    ArrayClose,
    DictOpen,
    DictClose,
    /// Operador o palabra clave (`obj`, `R`, `re`, `{`...).
    Keyword(&'a [u8]),
}

pub fn is_space(c: u8) -> bool {
    matches!(c, 0 | 9 | 10 | 12 | 13 | 32)
}

pub(crate) fn is_delim(c: u8) -> bool {
    matches!(c, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

fn hex(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

#[derive(Debug, Clone)]
pub struct Lexer<'a> {
    pub data: &'a [u8],
    pub pos: usize,
    /// Memoria de los objetos leídos con `object`, en valores de `size_of::<Obj>()` bytes.
    pub(crate) weight: usize,
    /// Bytes mirados detrás de un entero por si era una referencia, que luego se vuelven a leer.
    pub(crate) again: usize,
}

impl<'a> Lexer<'a> {
    pub fn new(data: &'a [u8], pos: usize) -> Self {
        Lexer { data, pos: pos.min(data.len()), weight: 0, again: 0 }
    }

    pub fn skip_space(&mut self) {
        while let Some(&c) = self.data.get(self.pos) {
            if is_space(c) {
                self.pos += 1;
            } else if c == b'%' {
                while self.data.get(self.pos).is_some_and(|&c| c != b'\n' && c != b'\r') {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    pub fn token(&mut self) -> Token<'a> {
        self.skip_space();
        let d = self.data;
        let Some(&c) = d.get(self.pos) else { return Token::Eof };
        let start = self.pos;
        self.pos += 1;
        match c {
            b'/' => Token::Value(Obj::Name(self.name())),
            b'(' => Token::Value(Obj::Str(self.literal())),
            b'[' => Token::ArrayOpen,
            b']' => Token::ArrayClose,
            b'<' if d.get(self.pos) == Some(&b'<') => {
                self.pos += 1;
                Token::DictOpen
            }
            b'<' => Token::Value(Obj::Str(self.hex_string())),
            b'>' if d.get(self.pos) == Some(&b'>') => {
                self.pos += 1;
                Token::DictClose
            }
            b'>' | b')' | b'{' | b'}' => Token::Keyword(&d[start..self.pos]),
            _ => {
                if matches!(c, b'0'..=b'9' | b'-' | b'+' | b'.')
                    && let Some((v, n)) = number(&d[start..])
                {
                    self.pos = start + n;
                    return Token::Value(v);
                }
                while d.get(self.pos).is_some_and(|&c| !is_space(c) && !is_delim(c)) {
                    self.pos += 1;
                }
                Token::Keyword(&d[start..self.pos])
            }
        }
    }

    fn name(&mut self) -> Bytes {
        let d = self.data;
        let start = self.pos;
        while d.get(self.pos).is_some_and(|&c| !is_space(c) && !is_delim(c)) {
            self.pos += 1;
        }
        let raw = &d[start..self.pos];
        if !raw.contains(&b'#') {
            return raw.into();
        }
        let mut out = Vec::with_capacity(raw.len());
        let mut i = 0;
        while i < raw.len() {
            match (raw[i], raw.get(i + 1).copied().and_then(hex), raw.get(i + 2).copied().and_then(hex)) {
                (b'#', Some(h), Some(l)) => {
                    out.push(h << 4 | l);
                    i += 3;
                }
                (c, ..) => {
                    out.push(c);
                    i += 1;
                }
            }
        }
        out.into()
    }

    fn literal(&mut self) -> Bytes {
        let d = self.data;
        let mut out = Vec::new();
        let mut depth = 1usize;
        while let Some(&c) = d.get(self.pos) {
            self.pos += 1;
            match c {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                b'\\' => {
                    let Some(&e) = d.get(self.pos) else { break };
                    self.pos += 1;
                    match e {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'0'..=b'7' => {
                            let mut v = (e - b'0') as u32;
                            for _ in 0..2 {
                                match d.get(self.pos) {
                                    Some(&o @ b'0'..=b'7') => {
                                        v = v * 8 + (o - b'0') as u32;
                                        self.pos += 1;
                                    }
                                    _ => break,
                                }
                            }
                            out.push(v as u8);
                        }
                        // Barra al final de línea: la línea continúa.
                        b'\r' => self.pos += (d.get(self.pos) == Some(&b'\n')) as usize,
                        b'\n' => {}
                        _ => out.push(e),
                    }
                    continue;
                }
                // Un fin de línea sin escapar vale `\n`, se escriba como se escriba.
                b'\r' => {
                    self.pos += (d.get(self.pos) == Some(&b'\n')) as usize;
                    out.push(b'\n');
                    continue;
                }
                _ => {}
            }
            out.push(c);
        }
        out.into()
    }

    fn hex_string(&mut self) -> Bytes {
        let mut out = Vec::new();
        let mut high = None;
        while let Some(&c) = self.data.get(self.pos) {
            self.pos += 1;
            if c == b'>' {
                break;
            }
            if let Some(v) = hex(c) {
                match high.take() {
                    Some(h) => out.push(h << 4 | v),
                    None => high = Some(v),
                }
            }
        }
        out.extend(high.map(|h: u8| h << 4)); // impar: el último dígito se completa con 0
        out.into()
    }

    /// Lee un objeto completo. Con `refs`, `N G R` es una referencia (en un flujo de contenido no las hay).
    pub fn object(&mut self, refs: bool) -> Result<Obj> {
        let first = self.token();
        self.object_from(first, refs)
    }

    /// Como `object`, con el primer token ya leído. Pila explícita: nada de recursión.
    pub fn object_from(&mut self, first: Token<'a>, refs: bool) -> Result<Obj> {
        if !refs && let Token::Value(v) = first {
            return Ok(v);
        }
        enum Frame {
            Array(Vec<Obj>),
            Dict(Vec<(Bytes, Obj)>, Option<Bytes>),
        }
        fn close(f: Frame) -> Obj {
            match f {
                Frame::Array(v) => Obj::Array(v.into()),
                Frame::Dict(pairs, _) => Obj::Dict(Dict::from_pairs(pairs).into()),
            }
        }
        fn put(f: &mut Frame, v: Obj) {
            match f {
                Frame::Array(a) => a.push(v),
                Frame::Dict(pairs, key) => match (key.take(), v) {
                    (Some(k), v) => pairs.push((k, v)),
                    (None, Obj::Name(k)) => *key = Some(k),
                    (None, _) => {} // clave que no es un nombre: se descarta
                },
            }
        }
        let mut stack: Vec<Frame> = Vec::new();
        let (mut values, start) = (0usize, self.weight);
        let mut tok = first;
        loop {
            let before = self.pos;
            let done = match tok {
                Token::Value(Obj::Int(n)) if refs => self.maybe_ref(n),
                Token::Value(v) => v,
                Token::ArrayOpen | Token::DictOpen => {
                    if stack.len() >= MAX_DEPTH {
                        return Err(Error::Limit("anidamiento de objetos"));
                    }
                    stack.push(if tok == Token::ArrayOpen {
                        Frame::Array(Vec::new())
                    } else {
                        Frame::Dict(Vec::new(), None)
                    });
                    tok = self.token();
                    continue;
                }
                // Un cierre que no casa cierra igualmente lo que haya abierto.
                Token::ArrayClose | Token::DictClose => close(stack.pop().ok_or(Error::Syntax("cierre suelto"))?),
                Token::Keyword(b"true") => Obj::Bool(true),
                Token::Keyword(b"false") => Obj::Bool(false),
                Token::Keyword(b"null") => Obj::Null,
                Token::Keyword(k)
                    if !stack.is_empty() && !matches!(k, b"endobj" | b"stream" | b"endstream" | b"obj") =>
                {
                    Obj::Null
                }
                Token::Keyword(_) | Token::Eof => {
                    // Contenedor sin cerrar: se entrega lo leído y la palabra queda para quien llama.
                    let mut v = close(stack.pop().ok_or(Error::Syntax("se esperaba un objeto"))?);
                    self.pos = before;
                    while let Some(mut f) = stack.pop() {
                        put(&mut f, v);
                        v = close(f);
                    }
                    return Ok(v);
                }
            };
            values += 1;
            // Lo que reserva además de su hueco: un diccionario, al menos cuatro entradas.
            self.weight += match &done {
                Obj::Name(b) | Obj::Str(b) => 2 + b.len() / size_of::<Obj>(),
                Obj::Array(_) => 2,
                Obj::Dict(_) => 7,
                _ => 1,
            };
            if values > MAX_VALUES || self.weight - start > MAX_WEIGHT {
                return Err(Error::Limit("objeto demasiado grande"));
            }
            match stack.last_mut() {
                None => return Ok(done),
                Some(f) => put(f, done),
            }
            tok = self.token();
        }
    }

    /// Tras un entero `n`: si sigue `G R`, la referencia; si no, el entero, sin consumir nada.
    fn maybe_ref(&mut self, n: i64) -> Obj {
        let save = self.pos;
        if let (Ok(num), Token::Value(Obj::Int(g))) = (u32::try_from(n), self.token())
            && let (Ok(r#gen), Token::Keyword(b"R")) = (u16::try_from(g), self.token())
        {
            return Obj::Ref(Ref { num, r#gen });
        }
        self.again += self.pos - save;
        self.pos = save;
        Obj::Int(n)
    }

    /// Cabecera `N G obj`.
    pub fn header(&mut self) -> Option<Ref> {
        let (Token::Value(Obj::Int(n)), Token::Value(Obj::Int(g)), Token::Keyword(b"obj")) =
            (self.token(), self.token(), self.token())
        else {
            return None;
        };
        Some(Ref { num: u32::try_from(n).ok()?, r#gen: u16::try_from(g).unwrap_or(0) })
    }
}

/// `[+-]dígitos[.dígitos]`. Un entero que no cabe en i64 pasa a real (y un real desmesurado, a infinito:
/// quien lo use comprueba que sea finito).
fn number(t: &[u8]) -> Option<(Obj, usize)> {
    let sign = usize::from(matches!(t[0], b'-' | b'+'));
    let mut i = sign;
    let mut dot = None;
    let mut value = 0u64;
    while let Some(&c) = t.get(i) {
        if c.is_ascii_digit() {
            // Si hay más de 18 cifras se usa parse sobre el token original.
            value = value.wrapping_mul(10).wrapping_add(u64::from(c - b'0'));
        } else if c == b'.' && dot.is_none() {
            dot = Some(i);
        } else if is_space(c) || is_delim(c) {
            break;
        } else {
            return None;
        }
        i += 1;
    }
    let digits = i - sign - usize::from(dot.is_some());
    // Un punto o un signo sueltos valen 0, como en los demás lectores.
    if digits <= 18 {
        let v = if t[0] == b'-' { -(value as i64) } else { value as i64 };
        let Some(at) = dot else { return Some((Obj::Int(v), i)) };
        // Si tanto el numerador como 10^n son exactos en f64, una única
        // división redondea igual que parse, incluido el cero negativo.
        if value <= 1 << 53 {
            const POW: [f64; 19] =
                [1., 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16, 1e17, 1e18];
            let v = value as f64 / POW[i - at - 1];
            return Some((Obj::Real(if t[0] == b'-' { -v } else { v }), i));
        }
    }
    let v: f64 = std::str::from_utf8(&t[..i]).ok()?.parse().ok()?;
    Some((if dot.is_none() && v.abs() < 9.2e18 { Obj::Int(v as i64) } else { Obj::Real(v) }, i))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &[u8]) -> Result<Obj> {
        Lexer::new(s, 0).object(true)
    }

    #[test]
    fn numbers_keep_their_kind() {
        assert_eq!(parse(b"12").unwrap(), Obj::Int(12));
        assert_eq!(parse(b"-7").unwrap(), Obj::Int(-7));
        assert_eq!(parse(b"+3.").unwrap(), Obj::Real(3.0));
        assert_eq!(parse(b"-.5").unwrap(), Obj::Real(-0.5));
        assert_eq!(parse(b"0.1").unwrap(), Obj::Real(0.1));
        assert_eq!(parse(b"18446744073709551615").unwrap(), Obj::Real(18446744073709551615.0));
        assert_eq!(parse(b"999999999999").unwrap(), Obj::Int(999999999999));
        assert!(parse(b"1e308").is_err() && parse(b"--1").is_err());
        assert_eq!((parse(b".").unwrap(), parse(b"-").unwrap()), (Obj::Real(0.0), Obj::Int(0)));
        let huge = [b'9'; 5000];
        assert_eq!(parse(&huge).unwrap(), Obj::Real(f64::INFINITY));
    }

    #[test]
    fn decimal_matches_parse() {
        for digits in [
            "0",
            "123456789012345678",
            "9007199254740991",
            "9007199254740992",
            "9007199254740993",
            "0000000000000000001",
        ] {
            for i in 0..=digits.len() {
                let s = format!("-{}.{}", &digits[..i], &digits[i..]);
                let value = s.parse::<f64>().unwrap();
                let input = format!("{s}/x");
                let mut lex = Lexer::new(input.as_bytes(), 0);
                let Token::Value(Obj::Real(actual)) = lex.token() else { panic!("{s}") };
                assert_eq!(actual.to_bits(), value.to_bits());
                assert_eq!(lex.token(), Token::Value(Obj::name(b"x")));
            }
        }
        for word in ["123a", "1.2.3", "-.e"] {
            assert_eq!(Lexer::new(word.as_bytes(), 0).token(), Token::Keyword(word.as_bytes()));
        }
    }

    #[test]
    fn names_strings_and_containers() {
        assert_eq!(parse(b"/A#42#20c#zz").unwrap(), Obj::name(b"AB c#zz"));
        assert_eq!(parse(b"(a(b)\\)\\101\\n\\\r\nz\r\n)").unwrap(), Obj::Str(b"a(b))A\nz\n"[..].into()));
        assert_eq!(parse(b"<4 1 4>").unwrap(), Obj::Str(b"A@"[..].into()));
        let o = parse(b"<< /K [1 2 0 R 3.5 null true] /K2 << /A (x) >> /K 9 /Z 5 0 R >> % fin").unwrap();
        let d = o.as_dict().unwrap();
        assert_eq!(d.get(b"K"), Some(&Obj::Int(9))); // clave repetida: la última
        assert_eq!(d.get(b"Z"), Some(&Obj::Ref(Ref { num: 5, r#gen: 0 })));
        assert_eq!(d.get(b"K2").unwrap().as_dict().unwrap().get(b"A").unwrap().as_str(), Some(&b"x"[..]));
        let a = parse(b"[1 2 0 R 3.5 null true 4 5]").unwrap();
        assert_eq!(a.as_array().unwrap().len(), 7);
        assert_eq!(a.as_array().unwrap()[1], Obj::Ref(Ref { num: 2, r#gen: 0 }));
        // En contenido no hay referencias.
        assert_eq!(Lexer::new(b"[1 0 R]", 0).object(false).unwrap().as_array().unwrap().len(), 3);
    }

    #[test]
    fn broken_input_ends_cleanly() {
        assert_eq!(parse(b"[1 [2 << /A 3 endobj").unwrap().as_array().unwrap().len(), 2);
        assert!(parse(b"[1 2").unwrap().as_array().is_some());
        assert!(parse(b"").is_err() && parse(b"]").is_err() && parse(b"endobj").is_err());
        assert_eq!(parse(&b"[".repeat(1_000_000)), Err(Error::Limit("anidamiento de objetos")));
        assert!(parse(&b"<<".repeat(100_000)).is_err());
        assert!(parse(b"(sin cerrar").is_ok() && parse(b"<41").is_ok());
        let mut l = Lexer::new(b"12 0 obj << >> stream", 0);
        assert_eq!(l.header(), Some(Ref { num: 12, r#gen: 0 }));
        assert!(l.object(true).unwrap().as_dict().is_some());
        assert_eq!(l.token(), Token::Keyword(b"stream"));
    }
}
