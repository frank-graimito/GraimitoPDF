//! Hilos persistentes. Crear hilos por página costaría una parte visible de los 2 ms de un desplazamiento.
// `fetch_update`: ver limits.rs.
#![allow(deprecated)]
use std::any::Any;
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};

type Task = dyn Fn(usize) + Sync;

struct Job {
    // Válido mientras quien lo pidió no vuelva: antes de salir espera a que `active` sea 0.
    f: *const Task,
    next: AtomicUsize,
    /// Tareas que hay. Solo crece en una [`Queue`], y con `Pool::jobs` cogido.
    n: AtomicUsize,
    /// Hilos que lo tienen entre manos, sin contar al que lo pidió. Solo cambia con `Pool::jobs` cogido.
    active: AtomicUsize,
    /// Qué se atiende antes.
    rank: Rank,
    /// Sus tareas pueden repartir lo suyo.
    open: bool,
    /// Del que cuelga: el suyo, o el de la tarea que lo pidió.
    root: usize,
    panic: Mutex<Option<Box<dyn Any + Send>>>,
}

#[derive(Clone, Copy, PartialEq, PartialOrd, Eq, Ord)]
enum Rank {
    /// Un reparto de fuera: son las tareas más grandes.
    Outer,
    /// El de dentro de una tarea.
    Inner,
    /// Lo que se va haciendo al lado de otra cosa.
    Beside,
}

// SAFETY: `f` apunta a un `dyn Fn + Sync`, que se puede llamar desde varios hilos a la vez.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

/// En `Job::next`: ya no hay más. Se le puede seguir sumando.
const CLOSED: usize = usize::MAX / 2;

impl Job {
    /// # Safety
    /// `f` tiene que seguir vivo hasta que el reparto no esté en `Pool::jobs` y `active` sea 0.
    unsafe fn new(f: &(dyn Fn(usize) + Sync), n: usize, rank: Rank, open: bool) -> Arc<Job> {
        static ROOTS: AtomicUsize = AtomicUsize::new(1);
        let root = if rank == Rank::Inner { ROOT.get() } else { ROOTS.fetch_add(1, Relaxed) };
        Arc::new(Job {
            // SAFETY: solo se borra la duración, de la que responde quien llama.
            f: unsafe { std::mem::transmute::<*const (dyn Fn(usize) + Sync + '_), *const Task>(f) },
            next: AtomicUsize::new(0),
            n: AtomicUsize::new(n),
            active: AtomicUsize::new(0),
            rank,
            open,
            root,
            panic: Mutex::new(None),
        })
    }

    fn left(&self) -> bool {
        self.next.load(Relaxed) < self.n.load(Relaxed)
    }

    fn done(&self) -> bool {
        self.active.load(Relaxed) == 0
    }

    /// Hace las que queden, y vuelve cuando no queda ninguna por empezar. De una [`Queue`], una.
    fn drain(&self) {
        let before = (INSIDE.replace(if self.open { Inside::Open } else { Inside::Closed }), ROOT.replace(self.root));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let n = self.n.load(Relaxed);
            // Una cola puede crecer después: nadie se lleva un número que aún no existe.
            let queued =
                || self.next.fetch_update(Relaxed, Relaxed, |i| (i < self.n.load(Relaxed)).then_some(i + 1)).ok();
            let take = || if self.rank == Rank::Beside { queued() } else { Some(self.next.fetch_add(1, Relaxed)) };
            while let Some(i) = take().filter(|&i| i < n || self.rank == Rank::Beside) {
                // SAFETY: ver `Job::new`.
                unsafe { (*self.f)(i) };
                if self.rank == Rank::Beside {
                    break; // por si mientras ha salido algo que va antes
                }
            }
        }));
        INSIDE.set(before.0);
        ROOT.set(before.1);
        if let Err(e) = r {
            self.next.store(CLOSED, Relaxed); // nadie empieza tareas nuevas
            lock(&self.panic).get_or_insert(e);
        }
    }
}

