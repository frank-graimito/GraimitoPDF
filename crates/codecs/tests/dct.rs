use gr_codecs::Limits;
use gr_codecs::dct;
use std::process::Command;

fn py() -> Command {
    Command::new(std::env::var("GRAIMITO_PY").unwrap_or_else(|_| "python3".into()))
}

fn pillow_jpeg(kind: &str) -> (Vec<u8>, u32, u32, u8, Vec<u8>) {
    let script = r#"
import io, sys
from PIL import Image
kind = sys.argv[1]
w, h = 48, 32
if kind == "gray":
    im = Image.new("L", (w, h))
    px = im.load()
    for y in range(h):
        for x in range(w):
            px[x, y] = (x * 7 + y * 13) & 255
    buf = io.BytesIO(); im.save(buf, format="JPEG", quality=90)
    raw = im.tobytes(); comps = 1
elif kind == "prog":
    im = Image.new("L", (w, h))
    px = im.load()
    for y in range(h):
        for x in range(w):
            px[x, y] = (x * 3 + y * 5) & 255
    buf = io.BytesIO(); im.save(buf, format="JPEG", quality=85, progressive=True)
    raw = im.tobytes(); comps = 1
elif kind == "420":
    im = Image.new("RGB", (w, h))
    px = im.load()
    for y in range(h):
        for x in range(w):
            px[x, y] = ((x * 9) & 255, (y * 11) & 255, ((x + y) * 5) & 255)
    buf = io.BytesIO(); im.save(buf, format="JPEG", quality=90, subsampling=2)
    raw = im.tobytes(); comps = 3
elif kind == "444":
    im = Image.new("RGB", (w, h), (20, 80, 160))
    buf = io.BytesIO(); im.save(buf, format="JPEG", quality=95, subsampling=0)
    raw = im.tobytes(); comps = 3
elif kind == "422":
    im = Image.new("RGB", (w, h))
    px = im.load()
    for y in range(h):
        for x in range(w):
            px[x, y] = ((x * 4) & 255, (y * 6) & 255, 90)
    buf = io.BytesIO(); im.save(buf, format="JPEG", quality=90, subsampling=1)
    raw = im.tobytes(); comps = 3
elif kind == "rst":
    im = Image.new("RGB", (w, h))
    px = im.load()
    for y in range(h):
        for x in range(w):
            px[x, y] = ((x * 8) & 255, (y * 8) & 255, 40)
    buf = io.BytesIO(); im.save(buf, format="JPEG", quality=90, subsampling=2)
    raw = im.tobytes(); comps = 3
elif kind == "cmyk":
    im = Image.new("CMYK", (16, 16), (10, 20, 30, 40))
    buf = io.BytesIO(); im.save(buf, format="JPEG", quality=95)
    raw = im.tobytes(); comps = 4
    w, h = 16, 16
else:
    raise SystemExit("kind")
data = buf.getvalue()
# Referencia: el propio Pillow
ref = Image.open(io.BytesIO(data))
if kind == "cmyk":
    ref = ref.convert("CMYK")
    # Pillow invierte el CMYK Adobe al leer; el filtro DCT entrega las muestras
    # tal como están en el JPEG (ISO 32000 no invierte por APP14).
    raw = bytes(255 - b for b in ref.convert("CMYK").tobytes())
    sys.stdout.buffer.write(bytes([comps, w & 255, w >> 8, h & 255, h >> 8]))
    sys.stdout.buffer.write(len(data).to_bytes(4, "little")); sys.stdout.buffer.write(data)
    sys.stdout.buffer.write(raw)
    raise SystemExit
elif comps == 1:
    ref = ref.convert("L")
else:
    ref = ref.convert("RGB")
raw = ref.tobytes()
sys.stdout.buffer.write(bytes([comps, w & 255, w >> 8, h & 255, h >> 8]))
sys.stdout.buffer.write(len(data).to_bytes(4, "little")); sys.stdout.buffer.write(data)
sys.stdout.buffer.write(raw)
"#;
    let out = py().arg("-c").arg(script).arg(kind).output().expect("python");
    assert!(out.status.success(), "pillow {kind}: {}", String::from_utf8_lossy(&out.stderr));
    let b = out.stdout;
    let comps = b[0];
    let w = u16::from_le_bytes([b[1], b[2]]) as u32;
    let h = u16::from_le_bytes([b[3], b[4]]) as u32;
    let n = u32::from_le_bytes(b[5..9].try_into().unwrap()) as usize;
    let jpeg = b[9..9 + n].to_vec();
    let raw = b[9 + n..].to_vec();
    (jpeg, w, h, comps, raw)
}

