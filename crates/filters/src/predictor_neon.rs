//! Predictores PNG con NEON. `row` es la fila en el sitio; cada función deshace un prefijo de píxeles enteros y
//! devuelve cuántos bytes ha hecho: el resto, y todo en otras máquinas, es de la versión escalar de `predict.rs`,
//! que da lo mismo byte a byte.
//!
//! Average y Paeth van encadenados píxel a píxel, así que manda la latencia y no el número de instrucciones: por
//! eso [`lanes`] lleva hasta tres filas independientes a la vez, casi al precio de una.
use crate::predict::Lane;
use std::arch::aarch64::*;

/// Filas que [`lanes`] entrelaza como mucho.
pub(crate) const LANES: usize = 3;

/// Lee `N <= 8` bytes, aunque toca ocho.
///
/// # Safety
/// Ocho bytes legibles en `p`.
#[inline(always)]
unsafe fn load(p: *const u8) -> uint8x8_t {
    // SAFETY: lo garantiza quien llama.
    unsafe { vld1_u8(p) }
}
/// Escribe un píxel de `N` bytes; con `N` de 3 o 6 toca hasta dos más.
///
/// # Safety
/// `N + 2` bytes escribibles en `p`.
#[inline(always)]
unsafe fn store<const N: usize>(p: *mut u8, v: uint8x8_t) {
    // SAFETY: lo garantiza quien llama.
    unsafe {
        if N <= 4 { p.cast::<u32>().write_unaligned(vget_lane_u32::<0>(vreinterpret_u32_u8(v))) } else { vst1_u8(p, v) }
    }
}

/// Predicción: Average si `PAETH` es falso. `a`, izquierda; `b`, arriba; `c`, arriba a la izquierda.
#[inline(always)]
fn predict<const PAETH: bool>(a: uint8x8_t, b: uint8x8_t, c: uint8x8_t) -> uint8x8_t {
    // SAFETY: solo aritmética de registros; NEON está habilitado al compilar.
    unsafe {
        if !PAETH {
            return vhadd_u8(a, b);
        }
        // Con a <= b, gana a si 3c >= a + 2b, b si 3c <= 2a + b, y si no, c; o sea, comparar 3c - a - b con ambos.
        // `a` entra lo más tarde posible: es la única que viene de la vuelta anterior.
        let (a, b, c) = (vmovl_u8(a), vmovl_u8(b), vmovl_u8(c));
        let base = vsubq_u16(vaddq_u16(c, vshlq_n_u16::<1>(c)), b);
        let t = vreinterpretq_s16_u16(vsubq_u16(base, a));
        let (lo, hi) = (vminq_u16(a, b), vmaxq_u16(a, b));
        let low = vcgeq_s16(t, vreinterpretq_s16_u16(hi));
        let high = vcleq_s16(t, vreinterpretq_s16_u16(lo));
        vmovn_u16(vbslq_u16(high, hi, vbslq_u16(low, lo, c)))
    }
}

/// Sub, a base de sumas de prefijos.
pub(crate) fn sub<const N: usize>(row: &mut [u8]) -> usize {
    let step = 16 / N * N;
    // Último píxel del bloque, repetido.
    let spread: [u8; 16] = std::array::from_fn(|i| (step - N + i % N) as u8);
    let mut at = 0;
    // SAFETY: cada vuelta lee y escribe 16 bytes dentro de `row`.
    unsafe {
        let (zero, spread) = (vdupq_n_u8(0), vld1q_u8(spread.as_ptr()));
        // Desplaza `v` tantos bytes hacia arriba.
        let up = |v: uint8x16_t, n: usize| {
            let at: [i8; 16] = std::array::from_fn(|i| i as i8 - n as i8);
            vqtbl1q_u8(v, vreinterpretq_u8_s8(vld1q_s8(at.as_ptr())))
        };
        let keep: [u8; 16] = std::array::from_fn(|i| if i < step { 255 } else { 0 });
        let keep = vld1q_u8(keep.as_ptr());
        let mut a = zero;
        while at + 16 <= row.len() {
            let p = row.as_mut_ptr().add(at);
            let raw = vld1q_u8(p);
            let mut v = vandq_u8(raw, keep);
            let mut n = N;
            while n < step {
                v = vaddq_u8(v, up(v, n));
                n *= 2;
            }
            v = vaddq_u8(v, a);
            a = vqtbl1q_u8(v, spread);
            // Lo que no cabe en píxeles enteros se queda como estaba.
            vst1q_u8(p, vbslq_u8(keep, v, raw));
            at += step;
        }
    }
    at
}