struct Pool {
    /// Los repartos en marcha y cuántos trabajadores duermen.
    jobs: Mutex<(Vec<Arc<Job>>, usize)>,
    wake: Condvar,
    idle: Condvar,
    busy: Mutex<()>,
}

type Jobs<'a> = MutexGuard<'a, (Vec<Arc<Job>>, usize)>;

#[derive(Clone, Copy, PartialEq)]
enum Inside {
    No,
    Closed,
    Open,
}

thread_local! {
    static INSIDE: Cell<Inside> = const { Cell::new(Inside::No) };
    /// [`Job::root`] del que se está haciendo.
    static ROOT: Cell<usize> = const { Cell::new(0) };
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Dice al sistema que alguien está esperando lo que hace este hilo: así no reparte los núcleos a partes iguales con lo
/// que haya de fondo. Los hilos nuevos no lo heredan. Si no lo atiende, todo va igual.
pub fn awaited() {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn pthread_set_qos_class_self_np(class: u32, priority: i32) -> i32;
        }
        const USER_INITIATED: u32 = 0x19;
        // SAFETY: solo cambia la prioridad de este hilo; un valor que no le guste lo devuelve como error.
        unsafe { pthread_set_qos_class_self_np(USER_INITIATED, 0) };
    }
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
            jobs: Mutex::default(),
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
    awaited();
    p.work(None, |mut jobs| {
        jobs.1 += 1;
        let mut jobs = p.wake.wait(jobs).unwrap_or_else(PoisonError::into_inner);
        jobs.1 -= 1;
        Some(jobs)
    });
}

impl Pool {
    /// Ayuda en lo que haya, o solo en lo que cuelgue de `root`. Sin nada que hacer, lo que diga `rest`: o espera, o se acaba.
    fn work<'a>(&'a self, root: Option<usize>, rest: impl Fn(Jobs<'a>) -> Option<Jobs<'a>>) {
        let mut jobs = lock(&self.jobs);
        loop {
            let Some(job) =
                jobs.0.iter().filter(|j| root.is_none_or(|r| j.root == r) && j.left()).min_by_key(|j| j.rank).cloned()
            else {
                match rest(jobs) {
                    Some(again) => jobs = again,
                    None => return,
                }
                continue;
            };
            job.active.fetch_add(1, Relaxed);
            drop(jobs);
            job.drain();
            jobs = lock(&self.jobs);
            if job.active.fetch_sub(1, Relaxed) == 1 {
                self.idle.notify_all();
            }
        }
    }

    /// Avisa de que hay `n` tareas más.
    fn call(&self, jobs: Jobs, rank: Rank, n: usize) {
        let asleep = jobs.1;
        drop(jobs);
        if n >= asleep && asleep > 0 {
            self.wake.notify_all();
        } else {
            (0..n.min(asleep)).for_each(|_| self.wake.notify_one());
        }
        // Quien espera a que acabe un reparto abierto también ayuda en lo de dentro.
        if rank == Rank::Inner {
            self.idle.notify_all();
        }
    }

    /// Ayuda hasta que `job` acabe, y solo en lo que cuelga de él: quien espera puede tener algo a medias (un objeto que
    /// está cargando, memoria prestada de su hilo) y una tarea ajena se lo encontraría.
    fn finish(&self, job: &Job) {
        self.work(Some(job.root), |jobs| {
            (!job.done()).then(|| self.idle.wait(jobs).unwrap_or_else(PoisonError::into_inner))
        });
    }

