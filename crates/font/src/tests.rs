use super::*;
use gr_base::Point;
use std::{hint::black_box, path::PathBuf, process::Command, time::Instant};

fn embedded(data: &[u8]) -> FontSpec {
    FontSpec {
        subtype: "TrueType".into(),
        encoding: "WinAnsiEncoding".into(),
        program: Some(Arc::from(data)),
        ..Default::default()
    }
}

#[test]
fn simple_and_cache() {
    let bytes = substitute::FACES[0];
    let font = Font::load(
        &FontSpec {
            first_char: 65,
            widths: vec![737.],
            differences: vec![(66, "uni0041.alt".into())],
            ..embedded(bytes)
        },
        &mut 0,
    )
    .unwrap();
    let v: Vec<_> = font.decode(b"AB").collect();
    assert_eq!(v[0].width, 737.);
    assert_eq!(v[0].gid, v[1].gid);
    assert_ne!(v[0].gid, 0);
    let a = font.outline(v[0].gid).unwrap();
    assert!(Arc::ptr_eq(&a, &font.outline(v[0].gid).unwrap()));
    assert!(font.is_space(32));
    assert_eq!(names::unicode("uniééé"), None);
    assert_eq!(names::unicode("u1F600"), Some(0x1f600));
    let t3 = Font::load(
        &FontSpec {
            subtype: "Type3".into(),
            differences: vec![(42, "custom".into())],
            widths: vec![300.],
            first_char: 42,
            ..Default::default()
        },
        &mut 0,
    )
    .unwrap();
    assert_eq!(t3.glyph_name(42), Some("custom"));
    assert_eq!(t3.decode(b"*").next().unwrap().width, 300.);
    assert!(t3.outline(42).is_none());
}

#[test]
fn symbolic_private_plane_and_post_fallback() {
    let mut data = substitute::FACES[0].to_vec();
    let face = Face::parse(&data).unwrap();
    let map = face.table(b"cmap");
    let at = map.as_ptr() as usize - data.as_ptr() as usize;
    let record = [0, 0, 0, 1, 0, 3, 0, 0, 0, 0, 0, 12, 0, 6, 0, 12, 0, 0, 240, 1, 0, 1, 0, 37];
    data[at..at + record.len()].copy_from_slice(&record);
    let mut spec = embedded(&data);
    spec.descriptor.flags = 4;
    spec.encoding.clear();
    spec.to_unicode = Some(Arc::from(&b"1 beginbfchar <01><0041> endbfchar"[..]));
    let font = Font::load(&spec, &mut 0).unwrap();
    assert_eq!(font.decode(&[1]).next().unwrap().gid, 37);
    spec.descriptor.flags = 32;
    spec.encoding = "WinAnsiEncoding".into();
    let font = Font::load(&spec, &mut 0).unwrap();
    assert_eq!(font.decode(b"A").next().unwrap().gid, 36);
    data[at + 5] = 3;
    data[at + 7] = 1;
    data[at + 18] = 0;
    data[at + 19] = 65;
    assert_eq!(Font::load(&embedded(&data), &mut 0).unwrap().decode(b"A").next().unwrap().gid, 37);
}

#[test]
fn standard_fonts() {
    for (base, code, w) in [
        ("Helvetica-Bold", b'M', 833.),
        ("Helvetica-Bold", b'I', 278.),
        ("Times-Roman", b'A', 722.),
        ("Courier-Oblique", b'i', 600.),
        ("ZapfDingbats", 33, 974.),
        ("Symbol", 65, 722.),
    ] {
        let font = Font::load(&FontSpec { base_font: base.into(), ..Default::default() }, &mut 0).unwrap();
        let g = font.decode(&[code]).next().unwrap();
        assert_eq!(g.width, w, "{base}");
        assert_ne!(g.gid as u16, 0, "{base}");
        assert!(!font.outline(g.gid).unwrap().is_empty());
    }
}

