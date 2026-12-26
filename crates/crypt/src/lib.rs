//! Cifrado estándar de PDF V1-V5
mod cipher;
mod hash;
use cipher::Aes;
pub use cipher::rc4;
use gr_base::{Error, Result, try_vec};
pub use hash::{md5, sha256, sha384, sha512};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Identity,
    Rc4,
    AesV2,
    AesV3,
}

/// Campos del diccionario Standard. Longitud en bits, nombres sin barra inicial.
/// En CF se traduce None a Identity y V2 a Rc4.
#[derive(Debug, Clone)]
pub struct EncryptParams {
    pub v: u8,
    pub r: u8,
    pub length: usize,
    pub p: i32,
    pub o: Vec<u8>,
    pub u: Vec<u8>,
    pub oe: Vec<u8>,
    pub ue: Vec<u8>,
    pub encrypt_metadata: bool,
    pub stm_f: Vec<u8>,
    pub str_f: Vec<u8>,
    pub cf: Vec<(Vec<u8>, Method)>,
}
impl Default for EncryptParams {
    fn default() -> Self {
        Self {
            v: 0,
            r: 0,
            length: 0,
            p: -4,
            o: vec![],
            u: vec![],
            oe: vec![],
            ue: vec![],
            encrypt_metadata: true,
            stm_f: vec![],
            str_f: vec![],
            cf: vec![],
        }
    }
}
const PAD: [u8; 32] = [
    0x28, 0xbf, 0x4e, 0x5e, 0x4e, 0x75, 0x8a, 0x41, 0x64, 0, 0x4e, 0x56, 0xff, 0xfa, 1, 8, 0x2e, 0x2e, 0, 0xb6, 0xd0,
    0x68, 0x3e, 0x80, 0x2f, 0x0c, 0xa9, 0xfe, 0x64, 0x53, 0x69, 0x7a,
];
const INVALID: Error = Error::Syntax("diccionario de cifrado");
const PASSWORD: Error = Error::Unsupported("contraseña no vacía");

fn join(parts: &[&[u8]]) -> Result<Vec<u8>> {
    let n = parts.iter().try_fold(0usize, |x, s| x.checked_add(s.len())).ok_or(Error::Limit("cifrado"))?;
    let mut result = try_vec(n, 0)?;
    let mut i = 0;
    for s in parts {
        result[i..i + s.len()].copy_from_slice(s);
        i += s.len()
    }
    Ok(result)
}
fn legacy(p: &EncryptParams, id: &[u8]) -> Result<Vec<u8>> {
    let n = match (p.v, p.length) {
        (1, _) | (_, 0) => 5,
        (_, bits @ 40..=128) if bits % 8 == 0 => bits / 8,
        _ => return Err(INVALID),
    };
    if p.o.len() != 32 || p.u.len() < if p.r == 2 { 32 } else { 16 } {
        return Err(INVALID);
    }
    let metadata: &[u8] = if p.r == 4 && !p.encrypt_metadata { &[255; 4] } else { &[] };
    let mut k = md5(&join(&[&PAD, &p.o, &p.p.to_le_bytes(), id, metadata])?);
    if p.r >= 3 {
        for _ in 0..50 {
            k = md5(&k[..n])
        }
    }
    let mut check = if p.r == 2 { PAD.to_vec() } else { md5(&join(&[&PAD, id])?).to_vec() };
    for i in 0..if p.r == 2 { 1 } else { 20 } {
        rc4(&k.map(|x| x ^ i)[..n], &mut check)?;
    }
    if !p.u.starts_with(&check) {
        return Err(PASSWORD);
    }
    Ok(k[..n].to_vec())
}

/// Algoritmo 2.B con contraseña vacía; `user` son los 48 bytes de /U si es la de propietario. El byte final
/// limita el bucle a 287 rondas.
fn salted(r: u8, salt: &[u8], user: &[u8]) -> Result<[u8; 32]> {
    let initial = sha256(&join(&[salt, user])?);
    if r == 5 {
        return Ok(initial);
    }
    let mut k = initial.to_vec();
    let mut e = [0; 64 * (64 + 48)];
    for round in 1..=287 {
        let n = k.len() + user.len();
        let data = &mut e[..n * 64];
        for chunk in data.chunks_exact_mut(n) {
            chunk[..k.len()].copy_from_slice(&k);
            chunk[k.len()..].copy_from_slice(user);
        }
        Aes::new(&k[..16])?.cbc(k[16..32].try_into().unwrap(), data, false)?;
        let selector = data[..16].iter().map(|&v| v as usize).sum::<usize>() % 3;
        k.clear();
        match selector {
            0 => k.extend_from_slice(&sha256(data)),
            1 => k.extend_from_slice(&sha384(data)),
            _ => k.extend_from_slice(&sha512(data)),
        }
        if round >= 64 && round >= data[data.len() - 1] as usize + 32 {
            return Ok(k[..32].try_into().unwrap());
        }
    }
    Err(INVALID)
}
/// Prueba la contraseña vacía como de usuario y como de propietario. /Perms no se comprueba: el resumen ya
/// autentica, y hay productores que lo escriben mal.
fn modern(p: &EncryptParams) -> Result<Vec<u8>> {
    if p.u.len() < 48 || p.ue.len() != 32 {
        return Err(INVALID);
    }
    for (hash, wrapped, user) in [(&p.u, &p.ue, &[][..]), (&p.o, &p.oe, &p.u[..48])] {
        if hash.len() >= 48 && wrapped.len() == 32 && salted(p.r, &hash[32..40], user)? == hash[..32] {
            let mut key = wrapped.clone();
            Aes::new(&salted(p.r, &hash[40..48], user)?)?.cbc([0; 16], &mut key, true)?;
            return Ok(key);
        }
    }
    Err(PASSWORD)
}

