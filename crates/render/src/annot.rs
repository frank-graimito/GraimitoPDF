//! Anotaciones: se pintan después del contenido, con su flujo /AP (§12.5.5).
use super::Interp;
use crate::state::GState;
use gr_base::{Budget, Matrix, Rect, Result};
use gr_doc::{Dict, Obj, Page};
use std::sync::Arc;

/// Tope de anotaciones por página: un array hostil no puede hacer crecer el trabajo sin cota.
const MAX_ANNOTS: usize = 1 << 16;
/// Hidden (2) y NoView (32): no se muestran en pantalla. Print (4) no oculta.
const HIDDEN: i64 = 2 | 32;
/// Invisible (1): solo oculta la de un tipo que no está en la norma (tabla 171).
const INVISIBLE: i64 = 1;
const KINDS: [&[u8]; 28] = [
    b"Text",
    b"Link",
    b"FreeText",
    b"Line",
    b"Square",
    b"Circle",
    b"Polygon",
    b"PolyLine",
    b"Highlight",
    b"Underline",
    b"Squiggly",
    b"StrikeOut",
    b"Caret",
    b"Stamp",
    b"Ink",
    b"Popup",
    b"FileAttachment",
    b"Sound",
    b"Movie",
    b"Screen",
    b"Widget",
    b"PrinterMark",
    b"TrapNet",
    b"Watermark",
    b"3D",
    b"Redact",
    b"Projection",
    b"RichMedia",
];
/// NoRotate (16): la apariencia no gira con /Rotate de la página.
const NO_ROTATE: i64 = 16;
/// Trabajo de una anotación que se ha dejado a medias porque lo suyo no cabía.
const ATTEMPT: u64 = 1 << 24;

