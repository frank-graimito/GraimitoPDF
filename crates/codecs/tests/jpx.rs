use gr_codecs::Limits;
use gr_codecs::jpx;
use std::process::Command;

fn py() -> Command {
    Command::new(std::env::var("GRAIMITO_PY").unwrap_or_else(|_| "python3".into()))
}

fn pillow_jpx(kind: &str) -> (Vec<u8>, u32, u32, u8, Vec<u8>) {
    let script = r#"
import io, sys
from PIL import Image
kind = sys.argv[1]
w, h = 32, 24
if kind == "gray":
    im = Image.new("L", (w, h))
    px = im.load()
    for y in range(h):
        for x in range(w):
            px[x, y] = (x * 7 + y * 13) & 255
    buf = io.BytesIO(); im.save(buf, format="JPEG2000", irreversible=False)
    raw = im.tobytes(); comps = 1
elif kind == "rgb":
    im = Image.new("RGB", (w, h))
    px = im.load()
    for y in range(h):
        for x in range(w):
            px[x, y] = ((x * 9) & 255, (y * 11) & 255, ((x + y) * 5) & 255)
    buf = io.BytesIO(); im.save(buf, format="JPEG2000", irreversible=False)
    raw = im.tobytes(); comps = 3
elif kind == "gray_lossy":
    im = Image.new("L", (w, h))
    px = im.load()
    for y in range(h):
        for x in range(w):
            px[x, y] = (x * 7 + y * 13) & 255
    buf = io.BytesIO(); im.save(buf, format="JPEG2000", irreversible=True, quality_mode="rates", quality_layers=[20])
    ref = Image.open(io.BytesIO(buf.getvalue())).convert("L")
    raw = ref.tobytes(); comps = 1
    data = buf.getvalue()
    sys.stdout.buffer.write(bytes([comps, w & 255, w >> 8, h & 255, h >> 8]))
    sys.stdout.buffer.write(len(data).to_bytes(4, "little")); sys.stdout.buffer.write(data)
    sys.stdout.buffer.write(raw)
    raise SystemExit
elif kind == "lossy":
    im = Image.new("RGB", (w, h))
    px = im.load()
    for y in range(h):
        for x in range(w):
            px[x, y] = ((x * 8) & 255, (y * 6) & 255, 90)
    buf = io.BytesIO(); im.save(buf, format="JPEG2000", irreversible=True, quality_mode="rates", quality_layers=[20])
    ref = Image.open(io.BytesIO(buf.getvalue())).convert("RGB")
    raw = ref.tobytes(); comps = 3
    data = buf.getvalue()
    sys.stdout.buffer.write(bytes([comps, w & 255, w >> 8, h & 255, h >> 8]))
    sys.stdout.buffer.write(len(data).to_bytes(4, "little")); sys.stdout.buffer.write(data)
    sys.stdout.buffer.write(raw)
    raise SystemExit
elif kind == "j2k":
    im = Image.new("L", (w, h))
    px = im.load()
    for y in range(h):
        for x in range(w):
            px[x, y] = (x * 3 + y * 5) & 255
    buf = io.BytesIO(); im.save(buf, format="JPEG2000", irreversible=False, no_jp2=True)
    raw = im.tobytes(); comps = 1
elif kind == "rgba":
    im = Image.new("RGBA", (w, h))
    px = im.load()
    for y in range(h):
        for x in range(w):
            px[x, y] = ((x * 4) & 255, (y * 8) & 255, 40, 200 if x > 8 else 30)
    buf = io.BytesIO(); im.save(buf, format="JPEG2000", irreversible=False)
    ref = Image.open(io.BytesIO(buf.getvalue())).convert("RGBA")
    raw = ref.tobytes(); comps = 4
    data = buf.getvalue()
    sys.stdout.buffer.write(bytes([comps, w & 255, w >> 8, h & 255, h >> 8]))
    sys.stdout.buffer.write(len(data).to_bytes(4, "little")); sys.stdout.buffer.write(data)
    sys.stdout.buffer.write(raw)
    raise SystemExit
elif kind.startswith("opt:"):
    # Lo que un fichero real trae y el guardado por defecto no: teselas, capas, precintos, otros órdenes.
    import random
    random.seed(7); w, h = 75, 61
    im = Image.new("RGB", (w, h)); px = im.load()
    for y in range(h):
        for x in range(w):
            px[x, y] = ((x * 9 + random.randrange(32)) & 255, (y * 11) & 255, ((x + y) * 5 + random.randrange(8)) & 255)
    buf = io.BytesIO(); im.save(buf, format="JPEG2000", **eval(kind[4:]))
    comps = 3
else:
    raise SystemExit("kind")
data = buf.getvalue()
ref = Image.open(io.BytesIO(data))
raw = ref.tobytes()
sys.stdout.buffer.write(bytes([comps, w & 255, w >> 8, h & 255, h >> 8]))
sys.stdout.buffer.write(len(data).to_bytes(4, "little")); sys.stdout.buffer.write(data)
sys.stdout.buffer.write(raw)
"#;
    let out = py().arg("-c").arg(script).arg(kind).output().expect("python");
    assert!(out.status.success(), "pillow {} {}", kind, String::from_utf8_lossy(&out.stderr));
    let b = out.stdout;
    let comps = b[0];
    let w = u16::from_le_bytes([b[1], b[2]]) as u32;
    let h = u16::from_le_bytes([b[3], b[4]]) as u32;
    let n = u32::from_le_bytes(b[5..9].try_into().unwrap()) as usize;
    let data = b[9..9 + n].to_vec();
    let raw = b[9 + n..].to_vec();
    (data, w, h, comps, raw)
}