/// `K` filas a la vez, de la misma longitud y sin que ninguna dependa de otra. `PAETH`: bit `k`, el tipo de la
/// fila `k`.
#[inline(never)]
fn run<const N: usize, const K: usize, const PAETH: usize>(l: &mut [Lane<'_>; K]) -> usize {
    let len = l.iter().map(|l| l.row.len().min(l.above.len())).min().unwrap_or(0);
    // Cada vuelta lee ocho bytes del píxel siguiente al que escribe.
    let end = len.saturating_sub(N + 8) / N * N;
    if end == 0 {
        return 0;
    }
    // SAFETY: `at + N + 8 <= len` en toda lectura y escritura.
    unsafe {
        let ptr: [(*mut u8, *const u8); K] = std::array::from_fn(|k| (l[k].row.as_mut_ptr(), l[k].above.as_ptr()));
        let zero = vdup_n_u8(0);
        let mut state: [_; K] = std::array::from_fn(|k| (load(ptr[k].0), zero, zero));
        let mut at = 0;
        while at < end {
            for k in 0..K {
                let (x, a, c) = state[k];
                let b = load(ptr[k].1.add(at));
                let p = if PAETH >> k & 1 == 1 { predict::<true>(a, b, c) } else { predict::<false>(a, b, c) };
                let v = vadd_u8(x, p);
                // Antes de escribir este píxel, que puede pisar el principio del siguiente.
                let next = load(ptr[k].0.add(at + N));
                store::<N>(ptr[k].0.add(at), v);
                state[k] = (next, v, b);
            }
            at += N;
        }
        // El píxel siguiente perdió sus primeros bytes, pero están en el registro.
        for (k, &(x, ..)) in state.iter().enumerate() {
            store::<N>(ptr[k].0.add(at), x);
        }
    }
    end
}

/// Deshace `lanes`, que no pueden depender unas de otras; `paeth(k)`, si la fila `k` es de ese tipo.
fn dispatch<const N: usize>(lanes: &mut [Lane], paeth: usize) -> usize {
    macro_rules! go {
        ($k:literal, $l:expr) => {
            match paeth {
                0 => run::<N, $k, 0>($l),
                1 => run::<N, $k, 1>($l),
                2 => run::<N, $k, 2>($l),
                3 => run::<N, $k, 3>($l),
                4 => run::<N, $k, 4>($l),
                5 => run::<N, $k, 5>($l),
                6 => run::<N, $k, 6>($l),
                _ => run::<N, $k, 7>($l),
            }
        };
    }
    if let Ok(l) = <&mut [Lane; 1]>::try_from(&mut *lanes) {
        return if paeth == 0 { run::<N, 1, 0>(l) } else { run::<N, 1, 1>(l) };
    }
    if let Ok(l) = <&mut [Lane; 2]>::try_from(&mut *lanes) {
        return match paeth {
            0 => run::<N, 2, 0>(l),
            1 => run::<N, 2, 1>(l),
            2 => run::<N, 2, 2>(l),
            _ => run::<N, 2, 3>(l),
        };
    }
    if let Ok(l) = <&mut [Lane; 3]>::try_from(&mut *lanes) {
        return go!(3, l);
    }
    0
}

/// Bytes hechos al principio de cada fila de `lanes` (de una a [`LANES`]), que no dependen unas de otras.
pub(crate) fn lanes(lanes: &mut [Lane], paeth: usize, stride: usize) -> usize {
    match stride {
        3 => dispatch::<3>(lanes, paeth),
        4 => dispatch::<4>(lanes, paeth),
        6 => dispatch::<6>(lanes, paeth),
        8 => dispatch::<8>(lanes, paeth),
        _ => 0,
    }
}