#[test]
fn mixed_vertical_and_inherited() {
    let mut spec = embedded(substitute::FACES[0]);
    spec.subtype = "Type0".into();
    spec.encoding.clear();
    spec.use_cmap.push(Arc::from(&b"2 begincodespacerange <00><7F> <8000><FFFF> endcodespacerange 1 begincidrange <8100><81FF> 10 endcidrange"[..]));
    spec.cmap = Some(Arc::from(&b"/WMode 1 def 2 begincidchar <20> 2 <8123> 1 endcidchar"[..]));
    spec.w = vec![(1, 10, 600.)];
    spec.w2 = vec![(1, 1, [-850., 20., 990.])];
    spec.cid_to_gid_map = Some(Arc::from(&[0, 0, 0, 36, 0, 3][..]));
    let font = Font::load(&spec, &mut 0).unwrap();
    let v: Vec<_> = font.decode(&[32, 129, 35, 129, 36, 129]).collect();
    assert!(font.is_space(32));
    assert_eq!(v.len(), 4);
    assert_eq!(v[0].vertical, Some(Vertical { w1y: -1000., v1x: 300., v1y: 880. }));
    assert_eq!(
        v[1],
        Glyph {
            code: 0x8123,
            code_len: 2,
            gid: 36,
            width: 600.,
            vertical: Some(Vertical { w1y: -850., v1x: 20., v1y: 990. })
        }
    );
    assert_eq!(v[2].gid, 0);
    assert_eq!(v[3].code_len, 1);
    // Lo que no tiene letra sale con la que diga `notdefrange`, la misma para todo el tramo (§9.7.6.3).
    let mut m = CMap::default();
    let source = b"1 begincodespacerange <0000><FFFF> endcodespacerange 1 begincidrange <0010><0012> 7 endcidrange \
        1 beginnotdefrange <0000><00FF> 3 endnotdefrange 1 beginnotdefchar <0100> 4 endnotdefchar";
    m.parse(source, &mut 0).unwrap();
    let cids = [[0, 17], [0, 32], [0, 200], [1, 0], [1, 1]].map(|c| m.next(&c).2);
    assert_eq!(cids, [8, 3, 3, 4, 0]);
    let mut m = CMap::default();
    m.parse(b"/Identity-V usecmap 1 begincidrange <0010><0020> 7 endcidrange", &mut 0).unwrap();
    assert_eq!(m.next(&[0, 17]), (17, 2, 8));
    assert!(m.vertical);
    let m = CMap::named("90ms-RKSJ-V");
    assert!(m.vertical);
    let (_, n, cid) = m.next(&[0x82, 0xa0]);
    assert_eq!((n, cid), (2, 843));
    assert_eq!(m.cid_unicode(cid), Some('あ' as u32));
    for name in ["UniGB-UCS2-H", "UniJIS-UTF16-H", "UniKS-UCS2-H", "UniCNS-UCS2-H"] {
        let m = CMap::named(name);
        assert_ne!(m.next(&[0x4e, 0]).2, 0, "{name}");
    }
}

#[test]
fn identity_substitute() {
    let f = Font::load(
        &FontSpec {
            subtype: "Type0".into(),
            encoding: "Identity-V".into(),
            to_unicode: Some(Arc::from(&b"1 beginbfrange <0010><0012>[<0041><0042><0043>]endbfrange"[..])),
            ..Default::default()
        },
        &mut 0,
    )
    .unwrap();
    assert!(!f.is_space(32));
    let g = f.decode(&[0, 17]).next().unwrap();
    assert_eq!(g.gid as u16, 37);
    assert_eq!(g.vertical.unwrap().v1x, 500.);
}

fn cff() -> Vec<u8> {
    let mut d = vec![
        1, 0, 4, 4, 0, 1, 1, 1, 2, 65, 0, 1, 1, 1, 5, 168, 15, 171, 17, 0, 1, 1, 1, 4, b'b', b'o', b'x', 0, 0, 0, 1,
        135, 0, 2, 1, 1, 2, 0, 14,
    ];
    d.extend([248, 136, 139, 139, 21, 239, 139, 139, 239, 39, 139, 5, 14]);
    d[37] = (d.len() - 37) as u8;
    d
}

fn encrypt(bytes: &mut [u8], mut r: u16) {
    for c in bytes {
        *c ^= (r >> 8) as u8;
        r = r.wrapping_add(u16::from(*c)).wrapping_mul(52845).wrapping_add(22719);
    }
}

