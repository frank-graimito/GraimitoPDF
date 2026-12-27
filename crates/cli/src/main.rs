//! Adaptador: `graimito FICHERO.pdf LADO_PX PREFIJO PAGINA [PAGINA...]` (protocolo de PDF Arena).
//!
//! Abre el PDF una vez y dibuja cada página pedida con el lado mayor a `LADO_PX`, en `PREFIJO_pN.ppm`. Por
//! la salida estándar va una línea JSON por paso, en cuanto termina; `s` es el tiempo de reloj del paso y
//! escribir el PPM queda fuera. Un fallo es una línea con `error` y salida distinta de 0, nunca una señal.
#[cfg(target_os = "macos")]
mod large;
mod net;

use gr_base::Error;
use gr_doc::Doc;
use gr_render::{Options, page_size, render};
use std::ffi::OsString;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Instant;

#[cfg(target_os = "macos")]
#[global_allocator]
static HEAP: large::Large = large::Large;

fn emit(line: &str) {
    let mut out = std::io::stdout().lock();
    // Si ya no escucha nadie, no hay a quién avisar.
    _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

fn json_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out + "\""
}

fn error(step: &str, n: i64, msg: &str) {
    let n = if n > 0 { format!(",\"n\":{n}") } else { String::new() };
    emit(&format!("{{\"paso\":\"{step}\"{n},\"error\":{}}}", json_str(msg)));
}

/// Tamaño en píxeles con el lado mayor a `side`.
fn fit(w: f64, h: f64, side: usize) -> (usize, usize) {
    let minor = |a: f64, b: f64| ((side as f64 * a / b + 0.5) as usize).max(1);
    if w >= h { (side, minor(h, w)) } else { (minor(w, h), side) }
}

/// Lo que devuelva `f`, con los pánicos convertidos en un error más.
fn guarded<T>(f: impl FnOnce() -> gr_base::Result<T>) -> Result<T, String> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r.map_err(|e| e.to_string()),
        Err(p) => {
            let why = p.downcast_ref::<&str>().copied().or(p.downcast_ref::<String>().map(String::as_str));
            Err(format!("error interno: {}", why.unwrap_or("pánico")))
        }
    }
}

fn number<T: std::str::FromStr>(arg: &OsString) -> Option<T> {
    arg.to_str()?.trim().parse().ok()
}

fn run(args: &[OsString]) -> i32 {
    emit(&format!(
        "{{\"paso\":\"motor\",\"nombre\":\"GraimitoPDF\",\"version\":{}}}",
        json_str(env!("CARGO_PKG_VERSION"))
    ));
    let Some(side) = number::<usize>(&args[2]).filter(|&s| s > 0) else {
        error("abrir", 0, "LADO_PX no es un tamaño válido");
        return 1;
    };
    gr_base::pool::awaited();
    net::watch(error);
    net::begin("abrir", 0);
    let t = Instant::now();
    let opened = guarded(|| Doc::open(&args[1]));
    net::end();
    let doc = match opened {
        Ok(doc) => doc,
        Err(e) => {
            error("abrir", 0, &e);
            return 1;
        }
    };
    let count = doc.page_count();
    emit(&format!("{{\"paso\":\"abrir\",\"s\":{:.6},\"paginas\":{count}}}", t.elapsed().as_secs_f64()));

    let mut failures = 0;
    for arg in &args[4..] {
        let n = number::<i64>(arg).unwrap_or(0);
        if n < 1 || n as u64 > count as u64 {
            error("pagina", n, "la página no existe");
            failures += 1;
            continue;
        }
        net::begin("pagina", n);
        let t = Instant::now();
        let drawn = guarded(|| {
            let page = doc.page(n as usize - 1)?;
            let (wpt, hpt) = page_size(&page);
            if !(wpt > 0.0 && hpt > 0.0 && wpt.is_finite() && hpt.is_finite()) {
                return Err(Error::Syntax("tamaño de página"));
            }
            let (w, h) = fit(wpt, hpt, side);
            Ok((wpt, hpt, w, h, render(&doc, &page, w, h, &Options::default())?))
        });
        let s = t.elapsed().as_secs_f64();
        net::end();
        match drawn {
            Ok((wpt, hpt, w, h, rgb)) => {
                emit(&format!(
                    "{{\"paso\":\"pagina\",\"n\":{n},\"s\":{s:.6},\"pt\":[{wpt:.3},{hpt:.3}],\"px\":[{w},{h}]}}"
                ));
                let mut path = args[3].clone();
                path.push(format!("_p{n}.ppm"));
                let written = std::fs::File::create(&path).and_then(|mut f| {
                    f.write_all(format!("P6\n{w} {h}\n255\n").as_bytes()).and_then(|()| f.write_all(&rgb))
                });
                if let Err(e) = written {
                    eprintln!("graimito: no se pudo escribir {}: {e}", path.to_string_lossy());
                    failures += 1;
                }
            }
            Err(e) => {
                error("pagina", n, &e);
                failures += 1;
            }
        }
    }
    // Desmontar un documento de un millón de páginas no le sirve a nadie: el proceso acaba aquí.
    std::mem::forget(doc);
    (failures > 0) as i32
}

#[cfg(test)]
#[test]
fn fit_rounds_the_minor_side() {
    assert_eq!(fit(612.0, 792.0, 1000), (773, 1000));
    assert_eq!(fit(792.0, 612.0, 1000), (1000, 773));
    assert_eq!(fit(300.0, 100.0, 50), (50, 17)); // 16,67 sube
    assert_eq!(fit(1.0, 1e9, 100), (1, 100)); // nunca 0
    assert_eq!(json_str("a\"b\\\n"), r#""a\"b\\\u000a""#);
}

fn main() {
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.len() < 5 {
        eprintln!("uso: graimito FICHERO LADO_PX PREFIJO PAGINA [PAGINA...]");
        std::process::exit(2);
    }
    std::process::exit(run(&args));
}