    /// Quita `job` y espera a que nadie lo tenga.
    fn remove(&self, job: &Arc<Job>) {
        let mut jobs = lock(&self.jobs);
        jobs.0.retain(|j| !Arc::ptr_eq(j, job)); // desde aquí no se apunta nadie más
        while !job.done() {
            jobs = self.idle.wait(jobs).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Ejecuta `f(0..n)` repartido entre los hilos y vuelve cuando han acabado todos. El reparto es dinámico:
/// `f` no puede depender del orden. Dentro de otro reparto (ver [`map_open`]), o si otro hilo ya está usando los trabajadores, se ejecuta
/// en serie. Un pánico de `f` se propaga a quien llama, ya sin nadie trabajando.
pub fn run(n: usize, f: impl Fn(usize) + Sync) {
    share(n, &f, false);
}

fn share(n: usize, f: &(dyn Fn(usize) + Sync), open: bool) {
    let inside = INSIDE.get();
    let alone = n < 2 || threads() == 1 || (inside == Inside::Closed && !open);
    // De fuera, uno a la vez.
    let guard = if alone || inside != Inside::No { None } else { pool().busy.try_lock().ok() };
    if alone || (guard.is_none() && inside == Inside::No) {
        (0..n).for_each(f);
        return;
    }
    let (p, rank) = (pool(), if guard.is_some() { Rank::Outer } else { Rank::Inner });
    // SAFETY: `remove`, más abajo, no vuelve mientras lo tenga alguien, y `drain` y `finish` no entran en pánico.
    let job = unsafe { Job::new(f, n, rank, open || rank == Rank::Inner) };
    let mut jobs = lock(&p.jobs);
    jobs.0.push(job.clone());
    p.call(jobs, rank, n - 1);
    job.drain();
    if rank == Rank::Outer {
        p.finish(&job); // lo que falta puede estar repartiéndose por dentro
    }
    p.remove(&job);
    let e = lock(&job.panic).take();
    if let Some(e) = e {
        drop(guard);
        std::panic::resume_unwind(e);
    }
}

/// Trabajo que se va apuntando y que hacen los hilos libres (ver [`beside`]).
pub struct Queue<J> {
    items: Mutex<Vec<Option<J>>>,
    job: OnceLock<Arc<Job>>,
}

impl<J: Send> Queue<J> {
    /// Apunta algo que hacer. No espera a nada.
    pub fn push(&self, item: J) {
        let Some(job) = self.job.get() else { return };
        lock(&self.items).push(Some(item));
        let (p, jobs) = (pool(), lock(&pool().jobs));
        job.n.fetch_add(1, Relaxed);
        p.call(jobs, Rank::Beside, 1);
    }

    /// Ayuda con lo que quede y vuelve cuando está todo hecho.
    pub fn finish(&self) {
        if let Some(job) = self.job.get() {
            pool().finish(job);
        }
    }
}

/// Ejecuta `main` y, mientras, en los hilos que estén libres, `each` con lo que `main` vaya apuntando en la cola. Es solo
/// un adelanto: al acabar `main` lo que no haya empezado no se hace, con un solo hilo no se hace nada y un pánico de
/// `each` se pierde. `main` no puede dar por hecho más que lo que vea hecho. Las tareas pueden repartir lo suyo.
pub fn beside<J: Send, T>(each: impl Fn(J) + Sync, main: impl FnOnce(&Queue<J>) -> T) -> T {
    let queue = Queue { items: Mutex::default(), job: OnceLock::new() };
    if threads() == 1 || INSIDE.get() != Inside::No {
        return main(&queue);
    }
    let take = |i: usize| {
        let item = lock(&queue.items).get_mut(i).and_then(Option::take);
        item.into_iter().for_each(&each);
    };
    // SAFETY: `Gone` lo quita y espera a que nadie lo tenga antes de que `take` muera, también si `main` entra en pánico.
    let job = unsafe { Job::new(&take, 0, Rank::Beside, true) };
    struct Gone(Arc<Job>);
    impl Drop for Gone {
        fn drop(&mut self) {
            self.0.next.store(CLOSED, Relaxed);
            pool().remove(&self.0);
        }
    }
    let gone = Gone(job.clone());
    lock(&pool().jobs).0.push(job.clone());
    _ = queue.job.set(job);
    let out = main(&queue);
    drop(gone);
    out
}

/// Como `run`, guardando los resultados en orden.
pub fn map<T: Send>(n: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    gather(n, f, false)
}

/// Como [`map`], pero también dentro de otro reparto, y las tareas pueden llamar a [`run`] y a [`map`]: les ayudan los
/// hilos que se queden sin ninguna.
/// Para pocas tareas de tamaños muy distintos. Lo que apunten en su hilo (`thread_local`) se queda en el que las ayudó.
pub fn map_open<T: Send>(n: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    gather(n, f, true)
}

fn gather<T: Send>(n: usize, f: impl Fn(usize) -> T + Sync, open: bool) -> Vec<T> {
    let out: Vec<Mutex<Option<T>>> = (0..n).map(|_| Mutex::new(None)).collect();
    share(n, &|i| *lock(&out[i]) = Some(f(i)), open);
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
    fn open_tasks_are_helped() {
        for _ in 0..200 {
            let sums =
                map_open(3, |i| map(9 * i, |j| map(5, |k| i + j + k).iter().sum::<usize>()).iter().sum::<usize>());
            assert_eq!(sums, [0, 9 * 15 + 5 * 36, 18 * 20 + 5 * 153]);
        }
        let r = std::panic::catch_unwind(|| map_open(4, |i| run(50, |j| assert!(i != 2 || j != 37))));
        assert!(r.is_err());
        assert_eq!(map(10, |i| i).len(), 10);
    }

    #[test]
    fn work_beside_is_done_once_and_waited_for() {
        for round in 0..300 {
            let (sum, n) = (AtomicUsize::new(0), round % 40);
            let each = |i: usize| _ = sum.fetch_add(map(3, |j| i * j).iter().sum::<usize>(), Relaxed);
            let main = |q: &Queue<usize>| {
                for i in 0..n {
                    q.push(i);
                    // Lo de fuera va antes y no se mezcla.
                    assert!(i % 8 != 0 || map(9, |k| k + i).len() == 9);
                }
                q.finish();
                sum.load(Relaxed)
            };
            let all = 3 * n * n.saturating_sub(1) / 2;
            assert_eq!(beside(each, main), if threads() == 1 { 0 } else { all });
        }
        // Sin esperar, y con pánicos a los dos lados, se sale igual y nadie sigue con lo prestado.
        beside(|i: usize| assert!(i != 3), |q| (0..20).for_each(|i| q.push(i)));
        let r = std::panic::catch_unwind(|| {
            beside(
                |_: usize| {},
                |q| {
                    q.push(1);
                    assert!(threads() == 0);
                },
            )
        });
        assert!(r.is_err());
        assert_eq!(map(10, |i| i).len(), 10);
    }

    /// Quien espera a un reparto no hace nada que no cuelgue de él.
    #[test]
    fn waiting_does_not_run_the_work_of_others() {
        thread_local!(static HALF: Cell<bool> = const { Cell::new(false) });
        let wait = |us| std::thread::sleep(std::time::Duration::from_micros(us));
        let (me, mixed) = (std::thread::current().id(), AtomicUsize::new(0));
        let each = |_: usize| {
            run(32, |_| {
                // Ni este hilo mientras espera, ni el de otra prueba que esté esperando lo suyo.
                let t = std::thread::current();
                let other = t.id() != me && !t.name().is_some_and(|n| n.starts_with("gr"));
                mixed.fetch_add((HALF.get() || other) as usize, Relaxed);
                wait(100);
            })
        };
        beside(each, |q| {
            // Si otra prueba tiene los trabajadores se va en serie y no se espera a nadie: esas vueltas no cuentan.
            let helped = AtomicUsize::new(0);
            for _ in 0..200 {
                (0..8).for_each(|i| q.push(i));
                let begun = AtomicUsize::new(0);
                HALF.set(true);
                // La otra tarea acaba después: mientras, este hilo espera.
                run(2, |_| {
                    begun.fetch_add(1, Relaxed);
                    (0..20).take_while(|_| begun.load(Relaxed) < 2).for_each(|_| wait(100));
                    if std::thread::current().id() != me {
                        helped.fetch_add(1, Relaxed);
                        wait(500);
                    }
                });
                HALF.set(false);
                if helped.load(Relaxed) == 10 {
                    break;
                }
            }
            q.finish();
        });
        assert_eq!(mixed.into_inner(), 0);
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
