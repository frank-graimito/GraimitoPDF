// `fetch_update` pasó a llamarse `try_update`; el nombre viejo compila también en versiones anteriores.
#![allow(deprecated)]
use crate::{Error, Result, pool};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Reserva comprobada: un tamaño sacado del fichero nunca debe tumbar el proceso.
pub fn try_vec<T: Clone>(n: usize, value: T) -> Result<Vec<T>> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).map_err(|_| Error::Limit("memoria"))?;
    v.resize(n, value);
    Ok(v)
}

/// Presupuesto de una página. Se decide por trabajo **contado**, no por reloj: el dibujo no puede
/// depender de lo ocupada que esté la máquina ni del número de hilos.
#[derive(Debug)]
pub struct Budget {
    mem: AtomicU64,
    work: AtomicU64,
    mem_max: u64,
    work_max: u64,
    /// Lo de todas las partes de un reparto, y su tope: ver [`Budget::spread`].
    team: Option<(Arc<AtomicU64>, u64)>,
}

/// Hilos con los que se cuenta en un reparto: los núcleos rápidos.
const TEAM: u64 = 4;
/// Memoria pasajera de un reparto (las capas de los grupos abiertos), y partes que se dibujan a la vez como mucho.
const PASSING: u64 = 1 << 30;
const PARTS: usize = 8;
/// Trabajo que una parte se guarda antes de sumarlo a lo de todas.
const STEP: u64 = 1 << 16;

impl Budget {
    /// El error de [`Budget::work`].
    pub const SPENT: Error = Error::Limit("trabajo de la página");

    pub fn new(mem_max: u64, work_max: u64) -> Self {
        Budget { mem: AtomicU64::new(0), work: AtomicU64::new(0), mem_max, work_max, team: None }
    }

    /// Anota `bytes` retenidos; si no caben, no los anota y devuelve error.
    pub fn take(&self, bytes: u64) -> Result<()> {
        self.mem
            .fetch_update(Relaxed, Relaxed, |m| m.checked_add(bytes).filter(|&t| t <= self.mem_max))
            .map(|_| ())
            .map_err(|_| Error::Limit("memoria de la página"))
    }

    pub fn give(&self, bytes: u64) {
        let _ = self.mem.fetch_update(Relaxed, Relaxed, |m| Some(m.saturating_sub(bytes)));
    }

    pub fn work(&self, units: u64) -> Result<()> {
        let before = self
            .work
            .fetch_update(Relaxed, Relaxed, |w| w.checked_add(units).filter(|&t| t <= self.work_max))
            .map_err(|_| Self::SPENT)?;
        // A la cuenta común se va a saltos: si todos los hilos la tocaran en cada orden, se estorbarían.
        let step = (before + units) / STEP - before / STEP;
        match &self.team {
            Some((all, max)) if step > 0 && all.fetch_add(step * STEP, Relaxed) + step * STEP > *max => {
                Err(Self::SPENT)
            }
            _ => Ok(()),
        }
    }

    /// Da por gastado todo el trabajo. Al agotarlo lo que se reparte entre hilos, lo que sobra depende de ellos: si quien
    /// llama puede seguir sin eso, que no quede nada.
    pub fn close(&self) {
        self.work.store(self.work_max, Relaxed);
    }

    /// Para una de las `n` partes de un reparto: hasta `work`, y con la memoria pasajera que le toca.
    pub fn part(n: usize, work: u64) -> Self {
        Budget::new(PASSING / n.clamp(1, PARTS) as u64, work)
    }

    /// Como [`pool::map`], con un presupuesto para cada parte, en unidades de un solo hilo. Cobra lo que tardaría un
    /// equipo: la parte más cargada o, si están equilibradas, su reparto entre [`TEAM`]. Un PDF puede amontonarlo todo en
    /// una parte, y entonces los demás hilos no ayudan.
    pub fn spread<T: Send>(&self, n: usize, f: impl Fn(usize, &Budget) -> Result<T> + Sync) -> Result<Vec<T>> {
        let left = self.work_max.saturating_sub(self.used().1);
        let all = Arc::new(AtomicU64::new(0));
        let done = pool::map(n, |i| {
            let own = Budget { team: Some((all.clone(), left.saturating_mul(TEAM))), ..Budget::part(n, left) };
            (f(i, &own), own.used().1)
        });
        let (most, sum) = done.iter().fold((0, 0u64), |(m, s), d| (d.1.max(m), s.saturating_add(d.1)));
        let spent = done.iter().any(|d| matches!(&d.0, Err(e) if *e == Self::SPENT));
        if spent || self.work(most.max(sum / TEAM)).is_err() {
            self.close();
            return Err(Self::SPENT);
        }
        done.into_iter().map(|d| d.0).collect()
    }

    pub fn used(&self) -> (u64, u64) {
        (self.mem.load(Relaxed), self.work.load(Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Se paga la parte más cargada, o la cuarta parte de todas; agotarlo no deja nada, se reparta como se reparta.
    #[test]
    fn spread_charges_the_busiest_part() {
        let run = |max: u64, parts: &[u64]| {
            let b = Budget::new(0, max);
            let ok = b.spread(parts.len(), |i, own| (0..parts[i]).try_for_each(|_| own.work(1))).is_ok();
            (ok, b.used().1)
        };
        assert_eq!(run(100, &[90, 1, 1]), (true, 90));
        assert_eq!(run(100, &[20; 16]), (true, 80));
        assert_eq!(run(100, &[101, 1, 1]), (false, 100));
        assert_eq!(run(100, &[30; 16]), (false, 100));
    }

    #[test]
    fn budget_rejects_without_charging() {
        let b = Budget::new(10, 5);
        assert!(b.take(8).is_ok());
        assert!(b.take(3).is_err());
        assert!(b.take(u64::MAX).is_err());
        assert_eq!(b.used().0, 8);
        b.give(8);
        assert!(b.take(10).is_ok());
        assert!(b.work(6).is_err());
        assert!(try_vec(usize::MAX, 0u8).is_err());
    }
}
