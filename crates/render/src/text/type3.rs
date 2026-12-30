//! Las fuentes Type 3 dibujan con operadores de contenido. Comparten con `Do`
//! la pila de ejecución y su límite, incluso si el ciclo pasa por un formulario.
use super::{Dict, Doc, Font, Interp, Matrix, Obj, Result, array, matrix, number};
use gr_doc::Ref;
use gr_font::Glyph;
use std::sync::OnceLock;

#[derive(Default, Clone, Copy)]
pub(in crate::interp) struct CharProc<'a> {
    pub(in crate::interp) page: Option<&'a Dict>,
    pub(in crate::interp) active: bool,
    stencil: bool,
    width: Option<f64>,
}

/// Lo de una fuente Type 3 que hace falta en cada letra, una vez por página: puede haber sesenta citas hasta cada cosa, y
/// nombres de miles de letras. De lo que puede ser grande solo se guarda dónde está.
pub(super) struct Procedures {
    matrix: Matrix,
    resources: Obj,
    procs: Obj,
    widths: bool,
    /// El flujo de cada código, si lo tiene, de los que ya han salido.
    pub(super) streams: [OnceLock<Option<Ref>>; 256],
}

/// `o` sin las citas de en medio: la última de ellas. Sigue tantas como `Doc::resolve`.
fn last(doc: &Doc, mut o: Obj) -> Obj {
    for _ in 1..64 {
        let Obj::Ref(r) = o else { return o };
        match doc.get(r) {
            Ok(next @ Obj::Ref(_)) => o = next,
            _ => return o,
        }
    }
    Obj::Null
}

impl Procedures {
    pub(super) fn new(doc: &Doc, d: &Dict, face: &Font) -> Option<Self> {
        face.glyph_name(0)?;
        let at = |k: &[u8]| doc.at(d, k).unwrap_or_default();
        let place = |k: &[u8]| d.get(k).map_or(Obj::Null, |o| last(doc, o.clone()));
        Some(Self {
            matrix: at(b"FontMatrix")
                .as_array()
                .and_then(|a| array(doc, a, &mut 0))
                .map(matrix)
                .unwrap_or(Matrix::new(0.001, 0., 0., 0.001, 0., 0.)),
            resources: place(b"Resources"),
            procs: place(b"CharProcs"),
            widths: at(b"Widths").as_array().is_some_and(|a| !a.is_empty()),
            streams: [const { OnceLock::new() }; 256],
        })
    }

    fn stream(&self, doc: &Doc, face: &Font, code: u32) -> Option<Ref> {
        *self.streams.get(code as usize)?.get_or_init(|| {
            let name = face.glyph_name(code).unwrap_or(".notdef");
            let procs = doc.resolve(&self.procs).ok()?;
            let d = procs.as_dict()?;
            match doc.resolve(d.get(name.as_bytes()).or_else(|| d.get(b".notdef"))?) {
                Ok(Obj::Stream(s)) => Some(s.id),
                _ => None,
            }
        })
    }
}

impl Interp<'_> {
    /// Se está pintando una letra Type 3.
    pub(crate) fn in_glyph(&self) -> bool {
        self.type3.active
    }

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
        let ctm = p.matrix.then(&scale).then(&self.text.tm).then(&self.gs.ctm);
        let mut width = glyph.width;
        if self.gs.text.mode != 3
            && ctm.invert().is_some()
            && let Some(id) = p.stream(self.doc, face, glyph.code)
            && let Ok(Obj::Stream(s)) = self.doc.get(id)
        {
            let own = self.doc.resolve(&p.resources).unwrap_or_default();
            let resources = own.as_dict().or(self.type3.page).unwrap_or(res);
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
