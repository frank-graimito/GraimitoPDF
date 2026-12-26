//! De los bytes de una imagen a muestras de 16 bits. El camino se elige una vez por imagen, mirando sus bits, su
//! espacio de color y su `/Decode`.
use crate::color::{ColorSpace, Fast};
use crate::mesh::quantize;

/// Muestras que se convierten de una vez.
pub(crate) const BATCH: usize = 256;

/// De bytes a RGBA premultiplicado (`C = 4`) u opacidad (`C = 1`).
pub(crate) enum Decoder<const C: usize> {
    /// Bytes que ya son el valor: uno por muestra (gris, opacidad) o tres (RGB).
    Raw(usize),
    /// Un componente que da gris u opacidad: el resultado de cada valor posible.
    Luma(Vec<u16>),
    /// Un componente que da color.
    Table(Vec<[u16; C]>),
    /// Opacidad de 16 bits con este `/Decode`, muestra a muestra: la imagen tiene menos que entradas tendría la tabla.
    Deep([f64; 2]),
    /// Tres o cuatro componentes de 8 bits, con tablas. Difiere de `Color` en menos de 0,2 niveles.
    Fast(Fast),
    /// Muestras que ya pasaron por otro: ocho bytes nativos, el resultado (`C = 4`). Ver `image::converted`.
    Done,
    Color {
        space: ColorSpace,
        decode: Vec<[f64; 2]>,
        key: Vec<[u32; 2]>,
    },
}

/// Valor `i` de una fila de componentes de `bits` bits.
#[inline]
fn sample(row: &[u8], bits: u8, i: usize) -> u32 {
    match bits {
        8 => row[i] as u32,
        16 => u16::from_be_bytes([row[2 * i], row[2 * i + 1]]) as u32,
        b => {
            let (b, at) = (b as usize, i * b as usize);
            (row[at / 8] as u32 >> (8 - b - at % 8)) & ((1 << b) - 1)
        }
    }
}

/// La muestra `v` de una máscara de `bits` bits, tras su `/Decode`.
#[inline]
pub(crate) fn opacity([lo, hi]: [f64; 2], bits: u8, v: u32) -> f64 {
    (lo + v as f64 * (hi - lo) / ((1u32 << bits) - 1) as f64).clamp(0.0, 1.0)
}

/// Por su tabla, las muestras de un componente desde la `from`.
fn lookup<T: Copy>(table: &[T], (row, bits): (&[u8], u8), from: usize, out: &mut [T]) {
    match bits {
        8 if table.len() == 256 => out.iter_mut().zip(&row[from..]).for_each(|(o, &v)| *o = table[v as usize]),
        _ => out.iter_mut().enumerate().for_each(|(i, o)| *o = table[sample(row, bits, from + i) as usize]),
    }
}

/// Como [`lookup`], con ocho muestras de un bit por byte.
pub(crate) fn luma(table: &[u16], (row, bits): (&[u8], u8), mut from: usize, mut out: &mut [u16]) {
    if bits == 1 {
        let head = (from.next_multiple_of(8) - from).min(out.len());
        let (first, rest) = out.split_at_mut(head);
        lookup(table, (row, bits), from, first);
        from += head;
        let (bytes, tail) = rest.as_chunks_mut::<8>();
        let (zero, diff) = (table[0], table[0] ^ table[1]);
        for (o, &b) in bytes.iter_mut().zip(&row[from / 8..]) {
            *o = std::array::from_fn(|i| zero ^ if b as u16 & (128 >> i) != 0 { diff } else { 0 });
        }
        from += 8 * bytes.len();
        out = tail;
    }
    lookup(table, (row, bits), from, out);
}

impl Decoder<4> {
    /// `cols` se reutiliza entre llamadas.
    pub(crate) fn color(
        (space, decode, key): (&ColorSpace, &[[f64; 2]], &[[u32; 2]]),
        (row, bits): (&[u8], u8),
        from: usize,
        out: &mut [[u16; 4]],
    ) {
        let (n, max) = (decode.len(), ((1u32 << bits) - 1) as f64);
        let mut cols = vec![0.0; n * BATCH.min(out.len())];
        let mut rgb = [[0.0; 3]; BATCH];
        for (b, out) in out.chunks_mut(BATCH).enumerate() {
            let (len, first) = (out.len(), (from + b * BATCH) * n);
            for (c, (col, [lo, hi])) in cols.chunks_exact_mut(len).zip(decode).enumerate() {
                for (i, v) in col.iter_mut().enumerate() {
                    *v = lo + sample(row, bits, first + i * n + c) as f64 * (hi - lo) / max;
                }
            }
            let views: Vec<&[f64]> = cols.chunks_exact(len).take(n).collect();
            space.convert(&views, &mut rgb[..len]);
            for (o, c) in out.iter_mut().zip(&rgb) {
                let [r, g, b] = c.map(quantize);
                *o = [r, g, b, u16::MAX];
            }
            if !key.is_empty() {
                for (i, o) in out.iter_mut().enumerate() {
                    let hidden =
                        |(c, [lo, hi]): (usize, &[u32; 2])| (*lo..=*hi).contains(&sample(row, bits, first + i * n + c));
                    if key.iter().enumerate().all(hidden) {
                        *o = [0; 4];
                    }
                }
            }
        }
    }
}