fn type1(recursive: bool) -> Vec<u8> {
    let mut raw = b"%!PS\n/FontMatrix [0.002 0 0 0.001 0 0] def\ncurrentfile eexec\n".to_vec();
    let mut body = b"abcd /lenIV 4 def /Subrs 1 array dup 0 ".to_vec();
    let mut sub = vec![0, 0, 0, 0];
    if recursive {
        sub.extend([139, 10, 11]);
    } else {
        sub.extend([239, 139, 5, 11]);
    }
    encrypt(&mut sub, 4330);
    body.extend(format!("{} RD ", sub.len()).as_bytes());
    body.extend(sub);
    let mut cs = vec![1, 2, 3, 4, 139, 248, 136, 13, 139, 139, 21, 139, 10, 139, 239, 5, 39, 139, 5, 9, 14];
    encrypt(&mut cs, 4330);
    body.extend(format!(" NP /CharStrings 1 dict dup begin /box {} RD ", cs.len()).as_bytes());
    body.extend(cs);
    body.extend(b" ND end");
    encrypt(&mut body, 55665);
    raw.extend(body);
    raw
}

#[test]
fn charstrings() {
    for (bytes, scale) in [(cff(), 1.), (type1(false), 2.)] {
        let mut work = [0; 2];
        let f =
            Font::load(&FontSpec { differences: vec![(65, "box".into())], ..embedded(&bytes) }, &mut work[0]).unwrap();
        let g = f.decode(b"A").next().unwrap();
        assert_eq!(g.width, 500. * scale);
        // Sin /Widths hay que interpretar las letras para medirlas; con ellos, no.
        let widths = FontSpec { widths: vec![500.; 256], ..embedded(&bytes) };
        Font::load(&widths, &mut work[1]).unwrap();
        assert!(work[0] > work[1], "{work:?}");
        let b = f.outline(g.gid).unwrap().bounds();
        assert_eq!((b.x1, b.y1), (100. * scale, 100.));
    }
    let f = Font::load(&embedded(&type1(true)), &mut 0).unwrap();
    assert!(f.outline(0).is_none());
    let mut corrupt = cff();
    corrupt[37] = 1;
    assert!(Font::load(&embedded(&corrupt), &mut 0).is_err());
}

#[test]
fn subset_names_and_explicit_cff_map() {
    let f = Font::load(&FontSpec { differences: vec![(65, "g37".into())], ..embedded(substitute::FACES[0]) }, &mut 0)
        .unwrap();
    assert_eq!(f.decode(b"A").next().unwrap().gid, 37);
    let f = Font::load(
        &FontSpec {
            subtype: "Type0".into(),
            encoding: "Identity-H".into(),
            cid_to_gid_map: Some(Arc::from([0, 0, 0, 0, 0, 1])),
            program: Some(Arc::from(cff())),
            ..Default::default()
        },
        &mut 0,
    )
    .unwrap();
    assert_eq!(f.decode(&[0, 2]).next().unwrap().gid, 1);
}

#[test]
fn reordered_loca() {
    let mut data = substitute::FACES[0].to_vec();
    let face = Face::parse(&data).unwrap();
    let loca = face.table(b"loca");
    let stride = if sfnt::word(face.table(b"head"), 50) == Some(0) { 2 } else { 4 };
    let start = loca.as_ptr() as usize - data.as_ptr() as usize + 37 * stride;
    let expected = face.outline(36).0.unwrap();
    data[start..start + stride].fill(0);
    assert_eq!(Face::parse(&data).unwrap().outline(36).0.unwrap(), expected);
}

#[test]
fn cid_and_global_subr() {
    // ROS, charset, CharStrings, FDArray y FDSelect. El charstring llama a la primera subrutina.
    let mut data = vec![
        1, 0, 4, 4, 0, 1, 1, 1, 2, 65, 0, 1, 1, 1, 16, 139, 139, 139, 12, 30, 181, 15, 184, 17, 198, 12, 36, 203, 12,
        37, 0, 0, 0, 1, 1, 1, 6, 239, 139, 5, 11, 11,
    ];
    assert_eq!(data.len(), 42);
    data.extend([0, 0, 77, 0, 2, 1, 1, 2, 9, 14, 139, 139, 21, 32, 29, 14, 14, 0, 1, 1, 1, 1, 0, 0, 0]);
    let font = Font::load(
        &FontSpec {
            subtype: "Type0".into(),
            encoding: "Identity-H".into(),
            program: Some(Arc::from(data.clone())),
            ..Default::default()
        },
        &mut 0,
    )
    .unwrap();
    assert_eq!(font.decode(&[0, 77]).next().unwrap().gid, 1);
    assert_eq!(font.outline(1).unwrap().bounds().x1, 100.);
    data[37..40].copy_from_slice(&[32, 29, 11]);
    let font = Font::load(&embedded(&data), &mut 0).unwrap();
    assert!(font.outline(1).is_none());
}

