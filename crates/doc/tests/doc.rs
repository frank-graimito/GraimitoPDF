//! PDFs montados a mano, byte a byte, para cada forma de xref y cada manera de mentir.
use gr_base::Error;
use gr_doc::{Doc, Obj, Ref};
use std::collections::BTreeMap;

type Objs = Vec<(u32, Vec<u8>)>;

fn o(n: u32, body: &str) -> (u32, Vec<u8>) {
    (n, body.as_bytes().to_vec())
}

fn stream(n: u32, dict: &str, data: &[u8]) -> (u32, Vec<u8>) {
    let mut b = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    b.extend_from_slice(data);
    b.extend_from_slice(b"\nendstream");
    (n, b)
}

/// Escribe los objetos y devuelve dónde ha quedado cada uno.
fn body(out: &mut Vec<u8>, objs: &Objs) -> BTreeMap<u32, usize> {
    let mut at = BTreeMap::new();
    for (n, b) in objs {
        at.insert(*n, out.len());
        out.extend(format!("{n} 0 obj\n").bytes());
        out.extend_from_slice(b);
        out.extend(b"\nendobj\n");
    }
    at
}

/// Añade una sección clásica con los objetos de `at`.
fn table(out: &mut Vec<u8>, at: &BTreeMap<u32, usize>, trailer: &str) -> usize {
    let (pos, size) = (out.len(), at.keys().max().unwrap() + 1);
    out.extend(format!("xref\n0 {size}\n").bytes());
    for n in 0..size {
        let line = at.get(&n).map_or("0000000000 65535 f \n".into(), |p| format!("{p:010} 00000 n \n"));
        out.extend(line.bytes());
    }
    out.extend(format!("trailer\n<< /Size {size} {trailer} >>\nstartxref\n{pos}\n%%EOF\n").bytes());
    pos
}

fn classic(objs: &Objs) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let at = body(&mut out, objs);
    table(&mut out, &at, "/Root 1 0 R");
    out
}

/// Dos páginas: la primera hereda caja y recursos; la segunda tiene las suyas, girada y con UserUnit.
fn two_pages() -> Objs {
    vec![
        o(1, "<< /Type /Catalog /Pages 2 0 R >>"),
        o(2, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 100] /Resources 6 0 R >>"),
        o(3, "<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>"),
        o(
            4,
            "<< /Type /Page /Parent 2 0 R /MediaBox [100 400 0 0] /CropBox [10 10 500 390] /Rotate -270 /UserUnit 2.5 >>",
        ),
        stream(5, "", b"0 0 10 10 re f"),
        o(6, "<< /ExtGState << >> >>"),
    ]
}

