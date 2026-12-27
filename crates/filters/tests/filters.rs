use gr_filters::*;
use std::io::Read;
use std::process::{Command, Stdio};
#[test]
fn python_reference() {
    let mut child = Command::new("python3").arg("tests/generate.py").stdout(Stdio::piped()).spawn().unwrap();
    let mut src = child.stdout.take().unwrap();
    let mut plain = vec![];
    let mut records = 0;
    loop {
        let mut header = [0; 5];
        if src.read(&mut header[..1]).unwrap() == 0 {
            break;
        }
        src.read_exact(&mut header[1..]).unwrap();
        let size = u32::from_le_bytes(header[1..].try_into().unwrap()) as usize;
        let mut data = vec![0; size];
        src.read_exact(&mut data).unwrap();
        let len = plain.len();
        let result = match header[0] {
            0 => {
                plain = data;
                continue;
            }
            1 => {
                if size >= 512 * 1024 {
                    let mut pos = 0;
                    assert!(inflate_parallel(&data, len, |chunk| {
                        assert!(plain[pos..].starts_with(chunk));
                        pos += chunk.len();
                        true
                    }));
                    assert_eq!(pos, len);
                }
                inflate(&data, len)
            }
            2 | 3 => lzw(&data, header[0] - 2, len),
            4 => ascii85(&data, len),
            _ => brotli(&data, len),
        };
        assert!(
            result.complete && result.data == plain,
            "registro {records}, filtro {}, {size} bytes, obtuvo {} de {len}, diferencia en {:?}",
            header[0],
            result.data.len(),
            plain.iter().zip(&result.data).position(|(a, b)| a != b)
        );
        records += 1;
    }
    assert!(child.wait().unwrap().success());
    assert!(records > 220);
}
fn got(d: Decoded) -> (Vec<u8>, bool) {
    (d.data, d.complete)
}
const BR: &[u8] = &[
    31, 9, 5, 248, 141, 148, 110, 222, 180, 46, 67, 75, 163, 83, 32, 109, 61, 72, 48, 249, 24, 166, 117, 144, 34, 26,
    154, 244, 226, 34, 134, 250, 66, 103, 2,
];
#[test]
fn filters() {
    assert_eq!(got(ascii_hex(b"5 2\n3>", 2)), (vec![0x52, 0x30], true));
    assert_eq!(got(ascii85(b"<~z~>", 4)), (vec![0; 4], true));
    assert_eq!(got(run_length(&[1, 2, 3, 254, 5, 128], 5)), (vec![2, 3, 5, 5, 5], true));
    assert_eq!(got(brotli(BR, 4096)), (b"the time and the other words in the world. ".repeat(30), true));
}
#[test]
fn prediction() {
    for bits in [1, 2, 4, 8, 16] {
        let p = PredictorParams { predictor: 2, colors: 3, bits_per_component: bits, columns: 11 };
        let mut deltas = vec![0; (33 * bits).div_ceil(8)];
        let mut expected = deltas.clone();
        for i in 0..33 {
            for bit in 0..bits {
                let j = i * bits + bit;
                let mask = 128 >> (j % 8);
                if bit == bits - 1 {
                    deltas[j / 8] |= mask
                }
                if ((i / 3 + 1) >> (bits - 1 - bit)) & 1 != 0 {
                    expected[j / 8] |= mask
                }
            }
        }
        assert_eq!(got(predictor(&deltas, p)), (expected, true));
    }
    let p = PredictorParams { predictor: 15, colors: 1, bits_per_component: 8, columns: 3 };
    let d = [0, 3, 4, 5, 1, 1, 2, 3, 2, 2, 3, 4, 3, 1, 1, 1, 4, 5, 6];
    assert_eq!(got(predictor(&d, p)), (vec![3, 4, 5, 1, 3, 6, 3, 6, 10, 2, 5, 8, 7, 13], false));
    let mut input = vec![];
    let mut expected = vec![];
    for i in 0..100_000 {
        let mut row = [1, i as u8, 4];
        let kind = (i % 5) as u8;
        input.push(kind);
        input.extend(row);
        png_row(kind, &mut row, &expected[expected.len().saturating_sub(3)..], 1);
        expected.extend(row);
    }
    assert_eq!(predictor(&input, p).data, expected);
}
/// Lo que se cobra por deshacer filas va por su tipo: las baratas, que son casi todas, casi nada.
#[test]
fn prediction_costs_by_row() {
    let p = PredictorParams { predictor: 15, colors: 3, bits_per_component: 8, columns: 1000 };
    let cost = |kind: u8| {
        let mut d = vec![0; 3001 * 100];
        d.iter_mut().step_by(3001).for_each(|v| *v = kind);
        10 * predictor(&d, p).cost / d.len() as u64
    };
    assert!((0..3).all(|k| cost(k) < 3) && (3..5).all(|k| (10..20).contains(&cost(k))));
}
/// Treinta mil letras y en cada una cambia el tipo de bloque: ocupan seis bits, pero cuestan por seis.
#[test]
fn brotli_switches_cost() {
    let mut d = vec![0; 22519];
    d[..18].copy_from_slice(&[240, 82, 39, 42, 10, 4, 0, 56, 13, 18, 34, 50, 34, 240, 11, 192, 157, 3]);
    d[22518] = 6;
    let out = brotli(&d, 1 << 20);
    assert!(out.complete && out.data == vec![b' '; 30_000] && out.cost > 20 * 30_000, "{}", out.cost);
}
#[test]
fn mutations() {
    let z = &[120, 156, 75, 76, 74, 78, 164, 18, 2, 0, 67, 89, 28, 183];
    let mut state = 0x6ab8910u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state as usize
    };
    for i in 0..20000 {
        let mut data = if i % 3 == 0 {
            z.to_vec()
        } else if i % 3 == 1 {
            BR.to_vec()
        } else {
            vec![0; next() % 100 + 1]
        };
        for _ in 0..=next() % 12 {
            let at = next() % data.len();
            data[at] ^= next() as u8;
        }
        if i % 5 == 0 {
            data.truncate(next() % data.len())
        }
        let n = next() % 2048;
        for result in [
            inflate(&data, n),
            lzw(&data, (i % 2) as u8, n),
            ascii85(&data, n),
            ascii_hex(&data, n),
            run_length(&data, n),
            brotli(&data, n),
        ] {
            assert!(result.data.len() <= n)
        }
        let params = PredictorParams {
            predictor: [2, 12, 15][i % 3],
            colors: next(),
            columns: next(),
            bits_per_component: 1 << (i % 5),
        };
        assert!(predictor(&data, params).data.len() <= data.len());
    }
}

