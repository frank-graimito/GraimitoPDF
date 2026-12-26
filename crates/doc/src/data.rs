//! Bytes del fichero. Se proyecta en memoria: abrir 2 GB no lee 2 GB, y un flujo es un trozo sin copiar.
use std::ops::Deref;

/// Con cuánta antelación se avisa de lo que se va a leer.
#[cfg(target_os = "macos")]
const AHEAD: usize = 24 << 20;

pub(crate) enum Data {
    Owned(Vec<u8>),
    #[cfg(unix)]
    /// Además del trozo proyectado, el fichero: leer con `pread` no deja las páginas en la memoria del proceso.
    Map(*const u8, usize, std::fs::File),
}

// SAFETY: la proyección es de solo lectura y vive hasta `drop`; compartirla entre hilos es leer memoria inmutable.
unsafe impl Send for Data {}
unsafe impl Sync for Data {}

#[cfg(unix)]
unsafe extern "C" {
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    fn munmap(addr: *mut u8, len: usize) -> i32;
}

/// Pide al sistema que vaya leyendo `len` bytes desde `at`: así `pread` los encuentra ya en memoria. Los accesos
/// salteados de varios hilos despistan a la lectura anticipada de macOS; Linux no lo necesita.
#[cfg(target_os = "macos")]
fn advise(file: &std::fs::File, at: usize, len: usize) {
    use std::os::fd::AsRawFd;
    #[repr(C)]
    struct Radvisory {
        offset: i64,
        count: i32,
    }
    unsafe extern "C" {
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    }
    let (Ok(offset), Ok(count)) = (i64::try_from(at), i32::try_from(len)) else { return };
    // SAFETY: F_RDADVISE (44) solo lee la estructura, que vive durante la llamada, y no toca memoria del proceso.
    // Es un consejo: si falla, no pasa nada.
    unsafe { fcntl(file.as_raw_fd(), 44, &Radvisory { offset, count }) };
}

impl Data {
    pub(crate) fn open(path: &std::path::Path) -> std::io::Result<Data> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let file = std::fs::File::open(path)?;
            let len = usize::try_from(file.metadata()?.len()).unwrap_or(usize::MAX);
            if len > 0 {
                // SAFETY: proyección nueva, privada y de solo lectura (PROT_READ = 1, MAP_PRIVATE = 2) de un
                // descriptor abierto; no toca memoria existente.
                let p = unsafe { mmap(std::ptr::null_mut(), len, 1, 2, file.as_raw_fd(), 0) };
                if p as isize != -1 {
                    return Ok(Data::Map(p, len, file));
                }
            }
        }
        std::fs::read(path).map(Data::Owned) // sin mmap (o fichero vacío, o una tubería): lectura corriente
    }

    /// Copia los bytes desde `at` sin pasar por la proyección, si se puede. Lo que caiga fuera queda como estaba.
    pub(crate) fn copy(&self, at: usize, out: &mut [u8]) {
        #[cfg(unix)]
        if let Data::Map(_, _, file) = self {
            use std::os::unix::fs::FileExt;
            #[cfg(target_os = "macos")]
            advise(file, at.saturating_add(AHEAD), out.len());
            if file.read_exact_at(out, at as u64).is_ok() {
                return;
            }
        }
        let from = self.get(at..).unwrap_or(&[]);
        let n = from.len().min(out.len());
        out[..n].copy_from_slice(&from[..n]);
    }
}

impl Deref for Data {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Data::Owned(v) => v,
            // SAFETY: `p` apunta a `len` bytes proyectados y legibles hasta `drop`. Si otro proceso recorta el
            // fichero mientras tanto, leer daría SIGBUS: la arena no lo hace y no hay forma portable de evitarlo.
            #[cfg(unix)]
            Data::Map(p, len, _) => unsafe { std::slice::from_raw_parts(*p, *len) },
        }
    }
}

impl Drop for Data {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Data::Map(p, len, _) = &*self {
            // SAFETY: es la proyección que creó `open`, y nadie conserva referencias: se está soltando.
            unsafe { munmap(*p as *mut u8, *len) };
        }
    }
}

/// `copy` da lo mismo que la proyección, también cuando `pread` no llega: más allá del final y con un descriptor
/// del que no se puede leer.
#[test]
fn copy_matches_map() {
    let path = std::env::temp_dir().join(format!("graimito-copy-{}", std::process::id()));
    let bytes: Vec<u8> = (0..100_000u32).map(|i| (i * 7 / 3) as u8).collect();
    std::fs::write(&path, &bytes).unwrap();
    let mut data = Data::open(&path).unwrap();
    for broken in [false, true] {
        #[cfg(unix)]
        if let Data::Map(_, _, file) = &mut data
            && broken
        {
            *file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        }
        for (at, n) in [(0, 100_000), (16_385, 3), (99_990, 10), (99_990, 50), (100_000, 5), (usize::MAX, 5)] {
            let mut out = vec![9; n];
            data.copy(at, &mut out);
            let from = bytes.get(at..).unwrap_or(&[]);
            let k = from.len().min(n);
            assert!(out[..k] == from[..k], "{at} {n} {broken}");
        }
    }
    std::fs::remove_file(&path).unwrap();
}