fn check_two_pages(doc: &Doc) {
    assert_eq!(doc.page_count(), 2);
    let p = doc.page(0).unwrap();
    assert_eq!((p.bbox.x1, p.bbox.y1, p.rotate, p.user_unit), (200.0, 100.0, 0, 1.0));
    assert_eq!(p.resources, Obj::Ref(Ref { num: 6, r#gen: 0 }));
    let contents = doc.at(&p.dict, b"Contents").unwrap();
    let data = doc.stream(contents.as_stream().unwrap(), 1 << 20).unwrap();
    assert_eq!(&*data.data, b"0 0 10 10 re f");
    assert!(data.complete && data.codec.is_none());
    let p = doc.page(1).unwrap();
    assert_eq!((p.bbox.x0, p.bbox.y0, p.bbox.x1, p.bbox.y1), (10.0, 10.0, 100.0, 390.0));
    assert_eq!((p.rotate, p.user_unit, p.id.num), (90, 2.5, 4));
    assert!(doc.page(2).is_err());
    assert_eq!(doc.get(Ref { num: 99, r#gen: 0 }).unwrap(), Obj::Null);
}

#[test]
fn classic_xref() {
    let pdf = classic(&two_pages());
    check_two_pages(&Doc::from_bytes(pdf.clone()).unwrap());
    // Desde disco, proyectado en memoria.
    let path = std::env::temp_dir().join(format!("gr-doc-{}.pdf", std::process::id()));
    std::fs::write(&path, &pdf).unwrap();
    check_two_pages(&Doc::open(&path).unwrap());
    std::fs::remove_file(&path).unwrap();
    assert!(matches!(Doc::open("/no/existe.pdf"), Err(Error::Io(_))));
}

/// Flujo /XRef sin comprimir con campos de 1, 4 y 2 bytes.
fn xref_stream(n: u32, at: &BTreeMap<u32, usize>, packed: &[(u32, u32, u32)], extra: &str) -> (u32, Vec<u8>) {
    let size = n + 1;
    let mut recs = vec![0u8; size as usize * 7];
    let mut put = |num: u32, kind: u8, a: u32, b: u16| {
        let r = &mut recs[num as usize * 7..][..7];
        r[0] = kind;
        r[1..5].copy_from_slice(&a.to_be_bytes());
        r[5..7].copy_from_slice(&b.to_be_bytes());
    };
    at.iter().for_each(|(&num, &pos)| put(num, 1, pos as u32, 0));
    packed.iter().for_each(|&(num, stm, i)| put(num, 2, stm, i as u16));
    stream(n, &format!("/Type /XRef /Size {size} /W [1 4 2] /Root 1 0 R {extra}"), &recs)
}

fn object_stream(n: u32, objs: &[(u32, &str)]) -> (u32, Vec<u8>) {
    let (mut head, mut data) = (String::new(), String::new());
    for (num, b) in objs {
        head += &format!("{num} {} ", data.len());
        data += &format!("{b}\n");
    }
    stream(n, &format!("/Type /ObjStm /N {} /First {}", objs.len(), head.len()), (head + &data).as_bytes())
}

/// Catálogo, nodo y páginas dentro de un object stream; solo los flujos quedan fuera.
fn packed_pages() -> (Objs, Vec<(u32, u32, u32)>) {
    let all = two_pages();
    let text = |n: usize| String::from_utf8(all[n].1.clone()).unwrap();
    let inside: Vec<(u32, String)> = [0, 1, 2, 3, 5].iter().map(|&i| (all[i].0, text(i))).collect();
    let refs: Vec<(u32, &str)> = inside.iter().map(|(n, b)| (*n, b.as_str())).collect();
    let packed = inside.iter().enumerate().map(|(i, (n, _))| (*n, 7, i as u32)).collect();
    (vec![all[4].clone(), object_stream(7, &refs)], packed)
}

#[test]
fn xref_stream_and_object_stream() {
    let (objs, packed) = packed_pages();
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut at = body(&mut out, &objs);
    let pos = out.len();
    at.insert(8, pos);
    body(&mut out, &vec![xref_stream(8, &at, &packed, "")]);
    out.extend(format!("startxref\n{pos}\n%%EOF").bytes());
    check_two_pages(&Doc::from_bytes(out.clone()).unwrap());
    // Sin el final hay que reconstruir: el catálogo sale del flujo /XRef y el resto de indexar el object stream.
    out.truncate(pos + 60);
    check_two_pages(&Doc::from_bytes(out).unwrap());
}

#[test]
fn hybrid_file() {
    let (objs, packed) = packed_pages();
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut at = body(&mut out, &objs);
    let stm = out.len();
    // El flujo /XRef solo declara lo comprimido; la tabla, lo demás (y da por libre el resto).
    body(&mut out, &vec![xref_stream(8, &BTreeMap::new(), &packed, "")]);
    at.insert(8, stm);
    table(&mut out, &at, &format!("/Root 1 0 R /XRefStm {stm}"));
    check_two_pages(&Doc::from_bytes(out).unwrap());
}

#[test]
fn incremental_update_and_prev_loop() {
    let mut out = b"%PDF-1.7\n".to_vec();
    let at = body(&mut out, &two_pages());
    let first = table(&mut out, &at, "/Root 1 0 R");
    // La actualización cambia la página 1 y nada más.
    let at = body(&mut out, &vec![o(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 7 9] >>")]);
    let pos = out.len();
    out.extend(
        format!("xref\n3 1\n{:010} 00000 n \ntrailer\n<< /Size 7 /Root 1 0 R /Prev {first} >>\n", at[&3]).bytes(),
    );
    out.extend(format!("startxref\n{pos}\n%%EOF\n\n\n   \n").bytes());
    let doc = Doc::from_bytes(out.clone()).unwrap();
    assert_eq!(doc.page(0).unwrap().bbox.x1, 7.0);
    assert_eq!(doc.page(1).unwrap().rotate, 90);
    // /Prev que se apunta a sí misma: se abandona la xref y se reconstruye; gana el objeto más reciente.
    let text = String::from_utf8(out).unwrap().replace(&format!("/Prev {first}"), &format!("/Prev {pos}"));
    let doc = Doc::from_bytes(text.into_bytes()).unwrap();
    assert_eq!(doc.page(0).unwrap().bbox.x1, 7.0);
}

#[test]
fn repair_when_xref_is_missing_or_lies() {
    let good = classic(&two_pages());
    let cut = good.windows(4).position(|w| w == b"xref").unwrap();
    check_two_pages(&Doc::from_bytes(good[..cut].to_vec()).unwrap()); // truncado: sin xref ni trailer
    let mut bad = good.clone();
    bad.extend(b"startxref\n999999999\n%%EOF"); // startxref fuera del fichero
    check_two_pages(&Doc::from_bytes(bad).unwrap());
    // Todos los desplazamientos corridos: la tabla se lee, pero no hay objeto donde dice.
    let mut shifted = b"%PDF-1.7\n% un comentario que lo descuadra todo\n".to_vec();
    shifted.extend_from_slice(&good[9..]);
    check_two_pages(&Doc::from_bytes(shifted).unwrap());
    // Una sola entrada mentirosa (la 3 apunta al objeto 4): se descubre al pedirla y se reconstruye entonces.
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut at = body(&mut out, &two_pages());
    at.insert(3, at[&4]);
    table(&mut out, &at, "/Root 1 0 R");
    check_two_pages(&Doc::from_bytes(out).unwrap());
    for junk in [&b""[..], b"hola", b"%PDF-1.7\n1 0 obj << >> endobj", &good[..40]] {
        assert!(matches!(Doc::from_bytes(junk.to_vec()), Err(Error::Syntax(_))), "{junk:?}");
    }
}

#[test]
fn lying_lengths() {
    let data = b"0 0 10 10 re f";
    let variants = [
        "<< /Length 3 >>\nstream\n0 0 10 10 re f\nendstream".to_string(),
        "<< /Length 99999 >>\nstream\r\n0 0 10 10 re f\r\nendstream".to_string(),
        "<< /Length -5 >>\nstream\n0 0 10 10 re f\nendstream".to_string(),
        "<< /Length 8 0 R >>\nstream\n0 0 10 10 re f\nendstream".to_string(), // la longitud es buena
        "<< /Length 9 0 R >>\nstream\n0 0 10 10 re f\nendstream".to_string(), // se apunta a sí misma
        "<< /Length 5 0 R >>\nstream\n0 0 10 10 re f\nendstream".to_string(), // la longitud es el propio flujo
        "<< >>\nstream\n0 0 10 10 re f".to_string(),                          // ni /Length ni endstream
    ];
    for v in variants {
        let mut objs = two_pages();
        objs[4] = o(5, &v);
        objs.push(o(8, "14"));
        objs.push(o(9, "9 0 R"));
        let doc = Doc::from_bytes(classic(&objs)).unwrap();
        let s = doc.get(Ref { num: 5, r#gen: 0 }).unwrap();
        assert_eq!(&*doc.stream(s.as_stream().unwrap(), 1 << 20).unwrap().data, data, "{v}");
    }
}

#[test]
fn references_that_go_nowhere() {
    let mut objs = two_pages();
    objs.push(o(8, "8 0 R"));
    objs.push(o(9, "10 0 R"));
    objs.push(o(10, "9 0 R"));
    objs.push(o(11, "[11 0 R 77 0 R (x)]"));
    let doc = Doc::from_bytes(classic(&objs)).unwrap();
    let r = |num| Obj::Ref(Ref { num, r#gen: 0 });
    assert_eq!(doc.resolve(&r(8)).unwrap(), Obj::Null);
    assert_eq!(doc.resolve(&r(9)).unwrap(), Obj::Null);
    assert_eq!(doc.resolve(&r(77)).unwrap(), Obj::Null);
    assert_eq!(doc.resolve(&r(11)).unwrap().as_array().unwrap().len(), 3);
    // Sin árbol de páginas no hay documento.
    for broken in ["<< /Type /Catalog >>", "<< /Type /Catalog /Pages 77 0 R >>", "<< /Type /Catalog /Pages 5 0 R >>"] {
        let mut objs = two_pages();
        objs[0] = o(1, broken);
        assert!(matches!(Doc::from_bytes(classic(&objs)), Err(Error::Syntax(_))), "{broken}");
    }
    // Un hijo que no existe: la página que sí está se sirve; la otra es un error.
    let mut objs = two_pages();
    objs[1] = o(2, "<< /Type /Pages /Kids [3 0 R 77 0 R] /Count 2 >>");
    let doc = Doc::from_bytes(classic(&objs)).unwrap();
    assert_eq!(doc.page(0).unwrap().id.num, 3);
    assert!(matches!(doc.page(1), Err(Error::Syntax(_))));
}

#[test]
fn page_tree_cycles_and_wrong_counts() {
    let tree = |nodes: &[&str]| {
        let mut objs = vec![o(1, "<< /Type /Catalog /Pages 2 0 R >>")];
        objs.extend(nodes.iter().enumerate().map(|(i, b)| o(i as u32 + 2, b)));
        Doc::from_bytes(classic(&objs))
    };
    let page = "<< /Type /Page >>";
    let doc = tree(&[
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /Rotate 90 /MediaBox [0 0 42 21] >>",
        "<< /Type /Pages /Kids [4 0 R] /Count 1 /Rotate null >>",
        "<< /Type /Page /MediaBox [0 0 1 1] /MediaBox null >>",
    ])
    .unwrap();
    let p = doc.page(0).unwrap();
    assert_eq!((p.rotate, p.bbox.x1), (90, 42.));
    // El nodo es su propio hijo.
    let doc = tree(&["<< /Type /Pages /Kids [2 0 R] /Count 1 >>"]).unwrap();
    assert_eq!(doc.page(0).unwrap_err(), Error::Syntax("árbol de páginas en ciclo"));
    // Ciclo de tres, con /Count que invita a seguir bajando.
    let node = |kid: u32| format!("<< /Type /Pages /Kids [{kid} 0 R] /Count 5 >>");
    let doc = tree(&[&node(3), &node(4), &node(2)]).unwrap();
    assert_eq!(doc.page(3).unwrap_err(), Error::Syntax("árbol de páginas en ciclo"));
    // Ciclo después de una página buena: la buena se sirve.
    let doc = tree(&["<< /Type /Pages /Kids [3 0 R 2 0 R] /Count 2 >>", page]).unwrap();
    assert_eq!(doc.page(0).unwrap().id.num, 3);
    assert!(doc.page(1).is_err());
    // Un nodo interior sin /Count: no se puede saltar, se recorre en orden.
    let doc = tree(&[
        "<< /Type /Pages /Kids [3 0 R 6 0 R] /Count 3 >>",
        "<< /Type /Pages /Kids [4 0 R 5 0 R] /Rotate 180 >>",
        page,
        page,
        page,
    ])
    .unwrap();
    assert_eq!([0, 1, 2].map(|i| doc.page(i).unwrap().id.num), [4, 5, 6]);
    assert_eq!([0, 1, 2].map(|i| doc.page(i).unwrap().rotate), [180, 180, 0]);
    assert!(doc.page(3).is_err());
    // Tres hijos y tres hojas, repartidas 2 + 1 + 0.
    let doc = tree(&[
        "<< /Type /Pages /Kids [3 0 R 6 0 R 7 0 R] /Count 3 >>",
        "<< /Type /Pages /Kids [4 0 R 5 0 R] /Count 2 >>",
        page,
        page,
        page,
        "<< /Type /Pages /Kids [] /Count 0 >>",
    ])
    .unwrap();
    assert_eq!([0, 1, 2].map(|i| doc.page(i).unwrap().id.num), [4, 5, 6]);
    // Sin /Count se cuenta a mano; un nodo repetido cuenta una vez.
    let doc = tree(&["<< /Kids [3 0 R 3 0 R 4 0 R] >>", "<< /Kids [4 0 R 4 0 R 2 0 R] >>", page]).unwrap();
    assert_eq!(doc.page_count(), 3);
    assert_eq!(doc.page(2).unwrap().id.num, 4);
}

#[test]
fn wide_and_deep_trees() {
    // 100.000 hijos en un nodo: se va al que toca sin leer los demás.
    let n = 100_000u32;
    let kids: String = (0..n).map(|i| format!("{} 0 R ", i + 3)).collect();
    let mut objs =
        vec![o(1, "<< /Type /Catalog /Pages 2 0 R >>"), o(2, &format!("<< /Type /Pages /Kids [{kids}] /Count {n} >>"))];
    objs.extend((0..n).map(|i| o(i + 3, "<< /Type /Page /Parent 2 0 R >>")));
    let doc = Doc::from_bytes(classic(&objs)).unwrap();
    let t = std::time::Instant::now();
    assert_eq!(doc.page(n as usize - 1).unwrap().id.num, n + 2);
    assert_eq!(doc.page(12_345).unwrap().id.num, 12_348);
    assert!(t.elapsed().as_secs_f64() < 0.5, "{:?}", t.elapsed());

    // 200.000 niveles, cada uno con un hijo; la caja la pone el nivel 100.000.
    let depth = 200_000u32;
    let mut objs = vec![o(1, "<< /Type /Catalog /Pages 2 0 R >>")];
    objs.extend((0..depth).map(|i| {
        let media = if i == depth / 2 { "/MediaBox [0 0 33 44]" } else { "" };
        o(i + 2, &format!("<< /Type /Pages /Kids [{} 0 R] /Count 1 {media} >>", i + 3))
    }));
    objs.push(o(depth + 2, "<< /Type /Page >>"));
    let pdf = classic(&objs);
    let t = std::time::Instant::now();
    let doc = Doc::from_bytes(pdf).unwrap();
    let p = doc.page(0).unwrap();
    assert!(t.elapsed().as_secs_f64() < 1.0, "{:?}", t.elapsed());
    assert_eq!((p.id.num, p.bbox.x1, p.bbox.y1), (depth + 2, 33.0, 44.0));
    assert!(doc.page(1).is_err());
}

/// Todo en object streams de 300 objetos.
fn packed_doc(objs: &[(u32, String)]) -> Doc {
    let first = objs.iter().map(|o| o.0).max().unwrap() + 1;
    let (mut packed, mut streams) = (Vec::new(), Vec::new());
    for (s, part) in (first..).zip(objs.chunks(300)) {
        packed.extend(part.iter().zip(0..).map(|(o, i)| (o.0, s, i)));
        streams.push(object_stream(s, &part.iter().map(|(n, b)| (*n, b.as_str())).collect::<Vec<_>>()));
    }
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut at = body(&mut out, &streams);
    let (pos, last) = (out.len(), first + streams.len() as u32);
    at.insert(last, pos);
    body(&mut out, &vec![xref_stream(last, &at, &packed, "")]);
    out.extend(format!("startxref\n{pos}\n%%EOF").bytes());
    Doc::from_bytes(out).unwrap()
}

/// Un árbol hondo da las mismas páginas suelto que repartido entre object streams, donde se baja de otra forma.
#[test]
fn deep_tree_in_object_streams() {
    // Nodo `k`: una página (o dos) y el nodo siguiente. Los objetos van desordenados: 3 + 7919·i mod 2n.
    let n = 20_000u32;
    let id = |i: u32| (i as u64 * 7919 % (2 * n as u64)) as u32 + 3;
    let extra = |k: u32| (k % 500 == 77) as u32;
    let mut count = n + (0..n).map(extra).sum::<u32>();
    let mut objs = vec![(1, "<< /Type /Catalog /Pages 3 0 R >>".to_string()), (2, "<< /Type /Page >>".to_string())];
    for k in 0..n {
        let keys = match k {
            0 => "/Resources << /R 1 >> /MediaBox [0 0 10 10]".to_string(),
            _ if k % 900 == 5 => format!("/MediaBox [0 0 {k} 9]"),
            _ if k % 1100 == 6 => format!("/Rotate {}", k % 4 * 90),
            _ if k % 2500 == 7 => format!("/CropBox [0 0 {} 5] /Resources << /R {k} >>", k / 2),
            _ => String::new(),
        };
        let more = if extra(k) == 1 { "2 0 R" } else { "" };
        let next = if k + 1 < n { format!("{} 0 R", id(k + 1)) } else { String::new() };
        objs.push((id(k), format!("<< /Type /Pages /Kids [{} 0 R {more} {next}] /Count {count} {keys} >>", id(n + k))));
        objs.push((id(n + k), format!("<< /Type /Page /K {k} >>")));
        count -= 1 + extra(k);
    }
    objs.sort_by_key(|o| o.0);
    let plain = Doc::from_bytes(classic(&objs.iter().map(|(n, b)| o(*n, b)).collect())).unwrap();

    let packed = packed_doc(&objs);

    let look = |d: &Doc, i: usize| {
        d.page(i)
            .map(|p| (p.id, p.resources, p.bbox.x1, p.bbox.y1, p.rotate, p.dict.int(b"K")))
            .map_err(|e| e.to_string())
    };
    let total = plain.page_count();
    for i in (0..total).step_by(1237).chain([63, 64, 65, 66, 77, 78, 79, 80, total - 2, total - 1, total]) {
        assert_eq!(look(&packed, i), look(&plain, i), "{i}");
    }
    assert_eq!(look(&packed, total - 1).unwrap().5, Some(n as i64 - 1));

    // Mil nodos y el último vuelve al del medio.
    let next = |i: u32| if i == 1001 { 500 } else { i + 1 };
    let ring = (2..1002).map(|i| (i, format!("<< /Type /Pages /Kids [{} 0 R] /Count 9 >>", next(i))));
    let ring: Vec<_> = [(1, "<< /Type /Catalog /Pages 2 0 R >>".to_string())].into_iter().chain(ring).collect();
    assert_eq!(packed_doc(&ring).page(3).unwrap_err(), Error::Syntax("árbol de páginas en ciclo"));
}

/// zlib con bloques sin comprimir: lo justo para probar el enlace con `gr-filters` sin un compresor.
fn zlib(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let mut chunks = data.chunks(65535).peekable();
    while let Some(c) = chunks.next() {
        out.push(chunks.peek().is_none() as u8);
        out.extend((c.len() as u16).to_le_bytes());
        out.extend((!(c.len() as u16)).to_le_bytes());
        out.extend_from_slice(c);
    }
    let (a, b) = data.iter().fold((1u32, 0u32), |(a, b), &c| ((a + c as u32) % 65521, (b + a + c as u32) % 65521));
    out.extend((b << 16 | a).to_be_bytes());
    out
}

#[test]
fn filters() {
    let content = b"0 0 10 10 re f";
    let hex: String = zlib(content).iter().map(|b| format!("{b:02x}")).collect();
    let mut cut = zlib(content);
    cut.truncate(cut.len() - 9);
    let mut objs = two_pages();
    objs.push(stream(8, "/Filter /FlateDecode", &zlib(content)));
    objs.push(stream(
        9,
        "/Filter [/ASCIIHexDecode /FlateDecode] /DecodeParms [null 10 0 R]",
        format!("{hex}>").as_bytes(),
    ));
    objs.push(o(10, "<< /Predictor 1 >>"));
    // Predictor PNG «arriba» con dos columnas: cada fila se suma a la anterior.
    objs.push(stream(11, "/Filter /Fl /DecodeParms << /Predictor 12 /Columns 2 >>", &zlib(&[2, 1, 2, 2, 10, 20])));
    objs.push(stream(12, "/Filter /FlateDecode", &cut));
    objs.push(stream(
        13,
        "/Filter [/FlateDecode /DCTDecode] /DecodeParms [null << /ColorTransform 0 >>]",
        &zlib(b"jpeg"),
    ));
    objs.push(stream(14, "/Filter 14 0 R", b"x"));
    let doc = Doc::from_bytes(classic(&objs)).unwrap();
    let get = |num, max| {
        let s = doc.get(Ref { num, r#gen: 0 }).unwrap();
        doc.stream(s.as_stream().unwrap(), max).map(|d| (d.data.into_owned(), d.complete, d.codec))
    };
    assert_eq!(get(8, 1 << 20).unwrap(), (content.to_vec(), true, None));
    assert_eq!(get(9, 1 << 20).unwrap(), (content.to_vec(), true, None));
    assert_eq!(get(11, 1 << 20).unwrap(), (vec![1, 2, 11, 22], true, None));
    assert_eq!(get(12, 1 << 20).unwrap(), (content[..9].to_vec(), false, None));
    assert_eq!(get(8, 4).unwrap(), (content[..4].to_vec(), false, None)); // el tope corta, y se sabe
    let (data, complete, codec) = get(13, 1 << 20).unwrap();
    let (name, parms) = codec.unwrap();
    assert_eq!((&data[..], complete, &*name), (&b"jpeg"[..], true, &b"DCTDecode"[..]));
    assert_eq!(parms.as_dict().unwrap().int(b"ColorTransform"), Some(0));
    assert!(get(14, 1 << 20).is_err()); // el filtro es el propio flujo
}

/// Xref en flujo comprimido con predictor, como lo escribe casi todo el mundo.
#[test]
fn compressed_xref_stream() {
    let (objs, packed) = packed_pages();
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut at = body(&mut out, &objs);
    let pos = out.len();
    at.insert(8, pos);
    let (_, plain) = xref_stream(8, &at, &packed, "");
    let recs = &plain[plain.windows(7).position(|w| w == b"stream\n").unwrap() + 7..plain.len() - 10];
    let rows: Vec<u8> = recs.chunks(7).flat_map(|r| [&[0u8][..], r].concat()).collect();
    let dict =
        "/Type /XRef /Size 9 /W [1 4 2] /Root 1 0 R /Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 7 >>";
    body(&mut out, &vec![stream(8, dict, &zlib(&rows))]);
    out.extend(format!("startxref\n{pos}\n%%EOF").bytes());
    check_two_pages(&Doc::from_bytes(out).unwrap());
}

/// Cifrado RC4 de 40 bits (V1, R2) con contraseña vacía, montado con las piezas de `gr-crypt`.
/// Una cadena de /Prev cuyas secciones inflan gigas entre todas no se sigue: se reconstruye, y gana el último objeto.
#[test]
fn xref_chain_that_inflates_too_much() {
    let bomb = [129, 0].repeat((16 << 20) / 128); // RunLength: 128 ceros por cada dos bytes
    let page = |w: u32| o(3, &format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} 9] >>"));
    for (sections, width) in [(2, 7.0), (40, 9.0)] {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut at = body(&mut out, &two_pages());
        at.extend(body(&mut out, &vec![page(7)]));
        let mut prev = table(&mut out, &at, "/Root 1 0 R");
        body(&mut out, &vec![page(9)]); // nadie la nombra: solo la ve quien barre el fichero
        for i in 0..sections {
            let pos = out.len();
            let dict = format!("/Type /XRef /Size 0 /W [1 4 2] /Root 1 0 R /Prev {prev} /Filter /RunLengthDecode");
            body(&mut out, &vec![stream(20 + i, &dict, &bomb)]);
            prev = pos;
        }
        out.extend(format!("startxref\n{prev}\n%%EOF").bytes());
        assert_eq!(Doc::from_bytes(out).unwrap().page(0).unwrap().bbox.x1, width, "{sections}");
    }
}

#[test]
fn encrypted_rc4() {
    const PAD: [u8; 32] = [
        0x28, 0xbf, 0x4e, 0x5e, 0x4e, 0x75, 0x8a, 0x41, 0x64, 0, 0x4e, 0x56, 0xff, 0xfa, 1, 8, 0x2e, 0x2e, 0, 0xb6,
        0xd0, 0x68, 0x3e, 0x80, 0x2f, 0x0c, 0xa9, 0xfe, 0x64, 0x53, 0x69, 0x7a,
    ];
    let (owner, id, perms) = ([7u8; 32], *b"0123456789abcdef", -44i32);
    let key = &gr_crypt::md5(&[&PAD[..], &owner, &perms.to_le_bytes(), &id].concat())[..5];
    let crypt = |num: u32, data: &[u8]| {
        let k = gr_crypt::md5(&[key, &num.to_le_bytes()[..3], &[0, 0]].concat());
        let mut out = data.to_vec();
        gr_crypt::rc4(&k[..10], &mut out).unwrap();
        out
    };
    let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let mut user = PAD;
    gr_crypt::rc4(key, &mut user).unwrap();
    let mut objs = two_pages();
    objs[4] = stream(5, "", &crypt(5, b"0 0 10 10 re f"));
    objs.push(o(8, &format!("<< /Title <{}> >>", hex(&crypt(8, b"secreto")))));
    objs.push(o(9, &format!("<< /Filter /Standard /V 1 /R 2 /O <{}> /U <{}> /P {perms} >>", hex(&owner), hex(&user))));
    let mut out = b"%PDF-1.7\n".to_vec();
    let at = body(&mut out, &objs);
    table(&mut out, &at, &format!("/Root 1 0 R /Encrypt 9 0 R /ID [<{0}> <{0}>]", hex(&id)));
    let doc = Doc::from_bytes(out.clone()).unwrap();
    check_two_pages(&doc);
    let info = doc.get(Ref { num: 8, r#gen: 0 }).unwrap();
    assert_eq!(info.as_dict().unwrap().get(b"Title").unwrap().as_str(), Some(&b"secreto"[..]));
    // Con otra contraseña (aquí, otro /ID) no se abre, y se dice por qué.
    let at = out.windows(8).position(|w| w == b"/ID [<30").unwrap();
    out[at + 7] = b'1';
    assert_eq!(Doc::from_bytes(out).err(), Some(Error::Unsupported("contraseña no vacía")));
}
