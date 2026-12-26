use gr_base::{Error, Result};

pub fn rc4(key: &[u8], data: &mut [u8]) -> Result<()> {
    if key.is_empty() || key.len() > 256 {
        return Err(Error::Syntax("clave RC4"));
    }
    let mut s: [u8; 256] = std::array::from_fn(|i| i as u8);
    let mut j = 0;
    for i in 0..256 {
        j = (j + s[i] as usize + key[i % key.len()] as usize) & 255;
        s.swap(i, j);
    }
    j = 0;
    for (t, x) in data.iter_mut().enumerate() {
        let i = (t + 1) & 255;
        j = (j + s[i] as usize) & 255;
        s.swap(i, j);
        *x ^= s[s[i].wrapping_add(s[j]) as usize];
    }
    Ok(())
}
const fn twice(x: u8) -> u8 {
    (x << 1) ^ if x & 128 != 0 { 27 } else { 0 }
}
const fn mul(mut x: u8, mut y: u8) -> u8 {
    let mut p = 0;
    while y != 0 {
        if y & 1 == 1 {
            p ^= x
        }
        x = twice(x);
        y >>= 1;
    }
    p
}
const fn boxes() -> [[u8; 256]; 2] {
    let mut tables = [[0; 256]; 2];
    let mut i = 0;
    while i < 256 {
        let mut v = i as u8;
        let mut x = 1;
        let mut e = 254;
        while e > 0 {
            if e & 1 != 0 {
                x = mul(x, v)
            }
            v = mul(v, v);
            e >>= 1;
        }
        let y = 99 ^ x ^ x.rotate_left(1) ^ x.rotate_left(2) ^ x.rotate_left(3) ^ x.rotate_left(4);
        tables[0][i] = y;
        tables[1][y as usize] = i as u8;
        i += 1;
    }
    tables
}
const S: [[u8; 256]; 2] = boxes();
type Block = [u8; 16];
fn xor(a: &mut Block, b: &Block) {
    for (x, y) in a.iter_mut().zip(b) {
        *x ^= *y
    }
}
fn mix(block: &mut Block, inverse: bool) {
    for col in block.as_chunks_mut::<4>().0 {
        if inverse {
            let u = twice(twice(col[0] ^ col[2]));
            let v = twice(twice(col[1] ^ col[3]));
            col[0] ^= u;
            col[2] ^= u;
            col[1] ^= v;
            col[3] ^= v;
        }
        let t = col[0] ^ col[1] ^ col[2] ^ col[3];
        let first = col[0];
        for i in 0..3 {
            col[i] ^= t ^ twice(col[i] ^ col[i + 1])
        }
        col[3] ^= t ^ twice(col[3] ^ first);
    }
}
fn shift(block: &mut Block, inverse: bool) {
    let old = *block;
    for (i, byte) in block.iter_mut().enumerate() {
        let j = (i + (i % 4) * if inverse { 12 } else { 4 }) % 16;
        *byte = S[inverse as usize][old[j] as usize];
    }
}
pub(crate) struct Aes {
    keys: [Block; 15],
    rounds: usize,
}
impl Aes {
    pub fn new(key: &[u8]) -> Result<Self> {
        let n = key.len();
        if !matches!(n, 16 | 32) {
            return Err(Error::Syntax("clave AES"));
        }
        let mut aes = Self { keys: [[0; 16]; 15], rounds: 6 + n / 4 };
        let bytes = aes.keys.as_flattened_mut();
        bytes[..n].copy_from_slice(key);
        let mut rc = 1;
        for i in (n..16 * (aes.rounds + 1)).step_by(4) {
            let mut t: [u8; 4] = bytes[i - 4..i].try_into().unwrap();
            if i % n == 0 || (n == 32 && i % n == 16) {
                t = t.map(|x| S[0][x as usize]);
                if i % n == 0 {
                    t.rotate_left(1);
                    t[0] ^= rc;
                    rc = twice(rc);
                }
            }
            for j in 0..4 {
                bytes[i + j] = bytes[i + j - n] ^ t[j]
            }
        }
        Ok(aes)
    }
    pub fn decrypt(&self, b: &mut Block) {
        xor(b, &self.keys[self.rounds]);
        for i in (0..self.rounds).rev() {
            shift(b, true);
            xor(b, &self.keys[i]);
            if i != 0 {
                mix(b, true)
            }
        }
    }
    pub fn cbc(&self, mut iv: Block, data: &mut [u8], decrypt: bool) -> Result<()> {
        if !data.len().is_multiple_of(16) {
            return Err(Error::Syntax("longitud AES"));
        }
        for b in data.as_chunks_mut::<16>().0 {
            if decrypt {
                let saved = *b;
                self.decrypt(b);
                xor(b, &iv);
                iv = saved;
            } else {
                xor(b, &iv);
                xor(b, &self.keys[0]);
                for i in 1..=self.rounds {
                    shift(b, false);
                    if i != self.rounds {
                        mix(b, false)
                    }
                    xor(b, &self.keys[i]);
                }
                iv = *b;
            }
        }
        Ok(())
    }
}
