//! Funciones de resumen para el gestor Standard.
fn blocks<const N: usize>(data: &[u8], length: &[u8], mut compress: impl FnMut(&[u8])) {
    let (chunks, tail) = data.as_chunks::<N>();
    for chunk in chunks {
        compress(chunk)
    }

    let mut last = [0; N];
    last[..tail.len()].copy_from_slice(tail);
    last[tail.len()] = 128;
    if tail.len() >= N - length.len() {
        compress(&last);
        last.fill(0)
    }
    last[N - length.len()..].copy_from_slice(length);
    compress(&last);
}
const MD: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501, 0x698098d8,
    0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340,
    0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x2441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87,
    0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c,
    0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x4881d05, 0xd9d4d039,
    0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92,
    0xffeff47d, 0x85845dd1, 0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
    0xeb86d391,
];
const IV: [u64; 16] = [
    0x6a09e667f3bcc908,
    0xbb67ae8584caa73b,
    0x3c6ef372fe94f82b,
    0xa54ff53a5f1d36f1,
    0x510e527fade682d1,
    0x9b05688c2b3e6c1f,
    0x1f83d9abfb41bd6b,
    0x5be0cd19137e2179,
    0xcbbb9d5dc1059ed8,
    0x629a292a367cd507,
    0x9159015a3070dd17,
    0x152fecd8f70e5939,
    0x67332667ffc00b31,
    0x8eb44a8768581511,
    0xdb0c2e0d64f98fa7,
    0x47b5481dbefa4fa4,
];
const K: [u64; 80] = [
    0x428a2f98d728ae22,
    0x7137449123ef65cd,
    0xb5c0fbcfec4d3b2f,
    0xe9b5dba58189dbbc,
    0x3956c25bf348b538,
    0x59f111f1b605d019,
    0x923f82a4af194f9b,
    0xab1c5ed5da6d8118,
    0xd807aa98a3030242,
    0x12835b0145706fbe,
    0x243185be4ee4b28c,
    0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f,
    0x80deb1fe3b1696b1,
    0x9bdc06a725c71235,
    0xc19bf174cf692694,
    0xe49b69c19ef14ad2,
    0xefbe4786384f25e3,
    0xfc19dc68b8cd5b5,
    0x240ca1cc77ac9c65,
    0x2de92c6f592b0275,
    0x4a7484aa6ea6e483,
    0x5cb0a9dcbd41fbd4,
    0x76f988da831153b5,
    0x983e5152ee66dfab,
    0xa831c66d2db43210,
    0xb00327c898fb213f,
    0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2,
    0xd5a79147930aa725,
    0x6ca6351e003826f,
    0x142929670a0e6e70,
    0x27b70a8546d22ffc,
    0x2e1b21385c26c926,
    0x4d2c6dfc5ac42aed,
    0x53380d139d95b3df,
    0x650a73548baf63de,
    0x766a0abb3c77b2a8,
    0x81c2c92e47edaee6,
    0x92722c851482353b,
    0xa2bfe8a14cf10364,
    0xa81a664bbc423001,
    0xc24b8b70d0f89791,
    0xc76c51a30654be30,
    0xd192e819d6ef5218,
    0xd69906245565a910,
    0xf40e35855771202a,
    0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8,
    0x1e376c085141ab53,
    0x2748774cdf8eeb99,
    0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63,
    0x4ed8aa4ae3418acb,
    0x5b9cca4f7763e373,
    0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc,
    0x78a5636f43172f60,
    0x84c87814a1f0ab72,
    0x8cc702081a6439ec,
    0x90befffa23631e28,
    0xa4506cebde82bde9,
    0xbef9a3f7b2c67915,
    0xc67178f2e372532b,
    0xca273eceea26619c,
    0xd186b8c721c0c207,
    0xeada7dd6cde0eb1e,
    0xf57d4f7fee6ed178,
    0x6f067aa72176fba,
    0xa637dc5a2c898a6,
    0x113f9804bef90dae,
    0x1b710b35131c471b,
    0x28db77f523047d84,
    0x32caab7b40c72493,
    0x3c9ebe0a15c9bebc,
    0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6,
    0x597f299cfc657e2a,
    0x5fcb6fab3ad6faec,
    0x6c44198c4a475817,
];
pub fn md5(data: &[u8]) -> [u8; 16] {
    let mut state = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    blocks::<64>(data, &(data.len() as u64).wrapping_mul(8).to_le_bytes(), |block| {
        let [mut a, mut b, mut c, mut d] = state;
        for (i, &k) in MD.iter().enumerate() {
            let (f, index, shift) = match i / 16 {
                0 => ((b & c) | (!b & d), i, [7, 12, 17, 22]),
                1 => ((d & b) | (!d & c), 5 * i + 1, [5, 9, 14, 20]),
                2 => (b ^ c ^ d, 3 * i + 5, [4, 11, 16, 23]),
                _ => (c ^ (b | !d), 7 * i, [6, 10, 15, 21]),
            };
            let j = 4 * (index % 16);
            let x = u32::from_le_bytes(block[j..j + 4].try_into().unwrap());
            let next = a.wrapping_add(f).wrapping_add(x).wrapping_add(k).rotate_left(shift[i % 4]);
            (a, b, c, d) = (d, b.wrapping_add(next), b, c);
        }
        for (v, w) in state.iter_mut().zip([a, b, c, d]) {
            *v = v.wrapping_add(w)
        }
    });
    let mut out = [0; 16];
    for (dst, x) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        dst.copy_from_slice(&x.to_le_bytes())
    }
    out
}

