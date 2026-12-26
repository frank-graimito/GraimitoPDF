//! Decodifica los flujos de un manifiesto (lo escribe `reales.py`) y deja las muestras en crudo.
//! Una línea por flujo en la salida: `ruta\tok ancho alto comps ms` o `ruta\tERR motivo`.
use gr_codecs::{Limits, ccitt, dct, jpx};
use std::time::Instant;

fn main() {
    let manifest = std::fs::read_to_string(std::env::args().nth(1).expect("manifiesto")).expect("leer");
    std::panic::set_hook(Box::new(|_| {}));
    // Con `MUTAR=n`, en vez de decodificar cada flujo se decodifican n copias estropeadas.
    let mutations: usize = std::env::var("MUTAR").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut state = 0x9e3779b97f4a7c15u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for line in manifest.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        let n = |i: usize| f[i].parse::<i64>().unwrap();
        let Ok(data) = std::fs::read(f[1]) else { continue };
        if data.is_empty() {
            continue;
        }
        let limits = Limits::default();
        let run = |data: &[u8], limits: Limits| match f[0] {
            "jpx" => jpx::decode_with(data, n(11) as usize, n(12) != 0, limits).map(|d| {
                // Con opacidad, intercalada tras el color: así la entrega Pillow.
                let n = d.image.components as usize;
                let i = d.image;
                match d.alpha {
                    Some(a) => {
                        let px = i.data.chunks(n).zip(a).flat_map(|(c, a)| c.iter().copied().chain([a])).collect();
                        (i.width, i.height, i.components + 1, px)
                    }
                    None => (i.width, i.height, i.components, i.data),
                }
            }),
            "dct" => dct::decode(data, Limits { color_transform: u8::try_from(n(10)).ok(), ..limits })
                .map(|i| (i.width, i.height, i.components, i.data)),
            _ => ccitt::decode(
                data,
                &ccitt::Params {
                    k: n(3) as i32,
                    columns: n(4) as u32,
                    rows: n(5) as u32,
                    end_of_line: n(6) != 0,
                    encoded_byte_align: n(7) != 0,
                    end_of_block: n(8) != 0,
                    black_is_1: n(9) != 0,
                    limits,
                },
            )
            .map(|b| (b.width, b.height, 1, b.data)),
        };
        if mutations > 0 {
            // Entrada hostil: el flujo real con bytes cambiados (la mitad de las veces, en la cabecera) y a
            // veces cortado. No se mira el resultado, solo que no haya pánico.
            let small = Limits { max_pixels: 1 << 22, max_bytes: 64 << 20, ..limits };
            for i in 0..mutations * usize::from(data.len() <= 1 << 17) {
                let mut bad = data.clone();
                for _ in 0..=next() % 6 {
                    let span = if next() % 2 == 0 { bad.len().min(256) } else { bad.len() };
                    let at = next() as usize % span.max(1);
                    bad[at] = if next() % 3 == 0 { 0xff } else { next() as u8 };
                }
                bad.truncate(if i % 7 == 0 { next() as usize % bad.len() } else { bad.len() });
                if std::panic::catch_unwind(|| run(&bad, small).is_ok()).is_err() {
                    println!("{}\tPÁNICO mutación {i}", f[1]);
                    std::fs::write(format!("{}.malo{i}", f[2]), &bad).expect("escribir");
                }
            }
            continue;
        }
        let t = Instant::now();
        let r = std::panic::catch_unwind(|| run(&data, limits));
        let ms = t.elapsed().as_secs_f64() * 1e3;
        match r {
            Ok(Ok((w, h, c, d))) => {
                std::fs::write(f[2], &d).expect("escribir");
                println!("{}\tok {w} {h} {c} {ms:.1}", f[1]);
            }
            Ok(Err(e)) => println!("{}\tERR {e:?}", f[1]),
            Err(_) => println!("{}\tPÁNICO", f[1]),
        }
    }
}