/// Una incrustada que dice llamarse Symbol no es la Symbol estándar: manda la codificación de su programa.
#[test]
fn embedded_symbol_keeps_its_encoding() {
    let mut d =
        b"%!PS\n/Encoding 256 array\ndup 97 /B put\nreadonly def /lenIV -1 def /CharStrings 2 dict begin ".to_vec();
    for name in ["A", "B"] {
        d.extend(format!("/{name} 7 RD ").as_bytes());
        d.extend([139, 139, 21, 149, 139, 5, 14]);
        d.extend(b" ND ");
    }
    let spec = FontSpec { subtype: "Type1".into(), base_font: "Symbol".into(), encoding: "".into(), ..embedded(&d) };
    assert_eq!(Font::load(&spec, &mut 0).unwrap().decode(b"a").next().unwrap().gid, 1);
}

#[test]
fn seac_and_flex() {
    let mut d = b"%!PS\n/lenIV -1 def /CharStrings 4 dict begin ".to_vec();
    for (name, code) in [
        ("A", &[139, 139, 21, 149, 139, 5, 14][..]),
        ("acute", &[139, 139, 21, 139, 149, 5, 14]),
        ("Aacute", &[139, 159, 169, 204, 247, 86, 12, 6]),
        ("B", &[139, 139, 139, 205, 247, 86, 12, 6]),
    ] {
        d.extend(format!("/{name} {} RD ", code.len()).as_bytes());
        d.extend(code);
        d.extend(b" ND ");
    }
    let p = Program::type1(&d).unwrap();
    let path = p.outline(2).0.unwrap();
    assert_eq!((path.bounds().x1, path.bounds().y1), (20., 40.));
    assert!(p.outline(3).0.is_none());
    let mut data = cff();
    data.truncate(39);
    data.extend([139, 139, 21, 140, 141, 142, 143, 144, 145, 146, 12, 34, 14]);
    data[37] = (data.len() - 37) as u8;
    let p = Program::cff(data.into()).unwrap();
    let path = p.outline(1).0.unwrap();
    assert_eq!((path.len(), path.bounds().x1), (4, 25.));
}

#[test]
fn mutations() {
    let mut x = 0xc31f8f1d_u32;
    let mut random = || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x as usize
    };
    let cff = cff();
    let t1 = type1(false);
    let samples = [substitute::FACES[0], substitute::FACES[4], &cff, &t1];
    for i in 0..20000 {
        let sample = samples[i % 4];
        let mut d = sample.to_vec();
        let mut gid = 1;
        let mut range = 0..d.len();
        if i % 4 < 2 {
            gid = random() % 2000;
            let face = Face::parse(sample).unwrap();
            let loca = face.table(b"loca");
            let glyf = face.table(b"glyf");
            let offset = glyf.as_ptr() as usize - sample.as_ptr() as usize;
            let a = offset + sfnt::long(loca, 4 * gid).unwrap() as usize;
            let b = offset + sfnt::long(loca, 4 * gid + 4).unwrap() as usize;
            if i % 8 < 2 && b > a && b <= d.len() {
                range = a..b;
            } else {
                range = 0..256;
            }
        }
        for _ in 0..1 + random() % 6 {
            let at = range.start + random() % range.len();
            d[at] ^= (1 + random() % 255) as u8;
        }
        if random() % 7 == 0 {
            d.truncate(random() % d.len());
        }
        if let Ok(font) = Font::load(
            &FontSpec {
                subtype: "Type0".into(),
                encoding: "Identity-H".into(),
                program: Some(d.into()),
                ..Default::default()
            },
            &mut 0,
        ) {
            black_box(font.outline(gid as u32));
            black_box(font.outline(0));
        }
    }
}

fn noto() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap()).join("Projects/pdf-arena-ref/arena/fuentes/NotoSans-Regular.ttf")
}