macro_rules! sha2 {
    ($name:ident,$word:ty,$len:ty,$size:literal,$rounds:literal,$offset:literal,$shift:literal,
     $a:literal,$b:literal,$c:literal,$d:literal,$e:literal,$f:literal,
     $g:literal,$h:literal,$i:literal,$j:literal,$k:literal,$l:literal) => {
        pub fn $name(data:&[u8])->[u8;$size] {
            const BYTES:usize=std::mem::size_of::<$word>();
            let mut state:[$word;8]=std::array::from_fn(|i|(IV[i+$offset]>>$shift) as $word);
            blocks::<{16*BYTES}>(data,&(data.len() as $len).wrapping_mul(8).to_be_bytes(),|block|{
                let mut w=[0 as $word;$rounds];
                for (v,src) in w.iter_mut().zip(block.chunks_exact(BYTES)){*v=<$word>::from_be_bytes(src.try_into().unwrap())}
                let [mut a,mut b,mut c,mut d,mut e,mut f,mut g,mut h]=state;
                for t in 0..$rounds {
                    if t>=16 {
                        let x=w[t-15];let y=w[t-2];
                        let s0=x.rotate_right($a)^x.rotate_right($b)^(x>>$c);
                        let s1=y.rotate_right($d)^y.rotate_right($e)^(y>>$f);
                        w[t]=w[t-16].wrapping_add(s0).wrapping_add(w[t-7]).wrapping_add(s1);
                    }
                    let sum0=a.rotate_right($g)^a.rotate_right($h)^a.rotate_right($i);
                    let sum1=e.rotate_right($j)^e.rotate_right($k)^e.rotate_right($l);
                    let u=h.wrapping_add(sum1).wrapping_add((e&f)^(!e&g)).wrapping_add((K[t]>>$shift) as $word).wrapping_add(w[t]);
                    let v=sum0.wrapping_add((a&b)^(b&c)^(c&a));
                    (a,b,c,d,e,f,g,h)=(u.wrapping_add(v),a,b,c,d.wrapping_add(u),e,f,g);
                }
                for (v,x) in state.iter_mut().zip([a,b,c,d,e,f,g,h]){*v=v.wrapping_add(x)}
            });
            let mut out=[0;$size];
            for (dst,x) in out.chunks_exact_mut(BYTES).zip(state){dst.copy_from_slice(&x.to_be_bytes())}
            out
        }
    }
}
sha2!(sha256, u32, u64, 32, 64, 0, 32, 7, 18, 3, 17, 19, 10, 2, 13, 22, 6, 11, 25);
sha2!(sha384, u64, u128, 48, 80, 8, 0, 1, 8, 7, 19, 61, 6, 28, 34, 39, 14, 18, 41);
sha2!(sha512, u64, u128, 64, 80, 0, 0, 1, 8, 7, 19, 61, 6, 28, 34, 39, 14, 18, 41);
