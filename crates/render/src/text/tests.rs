use super::*;

fn document(resources: &str, content: &str, extra: &[&str]) -> Doc {
    let mut pdf = format!(
        "%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
         2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj\n\
         3 0 obj << /Type /Page /Parent 2 0 R /Resources << {resources} >> /MediaBox [0 0 100 100] /Contents 4 0 R >> endobj\n\
         4 0 obj {}\nendobj\n",
        stream("", content)
    );
    for (i, o) in extra.iter().enumerate() {
        pdf.push_str(&format!("{} 0 obj\n{o}\nendobj\n", i + 5));
    }
    pdf.push_str("trailer << /Root 1 0 R >>\n%%EOF\n");
    Doc::from_bytes(pdf.into_bytes()).unwrap()
}

fn stream(attrs: &str, data: &str) -> String {
    format!("<< {attrs} /Length {} >>\nstream\n{data}\nendstream", data.len())
}

fn dictionary(doc: &Doc) -> Arc<Dict> {
    let res = doc.resolve(&doc.page(0).unwrap().resources).unwrap();
    let Obj::Dict(d) = doc.at(res.as_dict().unwrap(), b"F").unwrap() else { panic!() };
    d
}

#[test]
fn broken_program_keeps_metrics_and_cache() {
    let doc = document(
        "/F 5 0 R",
        "",
        &[
            "<< /Subtype /MMType1 /FirstChar 65 /Widths [715] /Encoding << /Differences [65 /M] >> /FontDescriptor << /FontFile 6 0 R >> >>",
            &stream("", "ilegible"),
        ],
    );
    let f = font_of(&doc, &dictionary(&doc)).1.unwrap();
    assert!(Arc::ptr_eq(&f, &font_of(&doc, &dictionary(&doc)).1.unwrap()));
    let g = f.decode(b"A").next().unwrap();
    assert_eq!(g.width, 715.);
    assert!(f.outline(g.gid).is_some());
}

#[test]
fn composite_widths_and_inherited_map() {
    let doc = document(
        "/F << /Subtype /Type0 /Encoding 5 0 R /DescendantFonts [6 0 R] >>",
        "",
        &[
            &stream("/UseCMap 7 0 R", "1 begincidchar <0001> 22 endcidchar"),
            "<< /Subtype /CIDFontType2 /W [22 [600 700] 24 29 800] /DW 990 /W2 [22 [-930 123 456] 23 29 -950 350 500] /DW2 [777 -888] >>",
            &stream("/UseCMap /Identity-V", "1 begincidchar <0002> 24 endcidchar"),
        ],
    );
    let f = font_of(&doc, &dictionary(&doc)).1.unwrap();
    let g: Vec<_> = f.decode(&[0, 1, 0, 2, 0, 3]).collect();
    assert_eq!([g[0].width, g[1].width, g[2].width], [600., 800., 990.]);
    assert_eq!(g[0].vertical.unwrap().v1x, 123.);
    assert_eq!(g[1].vertical.unwrap().w1y, -950.);
    assert_eq!(g[2].vertical.unwrap().v1y, 777.);
}