impl Interp<'_> {
    /// Pinta /Annots visibles. Un /Annots o /AP roto se salta; solo aborta la página quedarse sin presupuesto.
    pub(crate) fn annotations(&mut self, page: &Page, res: &Dict) -> Result<()> {
        let Ok(annots) = self.doc.at(&page.dict, b"Annots") else { return Ok(()) };
        let Some(list) = annots.as_array() else { return Ok(()) };
        self.reset_for_annots();
        for item in list.iter().take(MAX_ANNOTS) {
            // Una imagen imposible da el mismo error sin haber gastado: se lleva solo su anotación, y se paga el intento.
            if self.annotation(item, page, res) == Err(Budget::SPENT) {
                self.budget.work(ATTEMPT)?;
            }
        }
        Ok(())
    }

    fn reset_for_annots(&mut self) {
        self.gs = GState::new(self.base);
        self.stack.clear();
        self.floor = 0;
        self.path = gr_base::Path::new();
        self.cur = None;
        self.clip = None;
        self.layers_reset_marked();
    }

    fn annotation(&mut self, item: &Obj, page: &Page, res: &Dict) -> Result<()> {
        let obj = self.doc.resolve(item)?;
        let Some(dict) = obj.as_dict() else { return Ok(()) };
        let kind = self.doc.at(dict, b"Subtype")?;
        let kind = kind.as_name().unwrap_or_default();
        let flags = self.flags(dict);
        if kind == b"Popup" || flags & HIDDEN != 0 || flags & INVISIBLE != 0 && !KINDS.contains(&kind) {
            return Ok(());
        }
        if !self.listed_visible(dict)? {
            return Ok(());
        }
        let Some(rect) = self.rect_of(dict)? else { return Ok(()) };
        let Some(stream) = self.appearance(dict)? else { return Ok(()) };
        if !self.listed_visible(&stream.dict)? {
            return Ok(());
        }
        let Some(aa) = self.fit_appearance(&stream.dict, rect)? else { return Ok(()) };
        let norotate = if flags & NO_ROTATE != 0 { norotate_matrix(rect, page.rotate) } else { Matrix::IDENTITY };
        self.gs = GState::new(norotate.then(&aa).then(&self.base));
        self.form(&stream, res)
    }

    fn flags(&self, dict: &Dict) -> i64 {
        dict.get(b"F").and_then(|o| self.doc.resolve(o).ok()).and_then(|o| o.as_f64()).unwrap_or(0.0) as i64
    }

    /// /AP /N directo, o el estado que nombra /AS cuando /N es un diccionario.
    fn appearance(&self, dict: &Dict) -> Result<Option<Arc<gr_doc::Stream>>> {
        let ap = self.doc.at(dict, b"AP")?;
        let Some(ap) = ap.as_dict() else { return Ok(None) };
        let n = self.doc.at(ap, b"N")?;
        if let Some(s) = n.as_stream() {
            return Ok(Some(s.clone()));
        }
        let Some(states) = n.as_dict() else { return Ok(None) };
        let Some(name) = self.doc.at(dict, b"AS").ok().and_then(|o| o.as_name().map(|n| n.to_vec())) else {
            return Ok(None);
        };
        Ok(self.doc.at(states, &name)?.as_stream().cloned())
    }

    fn rect_of(&self, dict: &Dict) -> Result<Option<Rect>> {
        Ok(numbers(self.doc, dict, b"Rect")?.and_then(|v| {
            let r = Rect { x0: v[0].min(v[2]), y0: v[1].min(v[3]), x1: v[0].max(v[2]), y1: v[1].max(v[3]) };
            (!r.is_empty() && [r.x0, r.y0, r.x1, r.y1].iter().all(|n| n.is_finite())).then_some(r)
        }))
    }

    /// Algoritmo de §12.5.5: BBox por Matrix, caja envolvente, encaje en Rect.
    fn fit_appearance(&self, form: &Dict, rect: Rect) -> Result<Option<Matrix>> {
        let Some(bbox) = numbers(self.doc, form, b"BBox")? else { return Ok(None) };
        let bb = Rect {
            x0: bbox[0].min(bbox[2]),
            y0: bbox[1].min(bbox[3]),
            x1: bbox[0].max(bbox[2]),
            y1: bbox[1].max(bbox[3]),
        };
        if bb.is_empty() {
            return Ok(None);
        }
        let m = numbers6(self.doc, form, b"Matrix")?
            .map(|v| Matrix::new(v[0], v[1], v[2], v[3], v[4], v[5]))
            .unwrap_or(Matrix::IDENTITY);
        let mapped = bb.transform(&m);
        if mapped.is_empty() || ![mapped.x0, mapped.y0, mapped.x1, mapped.y1].iter().all(|n| n.is_finite()) {
            return Ok(None);
        }
        let (sx, sy) = ((rect.x1 - rect.x0) / (mapped.x1 - mapped.x0), (rect.y1 - rect.y0) / (mapped.y1 - mapped.y0));
        if !sx.is_finite() || !sy.is_finite() {
            return Ok(None);
        }
        Ok(Some(Matrix::new(sx, 0.0, 0.0, sy, rect.x0 - mapped.x0 * sx, rect.y0 - mapped.y0 * sy)))
    }
}

fn numbers(doc: &gr_doc::Doc, dict: &Dict, key: &[u8]) -> Result<Option<[f64; 4]>> {
    numbers_n::<4>(doc, dict, key)
}

fn numbers6(doc: &gr_doc::Doc, dict: &Dict, key: &[u8]) -> Result<Option<[f64; 6]>> {
    numbers_n::<6>(doc, dict, key)
}

fn numbers_n<const N: usize>(doc: &gr_doc::Doc, dict: &Dict, key: &[u8]) -> Result<Option<[f64; N]>> {
    let obj = doc.at(dict, key)?;
    let Some(a) = obj.as_array() else { return Ok(None) };
    if a.len() < N {
        return Ok(None);
    }
    let mut out = [0.0; N];
    for (slot, item) in out.iter_mut().zip(a.iter()) {
        let Some(v) = doc.resolve(item)?.as_f64().filter(|v| v.is_finite()) else { return Ok(None) };
        *slot = v;
    }
    Ok(Some(out))
}

