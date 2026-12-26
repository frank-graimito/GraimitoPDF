//! Tablas inmutables ordenadas por nombre. Los índices solo proceden de data.py.
use crate::sfnt::{long, word};

const NAMES: &[u8] = include_bytes!("../data/names.bin");
const ENC: &[u8] = include_bytes!("../data/encoding.bin");
const WIDTHS: &[u8] = include_bytes!("../data/widths.bin");
const COUNT: usize = 4497;
const METRICS: usize = 575;

fn name(i: usize) -> &'static str {
    let at = COUNT * 9 + long(NAMES, i * 9).unwrap() as usize;
    std::str::from_utf8(&NAMES[at..at + NAMES[i * 9 + 8] as usize]).unwrap()
}

fn index(s: &str) -> Option<usize> {
    let mut lo = 0;
    let mut hi = COUNT;
    while lo < hi {
        let m = (lo + hi) / 2;
        match name(m).cmp(s) {
            std::cmp::Ordering::Equal => return Some(m),
            std::cmp::Ordering::Less => lo = m + 1,
            _ => hi = m,
        }
    }
    None
}

pub(crate) fn unicode(s: &str) -> Option<u32> {
    let s = s.split('.').next()?.split('_').next()?;
    let value = if let Some(i) = index(s) {
        long(NAMES, i * 9 + 4)?
    } else if let Some(hex) = s.strip_prefix("uni") {
        if !hex.len().is_multiple_of(4) {
            return None;
        }
        u32::from_str_radix(hex.get(..4)?, 16).ok()?
    } else {
        let hex = s.strip_prefix('u')?;
        if !(4..=6).contains(&hex.len()) {
            return None;
        }
        u32::from_str_radix(hex, 16).ok()?
    };
    char::from_u32(value).map(u32::from).filter(|&c| c != 0)
}

fn item(i: usize) -> &'static str {
    name(word(ENC, i * 2).unwrap().into())
}
pub(crate) fn post(i: usize) -> &'static str {
    item(1792 + i)
}
pub(crate) fn sid(i: usize) -> &'static str {
    item(2050 + i)
}
pub(crate) fn charset(kind: usize, gid: usize) -> Option<&'static str> {
    let (at, count) = [(2441, 229), (2670, 166), (2836, 87)].get(kind)?;
    (gid < *count).then(|| item(at + gid))
}

pub(crate) fn encoded(encoding: &str, code: u8) -> &'static str {
    let i = match encoding {
        "WinAnsiEncoding" => 1,
        "MacRomanEncoding" => 2,
        "MacExpertEncoding" => 3,
        "SymbolEncoding" | "Symbol" => 4,
        "ZapfDingbatsEncoding" | "ZapfDingbats" => 5,
        "PDFDocEncoding" => 6,
        _ => 0,
    };
    item(i * 256 + usize::from(code))
}

pub(crate) fn mac_code(s: &str) -> Option<u8> {
    let id = index(s)? as u16;
    (0..=255).find(|&c| word(ENC, 2 * (512 + usize::from(c))) == Some(id))
}

pub(crate) fn width(style: usize, s: &str) -> Option<f64> {
    let id = index(s)? as u16;
    let data = WIDTHS.get(style * METRICS * 4..)?;
    let mut lo = 0;
    let mut hi = METRICS;
    while lo < hi {
        let m = (lo + hi) / 2;
        match word(data, m * 4)?.cmp(&id) {
            std::cmp::Ordering::Less => lo = m + 1,
            std::cmp::Ordering::Greater => hi = m,
            std::cmp::Ordering::Equal => return word(data, m * 4 + 2).filter(|&w| w != 0).map(f64::from),
        }
    }
    None
}
