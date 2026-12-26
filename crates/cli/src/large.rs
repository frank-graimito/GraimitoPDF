//! Los bloques grandes, directos del sistema y de vuelta a él al soltarlos. El `malloc` de macOS se los queda: siguen
//! contando como memoria del proceso (`madvise` no lo cambia), y un contenido gigante dejaba así más de 100 MB muertos.
//! En Linux ya lo hace glibc.
use std::alloc::{GlobalAlloc, Layout, System};

/// Bytes desde los que un bloque es grande. Estrenar memoria cuesta un fallo por página, así que lo que se pide en cada
/// página corriente (su imagen de 1000 px, las capas de una banda) se queda por debajo y lo reutiliza `malloc`.
const LARGE: usize = 4 << 20;
/// `mmap` da páginas enteras: no hay que pedirle más alineación.
const PAGE: usize = 4096;

pub struct Large;

unsafe extern "C" {
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    fn munmap(addr: *mut u8, len: usize) -> i32;
    fn vm_copy(task: u32, from: usize, len: usize, to: usize) -> i32;
    static mach_task_self_: u32;
    static vm_page_size: usize;
}

fn large(l: &Layout) -> bool {
    l.size() >= LARGE && l.align() <= PAGE
}

// SAFETY, también de lo de dentro: cada bloque vuelve por donde vino, porque eso solo depende de su `Layout`, que es el mismo al pedirlo y al
// soltarlo. Lo pequeño es de `System`; lo grande, una proyección propia de al menos `size` bytes, a cero.
unsafe impl GlobalAlloc for Large {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if !large(&l) {
            return unsafe { System.alloc(l) };
        }
        // Lectura y escritura (3), MAP_PRIVATE | MAP_ANON (0x1002).
        let p = unsafe { mmap(std::ptr::null_mut(), l.size(), 3, 0x1002, -1, 0) };
        if p as isize == -1 { std::ptr::null_mut() } else { p }
    }

    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        if large(&l) { unsafe { self.alloc(l) } } else { unsafe { System.alloc_zeroed(l) } }
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if large(&l) {
            unsafe { munmap(p, l.size()) };
        } else {
            unsafe { System.dealloc(p, l) }
        }
    }

    unsafe fn realloc(&self, p: *mut u8, l: Layout, size: usize) -> *mut u8 {
        // SAFETY: quien llama garantiza que `size` vale con esta alineación.
        let new = unsafe { Layout::from_size_align_unchecked(size, l.align()) };
        if !large(&l) && !large(&new) {
            return unsafe { System.realloc(p, l, size) };
        }
        let q = unsafe { self.alloc(new) };
        if !q.is_null() {
            unsafe {
                // Entre dos proyecciones se comparten las páginas: ni se copian ni están nunca las dos en memoria.
                let len = size.min(l.size());
                let pages = len.next_multiple_of(vm_page_size);
                if !(large(&l) && large(&new) && vm_copy(mach_task_self_, p as usize, pages, q as usize) == 0) {
                    std::ptr::copy_nonoverlapping(p, q, len);
                }
                self.dealloc(p, l);
            }
        }
        q
    }
}

#[test]
fn blocks_survive_growing_and_shrinking() {
    let mut v: Vec<u64> = Vec::new();
    (0..3 << 20).for_each(|i| v.push(i)); // de 64 bytes a 32 MB: por debajo del umbral, a través de él y por encima
    for n in [3 << 20, (1 << 20) + 1, 600_000, 1000] {
        v.truncate(n);
        v.shrink_to_fit();
        assert!(v.len() == n && v.iter().zip(0..).all(|(&a, b)| a == b));
    }
    v.resize(2 << 20, 7);
    assert!(v[..1000].iter().zip(0..).all(|(&a, b)| a == b) && v[1000..].iter().all(|&a| a == 7));
    assert!(vec![0u8; 9 << 20].iter().all(|&b| b == 0));
}