fn max_diff(a: &[u8], b: &[u8]) -> u8 {
    a.iter().zip(b.iter()).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn pillow_gray_lossless() {
    let (data, w, h, comps, raw) = pillow_jpx("gray");
    let img = jpx::decode(&data, Limits::default()).expect("decode gray");
    assert_eq!((img.width, img.height, img.components), (w, h, comps));
    assert_eq!(img.data.len(), raw.len());
    let d = max_diff(&img.data, &raw);
    assert_eq!(d, 0, "gray maxdiff {d}");
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn pillow_rgb_lossless() {
    let (data, w, h, comps, raw) = pillow_jpx("rgb");
    let img = jpx::decode(&data, Limits::default()).expect("decode rgb");
    assert_eq!((img.width, img.height, img.components), (w, h, comps));
    let d = max_diff(&img.data, &raw);
    assert_eq!(d, 0, "rgb maxdiff {d}");
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn pillow_gray_lossy() {
    let (data, w, h, comps, raw) = pillow_jpx("gray_lossy");
    let img = jpx::decode(&data, Limits::default()).expect("decode gray lossy");
    assert_eq!((img.width, img.height, img.components), (w, h, comps));
    let d = max_diff(&img.data, &raw);
    assert!(d <= 2, "gray lossy maxdiff {d}");
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn pillow_rgb_lossy() {
    let (data, w, h, comps, raw) = pillow_jpx("lossy");
    let img = jpx::decode(&data, Limits::default()).expect("decode lossy");
    assert_eq!((img.width, img.height, img.components), (w, h, comps));
    let d = max_diff(&img.data, &raw);
    assert!(d <= 1, "lossy maxdiff {d}");
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn pillow_rgba_lossless() {
    let (data, w, h, comps, raw) = pillow_jpx("rgba");
    // El color va por un lado y la opacidad por otro: el PDF decide con /SMaskInData si la usa.
    let d = jpx::decode_with(&data, 3, false, Limits::default()).expect("decode rgba");
    assert_eq!((d.image.width, d.image.height, d.image.components, comps), (w, h, 3, 4));
    let alpha = d.alpha.expect("alfa");
    let both: Vec<u8> = d.image.data.chunks(3).zip(&alpha).flat_map(|(c, &a)| [c[0], c[1], c[2], a]).collect();
    assert_eq!(both, raw);
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn pillow_variants() {
    let layers = "'quality_mode': 'rates', 'quality_layers': [40, 10, 1]";
    for opt in [
        format!("{{'irreversible': False, 'tile_size': (32, 32), 'progression': 'RPCL', {layers}}}"),
        format!("{{'irreversible': False, 'codeblock_size': (16, 16), 'precinct_size': (32, 32), 'progression': 'PCRL', {layers}}}"),
        format!("{{'irreversible': False, 'num_resolutions': 3, 'progression': 'CPRL', 'tile_size': (40, 24), {layers}}}"),
        "{'irreversible': True, 'tile_size': (32, 32), 'progression': 'RLCP', 'quality_mode': 'rates', 'quality_layers': [30, 6]}".into(),
        "{'irreversible': True, 'mct': 0, 'num_resolutions': 2, 'quality_mode': 'rates', 'quality_layers': [8]}".into(),
    ] {
        let (data, w, h, comps, raw) = pillow_jpx(&format!("opt:{opt}"));
        let img = jpx::decode(&data, Limits::default()).unwrap_or_else(|e| panic!("{opt}: {e}"));
        assert_eq!((img.width, img.height, img.components), (w, h, comps), "{opt}");
        let d = max_diff(&img.data, &raw);
        assert!(d <= u8::from(opt.contains("True")), "{opt}: maxdiff {d}");
    }
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn pillow_raw_j2k() {
    let (data, w, h, comps, raw) = pillow_jpx("j2k");
    assert!(data.starts_with(&[0xFF, 0x4F]));
    let img = jpx::decode(&data, Limits::default()).expect("decode j2k");
    assert_eq!((img.width, img.height, img.components), (w, h, comps));
    let d = max_diff(&img.data, &raw);
    assert_eq!(d, 0, "j2k maxdiff {d}");
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn limits_and_empty() {
    assert!(jpx::decode(&[], Limits::default()).is_err());
    assert!(jpx::decode(&[0xFF, 0x4F], Limits::default()).is_err());
    let (data, w, h, _, _) = pillow_jpx("gray");
    let tight = Limits { max_pixels: 4, max_bytes: 64, color_transform: None, nested: false, spare: false };
    assert!(jpx::decode(&data, tight).is_err());
    let _ = (w, h);
}

#[test]
#[ignore = "requiere Python con Pillow (GRAIMITO_PY)"]
fn mutations() {
    let (seed, _, _, _, _) = pillow_jpx("gray");
    let mut state = 0x9e3779b97f4a7c15u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let limits = Limits { max_pixels: 1 << 16, max_bytes: 1 << 20, color_transform: None, nested: false, spare: false };
    for i in 0..20_000 {
        let mut data = if i % 3 == 0 { seed.clone() } else { vec![0u8; (next() as usize % 80) + 1] };
        for _ in 0..=(next() as usize % 10) {
            if !data.is_empty() {
                let at = next() as usize % data.len();
                data[at] ^= next() as u8;
            }
        }
        if i % 5 == 0 && !data.is_empty() {
            data.truncate(next() as usize % data.len());
        }
        let _ = jpx::decode(&data, limits);
    }
}

/// `tiles` teselas en fila, vacías, de `side` × `side` y con precintos de 1 px: cientos de bytes por píxel sin traer datos.
fn precincts(tiles: u32, side: u32) -> Vec<u8> {
    let mut d = vec![0xFF, 0x4F, 0xFF, 0x51, 0, 41, 0, 0];
    [tiles * side, side, 0, 0, side, side, 0, 0].iter().for_each(|v| d.extend(v.to_be_bytes()));
    d.extend([0, 1, 7, 1, 1]);
    d.extend([0xFF, 0x52, 0, 13, 1, 0, 0, 1, 0, 0, 4, 4, 0, 1, 0]);
    d.extend([0xFF, 0x5C, 0, 4, 0x40, 64]);
    for t in 0..tiles {
        d.extend([0xFF, 0x90, 0, 10, 0, t as u8, 0, 0, 0, 14, 0, 1, 0xFF, 0x93]);
    }
    d.extend([0xFF, 0xD9]);
    d
}

/// Lo que ocupan las imágenes o las teselas que se leen a la vez no pasa de lo que se permite a una: a la que no cabe en su
/// parte se le dice, y sola sale como siempre.
#[test]
fn memory_is_shared_between_threads() {
    let threads = gr_base::pool::threads() as u64;
    let limits = Limits { max_bytes: 12 * 200 * 200 * 2, ..Limits::default() };
    let small = precincts(1, 200);
    assert!(jpx::decode(&small, limits).is_ok());
    let nested = jpx::decode(&small, Limits { nested: true, ..limits });
    assert_eq!(matches!(nested, Err(gr_base::Error::Limit(_))), threads > 2, "{nested:?}");
    // Una tesela con más precintos de los que le tocan con todos los hilos ocupados.
    let side = ((1 << 21) as f64 / threads as f64).sqrt() as u32 + 1;
    let one = precincts(1, side.min(1448));
    let nested = jpx::decode(&one, Limits { nested: true, ..Limits::default() });
    assert_eq!(matches!(nested, Err(gr_base::Error::Limit(_))), threads > 1);
    let tiles = threads.max(2) as u32;
    let all = jpx::decode(&precincts(tiles, side.min(1448)), Limits::default()).unwrap();
    assert!(all.width == tiles * side.min(1448) && all.data.iter().all(|&v| v == 128));
    // Con hilos libres se reparten las teselas: sale y cuesta lo mismo.
    let read = |spare| {
        let limits = Limits { nested: true, spare, ..Limits::default() };
        let (image, ns) = jpx::decode_counted(&precincts(2 * tiles, 64), 0, false, limits);
        (image.unwrap().image.data, ns)
    };
    assert!(read(true) == read(false));
}

/// Los precintos de todas las teselas tienen un tope, y no solo los de cada una; lo leído se cuenta aunque no salga nada.
#[test]
fn precincts_are_capped_over_all_tiles() {
    assert!(jpx::decode(&precincts(8, 724), Limits::default()).is_ok());
    let (image, ns) = jpx::decode_counted(&precincts(64, 724), 0, false, Limits::default());
    assert!(matches!(image, Err(gr_base::Error::Limit(_))) && ns > 0, "{ns}");
}

/// Una imagen de `side` × `side` con bloques de 4 × 4 y 65.535 capas, `cod` veces ese COD, y `data` detrás.
fn layered(comps: u8, side: u32, cod: usize, data: &[u8]) -> Vec<u8> {
    row_of_tiles(1, comps, side, cod, data)
}

/// Lo mismo con `tiles` teselas en fila como esa, y solo la primera trae `data`.
fn row_of_tiles(tiles: u32, comps: u8, side: u32, cod: usize, data: &[u8]) -> Vec<u8> {
    let mut d = vec![0xFF, 0x4F, 0xFF, 0x51, 0, 38 + 3 * comps, 0, 0];
    [tiles * side, side, 0, 0, side, side, 0, 0].iter().for_each(|v| d.extend(v.to_be_bytes()));
    d.extend([0, comps]);
    d.extend([7, 1, 1].repeat(comps as usize));
    d.extend([0xFF, 0x52, 0, 13, 1, 0, 0xFF, 0xFF, 0, 0, 0, 0, 0, 1, 0xFF].repeat(cod));
    d.extend([0xFF, 0x5C, 0, 4, 0x40, 64]);
    for i in (1..tiles).rev() {
        d.extend([0xFF, 0x90, 0, 10, (i >> 8) as u8, i as u8, 0, 0, 0, 14, 0, 1, 0xFF, 0x93]);
    }
    d.extend([0xFF, 0x90, 0, 10, 0, 0, 0, 0, 0, 0, 0, 1, 0xFF, 0x93]);
    d.extend(data);
    d
}

/// Con un byte se dice de un millón de bloques que no traen nada, y así en cada capa: se paga por bloque.
#[test]
fn packet_headers_are_paid_by_block() {
    let read = |data: &[u8]| jpx::decode_counted(&layered(1, 512, 1, data), 0, false, Limits::default());
    let ((none, before), (some, after)) = (read(&[]), read(&[0xAA; 200]));
    assert!(none.is_ok() && some.is_ok() && after - before > 20 * 128 * 128 * 20, "{before} {after}");
}

/// Cada COD copia lo suyo en todos los componentes: se paga, y con un cuarto de millón ya no es una imagen.
#[test]
fn header_segments_are_paid_and_capped() {
    let read = |n: usize| {
        let (image, ns) = jpx::decode_counted(&layered(3, 8, n, &[]), 0, false, Limits::default());
        (image.is_ok(), ns)
    };
    let (few, many) = (read(1000), read((1 << 18) + 1));
    assert!(few.0 && few.1 > 1000 * 3 * 40 && !many.0, "{few:?} {many:?}");
}

/// Leer cabeceras tiene un tope entre todas las teselas, que pueden ir de una en una, y no solo en cada una: 8 segundos
/// repartidos entre cien son 80 ms.
#[test]
fn packet_headers_are_capped_over_all_tiles() {
    let data = row_of_tiles(100, 1, 256, 1, &[0xAA; 4000]);
    let (image, ns) = jpx::decode_counted(&data, 0, false, Limits::default());
    assert!(image.is_ok() && (80_000_000..200_000_000).contains(&ns), "{ns} {:?}", image.err());
}