#[test]
#[ignore = "requiere fontTools y fuentes locales"]
fn reference() {
    let root = noto();
    let python = root.ancestors().nth(3).unwrap().join("venv/bin/python");
    let mut paths = vec![root];
    paths.extend(
        std::fs::read_dir("data")
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "ttf")),
    );
    for file in ["Arial.ttf", "Impact.ttf", "Times New Roman Bold.ttf", "Arial Narrow.ttf", "STIXGeneral.otf"] {
        paths.push(PathBuf::from("/System/Library/Fonts/Supplemental").join(file));
    }
    let mut total = 0;
    for path in paths {
        let out = Command::new(&python).arg("reference.py").arg(&path).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let mut s = out.stdout.as_slice();
        fn get<const N: usize>(s: &mut &[u8]) -> [u8; N] {
            let (v, next) = s.split_at(N);
            *s = next;
            v.try_into().unwrap()
        }
        let data = std::fs::read(&path).unwrap();
        let face = Face::parse(&data).unwrap();
        let font = Font::load(&embedded(&data), &mut 0).unwrap();
        let n = u32::from_be_bytes(get(&mut s));
        let mut points = 0;
        for gid in 0..n {
            let width = f64::from_be_bytes(get(&mut s));
            assert_eq!(face.advance(gid as u16), Some(width), "{path:?}: {gid}");
            let count = u32::from_be_bytes(get(&mut s)) as usize;
            let outline = font.outline(gid).unwrap_or_else(|| panic!("{path:?} gid {gid}"));
            if let Source::PostScript(p) = &font.source {
                assert_eq!(p.advance(gid as u16).0, Some(width), "{path:?} gid {gid}");
                let mut expected = Path::new();
                for _ in 0..count {
                    let [op] = get(&mut s);
                    let mut pt = || {
                        points += 1;
                        Point { x: f64::from_be_bytes(get(&mut s)), y: f64::from_be_bytes(get(&mut s)) }
                    };
                    match op {
                        0 => expected.move_to(pt()),
                        1 => expected.line_to(pt()),
                        2 => expected.curve_to(pt(), pt(), pt()),
                        _ => expected.close(),
                    }
                }
                assert_eq!(*outline, expected, "{path:?} gid {gid}");
            } else {
                let ends = u32::from_be_bytes(get(&mut s)) as usize;
                let (pts, contours) = face.points(gid as u16);
                assert_eq!((pts.len(), contours.len()), (count, ends), "{path:?}: {gid}");
                for (pt, on) in pts {
                    let expected = Point { x: f64::from_be_bytes(get(&mut s)), y: f64::from_be_bytes(get(&mut s)) };
                    assert_eq!((pt, on), (expected, get::<1>(&mut s)[0] != 0), "{path:?} gid {gid}");
                }
                points += count;
                for end in contours {
                    assert_eq!(end, u32::from_be_bytes(get(&mut s)) as usize);
                }
            }
        }
        total += n;
        assert!(s.is_empty());
        println!("{path:?}: {n} glifos, {points} puntos");
    }
    println!("{total} glifos exactos");
}

#[test]
#[ignore = "ejecutar con turno.py --medir y perfil release"]
fn timing() {
    let data = std::fs::read(noto()).unwrap();
    let spec = embedded(&data);
    let start = Instant::now();
    for _ in 0..100 {
        black_box(Font::load(&spec, &mut 0).unwrap());
    }
    println!("carga {:.3} µs/fuente", start.elapsed().as_secs_f64() * 1e4);
    let font = Font::load(&spec, &mut 0).unwrap();
    let bytes = (32..=255).collect::<Vec<_>>();
    let gids: Vec<_> = font.decode(&bytes).map(|g| g.gid).collect();
    for cold in [true, false] {
        let start = Instant::now();
        for _ in 0..200 {
            if cold {
                *font.cache.lock().unwrap() = Cache::default();
            }
            for &gid in &gids {
                black_box(font.outline(gid).unwrap());
            }
        }
        println!(
            "contorno frío={cold}: {:.3} µs/glifo",
            start.elapsed().as_secs_f64() * 1e6 / (200 * gids.len()) as f64
        );
    }
    let start = Instant::now();
    for _ in 0..200 {
        let mut at = 0.;
        for g in font.decode(&bytes) {
            let path = font.outline(g.gid).unwrap();
            black_box(path.transform(&Matrix::new(0.012, 0., 0., 0.012, at, 0.)));
            at += g.width * 0.012;
        }
    }
    println!(
        "decodificación + caché + transformación {:.3} µs/glifo",
        start.elapsed().as_secs_f64() * 1e6 / (200 * gids.len()) as f64
    );
}