#[test]
fn long_and_cyclic_encoding() {
    for (depth, back, expected) in [(1, 5, 710.), (32, 11, 710.), (34, 5, 1000.)] {
        let maps: Vec<_> = (0..depth)
            .map(|i| {
                let last = i + 1 == depth;
                let next = if last { back } else { i + 6 };
                stream(&format!("/UseCMap {next} 0 R"), if last { "1 begincidchar <41> 9 endcidchar" } else { "" })
            })
            .collect();
        let doc = document(
            "/F << /Subtype /Type0 /Encoding 5 0 R /W [9 [710]] >>",
            "",
            &maps.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        let f = font_of(&doc, &dictionary(&doc)).1.unwrap();
        assert_eq!(f.decode(b"A").next().unwrap().width, expected);
    }
}

const SIMPLE: &str = "/Font << /F << /Subtype /Type1 /BaseFont /Courier >> >>";

fn interpret(doc: &Doc) -> crate::Tape {
    crate::interpret(doc, &doc.page(0).unwrap(), 100, 100, &gr_base::Budget::new(crate::MAX_MEM, crate::MAX_WORK))
        .unwrap()
}

#[test]
fn spacing_rise_quotes_and_negative_size() {
    let doc = document(
        SIMPLE,
        "/F 10 Tf BT 50 Tz 2 Ts 1 Tc 4 Tw 5 80 Td [(A ) 200 (A)] TJ \
        4 -12 TD (A) Tj (A) ' 8 2 ( A) \" /F -10 Tf (A) Tj 0 0 0 0 0 0 Tm (A) Tj ET",
        &[],
    );
    let tape = interpret(&doc);
    let pos: Vec<_> = tape.orders.iter().map(|o| (o.ctm.e, o.ctm.f)).collect();
    assert_eq!(pos, [(5., 18.), (13., 18.), (9., 30.), (9., 42.), (17., 54.), (21., 54.)]);
    assert!(tape.orders[5].ctm.a < 0.);
    assert!(Arc::ptr_eq(&tape.orders[0].path, &tape.orders[1].path));
}

#[test]
fn vertical_adjustment_and_two_byte_space() {
    let doc = document(
        "/Font << /F << /Subtype /Type0 /Encoding /Identity-V /DescendantFonts [<< /DW 600 >>] >> >>",
        "BT /F 10 Tf 50 Tz 40 Tw 1 Tc 10 80 Td [<00410020> -3000 <0041>] TJ ET",
        &[],
    );
    let tape = interpret(&doc);
    assert_eq!(tape.orders.len(), 2);
    assert_eq!(tape.orders[0].ctm.e, 8.5);
    assert!((tape.orders[1].ctm.f - 16.8).abs() < 1e-8);
}

#[test]
fn missing_resource_and_invisible_type3() {
    let doc = document(
        "/Font << /F << /Subtype /Type3 /Encoding << /Differences [65 /a] >> /Widths [500] /FirstChar 65 /CharProcs << /a 5 0 R >> >> >>",
        "BT /F 20 Tf 3 Tr (A) Tj 0 Tr (A) Tj /Absent 10 Tf (A) Tj ET",
        &[&stream("", "500 0 d0 0 0 500 500 re f")],
    );
    let tape = interpret(&doc);
    assert_eq!(tape.orders.len(), 1);
    assert_eq!(tape.orders[0].ctm.e, 10.);
}

#[test]
fn clipping_needs_an_outline() {
    for (text, visible) in [(" ".repeat(4096), true), (" A ".into(), false), ("A".into(), false)] {
        let doc = document(SIMPLE, &format!("BT /F 10 Tf 7 Tr 1000000 0 Td ({text}) Tj ET 0 0 100 100 re f"), &[]);
        let px = crate::render(&doc, &doc.page(0).unwrap(), 10, 10, &crate::Options::default()).unwrap();
        assert_eq!(px[0], if visible { 0 } else { 255 });
    }
}

#[test]
fn modes_and_deferred_clip() {
    for mode in 0..8 {
        let doc = document(
            SIMPLE,
            &format!("q BT /F 30 Tf {mode} Tr (A) Tj (B) Tj ET 0 0 100 100 re f Q 0 0 10 10 re f"),
            &[],
        );
        let tape = interpret(&doc);
        let n = [2, 2, 4, 0][mode & 3];
        assert_eq!(tape.orders.len(), n + 2);
        assert!(tape.orders[..n].iter().all(|o| o.clip.is_none()));
        assert_eq!(tape.orders[n].clip, (mode >= 4).then_some(0));
        assert!(tape.orders[n + 1].clip.is_none());
        if mode >= 4 {
            assert_eq!(tape.clips.len(), 1);
            assert!(tape.clips[0].path.bounds().x1 > 18.);
        }
    }
}

/// Dos emes al 50 % una encima de otra, en una cadena o en dos: con TK se ve una. Lo que no son letras no entra en el grupo,
/// y sin `ET` acaba con el formulario.
#[test]
fn knockout_overlapping_glyphs() {
    let two = "/G gs BT /F 80 Tf 10 10 Td (M) Tj (M) Tj".replace("(M) Tj (M)", "(M) Tj 0 0 Td (M)");
    let fill = "0 0 100 100 re f";
    for (tk, content, min) in [
        (true, "/G gs BT /F 80 Tf 10 10 Td [(M) 600 (M)] TJ ET", 128),
        (false, "/G gs BT /F 80 Tf 10 10 Td [(M) 600 (M)] TJ ET", 64),
        (true, &format!("{two} ET"), 128),
        (false, &format!("{two} ET"), 64),
        (true, &format!("{two} q 5 5 90 90 re W n (M) Tj Q ET"), 128),
        (true, &format!("BT /F 80 Tf 10 10 Td (M) Tj {} ET", &two[3..]), 0),
        (true, &format!("{two} /T 1 Tf (A) Tj ET"), 128),
        (true, &format!("{two} {fill} ET"), 64),
        (true, &format!("{two} {fill} 0 0 Td (M) Tj ET"), 32),
        (true, &format!("/X Do /G gs {fill} ET"), 64),
        (true, &format!("BT /F 80 Tf 10 10 Td (M) Tj /G gs /X Do {fill} ET"), 0),
    ] {
        let doc = document(
            &format!(
                "/Font << /F << /Subtype /Type1 /BaseFont /Courier >> /T << /Subtype /Type3 /FontMatrix [1 0 0 1 0 0] /CharProcs << >> >> >> \
                 /XObject << /X 5 0 R >> /ExtGState << /G << /TK {tk} /ca .5 >> >>"
            ),
            content,
            &[&stream("/Subtype /Form /BBox [0 0 100 100]", &two)],
        );
        let px = crate::render(&doc, &doc.page(0).unwrap(), 100, 100, &crate::Options::default()).unwrap();
        assert_eq!(px.into_iter().min(), Some(min), "{tk} {content}");
    }
}

#[test]
fn repeated_knockout_fill_keeps_edges_and_advance() {
    let draw = |tk: bool, letters: &str| {
        let doc = document(
            &format!("{SIMPLE} /ExtGState << /G << /TK {tk} /ca .5 >> >>"),
            &format!("/G gs BT /F 40 Tf 10 10 Td [{letters} (M) (A)] TJ ET"),
            &[],
        );
        crate::render(&doc, &doc.page(0).unwrap(), 100, 100, &crate::Options::default()).unwrap()
    };
    assert_eq!(draw(true, &"(M) 600 ".repeat(100)), draw(true, &"(M) 600 ".repeat(1024)));
    // Dos veces es una negrita.
    assert_ne!(draw(true, ""), draw(true, "(M) 600 "));
    assert_ne!(draw(false, ""), draw(false, "(M) 600 "));
    assert_ne!(draw(true, ""), draw(true, "(M) 500 "));
    assert_ne!(draw(true, ""), draw(true, "(W) 600 "));
}

/// De un texto translúcido mayor que la página solo se guarda lo que se ve de ella.
#[test]
fn huge_translucent_text() {
    let doc = document(
        &format!("{SIMPLE} /ExtGState << /G << /ca .5 >> >>"),
        "/G gs BT /F 90000 Tf -20000 -20000 Td [(M) 600 (M)] TJ ET",
        &[],
    );
    crate::render(&doc, &doc.page(0).unwrap(), 100, 100, &crate::Options::default()).unwrap();
}

#[test]
fn knockout_keeps_a_whole_type3_letter() {
    for proc in ["0 0 0 0 1 1 d1 0 0 1 1 re f", "0 0 d0 0 0 1 1 re f 0 0 .5 1 re f"] {
        for (tk, right) in [(true, [128, 128, 255]), (false, [128, 0, 128])] {
            let doc = document(
                &format!(
                    "/Font << /F << /Subtype /Type3 /FontMatrix [1 0 0 1 0 0]
                /Encoding << /Differences [65 /a] >> /CharProcs << /a 5 0 R >> >> >>
                /ExtGState << /G << /ca .5 /TK {tk} >> >>"
                ),
                "BT /F 100 Tf 1 0 0 rg (A) Tj /G gs 0 0 1 rg (A) Tj ET",
                &[&stream("", proc)],
            );
            let px = crate::render(&doc, &doc.page(0).unwrap(), 10, 10, &crate::Options::default()).unwrap();
            assert_eq!(px[24..27], right);
            if proc.contains("d0") {
                assert_eq!(px[..3], if tk { [64, 64, 255] } else { [64, 0, 191] });
            }
        }
    }
}

#[test]
fn type3_stencil_resources_and_cycle() {
    for own in ["", "/Resources << /XObject << /X 8 0 R >> >>"] {
        let doc = document(
            "/Font << /F 5 0 R >> /XObject << /X 9 0 R >>",
            "1 0 0 rg BT /F 10 Tf 5 10 Td (AB) Tj ET",
            &[
                &format!(
                    "<< /Subtype /Type3 /FontMatrix [.01 0 0 .01 0 0] /Encoding << /Differences [65 /a /b] >> /CharProcs << /a 6 0 R /b 7 0 R >> {own} >>"
                ),
                &stream("", "100 0 d0 /X Do BT (A) Tj ET"),
                &stream("", "100 0 0 0 100 100 d1 0 0 1 rg 0 0 100 100 re f"),
                &stream("/Subtype /Form", "0 0 1 rg 0 0 100 100 re f"),
                &stream("/Subtype /Form", "0 1 0 rg 0 0 100 100 re f"),
            ],
        );
        let tape = interpret(&doc);
        assert_eq!(tape.orders.len(), 2);
        let expected = if own.is_empty() { [0., 1., 0., 1.] } else { [0., 0., 1., 1.] };
        assert_eq!(tape.orders[0].paint.solid(), Some(expected));
        assert_eq!(tape.orders[1].paint.solid(), Some([1., 0., 0., 1.]));
        assert_eq!(tape.orders[1].ctm.e, 15.);
    }
}

#[test]
fn dense_lines_keep_color_position_and_advance() {
    let line = "AX".repeat(36);
    let content = format!("BT /F 2 Tf 0 90 Td ({line}) Tj 0 -20 Td 1 0 0 rg ({line}) Tj (A) Tj ET");
    let tape = interpret(&document(SIMPLE, &content, &[]));
    assert_eq!(tape.orders.len(), 3);
    assert!((tape.orders[2].ctm.e - 86.4).abs() < 1e-9);
    let px = tape.replay(100, 100, 1, &gr_base::Budget::new(crate::MAX_MEM, crate::MAX_WORK)).unwrap();
    assert!(px[8 * 300..10 * 300].iter().any(|&x| x < 255));
    for y in 8..10 {
        // La última A de la segunda línea empieza en x=86,4.
        for x in 0..86 {
            let i = (100 * y + x) * 3;
            assert_eq!(px[i + 6000..i + 6003], [255, px[i + 1], px[i + 2]]);
        }
    }
}

#[test]
#[ignore = "medir con turno.py --medir"]
fn many_glyphs() {
    for (rows, columns, size, varied) in
        [(20, 50, 1.5, false), (200, 500, 0.25, false), (200, 500, 0.1, false), (200, 500, 0.25, true)]
    {
        let mut line = "AhoMx".repeat(columns / 5).into_bytes();
        let mut content = format!("BT /F {size} Tf 0 100 Td {} TL ", 100. / rows as f64);
        for _ in 0..rows {
            if varied {
                line.rotate_left(1);
            }
            content.push_str(&format!("({}) ' ", std::str::from_utf8(&line).unwrap()));
        }
        content.push_str("ET");
        let doc = document(SIMPLE, &content, &[]);
        let page = doc.page(0).unwrap();
        let start = std::time::Instant::now();
        let tape =
            crate::interpret(&doc, &page, 800, 800, &gr_base::Budget::new(crate::MAX_MEM, crate::MAX_WORK)).unwrap();
        let split = start.elapsed();
        let px = tape.replay(800, 800, 1, &gr_base::Budget::new(crate::MAX_MEM, crate::MAX_WORK)).unwrap();
        let time = start.elapsed();
        let ink: u64 = px.iter().step_by(3).map(|&v| u64::from(255 - v)).sum();
        eprintln!(
            "{} glifos de {} px (variación {varied}): {} órdenes, interpretación {split:?}, total {time:?}, tinta {ink}",
            rows * columns,
            size * 8.,
            tape.orders.len()
        );
        assert!(ink > 0);
    }
}

/// Las primeras letras ilegibles con trazo se dibujan y las demás se estiman: a la izquierda y a la derecha se escribe
/// lo mismo, y tiene que haber una tinta parecida.
#[test]
fn many_tiny_strokes_keep_their_ink() {
    let side = |x: i32| {
        let line = |i: usize| format!("BT /F .5 Tf {x} {}.{} Td (abcXYZ01) Tj ET\n", i % 97, i % 7);
        (0..MANY / 8).map(line).collect::<String>()
    };
    let doc = document(SIMPLE, &format!(".05 w 2 Tr\n{}{}", side(10), side(60)), &[]);
    let options = crate::Options::default();
    let px = crate::render(&doc, &doc.page(0).unwrap(), 200, 200, &options).unwrap();
    let ink =
        |x: usize| -> f64 { px.chunks(600).flat_map(|r| &r[3 * x..3 * (x + 100)]).map(|&v| 255. - v as f64).sum() };
    let (drawn, estimated) = (ink(0), ink(100));
    assert!(drawn > 1e5 && (estimated / drawn - 1.).abs() < 0.1, "{drawn} {estimated}");
}

/// Lo que cobra una página de texto con esa fuente y ese contenido.
fn charged(doc: &Doc) -> u64 {
    let budget = gr_base::Budget::new(crate::MAX_MEM, crate::MAX_WORK);
    crate::walk(doc, &doc.page(0).unwrap(), (100, 100), Some(None), &budget).unwrap();
    budget.used().1
}

#[test]
fn letters_are_charged_once_per_page_whatever_is_cached() {
    let page = |n: usize, line: &str| document(SIMPLE, &format!("/F 20 Tf BT {} ET", line.repeat(n)), &[]);
    let (one, many) = (page(1, "(AB) Tj "), page(100, "(AB) Tj "));
    let first = charged(&one);
    assert_eq!(first, charged(&one));
    // Repetirlas solo cuesta lo escrito: unas 210 unidades por línea.
    assert!(charged(&many) - first < 25_000);
    // Tampoco se vuelven a medir las ilegibles al cambiar el espaciado.
    let tiny = |n| charged(&page(n, "/F 0.5 Tf 0 Tc (AB) Tj 1 Tc (AB) Tj "));
    let again = tiny(100) - tiny(1); // 396 letras de dieciséis partes; medirlas otra vez serían ocho millones
    assert!(again < 200_000, "{again}");
    // Y sin dibujarse también se pagan.
    let flat = charged(&document(SIMPLE, "1 0 0 0 0 0 cm /F 20 Tf BT (AB) Tj ET", &[]));
    assert!(flat > charged(&document(SIMPLE, "/F 20 Tf BT () Tj ET", &[])) + 1000);
}

#[test]
fn a_font_read_again_is_the_same_font() {
    let doc = document("/F << /Subtype /Type1 /BaseFont /Courier >>", "", &[]);
    let (dict, budget) = (dictionary(&doc), gr_base::Budget::new(1 << 30, 1 << 30));
    let mut fonts = Fonts::default();
    let (a, _) = fonts.open(&doc, &dict, &budget).unwrap();
    let paid = budget.used().1;
    // Otra dirección, el mismo contenido: ni se abre ni se cobra.
    let (b, _) = fonts.open(&doc, &Arc::new((*dict).clone()), &budget).unwrap();
    assert_eq!((b, budget.used().1), (a, paid));
    fonts.decide(a, 7, &budget).unwrap();
    fonts.decide(b, 7, &budget).unwrap();
    assert_eq!(budget.used().1, paid + 7);
    // Si no caben todas, se vacía y se vuelve a pagar, con otro número.
    fonts.size = MAX_USED;
    let other = Arc::new(Dict::from_pairs(vec![(b"Subtype"[..].into(), Obj::name(b"Type3"))]));
    let (c, _) = fonts.open(&doc, &other, &budget).unwrap();
    let (d, _) = fonts.open(&doc, &dict, &budget).unwrap();
    assert!(c > a && d > c && budget.used().1 > 2 * paid);
}

/// Una letra Type 3 que escribe con otra fuente no la vuelve a pagar en cada aparición.
#[test]
fn type3_letters_share_the_fonts_of_the_page() {
    let page = |n: usize| {
        document(
            "/Font << /T 5 0 R >>",
            &format!("BT /T 10 Tf 5 50 Td ({}) Tj ET", "a".repeat(n)),
            &[
                "<< /Subtype /Type3 /FontMatrix [.001 0 0 .001 0 0] /FirstChar 97 /Widths [600] /Encoding << /Differences [97 /a] >> \
                 /CharProcs << /a 6 0 R >> /Resources << /Font << /H 7 0 R >> >> >>",
                &stream("", "600 0 d0 BT /H 1000 Tf (x) Tj ET"),
                "<< /Subtype /Type1 /BaseFont /Helvetica >>",
            ],
        )
    };
    let (one, many) = (charged(&page(1)), charged(&page(101)));
    assert!(many < 2 * one, "{one} {many}");
}

/// El texto de una celda o de una máscara no mueve al que se está escribiendo.
#[test]
fn text_inside_tilings_and_masks_does_not_move_the_line() {
    let cell = "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 9 9] /XStep 9 /YStep 9";
    let mask = "/Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency /CS /DeviceGray >>";
    let font = "/Resources << /Font << /F << /Subtype /Type1 /BaseFont /Courier >> >> >>";
    let last = |ops: &str, inner: &str| {
        let doc = document(
            &format!("{SIMPLE} /Pattern << /P 5 0 R >> /ExtGState << /G << /SMask << /S /Luminosity /G 6 0 R >> >> >>"),
            &format!("BT /F 20 Tf 7 Tr 5 60 Td (A) Tj 0 Tr {ops} (B) Tj 0 g 0 -30 Td (C) Tj ET 0 0 100 100 re f"),
            &[&stream(&format!("{cell} {font}"), inner), &stream(&format!("{mask} {font}"), inner)],
        );
        let tape = interpret(&doc);
        // La C y el recorte de la A.
        let c = &tape.orders[tape.orders.len() - 2];
        (c.path.bounds().transform(&c.ctm), tape.clips.last().unwrap().path.bounds())
    };
    for ops in ["/Pattern cs /P scn", "/G gs"] {
        let text = "1 g 0 0 9 9 re f BT /F 5 Tf 3 3 Td (x) Tj ET";
        assert_eq!(last(ops, text), last(ops, "1 g 0 0 9 9 re f"), "{ops}");
    }
}

/// Una prueba que llena `FONTS` la vacía, y no puede coincidir con la que cuenta lo que hay dentro.
static FLOOD: Mutex<()> = Mutex::new(());

/// Nombrar fuentes sin usarlas no obliga a abrirlas todas: las que se adelantan tienen tope por lo que cuestan.
#[test]
fn fonts_opened_ahead_are_bounded() {
    let _alone = lock(&FLOOD);
    let program = stream("", &" ".repeat(3 << 19));
    let font = "<< /Subtype /TrueType /BaseFont /Q /FontDescriptor << /FontFile2 5 0 R >> >>";
    let names = |k: &dyn Fn(usize) -> String| (0..60).map(k).collect::<String>();
    let mut objects = vec![program.as_str()];
    objects.extend([font; 60]);
    let doc = document(
        &format!("/Font << {} >>", names(&|i| format!("/F{i} {} 0 R ", i + 6))),
        &format!("BT {} ET", names(&|i| format!("/F{i} 9 Tf "))),
        &objects,
    );
    interpret(&doc);
    let opened = (6..66).filter(|&num| {
        let Obj::Dict(d) = doc.get(gr_doc::Ref { num, r#gen: 0 }).unwrap() else { panic!() };
        lock(&FONTS).contains_key(&(Arc::as_ptr(&d) as usize))
    });
    let most = MOST_AHEAD.div_ceil(16 << 20) as usize + pool::threads();
    let opened = opened.count();
    assert!(opened <= most && (opened > 1 || pool::threads() == 1), "{opened} {most}");
}

/// Dos líneas de /W y /W2 son dos megas y medio de tablas: cuentan en lo que se tiene abierto.
#[test]
fn width_tables_count_as_open_fonts() {
    let _alone = lock(&FLOOD);
    let doc = document(SIMPLE, "", &[]);
    let budget = gr_base::Budget::new(crate::MAX_MEM, crate::MAX_WORK);
    let mut fonts = Fonts::default();
    for i in 0..300 {
        let text = format!(
            "<</Subtype/Type0/Encoding/Identity-V/X {i}/DescendantFonts[<</Subtype/CIDFontType2/W[0 65535 500]\
             /W2[0 65535 -1000 500 880]>>]>>"
        );
        let Obj::Dict(d) = gr_doc::Lexer::new(text.as_bytes(), 0).object(true).unwrap() else { panic!() };
        fonts.open(&doc, &d, &budget).unwrap();
        let held: usize = fonts.open.iter().map(|f| f.font.tables).sum();
        assert!(held <= MAX_USED, "{i}: {held}");
    }
    assert!(fonts.first > 0);
}

/// Cada letra de una cadena densa se guarda hasta que se dibuja: a 24 bytes, una cadena de treinta millones son 700 MB.
#[test]
fn letters_waiting_to_be_drawn_take_memory() {
    let n = 60_000;
    let doc = document(SIMPLE, &format!("BT /F 5 Tf .001 Tz ({}) Tj ET", "a".repeat(n)), &[]);
    let budget = gr_base::Budget::new(crate::MAX_MEM, crate::MAX_WORK);
    crate::interpret(&doc, &doc.page(0).unwrap(), 100, 100, &budget).unwrap();
    assert!(budget.used().0 >= 24 * n as u64, "{}", budget.used().0);
}

/// Las listas de una fuente se recorren enteras aunque de ellas solo valgan 256 nombres, y las comparten miles de fuentes.
#[test]
fn shared_lists_are_paid_for_by_each_font() {
    let page = |kind: &str, list: &str| {
        let fonts = (0..20).map(|i| format!("/F{i} << {kind} /X {i} >> ")).collect::<String>();
        let shows = (0..20).map(|i| format!("/F{i} 9 Tf (a) Tj ")).collect::<String>();
        charged(&document(&format!("/Font << {fonts} >>"), &format!("BT {shows} ET"), &[list]))
    };
    let simple = "/Subtype /Type1 /BaseFont /Courier /Encoding << /Differences 5 0 R >>";
    let names = page(simple, &format!("[{}]", "0 /a ".repeat(5000))) - page(simple, "[0 /a]");
    assert!(names > 20 * 9000 * ITEM, "{names}");
    let wide = "/Subtype /Type0 /Encoding /Identity-H /DescendantFonts [<< /Subtype /CIDFontType2 /W 5 0 R >>]";
    let widths = page(wide, &format!("[{}]", "0 0 9 ".repeat(5000))) - page(wide, "[0 0 9]");
    assert!(widths > 20 * 14_000 * ITEM, "{widths}");
    // Una lista de citas paga cada salto: detrás de una puede haber sesenta.
    let chain = |hops: usize| {
        let mut objects = vec![format!("[0 [{}]]", "6 0 R ".repeat(1000))];
        objects.extend((1..hops).map(|i| format!("{} 0 R", i + 6)));
        objects.push("500".into());
        let shows = (0..20).map(|i| format!("/F{i} 9 Tf (a) Tj ")).collect::<String>();
        let fonts = (0..20).map(|i| format!("/F{i} << {wide} /X {i} >> ")).collect::<String>();
        let objects: Vec<_> = objects.iter().map(String::as_str).collect();
        charged(&document(&format!("/Font << {fonts} >>"), &format!("BT {shows} ET"), &objects))
    };
    let hops = chain(51) - chain(1);
    assert_eq!(hops, 20 * 1000 * 50 * HOP);
}

/// Sesenta citas hasta cada cosa de una Type 3 se siguen una vez, no en cada letra.
#[test]
fn type3_letters_look_up_their_procedure_once() {
    let font = "/F << /Subtype /Type3 /FontMatrix [1 0 0 1 0 0] /CharProcs 5 0 R /Resources 7 0 R \
                /Encoding << /Differences [97 /a] >> /Widths [1] /FirstChar 97 >>";
    let glyph = stream("", "1 0 d0 /G Do");
    let form = stream("/Subtype /Form /BBox [0 0 9 9]", "0 0 1 1 re f");
    let extra = ["6 0 R", "<< /a 8 0 R >>", "9 0 R", "10 0 R", "<< /XObject << /G 11 0 R >> >>", &glyph, &form];
    let doc = document(&format!("/Font << {font} >> {font}"), "BT /F 9 Tf (aab) Tj ET", &extra);
    assert_eq!(interpret(&doc).orders.len(), 2);
    let (mut fonts, d) = (Fonts::default(), dictionary(&doc));
    let budget = gr_base::Budget::new(crate::MAX_MEM, crate::MAX_WORK);
    let (owner, _) = fonts.open(&doc, &d, &budget).unwrap();
    let procs = fonts.procedures(&doc, &d, owner).unwrap();
    assert!(Arc::ptr_eq(&procs, &fonts.procedures(&doc, &d, owner).unwrap()));
    // Los flujos se buscan al dibujar cada código, y se quedan.
    let page = doc.page(0).unwrap();
    let res = doc.resolve(&page.resources).unwrap();
    let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
    it.text.stamps.fonts = fonts;
    it.run(b"BT /F 9 Tf (aab) Tj ET", res.as_dict().unwrap(), &mut Vec::new(), true).unwrap();
    let found: Vec<_> = (0..256).filter(|&c| procs.streams[c].get().is_some()).collect();
    assert_eq!(found, [97, 98]);
}

/// Una letra ilegible se reparte por las partes de su caja que tienen tinta, y eso cuesta más que leerla.
#[test]
fn unreadable_letters_pay_for_their_parts() {
    let n = 100_000;
    let page = |size: f64, n| charged(&document(SIMPLE, &format!("BT /F {size} Tf ({}) Tj ET", "B".repeat(n)), &[]));
    let [whole, parts] = [0.3, 0.45].map(|size| (page(size, n) - page(size, 1)) / (n as u64 - 1));
    assert!(whole >= 7 && parts > 5 * whole, "{whole} {parts}");
    // Un espacio no tiene tinta, pero se recorre igual.
    let blanks = |n| charged(&document(SIMPLE, &format!("BT /F .45 Tf ({}) Tj ET", " ".repeat(n)), &[]));
    assert!(blanks(n) - blanks(1) >= 7 * (n as u64 - 1));
}

/// Texto ilegible con otro espaciado en cada cadena: cada una son otro `Tiny` y otro lote.
#[test]
fn unreadable_strings_pay_for_changing_the_spacing() {
    let page = |step: usize| {
        let shows = (0..200).map(|i| format!("{:04} Tc (a) Tj ", i * step)).collect::<String>();
        charged(&document(SIMPLE, &format!("BT /F .45 Tf {shows} ET"), &[]))
    };
    assert!(page(1) >= page(0) + 199 * SPACING);
}

/// La cinta retiene las fuentes del texto ilegible: cuando `Fonts` las suelta, cuentan en la época, con lo medido de ellas.
#[test]
fn fonts_of_unreadable_text_are_paid_when_dropped() {
    let _alone = lock(&FLOOD);
    let doc = document(SIMPLE, "", &[&stream("", &" ".repeat(4 << 20))]);
    let charged = |unreadable: bool| {
        let (mut fonts, budget) = (Fonts::default(), gr_base::Budget::new(crate::MAX_MEM, crate::MAX_WORK));
        for i in 0..70 {
            let text = format!("<</Subtype/TrueType/BaseFont/Q/X {i}/FontDescriptor<</FontFile2 5 0 R>>>>");
            let Obj::Dict(d) = gr_doc::Lexer::new(text.as_bytes(), 0).object(true).unwrap() else { panic!() };
            let (owner, _) = fonts.open(&doc, &d, &budget).unwrap();
            let before = fonts.size;
            if unreadable {
                fonts.measure(owner, "a".bytes(), &budget).unwrap();
                assert!(fonts.size > before + 256 * 200);
            }
        }
        assert!(fonts.first > 0);
        budget.used().0
    };
    assert_eq!(charged(false), 0);
    assert!(charged(true) > 200 << 20);
}

/// Las letras que recortan esperan a `ET` fuera de la cinta: cerrar una época no las libera.
#[test]
fn a_clip_under_construction_stays_in_memory() {
    let doc = document(SIMPLE, "", &[]);
    let budget = gr_base::Budget::new(crate::MAX_MEM, crate::MAX_WORK);
    let page = doc.page(0).unwrap();
    let res = doc.resolve(&page.resources).unwrap();
    let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
    let mut kept = |cut: bool, content: &str| {
        it.tape.epoch += cut as u32;
        it.run(content.as_bytes(), res.as_dict().unwrap(), &mut Vec::new(), true).unwrap();
        it.kept
    };
    assert_eq!(kept(false, "BT /F 9 Tf 7 Tr (B) Tj"), 0);
    let one = kept(true, "(B) Tj");
    assert!(one >= 64 * 10, "{one}");
    assert_eq!((kept(false, "(B) Tj"), kept(true, "(B) Tj")), (one, 3 * one));
    // Sin `ET` no recortan; con él, pasan a la cinta.
    assert_eq!((kept(false, "BT (B) Tj"), kept(true, "(B) Tj")), (0, one));
    assert_eq!(kept(false, "ET"), 0);
}

/// Un programa Type 1 con una letra, la `a`, de 48.000 tramos que van y vienen.
fn heavy() -> String {
    let line = [[189u8, 189, 89, 89].repeat(12), vec![6]].concat(); // 50 50 -50 -50 … hlineto
    let glyph = [&[139, 139, 13, 139, 139, 21][..], &line.repeat(1000), &[9, 14]].concat();
    let head = format!("%!PS\n/lenIV -1 def\n/CharStrings 1\n/a {} RD ", glyph.len());
    let hex = [head.as_bytes(), &glyph, b" ND\n"].concat().iter().map(|b| format!("{b:02x}")).collect::<String>();
    stream("/Filter /ASCIIHexDecode", &hex)
}

/// La cobertura de los sellos y la de un grupo con TK se saca en un solo hilo, y paga los tramos de cada letra.
#[test]
fn letters_drawn_by_one_thread_pay_for_their_outline() {
    let font = "/Font << /F << /Subtype /Type1 /FirstChar 97 /Widths [600] /FontDescriptor << /Flags 4 /FontFile 5 0 R >> >> >>";
    let page = |s: &str| charged(&document(&format!("{font} /ExtGState << /G << /ca .5 >> >>"), s, &[&heavy()]));
    let one = page("BT /F 20 Tf (a) Tj ET");
    let stamps = page(&format!("BT /F 5 Tf .01 Tc ({}) Tj ET", "a".repeat(64)));
    assert!(stamps > one + 60 * 480_000, "{one} {stamps}");
    let group = page("/G gs BT /F 20 Tf (aaaaaaaa) Tj ET");
    assert!(group > one + 7 * 480_000, "{one} {group}");
    let stroked = page("/G gs BT /F 20 Tf 1 Tr (aaaaaaaa) Tj ET");
    assert!(stroked > one + 7 * 2 * 480_000, "{one} {stroked}");
    // La que recorta se coloca y se copia, aunque nadie cierre el recorte.
    let [clip, clips] = ["a", "aaaaaaaa"].map(|s| page(&format!("BT /F 20 Tf 7 Tr ({s}) Tj BT ET")));
    assert!(clips > clip + 7 * 48_000 * COPY, "{clip} {clips}");
}

/// Cada fuente abierta guarda los contornos que ha sacado: miles de letras de cien mil tramos son gigas.
#[test]
fn outlines_count_as_open_fonts() {
    let _alone = lock(&FLOOD);
    let doc = document(SIMPLE, "", &[&heavy()]);
    let budget = gr_base::Budget::new(crate::MAX_MEM, crate::MAX_WORK);
    let mut stamps = run::Stamps::default();
    let mut opened = Vec::new();
    for i in 0..300 {
        let text = format!("<</Subtype/Type1/FirstChar 97/Widths[9]/X {i}/FontDescriptor<</Flags 4/FontFile 5 0 R>>>>");
        let Obj::Dict(d) = gr_doc::Lexer::new(text.as_bytes(), 0).object(true).unwrap() else { panic!() };
        let (owner, face) = stamps.fonts.open(&doc, &d, &budget).unwrap();
        let gid = face.decode(b"a").next().unwrap().gid;
        let path = stamps.outline(&face, owner, gid, &budget).unwrap().unwrap();
        assert!(path.len() > 48_000);
        assert!(40 * path.len() * stamps.fonts.open.len() <= MAX_USED + 40 * path.len(), "{i}");
        // Y los retiene la cinta hasta que se dibujen: a partir de ahí, también se cobran.
        assert!(budget.used().0 as usize + run::MOST_DRAWN >= 40 * (i + 1) * path.len(), "{i}");
        // Mientras quepan, no se vuelven a sacar.
        opened.push((owner, face, gid));
        let before = budget.used();
        if i == 40 {
            opened.iter().for_each(|(o, f, g)| assert!(stamps.outline(f, *o, *g, &budget).unwrap().is_some()));
        }
        assert_eq!(budget.used(), before);
    }
    assert!(budget.used().0 > 0);
}

/// La cinta retiene cada letra aplanada, una por cuerpo: con muchos cuerpos de una letra enorme también son gigas.
#[test]
fn flattened_letters_are_counted() {
    let _alone = lock(&FLOOD);
    let doc = document(CROSSED, "", &[&heavy()]);
    let (budget, page) = (gr_base::Budget::new(crate::MAX_MEM, crate::MAX_WORK), doc.page(0).unwrap());
    let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
    it.fx.page = Some(gr_base::Rect { x0: 0., y0: 0., x1: 100., y1: 100. });
    let line = |i: usize| format!("BT /F 12.{i:03} Tf 1 {i} Td (a{}) Tj ET ", "b".repeat(63));
    let content = (0..20).map(line).collect::<String>();
    it.run(content.as_bytes(), page.resources.as_dict().unwrap(), &mut Vec::new(), true).unwrap();
    let flats = it.text.stamps.flats;
    assert!(flats >= 20 * gr_raster::Flat::MOST, "{flats}");
    // Pasado el tope, las letras nuevas se dibujan sin aplanarlas.
    it.text.stamps.flats = run::MOST_FLATS;
    it.run(line(20).as_bytes(), page.resources.as_dict().unwrap(), &mut Vec::new(), true).unwrap();
    assert!(it.text.stamps.flats > run::MOST_FLATS);
}

/// Un programa Type 1 con una letra, la `a`, de 90 tramos que cruzan de lado a lado su caja: rellenarla cuesta cientos de
/// veces lo que dice su [`run::price`].
fn crossed() -> String {
    let number = |v: i32| match v {
        -107..=107 => vec![(v + 139) as u8],
        108.. => vec![((v - 108) / 256 + 247) as u8, ((v - 108) % 256) as u8],
        _ => vec![((-v - 108) / 256 + 251) as u8, ((-v - 108) % 256) as u8],
    };
    let (mut glyph, mut at) = (vec![139, 139, 13], (0, 0));
    for i in 0..90 {
        let to = (i * 367 % 900, if i % 2 == 0 { i * 7 } else { 900 - i * 5 });
        glyph.extend([number(to.0 - at.0), number(to.1 - at.1), vec![if i == 0 { 21 } else { 5 }]].concat());
        at = to;
    }
    glyph.extend([9, 14]);
    let head = format!("%!PS\n/lenIV -1 def\n/CharStrings 1\n/a {} RD ", glyph.len());
    let hex = [head.as_bytes(), &glyph, b" ND\n"].concat().iter().map(|b| format!("{b:02x}")).collect::<String>();
    stream("/Filter /ASCIIHexDecode", &hex)
}

const CROSSED: &str =
    "/Font << /F << /Subtype /Type1 /FirstChar 97 /Widths [600] /FontDescriptor << /Flags 4 /FontFile 5 0 R >> >> >>";

/// La tinta que se adelanta no la ha cobrado nadie: la de las cadenas que no se ven no se hace, y la de las demás, hasta un
/// tope.
#[test]
fn ink_done_ahead_is_bounded() {
    let ahead = |x: i32| {
        // Cada una con otro cuerpo, y por tanto con otros sellos.
        let line = |i: usize| format!("BT /F 12.{i:03} Tf {x} {} Td ({}) Tj ET ", i % 80, "a".repeat(64));
        let doc = document(CROSSED, "", &[&crossed()]);
        let (budget, res) = (gr_base::Budget::new(crate::MAX_MEM, crate::MAX_WORK), &doc.page(0).unwrap().resources);
        let content = (0..60).map(line).collect::<String>();
        gr_base::pool::beside(
            |job: crate::interp::Errand| job(&doc),
            |beside| {
                let mut it = Interp::new(&doc, &budget, Matrix::IDENTITY);
                it.fx.page = Some(gr_base::Rect { x0: 0., y0: 0., x1: 100., y1: 100. });
                (it.beside, it.tape.direct) = (Some(beside), true);
                it.run(content.as_bytes(), res.as_dict().unwrap(), &mut Vec::new(), true).unwrap();
                beside.finish();
                it.text.stamps.ahead.load(std::sync::atomic::Ordering::Relaxed)
            },
        )
    };
    assert_eq!(ahead(-5000), 0);
    if gr_base::pool::threads() > 1 {
        // La que esté haciendo cada hilo al llegar se acaba.
        let (most, one) = (run::MOST_AHEAD, 1 << 21);
        let seen = ahead(1);
        assert!((most / 2..most + one * gr_base::pool::threads() as u64).contains(&seen), "{seen}");
    }
}

/// Los sellos los paga la primera cadena que se ve, y aunque se vea poco, enteros.
#[test]
fn unseen_strings_leave_their_letters_to_pay() {
    let drawn = |content: &str| {
        // La máscara de /G es una cadena; con ponerla y quitarla se hace, y nadie la pinta.
        let mask = "BT /F 12 Tf 10 60 Td (X) Tj ET".replace('X', &"a".repeat(80));
        let mask = stream(&format!("/Subtype /Form /BBox [0 0 100 100] /Resources << {CROSSED} >>"), &mask);
        let res = format!("{CROSSED} /ExtGState << /G << /SMask << /S /Luminosity /G 6 0 R >> >> >>");
        let doc = document(&res, content, &[&crossed(), &mask]);
        let budget = gr_base::Budget::new(crate::MAX_MEM, crate::MAX_WORK);
        let tape = crate::walk(&doc, &doc.page(0).unwrap(), (100, 100), Some(None), &budget).unwrap().0;
        let walked = budget.used().1;
        tape.replay_on(Vec::new(), 100, 100, 1, &budget).unwrap();
        budget.used().1 - walked
    };
    // Con las mismas fases; la larga se recuerda entera, y la partida en dos usa los sellos sueltos.
    let (long, split) = (format!("({}) Tj", "a".repeat(64)), format!("[({}) ({})] TJ", "a".repeat(64), "a".repeat(9)));
    for text in [&long, &split] {
        let line = |x: i32, y: i32| format!("BT /F 12 Tf {x} {y} Td {text} ET ");
        let alone = drawn(&line(10, 20));
        assert!(alone > 1_000_000, "{alone}");
        for first in [line(-5000, 20), line(10, 500), line(-455, 52), "q /G gs Q ".into()] {
            let both = drawn(&(first.clone() + &line(10, 20)));
            // Al redondear, alguna fase cambia un poco. Cada línea cabe en una banda: entre dos se paga solo la mayor.
            assert!(both > alone / 10 * 9, "{first}: {both} {alone}");
        }
    }
}

/// Muchas cadenas en un solo lote, que se hace a trozos, dan los mismos píxeles que en lotes seguidos.
#[test]
fn long_batches_of_strings_are_split() {
    use crate::{specks::BATCH, tape::Shape};
    let line = |i: usize| {
        let size = if i / 5000 % 2 == 0 { ".5" } else { ".3" }; // cambia dentro de un trozo y sigue en otros
        format!("BT /F {size} Tf {}.{} {}.{} Td (aBc) Tj ET\n", i % 97, i % 7, i % 89, i % 5)
    };
    let doc = document(SIMPLE, &(0..3 * BATCH + 99).map(line).collect::<String>(), &[]);
    let budget = || gr_base::Budget::new(crate::MAX_MEM, crate::MAX_WORK);
    let mut tape = crate::walk(&doc, &doc.page(0).unwrap(), (100, 100), Some(None), &budget()).unwrap().0;
    let expected = tape.replay(100, 100, 1, &budget()).unwrap();
    let mut rest = std::mem::take(&mut tape.orders).into_iter();
    let mut first = rest.next().unwrap();
    let Shape::Specks(all) = &mut first.shape else { panic!() };
    for o in rest {
        let Shape::Specks(s) = o.shape else { panic!() };
        assert!(s.kind == all.kind && s.inks == all.inks);
        let (n, bytes) = (all.ends.len() as u32, all.bytes.len() as u32);
        all.forms.extend(s.forms.iter().map(|f| (f.0 + n, f.1)));
        all.ends.extend(s.ends.iter().map(|e| e + bytes));
        all.pts.extend(s.pts);
        all.bytes.extend(s.bytes);
    }
    assert!(all.ends.len() == 3 * BATCH + 99 && all.forms.len() >= 3);
    tape.orders.push(first);
    assert!(expected.iter().any(|&v| v != 255) && tape.replay(100, 100, 1, &budget()).unwrap() == expected);
}
