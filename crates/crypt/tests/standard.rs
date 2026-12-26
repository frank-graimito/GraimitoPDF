use gr_crypt::*;
fn bytes(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap()).collect()
}
#[test]
fn standard_pdf() {
    for line in include_str!("qpdf.txt").lines() {
        let f: Vec<_> = line.split_ascii_whitespace().collect();
        let r = f[1].parse().unwrap();
        let name = b"StdCF".to_vec();
        let mode = if r >= 5 { Method::AesV3 } else { Method::AesV2 };
        let p = EncryptParams {
            v: f[0].parse().unwrap(),
            r,
            length: f[2].parse().unwrap(),
            p: f[3].parse().unwrap(),
            encrypt_metadata: f[4] == "1",
            o: bytes(f[6]),
            u: bytes(f[7]),
            ue: bytes(f[8]),
            stm_f: name.clone(),
            str_f: name.clone(),
            cf: vec![(name, mode)],
            ..Default::default()
        };
        let d = Decryptor::new(&p, &bytes(f[5])).unwrap();
        assert_eq!(d.encrypt_metadata, p.encrypt_metadata);
        assert_eq!(d.decrypt_string(1, 0, &bytes(f[10])).unwrap(), b"vector de cadena");
        let body = bytes(f[12]);
        assert_eq!(d.decrypt_stream(f[11].parse().unwrap(), 0, None, &body).unwrap(), b"vector de flujo!\n");
        assert_eq!(d.decrypt_stream(5, 0, Some(b"Identity"), &body).unwrap(), body);
        if r >= 4 {
            // Cortado: sin vector inicial, solo con él o a medio bloque, no hay nada que devolver.
            for n in [15, 16, 31] {
                assert_eq!(d.decrypt_stream(5, 0, Some(b"StdCF"), &body[..n]).unwrap(), b"");
            }
        }
        let mut bad = p;
        bad.u[0] ^= 1;
        assert!(Decryptor::new(&bad, &bytes(f[5])).is_err());
        if r >= 4 {
            // Con solo los adjuntos cifrados, las páginas se leen sin contraseña.
            (bad.stm_f, bad.str_f) = (b"Identity".to_vec(), Vec::new());
            let d = Decryptor::new(&bad, &bytes(f[5])).unwrap();
            assert_eq!(d.decrypt_stream(5, 0, None, &body).unwrap(), body);
            assert!(d.decrypt_stream(5, 0, Some(b"StdCF"), &body).is_err());
        }
    }
}

/// Contraseña de usuario «secreta» y de propietario vacía, cifrado con qpdf: dos ceros comprimidos con zlib.
#[test]
fn empty_owner_password() {
    let name = b"StdCF".to_vec();
    let p = EncryptParams {
        v: 5,
        r: 6,
        o: bytes("b12f2be46f1d436d8a20479df16a093b780f2c5d5f91c4c783bbef6cc1f54f383bf8ff853adbb7a8f3bd3e59b21249cc"),
        u: bytes("b62d3c71ab6249f84b50f36a5554f94e9937eff5e0ed98fbce8069351ea493dfef131cfd4fc8b01b6d7993cb302ee5c6"),
        oe: bytes("892f7c5c18924b5d5fc140c56d4b925ab255f91e5c733e539c7e6d9776dc95ae"),
        ue: bytes("1445bd0e637d608d3f8ae7bf6d5634110c449d9ba43c598fb2bca5f54168a265"),
        stm_f: name.clone(),
        cf: vec![(name, Method::AesV3)],
        ..Default::default()
    };
    let body = bytes("f6657c863dd95f6d7b8f1da0a4ae31be1f1f9daa0124dea9f9e02266c3defad2");
    assert_eq!(
        Decryptor::new(&p, b"").unwrap().decrypt_stream(1, 0, None, &body).unwrap(),
        b"\x78\x9c\x63\x60\0\0\0\x02\0\x01"
    );
}

#[test]
fn hashlib() {
    let py = std::process::Command::new("python3")
        .arg("-c")
        .arg(
            r#"
import hashlib,random,sys
noise=random.Random(13790).randbytes(32768)
sys.stdout.buffer.write(noise)
for pattern in [b"El texto de la pagina.",noise,b'\0',bytes(range(256))]:
    for size in [0,1,55,56,63,64,111,112,127,128,32767,32768,32769,67108865]:
        data=(pattern*(size//len(pattern)+1))[:size]
        for h in [hashlib.md5,hashlib.sha256,hashlib.sha384,hashlib.sha512]:
            sys.stdout.buffer.write(h(data).digest())
"#,
        )
        .output()
        .unwrap();
    assert!(py.status.success());
    let (noise, mut expected) = py.stdout.split_at(32768);
    let series = std::array::from_fn::<u8, 256, _>(|i| i as u8);
    for pattern in [b"El texto de la pagina.".as_slice(), noise, b"\0", &series] {
        for size in [0usize, 1, 55, 56, 63, 64, 111, 112, 127, 128, 32767, 32768, 32769, 67108865] {
            let mut data = pattern.repeat(size.div_ceil(pattern.len()));
            data.truncate(size);
            for hash in [md5(&data).as_slice(), &sha256(&data), &sha384(&data), &sha512(&data)] {
                assert_eq!(hash, &expected[..hash.len()]);
                expected = &expected[hash.len()..]
            }
        }
    }
    assert!(expected.is_empty());
}