#[test]
fn truncated_pfb_trailer() {
    let raw = type1(false);
    let cut = raw.windows(6).position(|s| s == b"eexec\n").unwrap() + 6;
    let mut pfb = Vec::new();
    for (kind, part) in [(1, &raw[..cut]), (2, &raw[cut..])] {
        pfb.extend([128, kind]);
        pfb.extend((part.len() as u32).to_le_bytes());
        pfb.extend(part);
    }
    pfb.extend([128, 1, 20, 2, 0, 0]);
    assert!(Program::type1(&pfb).unwrap().outline(0).0.is_some());
}

#[test]
fn first_subr_wins() {
    let mut raw = type1(false);
    let cut = raw.windows(6).position(|s| s == b"eexec\n").unwrap() + 6;
    let mut body = raw.split_off(cut);
    let mut key = 55665u16;
    for b in &mut body {
        let c = *b;
        *b ^= (key >> 8) as u8;
        key = key.wrapping_add(u16::from(c)).wrapping_mul(52845).wrapping_add(22719);
    }
    let mut empty = vec![0, 0, 0, 0, 11];
    encrypt(&mut empty, 4330);
    let at = body.windows(12).position(|s| s == b"/CharStrings").unwrap();
    body.splice(at..at, [b"/Subrs 1 array dup 0 5 RD ", &empty[..], b" NP "].concat());
    encrypt(&mut body, 55665);
    raw.extend(body);
    let same = |d: &[u8]| Program::type1(d).unwrap().outline(0).0.unwrap().bounds();
    assert_eq!(same(&raw), same(&type1(false)));
}

#[test]
fn encoding_longer_than_font() {
    let mut d = cff();
    // Offset de Encoding en el Top DICT; charset y CharStrings se corren dos bytes.
    d[14] = 7;
    d[15] += 2;
    d[17] += 2;
    let at = d.len() as u8 + 2;
    d.splice(19..19, [at + 139, 16]);
    d.extend([0, 3, 65, 66, 67]);
    let p = Program::cff(Arc::from(d)).unwrap();
    assert_eq!((p.encoding.get(&65), p.encoding.get(&66)), (Some(&1), None));
}

#[test]
fn leftover_move_operands() {
    let mut d = cff();
    d.truncate(39);
    d.extend([248, 136, 139, 22, 12, 0, 189, 139, 139, 21, 239, 139, 139, 239, 39, 139, 5, 14]);
    d[37] = (d.len() - 37) as u8;
    let b = Program::cff(Arc::from(d)).unwrap().outline(1).0.unwrap().bounds();
    assert_eq!((b.x0, b.y0, b.x1, b.y1), (0., 0., 100., 100.));
}

#[test]
fn stream_encoding_on_simple_font() {
    let f = Font::load(
        &FontSpec {
            subtype: "Type1".into(),
            base_font: "Helvetica".into(),
            cmap: Some(Arc::from(&b"<0043> Tj"[..])),
            ..Default::default()
        },
        &mut 0,
    )
    .unwrap();
    let g: Vec<_> = f.decode(b"AB").collect();
    assert_eq!((g.len(), g[0].width), (2, 667.));
}

/// Un subtipo que anuncia más bytes de los que quedan en la tabla se usa hasta donde llega.
#[test]
fn cmap_longer_than_its_table() {
    let mut data = substitute::FACES[0].to_vec();
    let at = Face::parse(&data).unwrap().table(b"cmap").as_ptr() as usize - data.as_ptr() as usize;
    let record = [0, 0, 0, 1, 0, 3, 0, 1, 0, 0, 0, 12, 0, 6, 0, 40, 0, 0, 0, 65, 0, 1, 0, 37];
    data[at..at + record.len()].copy_from_slice(&record);
    let entry = (12..).step_by(16).find(|&k| data[k..].starts_with(b"cmap")).unwrap();
    data[entry + 12..entry + 16].copy_from_slice(&24u32.to_be_bytes());
    let mut spec = embedded(&data);
    spec.descriptor.flags = 32;
    spec.encoding = "WinAnsiEncoding".into();
    assert_eq!(Font::load(&spec, &mut 0).unwrap().decode(b"A").next().unwrap().gid, 37);
}

