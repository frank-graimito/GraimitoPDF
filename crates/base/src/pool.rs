//! Hilos persistentes. Crear hilos por página costaría una parte visible de los 2 ms de un desplazamiento.
use std::any::Any;
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};

type Task = dyn Fn(usize) + Sync;

struct Job {
    // Válido mientras `run` no vuelva: `run` espera a que `active` sea 0 antes de salir.
    f: *const Task,
    next: AtomicUsize,
    n: usize,
    panic: Mutex<Option<Box<dyn Any + Send>>>,
}

// SAFETY: `f` apunta a un `dyn Fn + Sync`, que se puede llamar desde varios hilos a la vez.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

#[derive(Default)]
struct Slot {
    job: Option<Arc<Job>>,
    epoch: u64,
    active: usize,
}

struct Pool {
    slot: Mutex<Slot>,
    wake: Condvar,
    idle: Condvar,
    busy: Mutex<()>,
}

thread_local!(static INSIDE: Cell<bool> = const { Cell::new(false) });

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Hilos que trabajan a la vez, contando el que llama. `GRAIMITO_THREADS` lo fija en las pruebas.
pub fn threads() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("GRAIMITO_THREADS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
            .clamp(1, 64)
    })
}

fn pool() -> &'static Pool {
    static P: OnceLock<&'static Pool> = OnceLock::new();
    P.get_or_init(|| {
        let p: &'static Pool = Box::leak(Box::new(Pool {
            slot: Mutex::default(),
            wake: Condvar::new(),
            idle: Condvar::new(),
            busy: Mutex::new(()),
        }));
        for i in 1..threads() {
            // Si el sistema no da más hilos se trabaja con los que haya.
            let _ = std::thread::Builder::new().name(format!("gr{i}")).stack_size(8 << 20).spawn(move || worker(p));
        }
        p
    })
}

fn worker(p: &'static Pool) {
    INSIDE.set(true);
    let mut seen = 0;
    loop {
        let job = {
            let mut s = lock(&p.slot);
            loop {
                if s.epoch != seen {
                    seen = s.epoch;
                    if let Some(j) = s.job.clone() {
                        s.active += 1;
                        break j;
                    }
                }
                s = p.wake.wait(s).unwrap_or_else(PoisonError::into_inner);
            }
        };
        drain(&job);
        let mut s = lock(&p.slot);
        s.active -= 1;
        if s.active == 0 {
            p.idle.notify_all();
        }
    }
}

fn drain(job: &Job) {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        loop {
            let i = job.next.fetch_add(1, Relaxed);
            if i >= job.n {
                break;
            }
            // SAFETY: ver `Job::f`.
            unsafe { (*job.f)(i) };
        }
    }));
    if let Err(e) = r {
        job.next.store(job.n, Relaxed); // nadie empieza tareas nuevas
        lock(&job.panic).get_or_insert(e);
    }
}

/// Ejecuta `f(0..n)` repartido entre los hilos y vuelve cuando han acabado todos. El reparto es dinámico:
/// `f` no puede depender del orden. Anidado, o si otro hilo ya está usando los trabajadores, se ejecuta
/// en serie. Un pánico de `f` se propaga a quien llama, ya sin nadie trabajando.
pub fn run(n: usize, f: impl Fn(usize) + Sync) {
    if n == 0 {
        return;
    }
    let guard = if n == 1 || threads() == 1 || INSIDE.get() { None } else { pool().busy.try_lock().ok() };
    let Some(_guard) = guard else {
        (0..n).for_each(f);
        return;
    };
    let p = pool();
    let job = Arc::new(Job {
        // SAFETY: solo se borra la duración; `f` sigue vivo hasta que `active` llega a 0, más abajo.
        f: unsafe { std::mem::transmute::<*const (dyn Fn(usize) + Sync + '_), *const Task>(&f) },
        next: AtomicUsize::new(0),
        n,
        panic: Mutex::new(None),
    });
    {
        let mut s = lock(&p.slot);
        s.job = Some(job.clone());
        s.epoch += 1;
    }
    p.wake.notify_all();
    INSIDE.set(true);
    drain(&job);
    INSIDE.set(false);
    let mut s = lock(&p.slot);
    s.job = None; // desde aquí no se apunta nadie más
    while s.active > 0 {
        s = p.idle.wait(s).unwrap_or_else(PoisonError::into_inner);
    }
    drop(s);
    let e = lock(&job.panic).take();
    if let Some(e) = e {
        drop(_guard);
        std::panic::resume_unwind(e);
    }
}

/// Como `run`, guardando los resultados en orden.
pub fn map<T: Send>(n: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let out: Vec<Mutex<Option<T>>> = (0..n).map(|_| Mutex::new(None)).collect();
    run(n, |i| *lock(&out[i]) = Some(f(i)));
    out.into_iter().filter_map(|m| m.into_inner().unwrap_or_else(PoisonError::into_inner)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_task_once_and_in_order() {
        for n in [0, 1, 2, 7, 1000] {
            assert_eq!(map(n, |i| i * i), (0..n).map(|i| i * i).collect::<Vec<_>>());
        }
        for _ in 0..2000 {
            let c = AtomicUsize::new(0);
            run(16, |i| {
                c.fetch_add(i, Relaxed);
            });
            assert_eq!(c.into_inner(), 120);
        }
    }

    #[test]
    fn nested_concurrent_and_panicking() {
        assert_eq!(map(8, |i| map(8, |j| i * j).iter().sum::<usize>()).iter().sum::<usize>(), 784);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| (0..200).for_each(|_| assert_eq!(map(50, |i| i).len(), 50)));
            }
        });
        let r = std::panic::catch_unwind(|| run(100, |i| assert!(i != 37)));
        assert!(r.is_err());
        assert_eq!(map(10, |i| i).len(), 10); // sigue sirviendo después de un pánico
    }
}
