//! Las fuentes Type 3 dibujan con operadores de contenido. Comparten con `Do`
//! la pila de ejecución y su límite, incluso si el ciclo pasa por un formulario.
use super::{Dict, Doc, Font, Interp, Matrix, Obj, Result, array, matrix, number};
use gr_font::Glyph;

#[derive(Default, Clone, Copy)]
pub(in crate::interp) struct CharProc<'a> {
    pub(in crate::interp) page: Option<&'a Dict>,
    pub(in crate::interp) active: bool,
    stencil: bool,
    width: Option<f64>,
}

pub(super) struct Procedures {
    matrix: Matrix,
    resources: Obj,
    procs: Obj,
    widths: bool,
}

impl Procedures {
    pub(super) fn new(doc: &Doc, d: &Dict, face: &Font) -> Option<Self> {
        face.glyph_name(0)?;
        let at = |k: &[u8]| doc.at(d, k).unwrap_or_default();
        Some(Self {
            matrix: at(b"FontMatrix")
                .as_array()
                .and_then(|a| array(doc, a, &mut 0))
                .map(matrix)
                .unwrap_or(Matrix::new(0.001, 0., 0., 0.001, 0., 0.)),
            resources: at(b"Resources"),
            procs: at(b"CharProcs"),
            widths: at(b"Widths").as_array().is_some_and(|a| !a.is_empty()),
        })
    }
}

impl Interp<'_> {
    pub(in crate::interp) fn char_op(&mut self, op: &[u8], ops: &[Obj]) -> bool {
        if matches!(op, b"d0" | b"d1") {
            self.type3.width = ops.first().and_then(number);
            if op == b"d1" {
                self.type3.stencil = true;
                self.gs.stroke = self.gs.fill.clone();
            }
            return true;
        }
        self.type3.stencil
            && matches!(
                op,
                b"g" | b"G" | b"rg" | b"RG" | b"k" | b"K" | b"cs" | b"CS" | b"sc" | b"SC" | b"scn" | b"SCN" | b"sh"
            )
    }

    pub(super) fn char_proc(
        &mut self,
        p: &Procedures,
        face: &Font,
        glyph: Glyph,
        scale: Matrix,
        res: &Dict,
    ) -> Result<f64> {
        let name = face.glyph_name(glyph.code).unwrap_or(".notdef");
        let procedure = p
            .procs
            .as_dict()
            .and_then(|d| d.get(name.as_bytes()).or_else(|| d.get(b".notdef")))
            .and_then(|o| self.doc.resolve(o).ok());
        let ctm = p.matrix.then(&scale).then(&self.text.tm).then(&self.gs.ctm);
        let mut width = glyph.width;
        if self.gs.text.mode != 3
            && let Some(Obj::Stream(s)) = procedure
            && ctm.invert().is_some()
        {
            let resources = p.resources.as_dict().or(self.type3.page).unwrap_or(res);
            let saved = self.type3;
            self.type3.active = true;
            self.type3.width = None;
            let old = std::mem::replace(&mut self.gs.ctm, ctm);
            let r = self.apart(|it| it.form(&s, resources));
            self.gs.ctm = old;
            if !p.widths {
                width = self.type3.width.unwrap_or(width);
            }
            self.type3 = saved;
            r?;
        }
        Ok(width * p.matrix.a)
    }
}
