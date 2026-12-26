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
fn corpus_111() {
    let dir = corpus();
    if !dir.is_dir() {
        eprintln!("sin corpus JBIG2 en {}", dir.display());
        return;
    }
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
    let huge = Limits { max_pixels: 16, max_bytes: 1024, color_transform: None, nested: false };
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
    let limits = Limits { max_pixels: 1 << 16, max_bytes: 1 << 20, color_transform: None, nested: false };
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
