use gr_codecs::Limits;
use gr_codecs::jbig2;
use std::fs;
use std::path::{Path, PathBuf};

fn corpus() -> PathBuf {
    PathBuf::from(
        std::env::var("GRAIMITO_JBIG2")
            .unwrap_or_else(|_| format!("{}/Projects/pdf-arena-ref/arena/jbig2", std::env::var("HOME").unwrap())),
    )
}

fn read_pbm(path: &Path) -> (u32, u32, Vec<u8>) {
    let raw = fs::read(path).expect("pbm");
    assert!(raw.starts_with(b"P4\n"));
    let rest = &raw[3..];
    let nl = rest.iter().position(|&b| b == b'\n').unwrap();
    let dims = std::str::from_utf8(&rest[..nl]).unwrap();
    let mut it = dims.split_whitespace();
    let w: u32 = it.next().unwrap().parse().unwrap();
    let h: u32 = it.next().unwrap().parse().unwrap();
    let bits = rest[nl + 1..].to_vec();
    (w, h, bits)
}

fn unpack(bm: &gr_codecs::Bitmap) -> Vec<u8> {
    let stride = (bm.width as usize).div_ceil(8);
    let mut out = vec![0u8; stride * bm.height as usize];
    for y in 0..bm.height as usize {
        for x in 0..bm.width as usize {
            let bit = (bm.data[y * bm.stride + x / 8] >> (7 - (x % 8))) & 1;
            if bit != 0 {
                out[y * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    out
}

#[test]
#[ignore = "requiere la carpeta jbig2 de PDF Arena (GRAIMITO_JBIG2)"]
fn corpus_111() {
    let dir = corpus();
    let (w, h, expect) = read_pbm(&dir.join("imagen.pbm"));
    let mut names: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("jb2"))
        .filter(|p| !p.file_name().unwrap().to_string_lossy().contains(".globales."))
        .collect();
    names.sort();
    assert_eq!(names.len(), 111, "se esperaban 111 flujos");
    let mut fail = Vec::new();
    for path in &names {
        let data = fs::read(path).unwrap();
        let stem = path.file_stem().unwrap().to_string_lossy();
        let glob_path = dir.join(format!("{stem}.globales.jb2"));
        let globals = fs::read(&glob_path).ok();
        match jbig2::decode(&data, globals.as_deref(), Limits::default()) {
            Ok(bm) => {
                if bm.width != w || bm.height != h {
                    fail.push(format!("{stem}: tamaño {}x{}", bm.width, bm.height));
                    continue;
                }
                let got = unpack(&bm);
                let n = got.iter().zip(&expect).filter(|(a, b)| a != b).count();
                if n != 0 {
                    fail.push(format!("{stem}: {n} bytes distintos"));
                }
            }
            Err(e) => fail.push(format!("{stem}: {e}")),
        }
    }
    assert!(fail.is_empty(), "{} fallos:\n{}", fail.len(), fail.join("\n"));
}

#[test]
fn limits_and_empty() {
    assert!(jbig2::decode(&[], None, Limits::default()).is_err());
    let huge = Limits { max_pixels: 16, max_bytes: 1024, color_transform: None, nested: false, spare: false };
    let dir = corpus();
    let p = dir.join("base.jb2");
    if p.is_file() {
        let data = fs::read(p).unwrap();
        assert!(jbig2::decode(&data, None, huge).is_err());
    }
}

#[test]
fn mutations() {
    let dir = corpus();
    let seed_path = dir.join("base.jb2");
    let seed = if seed_path.is_file() { fs::read(seed_path).unwrap() } else { vec![0u8; 64] };
    let mut state = 0x13198a2e03707344u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let limits = Limits { max_pixels: 1 << 16, max_bytes: 1 << 20, color_transform: None, nested: false, spare: false };
    for i in 0..20_000 {
        let mut data = if i % 3 == 0 { seed.clone() } else { vec![0u8; (next() as usize % 120) + 1] };
        for _ in 0..=(next() as usize % 12) {
            if !data.is_empty() {
                let at = next() as usize % data.len();
                data[at] ^= next() as u8;
            }
        }
        if i % 5 == 0 && !data.is_empty() {
            data.truncate(next() as usize % data.len());
        }
        let globals = if i % 7 == 0 { Some(data.as_slice()) } else { None };
        let _ = jbig2::decode(&data, globals, limits);
    }
}

/// Un segmento: tipo, a quién cita y datos.
fn segment(num: u32, kind: u8, refs: &[u8], data: &[u8]) -> Vec<u8> {
    let mut s = num.to_be_bytes().to_vec();
    s.push(kind);
    s.extend((0xE000_0000 | refs.len() as u32).to_be_bytes());
    s.resize(s.len() + (refs.len() + 1).div_ceil(8), 0);
    s.extend(refs);
    s.push(1);
    s.extend((data.len() as u32).to_be_bytes());
    s.extend(data);
    s
}

fn words(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|w| w.to_be_bytes()).collect()
}

fn bits(s: &str) -> Vec<u8> {
    let s: Vec<_> = s.bytes().filter(|b| *b != b' ').collect();
    s.chunks(8).map(|c| c.iter().enumerate().fold(0, |v, (i, b)| v | ((b - b'0') << (7 - i)))).collect()
}

/// Una página de 64 × 64 y un diccionario (el segmento 1) con un solo símbolo blanco de 8.192 × 8.192: 1 KB de MMR.
fn huge_symbol() -> Vec<u8> {
    let page = [words(&[64, 64, 0, 0]), vec![0, 0, 0]].concat();
    let sizes = format!("11111{:032b} 111110{:032b} 111111 110{:016b}", 8192 - 76, 8192 - 75, 1024 - 272);
    let dict = [vec![0, 1], words(&[1, 1]), bits(&sizes), vec![0xFF; 1024], bits("00000 00001")].concat();
    [segment(0, 48, &[], &page), segment(1, 0, &[], &dict)].concat()
}

fn region(w: u32, h: u32) -> Vec<u8> {
    [words(&[w, h, 0, 0]), vec![0]].concat()
}

/// Una región de texto Huffman de `side` píxeles de lado que dibuja `n` veces el símbolo 0 de `syms`, cada una en su fila.
fn text(side: u32, syms: usize, len: usize, n: u32) -> Vec<u8> {
    let run: String = (0..35).map(|i| if i == len { "0001" } else { "0000" }).collect();
    let ids = bits(&(run + &"0".repeat(syms)));
    let draw = format!("0 00 0000000 {} 01", "0".repeat(len));
    let body = bits(&("0".to_string() + &draw.repeat(n as usize)));
    [region(side, side), vec![0, 0x11, 0, 0], words(&[n]), ids, body].concat()
}

/// Citar mil veces un símbolo enorme no lo copia mil veces: serían 64 GB.
#[test]
fn repeated_references_are_shared() {
    let data = [huge_symbol(), segment(2, 6, &[1; 1000], &text(64, 1000, 10, 1))].concat();
    let bm = jbig2::decode(&data, None, Limits::default()).unwrap();
    assert_eq!((bm.width, bm.height), (64, 64));
}

/// Y dibujarlo trescientas, o llenar una rejilla sin fin con un solo patrón, se corta por trabajo.
#[test]
fn repeated_drawing_is_charged() {
    let limit = |segments: &[Vec<u8>]| {
        let r = jbig2::decode(&segments.concat(), None, Limits::default());
        assert!(matches!(r, Err(gr_base::Error::Limit(_))), "{:?}", r.err());
    };
    limit(&[huge_symbol(), segment(2, 6, &[1], &text(8192, 1, 1, 300))]);
    let pattern = [vec![0, 8, 8], words(&[0]), vec![0; 8]].concat();
    let grid = [region(64, 64), vec![0], words(&[u32::MAX, u32::MAX, 0, 0, 0]), vec![0; 8]].concat();
    limit(&[huge_symbol(), segment(2, 16, &[], &pattern), segment(3, 22, &[2], &grid)]);
}

/// Lo que un segmento de unos bytes hace por dentro también se paga: alargar una página, pedir contextos y ordenar tablas.
#[test]
fn tiny_segments_are_charged() {
    let limit = |data: &[u8]| {
        let r = jbig2::decode(data, None, Limits::default());
        assert!(matches!(r, Err(gr_base::Error::Limit(_))), "{:?}", r.err());
    };
    let page = |h: u32| segment(0, 48, &[], &[words(&[1 << 14, h, 0, 0]), vec![0, 0, 0]].concat());
    limit(&[page(u32::MAX), segment(0, 50, &[], &words(&[(1 << 14) - 1]))].concat().repeat(3));
    let table = segment(1, 53, &[], &[vec![0], words(&[0, 65_535]), vec![0xAA; 16_384], vec![0xFF]].concat());
    limit(&table.repeat(600));
    let dict = segment(1, 0, &[], &[vec![4, 0, 3, 0xFF], words(&[0, 0]), vec![0]].concat());
    let (image, ns) = jbig2::decode_counted(&[page(8), dict.repeat(1000)].concat(), None, Limits::default());
    assert!(image.is_ok() && ns > 1000 * 4000, "{ns}");
    // Las citas de las cabeceras que van todas delante, que se guardan, y los códigos de los símbolos de una región.
    let cost = |s: &[Vec<u8>]| jbig2::decode_counted(&s.concat(), None, Limits::default()).1;
    let cited = |n: usize| {
        let file = [0x97, 0x4A, 0x42, 0x32, 0x0D, 0x0A, 0x1A, 0x0A, 2].to_vec();
        cost(&[file, segment(2, 62, &vec![1; n], &[]), segment(3, 51, &[], &[])])
    };
    let coded = |n: usize| cost(&[huge_symbol(), segment(2, 6, &vec![1; n], &text(64, n, 10, 1))]);
    let (cited, coded) = (cited(1000) - cited(500), coded(1000) - coded(500));
    assert!(cited > 500 * 8 * 8 && coded > 500 * 8 * 8, "{cited} {coded}");
}
