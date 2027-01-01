use gr_codecs::Limits;
use gr_codecs::ccitt::{self, Params};
use std::process::Command;

fn py() -> Command {
    Command::new(std::env::var("GRAIMITO_PY").unwrap_or_else(|_| "python3".into()))
}

/// Devuelve (flujo CCITT, ancho, alto, bits 0/1 negro=1 del dibujo).
fn tiff_ccitt(kind: &str) -> (Vec<u8>, u32, u32, Vec<u8>) {
    let script = r#"
import io, sys, struct
from PIL import Image
kind = sys.argv[1]
w, h = 64, 40
im = Image.new("1", (w, h), 1)
px = im.load()
for y in range(h):
    for x in range(w):
        px[x, y] = 0 if ((x // 4) + (y // 3)) & 1 else 1
comp = {"g4": "group4", "g3": "group3", "g3_1d": "group3"}[kind]
buf = io.BytesIO()
im.save(buf, format="TIFF", compression=comp)
data = buf.getvalue()
# Extrae el primer strip: cabecera TIFF little-endian clásica.
assert data[:2] in (b"II", b"MM")
le = data[:2] == b"II"
def u16(o):
    return struct.unpack_from("<H" if le else ">H", data, o)[0]
def u32(o):
    return struct.unpack_from("<I" if le else ">I", data, o)[0]
ifd = u32(4)
n = u16(ifd)
strip_off = strip_cnt = None
photo = 0
for i in range(n):
    e = ifd + 2 + 12 * i
    tag, typ, cnt = u16(e), u16(e+2), u32(e+4)
    val = u32(e+8) if typ == 4 or cnt > 1 else (u16(e+8) if typ == 3 else data[e+8])
    if tag == 273:
        strip_off = val if cnt == 1 else u32(val)
    elif tag == 279:
        strip_cnt = val if cnt == 1 else u32(val)
    elif tag == 262:
        photo = val
payload = data[strip_off:strip_off+strip_cnt]
# Dibujo: 1 = negro
bits = []
for y in range(h):
    for x in range(w):
        bits.append(1 if px[x, y] else 0)  # fax: 1 = negro = muestra 1 de Pillow
sys.stdout.buffer.write(w.to_bytes(2,"little")+h.to_bytes(2,"little"))
sys.stdout.buffer.write(len(payload).to_bytes(4,"little")+payload)
sys.stdout.buffer.write(bytes(bits))
"#;
    let out = py().arg("-c").arg(script).arg(kind).output().expect("python");
    assert!(out.status.success(), "tiff {kind}: {}", String::from_utf8_lossy(&out.stderr));
    let b = out.stdout;
    let w = u16::from_le_bytes([b[0], b[1]]) as u32;
    let h = u16::from_le_bytes([b[2], b[3]]) as u32;
    let n = u32::from_le_bytes(b[4..8].try_into().unwrap()) as usize;
    (b[8..8 + n].to_vec(), w, h, b[8 + n..].to_vec())
}

fn unpack(bm: &gr_codecs::Bitmap, black_is_1: bool) -> Vec<u8> {
    let mut v = vec![0u8; (bm.width * bm.height) as usize];
    for y in 0..bm.height as usize {
        for x in 0..bm.width as usize {
            let bit = (bm.data[y * bm.stride + x / 8] >> (7 - (x % 8))) & 1;
            v[y * bm.width as usize + x] = if black_is_1 { bit } else { 1 - bit };
        }
    }
    v
}

#[test]
fn known_g4_inverted_rows() {
    let data = hex("26acdb9b66d8008008");
    let p = Params { k: -1, columns: 16, rows: 2, black_is_1: true, ..Params::default() };
    let bm = ccitt::decode(&data, &p).unwrap();
    let got = unpack(&bm, true);
    let mut exp = Vec::new();
    for y in 0..2 {
        for x in 0..16 {
            exp.push(if ((x / 4) + y) & 1 == 0 { 1 } else { 0 });
        }
    }
    assert_eq!(got, exp);
}

#[test]
fn known_g4_two_runs() {
    let data = hex("26ae002002");
    let p = Params { k: -1, columns: 8, rows: 1, black_is_1: true, ..Params::default() };
    let bm = ccitt::decode(&data, &p).unwrap();
    assert_eq!(unpack(&bm, true), vec![1, 1, 1, 1, 0, 0, 0, 0]);
}

/// Dónde acaba una imagen que no dice cuánto ocupa: su línea son 15 bits y el cierre de bloque, 24 más.
#[test]
fn end_of_image() {
    let mut data = hex("26ae002002");
    data.extend(b" EI Q");
    let p = Params { k: -1, columns: 8, rows: 1, ..Params::default() };
    let (whole, ends, _) = ccitt::end(&data, &p);
    assert_eq!((whole, ends), (true, [2, 5]));
    assert!(!ccitt::end(&data[..1], &p).0);
    // Una de grupo 3 a la que le faltan líneas no sigue leyendo lo que haya detrás en el contenido.
    data = [0, 0xFF].repeat(50_000); // ni código ni fin de línea
    let (whole, _, ns) = ccitt::end(&data, &Params { k: 0, columns: 1728, rows: 900, ..p });
    assert!(!whole && ns < 100_000, "{ns}");
}

#[test]
fn known_g4_white_black() {
    // Flujos G4 de Pillow 16×2: negro fax = muestra 1.
    let white = hex("c0040040"); // dos líneas blancas + EOFB
    let black = hex("26a0be002002");
    let p = Params { k: -1, columns: 16, rows: 2, black_is_1: true, end_of_block: true, ..Params::default() };
    let w = ccitt::decode(&white, &p).unwrap();
    let b = ccitt::decode(&black, &p).unwrap();
    assert!(unpack(&w, true).iter().all(|&x| x == 0), "blanco {:?}", unpack(&w, true));
    assert!(unpack(&b, true).iter().all(|&x| x == 1), "negro {:?}", unpack(&b, true));
}

/// Con K > 0 el bit que dice cómo viene cada fila está aunque no haya fines de línea.
#[test]
fn mixed_rows_without_end_of_line() {
    // 1, blanco 4, negro 4; 0, V0, V0. La primera acaba justo en un byte: alineada es igual.
    for encoded_byte_align in [false, true] {
        let p = Params { k: 4, columns: 8, rows: 2, encoded_byte_align, black_is_1: true, ..Params::default() };
        assert_eq!(ccitt::decode(&[0b1101_1011, 0b0110_0000], &p).unwrap().data, [0x0F, 0x0F]);
    }
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn pillow_g4_g3() {
    // Los fines de línea se aceptan aunque /EndOfLine no los anuncie: es lo que hay en ficheros reales.
    for (kind, k, eol) in [("g4", -1, false), ("g3", 0, true), ("g3_1d", 0, true), ("g3", 0, false)] {
        let (payload, w, h, bits) = tiff_ccitt(kind);
        let params = Params {
            k,
            columns: w,
            rows: h,
            end_of_line: eol,
            encoded_byte_align: false,
            end_of_block: true,
            black_is_1: true,
            limits: Limits::default(),
        };
        let bm = ccitt::decode(&payload, &params).unwrap_or_else(|e| panic!("{kind}: {e}"));
        assert_eq!((bm.width, bm.height), (w, h), "{kind}");
        let got = unpack(&bm, true);
        let diff = got.iter().zip(&bits).filter(|(a, b)| a != b).count();
        assert_eq!(diff, 0, "{kind}: {diff} píxeles distintos");
    }
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn damaged_and_limits() {
    let (mut payload, w, h, _) = tiff_ccitt("g4");
    if payload.len() > 8 {
        payload[4] ^= 0xff;
    }
    let params = Params { k: -1, columns: w, rows: h, black_is_1: true, ..Params::default() };
    let _ = ccitt::decode(&payload, &params);
    let huge = Params { columns: 1 << 24, rows: 1 << 24, ..Params::default() };
    assert!(ccitt::decode(&[0; 16], &huge).is_err());
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn mutations() {
    let (payload, w, h, _) = tiff_ccitt("g4");
    let mut state = 0x243f6a8885a308d3u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for i in 0..20_000 {
        let mut data = if i % 3 == 0 { payload.clone() } else { vec![0u8; (next() as usize % 80) + 1] };
        for _ in 0..=(next() as usize % 10) {
            if !data.is_empty() {
                let at = next() as usize % data.len();
                data[at] ^= next() as u8;
            }
        }
        if i % 5 == 0 && !data.is_empty() {
            data.truncate(next() as usize % data.len());
        }
        let params = Params {
            k: [-1, 0, 4][i % 3],
            columns: w,
            rows: if i % 7 == 0 { 0 } else { h },
            end_of_line: i % 2 == 0,
            encoded_byte_align: i % 3 == 0,
            end_of_block: i % 4 != 0,
            black_is_1: i % 2 == 1,
            limits: Limits {
                max_pixels: 1 << 16,
                max_bytes: 1 << 20,
                color_transform: None,
                nested: false,
                spare: false,
            },
        };
        let _ = ccitt::decode(&data, &params);
    }
}

#[test]
fn packed_limit() {
    let limits = Limits { max_pixels: 16, ..Limits::default() };
    let p = Params { k: -1, columns: 16, rows: 8, limits, ..Params::default() };
    assert_eq!(ccitt::decode(&[255], &p).unwrap().data.len(), 16);
    assert!(ccitt::decode(&[255], &Params { rows: 9, ..p }).is_err());
}

/// Lo escrito se cuenta aunque al final no quepa y no salga nada, y cada fila cuesta aunque sea de un píxel.
#[test]
fn failures_and_rows_are_counted() {
    let limits = Limits { max_pixels: 1 << 20, ..Limits::default() };
    let p = Params { k: -1, columns: 1 << 20, rows: 0, limits, ..Params::default() };
    let (image, ns) = ccitt::decode_counted(&[255; 9], &p);
    assert!(image.is_err() && ns >= (1 << 20) / 5, "{ns}");
    let (image, ns) = ccitt::decode_counted(&[255; 1000], &Params { columns: 1, rows: 7000, ..p });
    assert!(image.unwrap().data.len() == 7000 && ns >= 7000 * 20, "{ns}");
}
