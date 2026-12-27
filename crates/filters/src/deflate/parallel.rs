//! Inflar en paralelo lo que está en memoria: buscar inicios de bloque y repartir con ahead.rs.
use super::ahead::inflate_beside;
use super::*;
use gr_base::pool;

pub(super) fn find(mut b: Bits) -> Option<usize> {
    let end = b.pos.saturating_add(8 * 128 * 1024).min(b.data.len().saturating_mul(8).saturating_sub(80));
    let mut tables = Tables::default();
    while b.pos < end {
        let start = b.pos;
        let mut word = b.peek();
        b.pos += 1;
        if word & 6 != 4 || (word >> 3) & 31 > 29 {
            continue;
        }
        // Criba de Kraft para los primeros códigos de longitud, antes de crear tablas.
        let n = 4 + ((word >> 13) & 15);
        const KRAFT: [u16; 512] = {
            let mut t = [0; 512];
            let mut i = 0;
            while i < 512 {
                let mut x = i;
                while x != 0 {
                    if x & 7 != 0 {
                        t[i] += 128 >> (x & 7)
                    }
                    x >>= 3;
                }
                i += 1;
            }
            t
        };
        word = (word >> 17) & ((1 << (3 * n.min(12))) - 1);
        let sum = KRAFT[(word & 511) as usize]
            + KRAFT[((word >> 9) & 511) as usize]
            + KRAFT[((word >> 18) & 511) as usize]
            + KRAFT[(word >> 27) as usize];
        if sum > 128 || (n <= 12 && sum != 128) {
            continue;
        }
        let mut probe = Bits { data: b.data, pos: start + 3 };
        if tables.dynamic(&mut probe).is_some() {
            return Some(start);
        }
    }
    None
}

fn finish(mut r: InflateReader, mut consumer: impl FnMut(&[u8]) -> bool) -> (bool, u64) {
    while let Some(bytes) = r.next_chunk() {
        if !consumer(bytes) {
            return (false, r.cost());
        }
    }
    (r.complete(), r.cost())
}

/// Emite en orden, hasta max_out bytes. Devuelve true solo con un final y suma válidos. Si el consumidor
/// devuelve false, no se infla más. Corre en el hilo que llama y no necesita ser Sync.
pub fn inflate_parallel(data: &[u8], max_out: usize, mut consumer: impl FnMut(&[u8]) -> bool) -> bool {
    let read = |at: usize, out: &mut [u8]| out.copy_from_slice(&data[at..at + out.len()]);
    inflate_parallel_map(data, read, max_out, |_| (), |bytes, _| consumer(bytes)).0
}

/// Como [`inflate_parallel`]; de cada trozo inflado en paralelo, el mismo hilo que lo acaba calcula además `map`.
/// Los que se inflan en serie llegan al consumidor sin él. Mientras consume no se para de inflar (ver ahead.rs).
/// `read(at, out)` copia los mismos bytes que hay en `data`, si puede ser sin traer a memoria un fichero proyectado.
/// Lo segundo es [`Decoded::cost`]: lo que da un flujo no dice lo que cuestan sus bloques, y hay que cobrarlo.
pub fn inflate_parallel_map<T: Send>(
    data: &[u8],
    read: impl Fn(usize, &mut [u8]) + Sync,
    max_out: usize,
    map: impl Fn(&[u8]) -> T + Sync,
    mut consumer: impl FnMut(&[u8], Option<T>) -> bool,
) -> (bool, u64) {
    let mut r = InflateReader::open(data, max_out, MAX_COST);
    if pool::threads() == 1 || data.len() < 512 * 1024 || max_out < WINDOW || r.done || r.end != 0 || r.damaged {
        return finish(r, |b| consumer(b, None));
    }
    let wrapped = r.wrapped;
    let work = |_, bytes: &mut [u8]| {
        let mut sum = Adler(1, 0);
        if wrapped {
            sum.update(bytes)
        }
        (sum, map(bytes))
    };
    let mut adler = r.adler;
    let done = inflate_beside(data.len(), read, max_out as u64, work, |_, bytes, (sum, mapped)| {
        // La suma de dos trozos seguidos, de las suyas.
        let extra = (adler.0 + 65520) % 65521;
        adler.1 = (adler.1 + sum.1 + (bytes.len() % 65521) as u32 * extra) % 65521;
        adler.0 = (extra + sum.0) % 65521;
        consumer(bytes, Some(mapped))
    });
    match done {
        Ok(Some((Some(end), cost))) => {
            r.bits.pos = end;
            (!wrapped || r.bits.bytes(4).is_some_and(|x| x == (adler.value() as u32).to_be_bytes()), cost)
        }
        Ok(Some((None, cost))) => (false, cost),
        Ok(None) => finish(r, |b| consumer(b, None)),
        Err(_) => (false, 0),
    }
}
