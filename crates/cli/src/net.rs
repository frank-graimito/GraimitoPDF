//! Red de seguridad. Lo que cuesta una página se cuenta y se corta antes, y siempre en el mismo sitio (`gr_base::Budget`):
//! esto es para lo que se escape a esa cuenta, que acaba en un error y no en un cuelgue. Nunca cambia un dibujo.
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Lo que puede durar un paso y lo que puede llegar a ocupar el proceso. Un presupuesto entero son unos 15 s en un M1.
const SECONDS: u64 = 30;
const MEMORY: u64 = 4 << 30;

/// El paso en marcha: cuándo empezó, cómo se llama y su página.
static STEP: Mutex<Option<(Instant, &str, i64)>> = Mutex::new(None);

fn step() -> MutexGuard<'static, Option<(Instant, &'static str, i64)>> {
    STEP.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Empieza un paso.
pub fn begin(name: &'static str, n: i64) {
    *step() = Some((Instant::now(), name, n));
}

/// Acaba el que hubiera: desde aquí ya no se puede dar por perdido.
pub fn end() {
    *step() = None;
}

fn over(time: Duration, memory: u64) -> Option<&'static str> {
    if time.as_secs() >= SECONDS {
        Some("límite: tiempo")
    } else {
        (memory >= MEMORY).then_some("límite: memoria del proceso")
    }
}

/// Memoria del proceso. En macOS, su huella: lo residente no cuenta lo que el sistema ya ha comprimido.
#[cfg(target_os = "macos")]
fn memory() -> u64 {
    unsafe extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, usage: *mut [u64; 12]) -> i32;
    }
    let mut usage = [0; 12];
    // SAFETY: con la versión 0 se escribe un `rusage_info_v0`: 16 bytes de UUID y diez enteros de 64 bits.
    let ok = unsafe { proc_pid_rusage(std::process::id() as i32, 0, &mut usage) } == 0;
    if ok { usage[9] } else { 0 } // ri_phys_footprint
}

#[cfg(not(target_os = "macos"))]
fn memory() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find_map(|l| l.strip_prefix("VmRSS:"));
    line.and_then(|l| l.trim().strip_suffix(" kB")?.parse::<u64>().ok()).map_or(0, |kb| kb << 10)
}

/// Vigila hasta que acabe el proceso. `lost` avisa del paso que se ha perdido.
pub fn watch(lost: fn(&str, i64, &str)) {
    // Sin hilo no hay red, pero se puede leer igual.
    _ = std::thread::Builder::new().spawn(move || {
        gr_base::pool::awaited();
        loop {
            std::thread::sleep(Duration::from_millis(20));
            let now = step();
            if let Some((start, name, n)) = *now
                && let Some(why) = over(start.elapsed(), memory())
            {
                lost(name, n, why);
                std::process::exit(1);
            }
        }
    });
}

#[test]
fn limits() {
    let sane = memory();
    assert!(cfg!(not(any(target_os = "macos", target_os = "linux"))) || (1 << 16..MEMORY).contains(&sane), "{sane}");
    assert_eq!(over(Duration::from_secs(SECONDS - 1), sane), None);
    assert!(over(Duration::from_secs(SECONDS), sane).is_some() && over(Duration::ZERO, MEMORY).is_some());
}