fn max_err(a: &[u8], b: &[u8]) -> u8 {
    a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn pillow_roundtrip() {
    for kind in ["gray", "prog", "420", "444", "422", "cmyk"] {
        let (jpeg, w, h, comps, raw) = pillow_jpeg(kind);
        let img = dct::decode(&jpeg, Limits::default()).unwrap_or_else(|e| panic!("{kind}: {e}"));
        assert_eq!((img.width, img.height, img.components), (w, h, comps), "{kind}");
        assert_eq!(img.data.len(), raw.len(), "{kind} tamaño");
        let err = max_err(&img.data, &raw);
        // Misma IDCT entera y mismo remuestreo que libjpeg: sale idéntico.
        assert_eq!(err, 0, "{kind}: error máximo {err}");
    }
}

/// Posición de la cabecera SOS (su marcador) en un JPEG de una sola pasada.
fn sos(jpeg: &[u8]) -> usize {
    jpeg.windows(2).position(|w| w == [0xff, 0xda]).expect("SOS")
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn sequential_ignores_spectral_fields() {
    // En un JPEG secuencial Ss, Se, Ah y Al no dicen nada y hay quien los escribe a cero.
    let (jpeg, ..) = pillow_jpeg("420");
    let good = dct::decode(&jpeg, Limits::default()).unwrap();
    let mut odd = jpeg.clone();
    let at = sos(&jpeg);
    let fields = at + 2 + usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]])) - 3;
    odd[fields + 1] = 0; // Se
    assert_eq!(dct::decode(&odd, Limits::default()).unwrap().data, good.data);
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn rgb_component_ids() {
    // Sin JFIF ni Adobe, tres componentes llamados R, G y B no llevan transformación de color.
    let (jpeg, ..) = pillow_jpeg("444");
    let plain = dct::decode(&jpeg, Limits { color_transform: Some(0), ..Limits::default() }).unwrap();
    let app0 = 4 + usize::from(u16::from_be_bytes([jpeg[4], jpeg[5]]));
    assert_eq!(&jpeg[2..4], [0xff, 0xe0]);
    let mut rgb = [&jpeg[..2], &jpeg[app0..]].concat();
    let sof = rgb.windows(2).position(|w| w == [0xff, 0xc0]).expect("SOF0");
    let at = sos(&rgb);
    for (i, id) in b"RGB".iter().enumerate() {
        rgb[sof + 10 + 3 * i] = *id;
        rgb[at + 5 + 2 * i] = *id;
    }
    assert_eq!(dct::decode(&rgb, Limits::default()).unwrap().data, plain.data);
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn truncated_returns_partial() {
    let (jpeg, w, h, comps, _) = pillow_jpeg("gray");
    let cut = &jpeg[..jpeg.len() / 2];
    let img = dct::decode(cut, Limits::default()).expect("truncado");
    assert_eq!((img.width, img.height, img.components), (w, h, comps));
}

#[test]
fn rejects_huge() {
    // SOF mínimo con 65535×65535: el límite de píxeles debe cortar antes de reservar.
    let mut j = vec![0xff, 0xd8, 0xff, 0xc0, 0x00, 0x0b, 8, 0xff, 0xff, 0xff, 0xff, 1, 1, 0x11, 0];
    j.extend_from_slice(&[0xff, 0xd9]);
    let err = dct::decode(&j, Limits::default()).unwrap_err();
    assert!(matches!(err, gr_base::Error::Limit(_)));
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn mutations() {
    let (plain, ..) = pillow_jpeg("420");
    // También con marcas de reinicio, con las que cada tramo se lee por su cuenta, y pidiendo la imagen reducida.
    let restarts = photo("RGB", 67, 45, "quality=80, subsampling=2, restart_marker_blocks=2");
    let mut state = 0x9e3779b97f4a7c15u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let limits =
        Limits { max_pixels: 1 << 20, max_bytes: 16 << 20, color_transform: None, nested: false, spare: false };
    for i in 0..20_000 {
        let mut data = match i % 4 {
            0 => plain.clone(),
            1 => restarts.clone(),
            _ => vec![0u8; (next() as usize % 200) + 1],
        };
        if data.is_empty() {
            data.push(0);
        }
        for _ in 0..=(next() as usize % 12) {
            let at = next() as usize % data.len();
            data[at] ^= next() as u8;
        }
        if i % 5 == 0 && !data.is_empty() {
            data.truncate(next() as usize % data.len());
        }
        let _ = dct::decode_scaled(&data, limits, 1 << (i % 4));
    }
    // Y con imágenes que ya se reparten entre hilos: por tramos de reinicio y por tandas.
    let big = [
        photo("RGB", 611, 453, "quality=80, subsampling=2, restart_marker_rows=1"),
        photo("RGB", 611, 453, "quality=80, subsampling=1"),
        photo("CMYK", 611, 453, "quality=80"),
    ];
    for i in 0..600 {
        let mut data = big[i % 3].clone();
        for _ in 0..=(next() as usize % 6) {
            let at = next() as usize % data.len();
            data[at] ^= next() as u8;
        }
        if i % 7 == 0 {
            data.truncate(next() as usize % data.len());
        }
        let _ = dct::decode_scaled(&data, limits, 1 << (i % 4));
    }
}

/// Partir entre hilos un barrido sin marcas de reinicio da lo mismo que leerlo seguido, también si está roto.
#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn split_scan_agrees() {
    let limits = Limits::default();
    for (mode, options) in [
        ("RGB", "quality=85, subsampling=2"),
        ("RGB", "quality=95, subsampling=0, optimize=True"),
        ("L", "quality=90"),
        ("CMYK", "quality=80"),
    ] {
        let good = photo(mode, 1100, 900, options);
        for i in 0..12usize {
            let mut data = good.clone();
            if i > 0 {
                let at = data.len() / 13 * i + i;
                data[at] ^= 1 << (i % 8);
            }
            if i > 9 {
                data.truncate(good.len() / 13 * (i + 1));
            }
            let read =
                |nested| dct::decode_scaled(&data, Limits { nested, ..limits }, 1 << (i % 2)).ok().map(|r| r.0.data);
            assert!(read(false) == read(true), "{mode} {options} {i}");
        }
    }
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn restart_markers() {
    let (jpeg, w, h, comps, raw) = pillow_jpeg("420");
    let dir = std::env::temp_dir();
    let src = dir.join("graimito_dct_rst_in.jpg");
    let dst = dir.join("graimito_dct_rst_out.jpg");
    std::fs::write(&src, &jpeg).unwrap();
    let st = Command::new("jpegtran").args(["-restart", "1", "-outfile"]).arg(&dst).arg(&src).status();
    if st.map(|s| s.success()).unwrap_or(false) {
        let with_rst = std::fs::read(&dst).unwrap();
        let img = dct::decode(&with_rst, Limits::default()).unwrap();
        assert_eq!((img.width, img.height, img.components), (w, h, comps));
        assert!(max_err(&img.data, &raw) <= 2);
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&dst);
    } else {
        let img = dct::decode(&jpeg, Limits::default()).unwrap();
        assert!(max_err(&img.data, &raw) <= 2);
    }
}

/// JPEG de una imagen con degradados, bordes y ruido, guardada por Pillow con las opciones dadas.
fn photo(mode: &str, w: usize, h: usize, options: &str) -> Vec<u8> {
    let script = format!(
        r#"
import io, sys
import numpy as np
from PIL import Image
rng = np.random.default_rng(7)
w, h, mode = {w}, {h}, "{mode}"
y, x = np.mgrid[0:h, 0:w]
base = np.stack([128 + 90 * np.sin(x / (9.0 + 4 * k)) * np.cos(y / (13.0 - 2 * k)) for k in range(len(mode))], -1)
base += 60 * ((x // 37 + y // 29) % 2)[..., None] - 30 + rng.normal(0, 5, base.shape)
im = Image.frombytes(mode, (w, h), base.clip(0, 255).astype(np.uint8).tobytes())
buf = io.BytesIO(); im.save(buf, format="JPEG", {options})
sys.stdout.buffer.write(buf.getvalue())
"#
    );
    let out = py().arg("-c").arg(script).output().expect("python");
    assert!(out.status.success(), "pillow: {}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn scaled_matches_average() {
    // Descodificar ya reducido frente a descodificar entero y promediar: como mucho 1 nivel de media, y como
    // mucho un 1 % de los bloques de 8 px con su media a más de 8 niveles.
    let (w, h) = (611usize, 453usize);
    for (mode, options) in [
        ("L", "quality=85"),
        ("RGB", "quality=85, subsampling=0"),
        ("RGB", "quality=85, subsampling=2"),
        ("RGB", "quality=92, subsampling=1"),
        ("CMYK", "quality=85"),
        ("RGB", "quality=85, subsampling=2, progressive=True"),
        ("RGB", "quality=75, subsampling=2, restart_marker_rows=1"),
    ] {
        let jpeg = photo(mode, w, h, options);
        let full = dct::decode(&jpeg, Limits::default()).unwrap();
        let n = usize::from(full.components);
        for s in [2usize, 4, 8] {
            let (small, size) = dct::decode_scaled(&jpeg, Limits::default(), s).unwrap();
            assert_eq!(size, [w as u32, h as u32]);
            assert_eq!((small.width as usize, small.height as usize), (w.div_ceil(s), h.div_ceil(s)));
            // Diferencia en una muestra reducida que promedia un cuadrado entero de la imagen.
            let diff = |x: usize, y: usize, k: usize| {
                let sum: u32 =
                    (0..s * s).map(|i| u32::from(full.data[((y * s + i / s) * w + x * s + i % s) * n + k])).sum();
                f64::from(small.data[(y * w.div_ceil(s) + x) * n + k]) - f64::from(sum) / (s * s) as f64
            };
            let (cw, ch) = (w / s, h / s);
            let all = (0..cw * ch * n).map(|i| diff(i / n % cw, i / n / cw, i % n).abs()).sum::<f64>();
            let mean = all / (cw * ch * n) as f64;
            let blocks = (cw / 8) * (ch / 8);
            let bad = (0..blocks)
                .filter(|b| {
                    let at = |i: usize, k| diff(b % (cw / 8) * 8 + i % 8, b / (cw / 8) * 8 + i / 8, k);
                    (0..n).any(|k| ((0..64).map(|i| at(i, k)).sum::<f64>() / 64.0).abs() > 8.0)
                })
                .count();
            assert!(mean <= 1.0 && bad * 100 <= blocks, "{mode} {options} 1/{s}: media {mean:.2}, {bad}/{blocks}");
        }
    }
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn ycck_is_inverted_ycc() {
    // El mismo CMYK de Adobe, leído como YCCK: C, M e Y son el complemento de la conversión; K no cambia.
    let jpeg = photo("CMYK", 40, 24, "quality=90");
    let plain = dct::decode(&jpeg, Limits::default()).unwrap();
    let mut ycck = jpeg.clone();
    let adobe = jpeg.windows(5).position(|w| w == b"Adobe").expect("APP14");
    assert_eq!(ycck[adobe + 11], 0);
    ycck[adobe + 11] = 2;
    let img = dct::decode(&ycck, Limits::default()).unwrap();
    for (got, src) in img.data.as_chunks::<4>().0.iter().zip(plain.data.as_chunks::<4>().0) {
        let (y, cb, cr) = (i32::from(src[0]), i32::from(src[1]) - 128, i32::from(src[2]) - 128);
        let rgb = [
            y + ((91881 * cr + 32768) >> 16),
            y + ((-22554 * cb - 46802 * cr + 32768) >> 16),
            y + ((116130 * cb + 32768) >> 16),
        ];
        assert_eq!(got[..3], rgb.map(|v| 255 - v.clamp(0, 255) as u8));
        assert_eq!(got[3], src[3]);
    }
}

/// JPEG de bloques lisos, sin DHT (valen las tablas típicas) y con cuantificación 1: `level(c, x, y)` es el
/// valor del bloque `(x, y)` del componente `c`, con los factores de muestreo `(h, v)` de `sampling`.
fn flat_jpeg(w: usize, h: usize, sampling: [(usize, usize); 3], level: impl Fn(usize, usize, usize) -> i32) -> Vec<u8> {
    let mut out = vec![0xff, 0xd8, 0xff, 0xdb, 0, 67, 0];
    out.extend([1; 64]);
    out.extend([0xff, 0xc0, 0, 17, 8, (h >> 8) as u8, h as u8, (w >> 8) as u8, w as u8, 3]);
    for (c, (sh, sv)) in sampling.iter().enumerate() {
        out.extend([c as u8 + 1, (sh << 4 | sv) as u8, 0]);
    }
    out.extend([0xff, 0xda, 0, 12, 3, 1, 0, 2, 0, 3, 0, 0, 63, 0]);
    let (hmax, vmax) = (sampling.iter().map(|s| s.0).max().unwrap(), sampling.iter().map(|s| s.1).max().unwrap());
    let (mut acc, mut bits, mut pred) = (0u64, 0u32, [0i32; 3]);
    let mut put = |out: &mut Vec<u8>, code: u64, len: u32| {
        (acc, bits) = (acc << len | code, bits + len);
        while bits >= 8 {
            bits -= 8;
            let b = (acc >> bits) as u8;
            out.push(b);
            if b == 0xff {
                out.push(0);
            }
        }
    };
    for my in 0..h.div_ceil(8 * vmax) {
        for mx in 0..w.div_ceil(8 * hmax) {
            for (c, &(sh, sv)) in sampling.iter().enumerate() {
                for i in 0..sh * sv {
                    // Diferencia del DC (el valor del bloque por 8) con la tabla típica de luminancia, y fin de bloque.
                    let dc = 8 * (level(c, mx * sh + i % sh, my * sv + i / sh) - 128);
                    let diff = dc - std::mem::replace(&mut pred[c], dc);
                    let s = 32 - diff.unsigned_abs().leading_zeros();
                    let (code, len) = match s {
                        0 => (0b00, 2),
                        1..=5 => (u64::from(s) + 1, 3),
                        _ => ((1 << (s - 2)) - 2, s - 2),
                    };
                    put(&mut out, code, len);
                    put(&mut out, (if diff < 0 { diff + (1 << s) - 1 } else { diff }) as u64, s);
                    put(&mut out, 0b1010, 4);
                }
            }
        }
    }
    put(&mut out, 0x7f, 7);
    out.extend([0xff, 0xd9]);
    out
}

#[test]
fn fractional_sampling() {
    // Muestreo 3:2:1 en horizontal y en vertical: cada muestra de croma cae donde le toca, así que una imagen de
    // franjas de 24 px sale igual que guardada sin submuestreo.
    let color = |c: usize, band: usize| [[60, 200, 110, 150], [90, 160, 128, 30], [140, 100, 220, 128]][c][band % 4];
    for (w, h, sampling) in [(96, 16, [(3, 1), (2, 1), (1, 1)]), (16, 96, [(1, 3), (1, 2), (1, 1)])] {
        let odd = flat_jpeg(w, h, sampling, |c, x, y| {
            let (sh, sv) = sampling[c];
            color(c, if w > h { x / sh } else { y / sv })
        });
        let whole = flat_jpeg(w, h, [(1, 1); 3], |c, x, y| color(c, if w > h { x / 3 } else { y / 3 }));
        let (odd, whole) =
            (dct::decode(&odd, Limits::default()).unwrap(), dct::decode(&whole, Limits::default()).unwrap());
        assert_eq!((odd.width as usize, odd.height as usize, odd.components), (w, h, 3));
        assert_eq!(odd.data, whole.data, "{sampling:?}");
    }
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn damaged_stays_gray() {
    // Lo que no llega a leerse queda gris medio, en gris y en color.
    for kind in ["gray", "444"] {
        let (jpeg, w, h, comps, _) = pillow_jpeg(kind);
        let at = sos(&jpeg);
        let img = dct::decode(&jpeg[..at + (jpeg.len() - at) / 3], Limits::default()).expect("truncado");
        let row = (w * u32::from(comps)) as usize;
        assert_eq!(img.data.len(), row * h as usize);
        assert!(img.data[img.data.len() - row..].iter().all(|&v| v == 128), "{kind}");
        assert!(img.data[..usize::from(comps)].iter().any(|&v| v != 128), "{kind}");
    }
    // Un tramo perdido entre dos marcas de reinicio: se queda gris y los siguientes siguen en su sitio.
    let jpeg = photo("L", 64, 80, "quality=90, restart_marker_rows=1");
    let good = dct::decode(&jpeg, Limits::default()).unwrap();
    let mark = |n: u8| jpeg.windows(2).position(|w| w == [0xff, 0xd0 + n]).expect("RST");
    let lost = [&jpeg[..mark(2)], &jpeg[mark(3)..]].concat();
    let img = dct::decode(&lost, Limits::default()).unwrap();
    let rows = |a: usize, b: usize| a * 8 * 64..b * 8 * 64;
    assert_eq!(img.data[rows(0, 3)], good.data[rows(0, 3)]);
    assert!(img.data[rows(3, 4)].iter().all(|&v| v == 128));
    assert_eq!(img.data[rows(4, 10)], good.data[rows(4, 10)]);
    // Una marca repetida no cuenta: vale la siguiente.
    let twice = [&jpeg[..mark(2)], &jpeg[mark(1)..mark(2)], &jpeg[mark(2)..]].concat();
    let img = dct::decode(&twice, Limits::default()).unwrap();
    assert_eq!(img.data[rows(0, 2)], good.data[rows(0, 2)]);
    assert_eq!(img.data[rows(3, 10)], good.data[rows(3, 10)]);
}

/// Cada pasada recorre los bloques aunque no traiga nada: pasadas de sobra no cuestan más que el tope, y lo leído queda.
#[test]
fn empty_scans_are_capped() {
    let jpeg = flat_jpeg(800, 800, [(1, 1); 3], |c, x, y| [60, 200, 110][c] + ((x + y) % 5) as i32);
    let (at, end) = (sos(&jpeg), jpeg.len() - 2);
    let read = |scans: usize| {
        let data = [&jpeg[..end], &jpeg[at..at + 14].repeat(scans), &jpeg[end..]].concat();
        let (image, ns) = dct::decode_scaled_counted(&data, Limits::default(), 1);
        (image.unwrap().0.width, ns)
    };
    let (few, many) = (read(200), read(5000));
    assert!((few.0, many.0) == (800, 800) && many.1 < 2 * few.1, "{few:?} {many:?}");
    // Y de una imagen diminuta, lo que cuesta empezarlas.
    let jpeg = flat_jpeg(8, 8, [(1, 1); 3], |_, _, _| 90);
    let (at, end) = (sos(&jpeg), jpeg.len() - 2);
    let read = |scans: usize| {
        let data = [&jpeg[..end], &jpeg[at..at + 14].repeat(scans), &jpeg[end..]].concat();
        dct::decode_scaled_counted(&data, Limits::default(), 1).1
    };
    assert!(read(1000) - read(0) > 1000 * 400, "{} {}", read(1000), read(0));
}

/// Un JPEG que no sale también dice lo que ha costado.
#[test]
fn failures_are_counted() {
    let jpeg = flat_jpeg(800, 800, [(1, 1); 3], |_, _, _| 90);
    let small = Limits { max_bytes: 1000, ..Limits::default() };
    assert!(matches!(dct::decode_scaled_counted(&jpeg, small, 1), (Err(_), 1..)));
}

/// Hacer una tabla de Huffman cuesta mucho más que leerla: se cobran, y las de sobra no se hacen.
#[test]
fn tables_are_paid_and_capped() {
    let jpeg = flat_jpeg(16, 16, [(1, 1); 3], |_, _, _| 90);
    let tables = [vec![0], vec![1], vec![0; 16]].concat().repeat(1000);
    let segment = [&[0xff, 0xc4][..], &(tables.len() as u16 + 2).to_be_bytes(), &tables].concat();
    let read = |n: usize| {
        let data = [&jpeg[..2], &segment.repeat(n), &jpeg[2..]].concat();
        let (image, ns) = dct::decode_scaled_counted(&data, Limits::default(), 1);
        (image.is_ok(), ns)
    };
    let (few, many) = (read(1), read(70));
    assert!(few.0 && few.1 > 1_000_000 && !many.0 && many.1 > 65_000_000, "{few:?} {many:?}");
}