/// Compensa /Rotate de la página alrededor de la esquina superior izquierda de /Rect.
fn norotate_matrix(rect: Rect, rotate: u16) -> Matrix {
    let r = match rotate {
        90 => Matrix::new(0.0, 1.0, -1.0, 0.0, 0.0, 0.0),
        180 => Matrix::new(-1.0, 0.0, 0.0, -1.0, 0.0, 0.0),
        270 => Matrix::new(0.0, -1.0, 1.0, 0.0, 0.0, 0.0),
        _ => return Matrix::IDENTITY,
    };
    let (x, y) = (rect.x0, rect.y1);
    Matrix::new(1.0, 0.0, 0.0, 1.0, -x, -y).then(&r).then(&Matrix::new(1.0, 0.0, 0.0, 1.0, x, y))
}

#[cfg(test)]
mod tests {
    use crate::{Options, render};
    use gr_doc::Doc;

    fn pdf(catalog_extra: &str, page: &str, content: &str, extra: &[&str]) -> Doc {
        let mut objs = vec![
            format!("<< /Type /Catalog /Pages 2 0 R {catalog_extra} >>"),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            format!("<< /Type /Page /Parent 2 0 R /Contents 4 0 R {page} >>"),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        ];
        objs.extend(extra.iter().map(|s| s.to_string()));
        let mut out = "%PDF-1.7\n".to_string();
        let mut at = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            at.push(out.len());
            out += &format!("{} 0 obj\n{o}\nendobj\n", i + 1);
        }
        let pos = out.len();
        out += &format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1);
        at.iter().for_each(|p| out += &format!("{p:010} 00000 n \n"));
        out += &format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{pos}\n%%EOF\n", objs.len() + 1);
        Doc::from_bytes(out.into_bytes()).unwrap()
    }

    fn form(dict: &str, content: &str) -> String {
        format!("<< /Type /XObject /Subtype /Form {dict} /Length {} >>\nstream\n{content}\nendstream", content.len())
    }

    fn draw(page: &str, content: &str, extra: &[&str]) -> Vec<u8> {
        let doc = pdf("", page, content, extra);
        let page = doc.page(0).unwrap();
        let (w, h) = crate::page_size(&page);
        render(&doc, &page, w as usize, h as usize, &Options { k: Some(1) }).unwrap()
    }

    fn pixel(px: &[u8], w: usize, x: usize, y: usize) -> [u8; 3] {
        px[(y * w + x) * 3..][..3].try_into().unwrap()
    }

    fn count(px: &[u8], color: [u8; 3]) -> usize {
        px.chunks(3).filter(|p| *p == color).count()
    }

    const RED: [u8; 3] = [255, 0, 0];
    const GREEN: [u8; 3] = [0, 255, 0];
    const BLUE: [u8; 3] = [0, 0, 255];
    const WHITE: [u8; 3] = [255, 255, 255];

    #[test]
    fn appearance_fits_bbox_into_rect() {
        // BBox 50×50 en Rect 100×100: el cuadrado verde cubre la página.
        let extra = [
            "<< /Type /Annot /Subtype /Square /Rect [0 0 100 100] /F 4 /AP << /N 6 0 R >> >>",
            &form("/BBox [0 0 50 50]", "0 1 0 rg 0 0 50 50 re f"),
        ];
        let px = draw("/MediaBox [0 0 100 100] /Annots [5 0 R]", "1 0 0 rg 0 0 100 100 re f", &extra);
        assert_eq!(count(&px, GREEN), 100 * 100);
        assert_eq!(count(&px, RED), 0);
    }

    #[test]
    fn appearance_matrix_then_fit() {
        // Matrix escala 2: BBox 25 → 50, Rect 100 → escala total 4. Un cuadro 10×10 pinta 40×40.
        let extra = [
            "<< /Type /Annot /Subtype /Square /Rect [0 0 100 100] /AP << /N 6 0 R >> >>",
            &form("/BBox [0 0 25 25] /Matrix [2 0 0 2 0 0]", "0 1 0 rg 0 0 10 10 re f"),
        ];
        let px = draw("/MediaBox [0 0 100 100] /Annots [5 0 R]", "", &extra);
        assert_eq!(count(&px, GREEN), 40 * 40);
        assert_eq!(pixel(&px, 100, 0, 99), GREEN);
    }

    #[test]
    fn hidden_noview_print_and_order() {
        let extra = [
            "<< /Type /Annot /Subtype /Square /Rect [0 0 100 100] /F 2 /AP << /N 9 0 R >> >>",
            "<< /Type /Annot /Subtype /Square /Rect [0 0 50 50] /F 4 /AP << /N 10 0 R >> >>",
            "<< /Type /Annot /Subtype /Square /Rect [50 50 100 100] /F 32 /AP << /N 11 0 R >> >>",
            "<< /Type /Annot /Subtype /Square /Rect [0 50 50 100] /AP << /N 12 0 R >> >>",
            &form("/BBox [0 0 100 100]", "1 0 0 rg 0 0 100 100 re f"),
            &form("/BBox [0 0 50 50]", "0 1 0 rg 0 0 50 50 re f"),
            &form("/BBox [0 0 50 50]", "0 0 1 rg 0 0 50 50 re f"),
            &form("/BBox [0 0 50 50]", "0 0 1 rg 0 0 50 50 re f"),
        ];
        let px = draw("/MediaBox [0 0 100 100] /Annots [5 0 R 6 0 R 7 0 R 8 0 R]", "", &extra);
        // Hidden y NoView no pintan; Print sí. El orden deja el último azul encima del verde en su cuadrante.
        assert_eq!(count(&px, RED), 0);
        assert_eq!(pixel(&px, 100, 10, 80), GREEN); // Print, abajo-izquierda en PDF → y pantalla 80
        assert_eq!(pixel(&px, 100, 10, 10), BLUE); // visible, arriba-izquierda
        assert_eq!(pixel(&px, 100, 80, 10), WHITE); // NoView
    }

    #[test]
    fn popup_unknown_and_missing_ap_are_silent() {
        let extra = [
            "<< /Type /Annot /Subtype /Popup /Rect [0 0 100 100] /AP << /N 8 0 R >> >>",
            "<< /Type /Annot /Subtype /Rara /F 1 /Rect [0 0 100 100] /AP << /N 8 0 R >> >>",
            "<< /Type /Annot /Subtype /Square /Rect [0 0 100 100] /C [1 0 0] >>",
            &form("/BBox [0 0 100 100]", "1 0 0 rg 0 0 100 100 re f"),
        ];
        let px = draw("/MediaBox [0 0 100 100] /Annots [5 0 R 6 0 R 7 0 R]", "", &extra);
        assert_eq!(count(&px, RED), 0);
        assert_eq!(count(&px, WHITE), 100 * 100);
    }

    /// Un enlace con apariencia la enseña, y /F Invisible solo cuenta en los tipos que no son de la norma.
    #[test]
    fn link_shows_its_appearance() {
        for kind in ["/Link", "/Link /F 1", "/Rara", "7 0 R"] {
            let extra = [
                &format!("<< /Type /Annot /Subtype {kind} /Rect [0 0 100 100] /AP << /N 6 0 R >> >>")[..],
                &form("/BBox [0 0 100 100]", "0 1 0 rg 0 0 100 100 re f"),
                "/Stamp",
            ];
            let px = draw("/MediaBox [0 0 100 100] /Annots [5 0 R]", "", &extra);
            assert_eq!(count(&px, GREEN), 100 * 100, "{kind}");
        }
    }

    #[test]
    fn widget_uses_appearance_state() {
        let extra = [
            "<< /Type /Annot /Subtype /Widget /Rect [0 0 100 100] /AS /Yes /AP << /N << /Yes 7 0 R /Off 8 0 R >> >> >>",
            "<< /Type /Annot /Subtype /Widget /Rect [0 0 50 50] /AS /Off /AP << /N << /Yes 7 0 R /Off 8 0 R >> >> >>",
            &form("/BBox [0 0 100 100]", "0 1 0 rg 0 0 100 100 re f"),
            &form("/BBox [0 0 50 50]", "1 0 0 rg 0 0 50 50 re f"),
        ];
        let px = draw("/MediaBox [0 0 100 100] /Annots [5 0 R 6 0 R]", "", &extra);
        assert_eq!(pixel(&px, 100, 80, 20), GREEN);
        assert_eq!(pixel(&px, 100, 10, 80), RED);
    }

    #[test]
    fn broken_annots_do_not_abort_the_page() {
        let extra = [
            "null",
            "<< /Type /Annot /Subtype /Square /Rect [0 0 100 100] /AP << /N 7 0 R >> >>",
            &form("/BBox [0 0 100 100]", "0 1 0 rg 0 0 100 100 re f"),
        ];
        let px = draw("/MediaBox [0 0 100 100] /Annots [5 0 R 99 0 R 6 0 R]", "1 0 0 rg 0 0 10 10 re f", &extra);
        assert_eq!(count(&px, GREEN), 100 * 100);
        // /Annots que no es array: la página sigue.
        let px = draw("/MediaBox [0 0 100 100] /Annots 5 0 R", "1 0 0 rg 0 0 10 10 re f", &["42"]);
        assert_eq!(count(&px, RED), 100);
    }

    #[test]
    fn norotate_keeps_appearance_upright() {
        // Página 100×50 con /Rotate 90 → salida 50×100. Sin NoRotate el bloque 20×10 giraría.
        let extra = [
            "<< /Type /Annot /Subtype /Square /Rect [0 0 20 10] /F 16 /AP << /N 6 0 R >> >>",
            &form("/BBox [0 0 20 10]", "0 1 0 rg 0 0 20 10 re f"),
        ];
        let doc = pdf("", "/MediaBox [0 0 100 50] /Rotate 90 /Annots [5 0 R]", "", &extra);
        let page = doc.page(0).unwrap();
        let px = render(&doc, &page, 50, 100, &Options { k: Some(1) }).unwrap();
        // Con NoRotate el rectángulo sigue midiendo 20×10 en pantalla, anclado arriba-izquierda del Rect.
        assert_eq!(count(&px, GREEN), 20 * 10);
    }

    /// Una imagen imposible en una anotación se lleva esa anotación; en el contenido, la página, aunque se lea tarde.
    #[test]
    fn images_fail_where_they_are_drawn() {
        let image = |size: u64, data: &str| {
            let head =
                format!("/Subtype /Image /Width {size} /Height {size} /ColorSpace /DeviceGray /BitsPerComponent 8");
            format!("<< {head} /Length {} >>\nstream\n{data}\nendstream", data.len())
        };
        let res = "/BBox [0 0 100 100] /Resources << /XObject << /I 9 0 R /J 10 0 R >> >>";
        let extra = [
            "<< /Type /Annot /Subtype /Stamp /Rect [0 0 100 100] /AP << /N 7 0 R >> >>",
            "<< /Type /Annot /Subtype /Stamp /Rect [0 0 50 100] /AP << /N 8 0 R >> >>",
            &form(res, "100 0 0 100 0 0 cm /I Do"),
            &form(res, "100 0 0 100 0 0 cm /J Do"),
            &image(2_000_000_000, "x"),
            &image(1, "\0"),
        ];
        let page = "/MediaBox [0 0 100 100] /Annots [5 0 R 6 0 R] /Resources << /XObject << /I 9 0 R >> >>";
        let px = draw(page, "1 0 0 rg 0 0 100 100 re f", &extra);
        assert_eq!((count(&px, RED), count(&px, [0; 3])), (5000, 5000));
        let doc = pdf("", page, "100 0 0 100 0 0 cm /I Do", &extra);
        assert!(render(&doc, &doc.page(0).unwrap(), 100, 100, &Options::default()).is_err());
    }
}