#[test]
fn symbol_only_cmap_ignores_names() {
    let mut data = substitute::FACES[0].to_vec();
    let at = Face::parse(&data).unwrap().table(b"cmap").as_ptr() as usize - data.as_ptr() as usize;
    let record = [0, 0, 0, 1, 0, 3, 0, 0, 0, 0, 0, 12, 0, 6, 0, 12, 0, 0, 240, 1, 0, 1, 0, 37];
    data[at..at + record.len()].copy_from_slice(&record);
    let mut spec = FontSpec { differences: vec![(1, "A".into())], ..embedded(&data) };
    spec.descriptor.flags = 4;
    assert_eq!(Font::load(&spec, &mut 0).unwrap().decode(&[1]).next().unwrap().gid, 37);
}

#[test]
fn substitute_only_condenses() {
    let bounds = |w| {
        let f = Font::load(
            &FontSpec {
                subtype: "Type1".into(),
                base_font: "Helvetica".into(),
                first_char: 72,
                widths: vec![w],
                ..Default::default()
            },
            &mut 0,
        )
        .unwrap();
        f.outline(f.decode(b"H").next().unwrap().gid).unwrap().bounds().x1
    };
    assert_eq!(bounds(1500.), bounds(800.));
    assert!(bounds(361.) < 0.51 * bounds(722.));
}

#[test]
fn truncated_truetype_is_rejected() {
    let data = substitute::FACES[0];
    let glyf = Face::parse(data).unwrap().table(b"glyf").as_ptr() as usize - data.as_ptr() as usize;
    assert!(Font::load(&embedded(&data[..glyf + 1000]), &mut 0).is_err());
}

#[test]
fn collection_member() {
    let two = [substitute::FACES[0], substitute::FACES[4]];
    let mut ttc = b"ttcf\0\x01\0\0\0\0\0\x02".to_vec();
    let second = 20 + two[0].len() as u32;
    ttc.extend([20u32.to_be_bytes(), second.to_be_bytes()].concat());
    for face in two {
        let base = ttc.len();
        ttc.extend(face);
        for i in 0..usize::from(face[5]) {
            let at = base + 12 + 16 * i + 8;
            let v = u32::from_be_bytes(ttc[at..at + 4].try_into().unwrap()) + base as u32;
            ttc[at..at + 4].copy_from_slice(&v.to_be_bytes());
        }
    }
    for (i, face) in two.iter().enumerate() {
        let (a, b) = (Face::nth(&ttc, i).unwrap(), Face::parse(face).unwrap());
        assert_eq!(a.advance(36), b.advance(36));
    }
    assert!(Face::nth(&ttc, 1 << 20).is_none());
}

#[test]
fn unembedded_cjk_uses_its_collection() {
    let mut m = CMap::named("Identity-H");
    assert_eq!(m.cid_unicode(843), None);
    m.collection("Japan1");
    assert_eq!(m.cid_unicode(843), Some('あ' as u32));
    m.collection("GB1");
    assert_eq!(m.cid_unicode(843), Some('あ' as u32));
    // El CID 34 de Japan1 es la A: la tiene cualquier sustituta, esté o no la del sistema.
    let spec = FontSpec {
        subtype: "Type0".into(),
        encoding: "Identity-H".into(),
        ordering: "Japan1".into(),
        ..Default::default()
    };
    let f = Font::load(&spec, &mut 0).unwrap();
    let g = f.decode(&[0, 34]).next().unwrap();
    assert_ne!(g.gid as u16, 0);
    assert!(!f.outline(g.gid).unwrap().is_empty());
}

