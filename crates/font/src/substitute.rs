use crate::FontSpec;

macro_rules! liberation {
    ($family:literal, $variant:literal) => {
        include_bytes!(concat!("../data/Liberation", $family, "-", $variant, ".ttf"))
    };
}

pub(crate) const FACES: [&[u8]; 15] = [
    liberation!("Sans", "Regular"),
    liberation!("Sans", "Bold"),
    liberation!("Sans", "Italic"),
    liberation!("Sans", "BoldItalic"),
    liberation!("Serif", "Regular"),
    liberation!("Serif", "Bold"),
    liberation!("Serif", "Italic"),
    liberation!("Serif", "BoldItalic"),
    liberation!("Mono", "Regular"),
    liberation!("Mono", "Bold"),
    liberation!("Mono", "Italic"),
    liberation!("Mono", "BoldItalic"),
    include_bytes!("../data/NotoSansSymbols2-Regular.ttf"),
    include_bytes!("../data/NotoSansSymbols-Regular.ttf"),
    include_bytes!("../data/NotoSansMath-Regular.ttf"),
];

// Los glifos de construcción de Symbol preceden a su inclusión en Unicode.
pub(crate) fn symbol_alias(u: u32) -> u32 {
    match u {
        0xf6d9 | 0xf8e9 => 0xa9,
        0xf6da | 0xf8e8 => 0xae,
        0xf6db | 0xf8ea => 0x2122,
        0x2329 => 0x27e8,
        0x232a => 0x27e9,
        0xf8e5 => 0x23af,
        0xf8e6 => 0x23d0,
        0xf8e7 => 0x23af,
        0xf8eb..=0xf8ed => 0x239b + (u - 0xf8eb),
        0xf8ee..=0xf8f0 => 0x23a1 + (u - 0xf8ee),
        0xf8f1..=0xf8f4 => 0x23a7 + (u - 0xf8f1),
        0xf8f5 => 0x23ae,
        0xf8f6..=0xf8f8 => 0x239e + (u - 0xf8f6),
        0xf8f9..=0xf8fb => 0x23a4 + (u - 0xf8f9),
        0xf8fc..=0xf8fe => 0x23ab + (u - 0xf8fc),
        _ => u,
    }
}

pub(crate) struct Choice {
    pub(crate) style: usize,
    pub(crate) standard: bool,
    name: String,
    cjk: bool,
}

impl Choice {
    pub(crate) fn new(spec: &FontSpec) -> Self {
        let raw = spec.base_font.trim_start_matches('/');
        let raw = raw
            .split_once('+')
            .filter(|(pre, _)| pre.len() == 6 && pre.bytes().all(|b| b.is_ascii_uppercase()))
            .map_or(raw, |(_, n)| n);
        let name: String = raw.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect();
        let standard = name.starts_with("helvetica")
            || name.starts_with("courier")
            || name.starts_with("times") && !name.starts_with("timesnewroman")
            || name == "symbol"
            || name == "zapfdingbats";
        let d = &spec.descriptor;
        let bold = name.contains("bold") || name.contains("black") || d.weight >= 600 || d.flags & (1 << 18) != 0;
        let italic = name.contains("italic") || name.contains("oblique") || d.italic_angle != 0. || d.flags & 64 != 0;
        let family = if name.contains("courier") || name.contains("mono") || d.flags & 1 != 0 {
            8
        } else if name.contains("times") || name.contains("serif") && !name.contains("sans") || d.flags & 2 != 0 {
            4
        } else {
            0
        };
        let style = if name.contains("dingbat") {
            13
        } else if name == "symbol" {
            12
        } else {
            family + usize::from(bold) + 2 * usize::from(italic)
        };
        let cjk = matches!(spec.ordering.as_str(), "Japan1" | "Japan2" | "GB1" | "CNS1" | "Korea1" | "KR");
        Self { style, standard, name, cjk }
    }

    pub(crate) fn bundled(&self) -> &'static [u8] {
        FACES[match self.style {
            12 => 0,
            13 => 12,
            i => i,
        }]
    }

    pub(crate) fn system(&self) -> Option<(&'static [u8], usize)> {
        if self.cjk {
            return Some((read("Supplemental/Arial Unicode.ttf")?, 0));
        }
        // Las estándar, con los dibujos de siempre y no con los de su equivalente métrica.
        if self.standard {
            let file = match self.style {
                12 => "Symbol.ttf",
                13 => "ZapfDingbats.ttf",
                0..4 => "Helvetica.ttc",
                4..8 => "Times.ttc",
                _ => "Courier.ttc",
            };
            return Some((read(file)?, if self.style < 12 { self.style % 4 } else { 0 }));
        }
        // Solo nombres de la lista local: nada de interpolar rutas arbitrarias del PDF.
        let name = self.name.trim_end_matches("mt").trim_end_matches("ps");
        let family = name.trim_end_matches("italic").trim_end_matches("bold").trim_end_matches("ps");
        let family = match family {
            "arial" => "Arial",
            "arialnarrow" => "Arial Narrow",
            "arialblack" => "Arial Black",
            "times" | "timesroman" | "timesnewroman" => "Times New Roman",
            "couriernew" => "Courier New",
            "impact" => "Impact",
            "calibri" => "Calibri",
            "verdana" => "Verdana",
            "georgia" => "Georgia",
            "tahoma" => "Tahoma",
            "trebuchetms" => "Trebuchet MS",
            "comicssansms" | "comicsansms" => "Comic Sans MS",
            "arialunicode" => "Arial Unicode",
            _ => return None,
        };
        let variant = if matches!(family, "Arial Black" | "Impact") {
            ""
        } else {
            ["", " Bold", " Italic", " Bold Italic"][self.style % 4]
        };
        Some((read(&format!("Supplemental/{family}{variant}.ttf"))?, 0))
    }
}

/// Las del sistema se proyectan una vez y ya no se sueltan: la de CJK ocupa 23 MB y de ella se usan unas pocas letras.
/// Son las de la lista de arriba, así que las proyecciones están contadas.
#[cfg(target_os = "macos")]
fn read(file: &str) -> Option<&'static [u8]> {
    use std::{collections::BTreeMap, os::fd::AsRawFd, sync::Mutex};
    unsafe extern "C" {
        fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    }
    static OPEN: Mutex<BTreeMap<String, &'static [u8]>> = Mutex::new(BTreeMap::new());
    let mut open = OPEN.lock().ok()?;
    if let Some(data) = open.get(file) {
        return Some(data);
    }
    let font = std::fs::File::open(format!("/System/Library/Fonts/{file}")).ok()?;
    let len = usize::try_from(font.metadata().ok()?.len()).ok().filter(|n| (1..=64 << 20).contains(n))?;
    // SAFETY: proyección nueva, privada y de solo lectura (PROT_READ = 1, MAP_PRIVATE = 2) de un descriptor abierto; no
    // toca memoria existente.
    let p = unsafe { mmap(std::ptr::null_mut(), len, 1, 2, font.as_raw_fd(), 0) };
    if p as isize == -1 {
        return None;
    }
    // SAFETY: `p` apunta a `len` bytes legibles que nadie suelta. El fichero está en el volumen sellado del sistema: no
    // cambia ni encoge con el proceso en marcha.
    let data: &'static [u8] = unsafe { std::slice::from_raw_parts(p, len) };
    open.insert(file.into(), data);
    Some(data)
}

#[cfg(not(target_os = "macos"))]
fn read(_: &str) -> Option<&'static [u8]> {
    None
}