#[test]
fn damaged_headers_and_reads() {
    let mut z = [120, 156, 75, 76, 74, 78, 164, 18, 2, 0, 67, 89, 28, 183];
    for i in [0, 1, 12] {
        z[i] ^= 1;
        let mut r = InflateReader::new(&z, 100);
        let mut plain = vec![];
        let mut buf = [0; 7];
        loop {
            let count = r.read(&mut buf).unwrap();
            if count == 0 {
                break;
            }
            plain.extend_from_slice(&buf[..count]);
        }
        assert_eq!(plain, b"abc".repeat(25));
        assert!(!r.complete());
        assert_eq!(got(inflate(&z, 100)), (plain, false));
        z[i] ^= 1;
    }
    let raw = [120, 1, 0, 254, 255, 42, 3, 0];
    assert_eq!(got(inflate(&raw, 10)), (vec![42], true));
}
#[test]
fn parallel_prefixes() {
    let py = Command::new("python3")
        .arg("-c")
        .arg(
            r#"
import random,sys,zlib
x=random.Random(243).randbytes(4_000_000).translate(bytes(i%9 for i in range(256)))
sys.stdout.buffer.write(zlib.compress(x,1))
"#,
        )
        .output()
        .unwrap();
    assert!(py.status.success());
    let mut z = py.stdout;
    let n = z.len();
    let check = |data: &[u8], limit: usize| {
        let expected = inflate(data, limit);
        let mut bytes = vec![];
        let valid = inflate_parallel(data, limit, |part| {
            bytes.extend_from_slice(part);
            true
        });
        assert_eq!(expected.complete, valid);
        assert!(expected.data == bytes);
    };
    check(&z, 4_000_000);
    check(&z[2..n - 4], 4_000_000);
    check(&z, 1_000_001);
    check(&z[..n - 78], 4_000_000);
    for i in [n / 2, n - 1] {
        z[i] ^= 16;
        check(&z, 4_000_000);
        z[i] ^= 16;
    }
}
/// El inflado por delante da los mismos bytes que el que va en serie, enteros, cortados, limitados o dañados.
#[test]
fn ahead_prefixes() {
    let py = Command::new("python3")
        .arg("-c")
        .arg(
            r#"
import random,struct,sys,zlib
r=random.Random(7)
noise=r.randbytes(9_000_000).translate(bytes(i%9 for i in range(256)))
words=[r.randbytes(r.randrange(2,9)) for _ in range(300)]
text=b''.join(r.choice(words) for _ in range(1_500_000))
mixed=noise[:3_000_000]+bytes(30_000_000)+text[:3_000_000]
raw=zlib.compressobj(1,zlib.DEFLATED,-15)
fixed=zlib.compressobj(6,zlib.DEFLATED,15,9,zlib.Z_FIXED)
for z in (zlib.compress(noise,1),zlib.compress(text,6),zlib.compress(mixed,9),zlib.compress(noise,0),
          raw.compress(text)+raw.flush(),fixed.compress(text)+fixed.flush(),zlib.compress(b'abc')):
    sys.stdout.buffer.write(struct.pack('<I',len(z))+z)
"#,
        )
        .output()
        .unwrap();
    assert!(py.status.success());
    let mut rest = &py.stdout[..];
    while let Some((size, tail)) = rest.split_first_chunk() {
        let (z, tail) = tail.split_at(u32::from_le_bytes(*size) as usize);
        rest = tail;
        let whole = inflate(z, usize::MAX);
        assert!(whole.complete);
        let check = |z: &[u8], limit: usize| {
            let expected = inflate(z, limit).data;
            let mut got: Vec<u8> = Vec::new();
            let read = |at: usize, out: &mut [u8]| out.copy_from_slice(&z[at..at + out.len()]);
            // Lo que cambie `work` no puede estropear lo que viene detrás.
            let work = |offset: u64, bytes: &mut [u8]| {
                let copy = bytes.to_vec();
                bytes.fill(0xaa);
                (offset, copy)
            };
            let done = inflate_ahead(z.len(), read, limit as u64, work, |offset, bytes, (same, copy)| {
                assert_eq!((offset, same, bytes.len()), (got.len() as u64, offset, copy.len()));
                got.extend(copy);
                true
            });
            if let Some((_, cost)) = done.unwrap() {
                assert!(expected == got, "{} y {} bytes", expected.len(), got.len());
                // Lo que cuestan los bloques no depende de cómo se repartan.
                assert!(limit < usize::MAX || cost == inflate(z, limit).cost);
            }
        };
        check(z, usize::MAX);
        check(z, whole.data.len());
        check(z, whole.data.len() / 3);
        check(&z[..z.len() * 3 / 4], usize::MAX);
        let mut bad = z.to_vec();
        bad[z.len() / 2] ^= 0x55;
        check(&bad, usize::MAX);
    }
}
