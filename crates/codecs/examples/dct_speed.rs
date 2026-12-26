//! Mide el caudal de `dct::decode_scaled` sobre un JPEG 4:2:0 generado al vuelo, o sobre el fichero que se le
//! diga: `dct_speed [FICHERO [REDUCCIÓN [VECES]]]`.
use gr_codecs::{Limits, dct};
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Instant;

fn generated() -> Vec<u8> {
    let py = std::env::var("GRAIMITO_PY").unwrap_or_else(|_| "python3".into());
    let mut child = Command::new(py)
        .args([
            "-c",
            r#"
from PIL import Image
import io, sys
im = Image.new("RGB", (1280, 720))
px = im.load()
for y in range(720):
    for x in range(1280):
        px[x, y] = ((x * 3) & 255, (y * 5) & 255, ((x + y) * 7) & 255)
buf = io.BytesIO(); im.save(buf, format="JPEG", quality=85, subsampling=2)
sys.stdout.buffer.write(buf.getvalue())
"#,
        ])
        .stdout(Stdio::piped())
        .spawn()
        .expect("python");
    let mut jpeg = Vec::new();
    std::io::Read::read_to_end(&mut child.stdout.take().unwrap(), &mut jpeg).unwrap();
    assert!(child.wait().unwrap().success());
    jpeg
}

fn main() {
    let arg = |i: usize| std::env::args().nth(i);
    let jpeg = arg(1).map_or_else(generated, |path| std::fs::read(path).expect("fichero"));
    let shrink = arg(2).and_then(|s| s.parse().ok()).unwrap_or(1);
    let limits = Limits::default();
    let (img, _) = dct::decode_scaled(&jpeg, limits, shrink).expect("decode");
    let raw = (img.width as u64) * (img.height as u64) * (img.components as u64);
    for _ in 0..3 {
        let _ = dct::decode_scaled(&jpeg, limits, shrink).unwrap();
    }
    let n = arg(3).and_then(|s| s.parse().ok()).unwrap_or(20u32);
    let t0 = Instant::now();
    for _ in 0..n {
        let _ = dct::decode_scaled(&jpeg, limits, shrink).unwrap();
    }
    let secs = t0.elapsed().as_secs_f64();
    let mb = (raw as f64 * n as f64) / (1024.0 * 1024.0);
    let jpeg_mb = (jpeg.len() as f64 * n as f64) / (1024.0 * 1024.0);
    println!(
        "dct {}x{}x{} jpeg {} B  {:.1} MB/s salida  {:.1} MB/s entrada  {:.2} ms/imagen",
        img.width,
        img.height,
        img.components,
        jpeg.len(),
        mb / secs,
        jpeg_mb / secs,
        secs * 1000.0 / n as f64
    );
    let _ = std::io::stdout().flush();
}