#[derive(Clone)]
pub struct Decryptor {
    key: Vec<u8>,
    stm: Method,
    string: Method,
    cf: Vec<(Vec<u8>, Method)>,
    pub encrypt_metadata: bool,
}
fn method(cf: &[(Vec<u8>, Method)], name: &[u8]) -> Result<Method> {
    if name.is_empty() || name == b"Identity" {
        return Ok(Method::Identity);
    }
    cf.iter().find(|(k, _)| k == name).map(|(_, m)| *m).ok_or(Error::Unsupported("filtro criptográfico"))
}
impl Decryptor {
    pub fn new(p: &EncryptParams, id0: &[u8]) -> Result<Self> {
        let (stm, string) =
            if p.v < 4 { (Method::Rc4, Method::Rc4) } else { (method(&p.cf, &p.stm_f)?, method(&p.cf, &p.str_f)?) };
        let key = match (p.v, p.r) {
            (1..=3, 2..=3) | (4, 4) => legacy(p, id0),
            (5, 5..=6) => modern(p),
            _ => return Err(INVALID),
        };
        let key = match key {
            // Solo van cifrados los adjuntos (/EFF): las páginas se leen sin la clave.
            Err(e) if e == PASSWORD && (stm, string) == (Method::Identity, Method::Identity) => Vec::new(),
            key => key?,
        };
        let mut cf = Vec::new();
        cf.try_reserve_exact(p.cf.len()).map_err(|_| Error::Limit("CF"))?;
        for (k, v) in &p.cf {
            cf.push((join(&[k])?, *v))
        }
        Ok(Self { key, stm, string, cf, encrypt_metadata: p.v < 4 || p.encrypt_metadata })
    }
    pub fn decrypt_string(&self, num: u32, r#gen: u16, data: &[u8]) -> Result<Vec<u8>> {
        self.decrypt(num, r#gen, self.string, data)
    }
    /// El llamante omite los streams Metadata cuando encrypt_metadata es falso.
    pub fn decrypt_stream(&self, num: u32, r#gen: u16, crypt_filter: Option<&[u8]>, data: &[u8]) -> Result<Vec<u8>> {
        self.decrypt(num, r#gen, self.mode(crypt_filter)?, data)
    }
    fn mode(&self, crypt_filter: Option<&[u8]>) -> Result<Method> {
        crypt_filter.map_or(Ok(self.stm), |name| method(&self.cf, name))
    }
    /// Nanosegundos que tarda [`Self::decrypt_stream`] por byte.
    pub fn stream_cost(&self, crypt_filter: Option<&[u8]>) -> u64 {
        match self.mode(crypt_filter) {
            Ok(Method::AesV2) => 12,
            Ok(Method::AesV3) => 16,
            _ => 1,
        }
    }
    fn decrypt(&self, num: u32, generation: u16, mode: Method, data: &[u8]) -> Result<Vec<u8>> {
        if mode == Method::Identity {
            return join(&[data]);
        }
        let digest;
        let key = if mode == Method::AesV3 {
            if self.key.len() != 32 {
                return Err(INVALID);
            }
            &self.key[..]
        } else {
            if self.key.len() > 16 {
                return Err(INVALID);
            }
            let salt: &[u8] = if mode == Method::AesV2 { b"sAlT" } else { &[] };
            digest = md5(&join(&[&self.key, &num.to_le_bytes()[..3], &generation.to_le_bytes(), salt])?);
            &digest[..(self.key.len() + 5).min(16)]
        };
        if mode == Method::Rc4 {
            let mut plain = join(&[data])?;
            rc4(key, &mut plain)?;
            return Ok(plain);
        }
        // Un flujo cortado da los bloques enteros que tenga; sin relleno válido no se recorta nada.
        let Some((iv, body)) = data.split_first_chunk() else { return Ok(Vec::new()) };
        let mut plain = join(&[&body[..body.len() & !15]])?;
        Aes::new(key)?.cbc(*iv, &mut plain, true)?;
        let n = plain.last().map_or(0, |&n| n as usize);
        if (1..=16).contains(&n) && plain[plain.len() - n..].iter().all(|&x| x as usize == n) {
            plain.truncate(plain.len() - n);
        }
        Ok(plain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }
    #[test]
    fn vectors() {
        let mut zeros = [0; 16];
        rc4(&[1, 2, 3, 4, 5], &mut zeros).unwrap();
        assert_eq!(zeros.as_slice(), hex("b2396305f03dc027ccc3524a0a1118a8"));
        for (key, result) in [
            ("2b7e151628aed2a6abf7158809cf4f3c", "7649abac8119b246cee98e9b12e9197d"),
            ("603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4", "f58c4c04d6e5f1ba779eabfb5f7bfbd6"),
        ] {
            let aes = Aes::new(&hex(key)).unwrap();
            let iv = std::array::from_fn(|i| i as u8);
            let input = hex("6bc1bee22e409f96e93d7e117393172a");
            let mut data = input.clone();
            aes.cbc(iv, &mut data, false).unwrap();
            assert_eq!(data, hex(result));
            aes.cbc(iv, &mut data, true).unwrap();
            assert_eq!(data, input);
        }
    }
}
