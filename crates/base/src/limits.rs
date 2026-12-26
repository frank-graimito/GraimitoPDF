// `fetch_update` pasó a llamarse `try_update`; el nombre viejo compila también en versiones anteriores.
#![allow(deprecated)]
use crate::{Error, Result};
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
}

impl Budget {
    /// El error de [`Budget::work`].
    pub const SPENT: Error = Error::Limit("trabajo de la página");

    pub fn new(mem_max: u64, work_max: u64) -> Self {
        Budget { mem: AtomicU64::new(0), work: AtomicU64::new(0), mem_max, work_max }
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
        self.work
            .fetch_update(Relaxed, Relaxed, |w| w.checked_add(units).filter(|&t| t <= self.work_max))
            .map(|_| ())
            .map_err(|_| Self::SPENT)
    }

    /// Da por gastado todo el trabajo. Tras un reparto que lo agota, lo que sobre depende de los hilos: si quien llama
    /// puede seguir sin él, que no quede nada.
    pub fn close(&self) {
        self.work.store(self.work_max, Relaxed);
    }

    pub fn used(&self) -> (u64, u64) {
        (self.mem.load(Relaxed), self.work.load(Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