#[test]
fn width_tables_are_paid_for() {
    let font = |w: Vec<_>, w2| {
        let mut work = 0;
        let spec = FontSpec {
            subtype: "Type0".into(),
            encoding: "Identity-V".into(),
            ordering: "Japan1".into(),
            w,
            w2,
            ..FontSpec::default()
        };
        (Font::load(&spec, &mut work).map_or(0, |f| f.tables), work)
    };
    let none = font(vec![], vec![]);
    let full = font(vec![(0, 65535, 500.)], vec![(0, 65535, [-1000., 500., 880.])]);
    assert!(none.0 < 1000 && full.0 >= 65536 * 40 && full.1 > none.1 + 65536);
    // Si no caben, lo hecho hasta ahí también.
    let failed = font(vec![(0, 65535, 500.); 100], vec![]);
    assert!(failed.0 == 0 && failed.1 >= 61 * 8192, "{failed:?}");
}

/// Trocear un programa o un CMap cuesta lo mismo acabe en una fuente o en un error.
#[test]
fn broken_streams_are_paid_for() {
    let paid = |spec: FontSpec| {
        let mut work = 0;
        assert!(Font::load(&spec, &mut work).is_err());
        work
    };
    let n = 100_000;
    assert!(paid(FontSpec { subtype: "Type1".into(), ..embedded(&b"dup ".repeat(n / 4)) }) >= 7 * n as u64);
    let cmap = |body: &[u8]| Some([body, b" /H usecmap".repeat(9).as_slice()].concat().into());
    let text = FontSpec { to_unicode: cmap(&b"a b ".repeat(n / 4)), ..FontSpec::default() };
    assert!(paid(text) >= 5 * n as u64);
    let codes = b"begincidchar".iter().copied().chain(b"<01>1 ".repeat(n)).collect::<Vec<_>>();
    let codes = paid(FontSpec { subtype: "Type0".into(), cmap: cmap(&codes), ..FontSpec::default() });
    assert!(codes >= 130 * n as u64);
    // Un código que parte en dos el rango en el que cae cambia cuatro veces la tabla.
    let split = |top: &str| {
        let list = (1..2000).map(|c| format!("<{:04x}>0 ", c * 21 % 65536)).collect::<String>();
        let body = format!("begincidrange {top} endcidrange begincidchar {list}");
        paid(FontSpec { subtype: "Type0".into(), cmap: cmap(body.as_bytes()), ..FontSpec::default() })
    };
    assert!(split("<0000><ffff>0") >= split("") + 2000 * 250);
}

/// Una línea de /Subrs y los nombres de un Type 3 ocupan un mega por fuente, y no salen en el tamaño de sus flujos.
#[test]
fn indexes_and_names_are_counted() {
    let program = b"%!PS\n/lenIV -1 def\n/Subrs 1\ndup 65535 0 RD  NP\n/CharStrings 1\n/a 2 RD \x8b\x0e ND\n";
    let spec = FontSpec { subtype: "Type1".into(), ..embedded(program) };
    assert!(Font::load(&spec, &mut 0).unwrap().tables >= 65536 * 16);
    let differences = (0..=255).map(|c| (c, "x".repeat(4000))).collect();
    let spec = FontSpec { subtype: "Type3".into(), differences, ..FontSpec::default() };
    assert!(Font::load(&spec, &mut 0).unwrap().tables >= 256 * 4000);
}

/// Buscar cada letra en un CMap propio cuesta más cuantos más rangos tenga; en los de siempre, nada que cobrar.
#[test]
fn searching_a_cmap_is_priced_by_its_size() {
    let search = |encoding: &str, cmap: Option<String>| {
        let spec = FontSpec {
            subtype: "Type0".into(),
            encoding: encoding.into(),
            cmap: cmap.map(|s| s.into_bytes().into()),
            ..FontSpec::default()
        };
        Font::load(&spec, &mut 0).unwrap().search
    };
    let codes =
        |n: u32, len: usize| (0..n).map(|i| format!("<{0:01$x}><{0:01$x}>", 2 * i, 2 * len)).collect::<String>();
    assert_eq!(search("Identity-H", None), 0);
    let space = "begincodespacerange <0000><ffff> endcodespacerange begincidchar ";
    let maps = search("", Some(format!("{space}{}", codes(4096, 2))));
    assert_eq!(maps, 12);
    // Si son las longitudes lo que hay que mirar, un byte suelto las prueba todas.
    let spaces = search("", Some(format!("begincodespacerange <00><00>{}{}", codes(4096, 2), codes(4096, 3))));
    assert_eq!(spaces, 72);
}
