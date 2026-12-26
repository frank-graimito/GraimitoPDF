use crate::Decoded;
fn white(c: u8) -> bool {
    matches!(c, 0 | 9 | 10 | 12 | 13 | 32)
}
pub fn ascii_hex(data: &[u8], max_out: usize) -> Decoded {
    ascii_hex_counted(data, max_out).0
}

/// Devuelve también los bytes leídos, incluido el marcador de fin.
pub fn ascii_hex_counted(data: &[u8], max_out: usize) -> (Decoded, usize) {
    let mut out = Decoded::default();
    let mut high = None;
    let mut used = 0;
    for &c in data {
        used += 1;
        if white(c) {
            continue;
        }
        let Some(n) = (c as char).to_digit(16) else {
            out.complete = c == b'>';
            break;
        };
        if let Some(h) = high.take() {
            if out.append(&[h | n as u8], max_out).is_none() {
                return (out, used);
            }
        } else {
            high = Some((n as u8) << 4)
        }
    }
    if let Some(h) = high
        && out.append(&[h], max_out).is_none()
    {
        out.complete = false
    }
    (out, used)
}
pub fn ascii85(data: &[u8], max_out: usize) -> Decoded {
    ascii85_counted(data, max_out).0
}

/// Devuelve también los bytes leídos, incluido el marcador de fin.
pub fn ascii85_counted(data: &[u8], max_out: usize) -> (Decoded, usize) {
    let mut out = Decoded::default();
    let len = data.len();
    let data = data.trim_ascii_start();
    let data = data.strip_prefix(b"<~").unwrap_or(data);
    let mut used = len - data.len();
    let mut iter = data.iter().copied().inspect(|_| used += 1).filter(|&x| !white(x));
    let (mut value, mut digits) = (0u64, 0);
    while let Some(c) = iter.next() {
        match c {
            b'z' if digits == 0 => {
                if out.append(&[0; 4], max_out).is_none() {
                    return (out, used);
                }
            }
            b'~' => {
                out.complete = iter.next() == Some(b'>');
                break;
            }
            b'!'..=b'u' => {
                value = value * 85 + (c - b'!') as u64;
                digits += 1;
                if digits == 5 {
                    if value > u32::MAX as u64 || out.append(&(value as u32).to_be_bytes(), max_out).is_none() {
                        return (out, used);
                    }
                    digits = 0;
                    value = 0;
                }
            }
            _ => break,
        }
    }
    if digits == 1 {
        out.complete = false
    }
    if digits > 1 {
        for _ in digits..5 {
            value = value * 85 + 84
        }
        if value > u32::MAX as u64 || out.append(&(value as u32).to_be_bytes()[..digits - 1], max_out).is_none() {
            out.complete = false
        }
    }
    (out, used)
}
pub fn run_length(data: &[u8], max_out: usize) -> Decoded {
    run_length_counted(data, max_out).0
}

/// Devuelve también los bytes leídos, incluido el marcador de fin.
pub fn run_length_counted(mut data: &[u8], max_out: usize) -> (Decoded, usize) {
    let mut out = Decoded::default();
    let mut used = 0;
    while let Some((&n, rest)) = data.split_first() {
        used += 1;
        match n {
            128 => {
                out.complete = true;
                break;
            }
            0..=127 => {
                let len = (n as usize + 1).min(rest.len());
                used += len;
                if out.append(&rest[..len], max_out).is_none() {
                    break;
                }
                data = &rest[len..];
            }
            _ => {
                let Some((&x, tail)) = rest.split_first() else { break };
                used += 1;
                if out.append(&[x; 128][..257 - n as usize], max_out).is_none() {
                    break;
                }
                data = tail;
            }
        }
    }
    (out, used)
}

/// Códigos MSB primero. Cada entrada remite a un prefijo ya definido.
pub fn lzw(data: &[u8], early_change: u8, max_out: usize) -> Decoded {
    lzw_counted(data, early_change, max_out).0
}

/// Devuelve también los bytes leídos, incluido el marcador de fin.
pub fn lzw_counted(data: &[u8], early_change: u8, max_out: usize) -> (Decoded, usize) {
    let mut out = Decoded::default();
    let mut used = 0;
    if early_change > 1 {
        return (out, used);
    }
    let mut dict = [(0usize, 0u8); 4096];
    let mut stack = [0; 4096];
    let (mut next, mut width, mut previous) = (258, 9, None);
    let (mut bits, mut count) = (0usize, 0);
    let mut input = data.iter();
    loop {
        while count < width {
            let Some(&v) = input.next() else { return (out, used) };
            used += 1;
            bits = (bits << 8) | v as usize;
            count += 8;
        }
        count -= width;
        let code = (bits >> count) & ((1 << width) - 1);
        match code {
            256 => {
                next = 258;
                width = 9;
                previous = None;
                continue;
            }
            257 => {
                out.complete = true;
                break;
            }
            _ => {}
        }
        if code > next || (code == next && previous.is_none()) {
            break;
        }
        let mut v = if code == next { previous.unwrap() } else { code };
        let mut i = stack.len();
        while v >= 258 {
            i -= 1;
            (v, stack[i]) = dict[v];
        }
        i -= 1;
        stack[i] = v as u8;
        if out.append(&stack[i..], max_out).is_none() {
            break;
        }
        if code == next && out.append(&[v as u8], max_out).is_none() {
            break;
        }
        if let Some(prefix) = previous
            && next < 4096
        {
            dict[next] = (prefix, v as u8);
            next += 1;
            if width < 12 && next + early_change as usize == 1 << width {
                width += 1
            }
        }
        previous = Some(code);
    }
    (out, used)
}

#[test]
fn stops_at_eod() {
    for (decoded, used) in [
        ascii_hex_counted(b" 41>EI", 1),
        ascii85_counted(b"!!~>EI", 1),
        run_length_counted(b"\x01AB\x80EI", 2),
        lzw_counted(b"\x80\x40\x40EI", 1, 1),
    ] {
        assert!(decoded.complete);
        assert_eq!(used, if decoded.data.is_empty() { 3 } else { 4 });
    }
    assert!(!ascii85_counted(b"zz~>EI", 4).0.complete);
}