/// Un gris u opacidad, completo.
pub(crate) fn gray<const C: usize>(v: u16) -> [u16; C] {
    std::array::from_fn(|c| if C == 1 || c < 3 { v } else { u16::MAX })
}

impl<const C: usize> Decoder<C> {
    /// Canales que hacen falta para sumar sus muestras: gris y opacidad, uno; RGB, tres.
    pub(crate) fn channels(&self) -> usize {
        match self {
            Decoder::Raw(n) => *n,
            Decoder::Luma(_) => 1,
            _ => C,
        }
    }

    /// Lo que ocupan sus tablas.
    pub(crate) fn bytes(&self) -> usize {
        match self {
            Decoder::Luma(t) => size_of_val(&t[..]),
            Decoder::Table(t) => size_of_val(&t[..]),
            Decoder::Fast(f) => f.bytes(),
            _ => 0,
        }
    }

    /// Todas las muestras son opacas. Con `C = 1` no se pregunta.
    pub(crate) fn opaque(&self) -> bool {
        match self {
            Decoder::Table(t) => t.iter().all(|p| p[C - 1] == u16::MAX),
            Decoder::Color { key, .. } => key.is_empty(),
            _ => true,
        }
    }

    /// Volver a convertir una muestra cuesta menos que guardarla.
    pub(crate) fn cheap(&self) -> bool {
        !matches!(self, Decoder::Color { .. })
    }

    /// Como [`Self::row`], en un canal. Solo si [`Self::channels`] es uno.
    pub(crate) fn gray(&self, row: &[u8], bits: u8, from: usize, out: &mut [u16]) {
        match self {
            Decoder::Luma(t) => luma(t, (row, bits), from, out),
            Decoder::Deep(decode) => {
                let level = |i| quantize(opacity(*decode, bits, sample(row, bits, from + i)) as f32);
                out.iter_mut().enumerate().for_each(|(i, o)| *o = level(i));
            }
            _ => out.iter_mut().zip(&row[from..]).for_each(|(o, &v)| *o = v as u16 * 257),
        }
    }

    /// Muestras `from..from + out.len()` de la fila.
    pub(crate) fn row(&self, row: &[u8], bits: u8, from: usize, out: &mut [[u16; C]]) {
        match self {
            Decoder::Raw(1) => out.iter_mut().zip(&row[from..]).for_each(|(o, &v)| *o = gray(v as u16 * 257)),
            Decoder::Raw(_) => {
                for (o, p) in out.iter_mut().zip(row[3 * from..].as_chunks::<3>().0) {
                    *o = std::array::from_fn(|c| if c < 3 { p[c] as u16 * 257 } else { u16::MAX });
                }
            }
            Decoder::Luma(t) => {
                let mut buf = [0; BATCH];
                for (b, out) in out.chunks_mut(BATCH).enumerate() {
                    let buf = &mut buf[..out.len()];
                    luma(t, (row, bits), from + b * BATCH, buf);
                    out.iter_mut().zip(&*buf).for_each(|(o, &v)| *o = gray(v));
                }
            }
            Decoder::Table(t) => lookup(t, (row, bits), from, out),
            // Solo en máscaras, con C = 1.
            Decoder::Deep(_) => self.gray(row, bits, from, out.as_flattened_mut()),
            Decoder::Done => {
                for (o, p) in out.iter_mut().zip(row[8 * from..].as_chunks::<8>().0) {
                    *o = std::array::from_fn(|c| u16::from_ne_bytes([p[2 * c], p[2 * c + 1]]));
                }
            }
            // Estos dos solo se construyen con C = 4.
            Decoder::Fast(f) => f.row(&row[f.comps() * from..], out.as_flattened_mut().as_chunks_mut().0),
            Decoder::Color { space, decode, key } => {
                Decoder::color((space, decode, key), (row, bits), from, out.as_flattened_mut().as_chunks_mut().0);
            }
        }
    }

    /// Suma a `sum`, por `weight`, los canales de las muestras desde la `from`. `px` guarda las que haya que
    /// convertir; con `ready` ya las trae de la vez anterior.
    pub(crate) fn add(
        &self,
        (row, bits): (&[u8], u8),
        from: usize,
        weight: u32,
        (px, ready): (&mut [[u16; C]], bool),
        sum: &mut [u32],
    ) {
        match self {
            Decoder::Raw(n) => {
                let weight = weight * 257;
                sum.iter_mut().zip(&row[n * from..]).for_each(|(s, &v)| *s += v as u32 * weight);
            }
            _ => {
                let px = if let Decoder::Luma(t) = self {
                    let px = &mut px.as_flattened_mut()[..sum.len()];
                    if !ready {
                        luma(t, (row, bits), from, px);
                    }
                    px
                } else {
                    let px = &mut px[..sum.len() / C];
                    if !ready {
                        self.row(row, bits, from, px);
                    }
                    px.as_flattened_mut()
                };
                sum.iter_mut().zip(&*px).for_each(|(s, &v)| *s += v as u32 * weight);
            }
        }
    }
}
