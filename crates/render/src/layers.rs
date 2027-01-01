//! Contenido opcional (§8.11): grupos, pertenencia y contenido marcado.
use super::Interp;
use gr_base::{Budget, Result};
use gr_doc::{Dict, Obj};
use std::collections::{HashMap, HashSet};

const MAX_MARKED: usize = 4096;
/// Grupos dentro de grupos, por referencias y por expresiones: lo que pase de aquí se da por visible.
const MAX_NESTED: usize = 32;
const MAX_OCGS: usize = 1 << 16;
/// Trabajo de mirar un grupo o un paso de una expresión, y de leer una pertenencia: escrita en línea, no se recuerda.
const LOOK: u64 = 16;
const READ: u64 = 48;

/// Lo que no se puede leer se ve; quedarse sin presupuesto es de la página.
fn or_seen(visible: Result<bool>) -> Result<bool> {
    match visible {
        Err(e) if e == Budget::SPENT => Err(e),
        v => Ok(v.unwrap_or(true)),
    }
}

/// Estado de visibilidad de la página.
#[derive(Default)]
pub(crate) struct State {
    loaded: bool,
    /// Por número de objeto: un grupo escrito en línea no es ninguno de los de la lista (§8.11.2.1).
    on: HashMap<u32, bool>,
    /// Cada nivel de BMC/BDC: `false` si ese tramo o alguno de los de fuera está oculto.
    marked: Vec<bool>,
    /// OCMD/VE ya evaluados: un ciclo no puede ramificar 8^16 veces.
    memo: HashMap<u32, bool>,
    visiting: HashSet<u32>,
    depth: usize,
}

impl State {
    fn hidden(&self) -> bool {
        self.marked.last() == Some(&false)
    }
}

impl Interp<'_> {
    pub(crate) fn layers_load(&mut self) {
        if self.layers.loaded {
            return;
        }
        self.layers.loaded = true;
        let _ = self.load_oc();
    }

    pub(crate) fn layers_hidden(&self) -> bool {
        self.layers.hidden()
    }

    pub(crate) fn layers_reset_marked(&mut self) {
        self.layers.marked.clear();
    }

    pub(crate) fn layers_marked_save(&self) -> Vec<bool> {
        self.layers.marked.clone()
    }

    pub(crate) fn layers_marked_restore(&mut self, saved: Vec<bool>) {
        self.layers.marked = saved;
    }

    /// `BMC` / `BDC`. El contenido oculto no pinta, pero el estado y los recortes siguen.
    pub(crate) fn marked_begin(&mut self, ops: &[Obj], res: &Dict, with_props: bool) -> Result<()> {
        self.layers_load();
        if self.layers.marked.len() >= MAX_MARKED {
            return Ok(());
        }
        let mut visible = !self.layers.hidden();
        if with_props
            && ops.first().and_then(Obj::as_name) == Some(b"OC")
            && let Some(props) = self.oc_props(ops, res)
        {
            visible = visible && or_seen(self.oc_visible(&props))?;
        }
        self.layers.marked.push(visible);
        Ok(())
    }

    pub(crate) fn marked_end(&mut self) {
        self.layers.marked.pop();
    }

    /// Un XObject con /OC oculto, o invocado dentro de un tramo oculto, no se pinta.
    pub(crate) fn xobject_visible(&mut self, dict: &Dict) -> Result<bool> {
        self.layers_load();
        if self.layers.hidden() {
            return Ok(false);
        }
        self.listed_visible(dict)
    }

    /// ¿Deja ver a `dict` su /OC?
    pub(crate) fn listed_visible(&mut self, dict: &Dict) -> Result<bool> {
        dict.get(b"OC").map_or(Ok(true), |oc| or_seen(self.oc_visible(oc)))
    }

    fn oc_visible(&mut self, oc: &Obj) -> Result<bool> {
        self.layers_load();
        self.budget.work(LOOK)?;
        if let Some(r) = oc.as_ref() {
            if let Some(&v) = self.layers.memo.get(&r.num) {
                return Ok(v);
            }
            if self.layers.depth >= MAX_NESTED || !self.layers.visiting.insert(r.num) {
                return Ok(true);
            }
            let v = self.oc_nested(|me| me.oc_visible_fresh(oc))?;
            self.layers.visiting.remove(&r.num);
            self.layers.memo.insert(r.num, v);
            return Ok(v);
        }
        self.oc_nested(|me| me.oc_visible_fresh(oc))
    }

    /// Una sola cuenta para los dos caminos que se llaman entre sí: cada objeto puede remitir a otro, sin fin.
    fn oc_nested(&mut self, f: impl FnOnce(&mut Self) -> Result<bool>) -> Result<bool> {
        if self.layers.depth >= MAX_NESTED {
            return Ok(true);
        }
        self.layers.depth += 1;
        let v = f(self);
        self.layers.depth -= 1;
        v
    }

    fn oc_visible_fresh(&mut self, oc: &Obj) -> Result<bool> {
        let resolved = self.doc.resolve(oc)?;
        let Some(dict) = resolved.as_dict() else { return Ok(true) };
        if self.doc.at(dict, b"Type")?.as_name() == Some(b"OCMD")
            || dict.get(b"OCGs").is_some()
            || dict.get(b"VE").is_some()
            || dict.get(b"P").is_some()
        {
            return self.ocmd_visible(dict);
        }
        Ok(oc.as_ref().and_then(|r| self.layers.on.get(&r.num)).is_none_or(|&on| on))
    }

    fn load_oc(&mut self) -> Result<()> {
        let root = self.doc.at(self.doc.trailer(), b"Root")?;
        let Some(catalog) = root.as_dict() else { return Ok(()) };
        let props = self.doc.at(catalog, b"OCProperties")?;
        let Some(props) = props.as_dict() else { return Ok(()) };
        let conf = self.doc.at(props, b"D")?;
        let conf = conf.as_dict();
        let base = conf.map_or(Ok(Obj::Null), |d| self.doc.at(d, b"BaseState"))?;
        let default_on = base.as_name() != Some(b"OFF");
        if let Obj::Array(list) = self.doc.at(props, b"OCGs")? {
            for item in list.iter().take(MAX_OCGS) {
                if let Some(r) = item.as_ref() {
                    self.layers.on.insert(r.num, default_on);
                }
            }
        }
        if let Some(conf) = conf {
            self.apply_list(conf, b"ON", true)?;
            self.apply_list(conf, b"OFF", false)?;
            self.apply_usage(conf)?;
        }
        Ok(())
    }

    fn apply_list(&mut self, conf: &Dict, key: &[u8], on: bool) -> Result<()> {
        let Obj::Array(list) = self.doc.at(conf, key)? else { return Ok(()) };
        for item in list.iter().take(MAX_OCGS) {
            if let Some(r) = item.as_ref() {
                self.layers.on.insert(r.num, on);
            }
        }
        Ok(())
    }

    /// /AS (§8.11.4.4): en pantalla manda lo que dice /Usage de cada grupo en las categorías que se citan, y basta un OFF.
    /// De las que dependen de quien mira, solo se sabe responder a View.
    fn apply_usage(&mut self, conf: &Dict) -> Result<()> {
        let uses = self.doc.at(conf, b"AS")?;
        for u in uses.as_array().into_iter().flatten().take(MAX_OCGS) {
            self.budget.work(READ)?;
            let u = self.doc.resolve(u)?;
            let Some(u) = u.as_dict() else { continue };
            let categories = self.doc.at(u, b"Category")?;
            let mut view = false;
            for c in categories.as_array().into_iter().flatten().take(16) {
                view |= self.doc.resolve(c)?.as_name() == Some(b"View");
            }
            if !view || self.doc.at(u, b"Event")?.as_name() != Some(b"View") {
                continue;
            }
            let groups = self.doc.at(u, b"OCGs")?;
            for g in groups.as_array().into_iter().flatten().take(MAX_OCGS) {
                self.budget.work(READ)?;
                let Some(r) = g.as_ref() else { continue };
                let mut state = self.doc.resolve(g)?;
                for key in [&b"Usage"[..], b"View", b"ViewState"] {
                    state = state.as_dict().map_or(Ok(Obj::Null), |d| self.doc.at(d, key))?;
                }
                if let Some(on @ (b"ON" | b"OFF")) = state.as_name() {
                    self.layers.on.insert(r.num, on == b"ON");
                }
            }
        }
        Ok(())
    }

    fn oc_props(&self, ops: &[Obj], res: &Dict) -> Option<Obj> {
        let props = ops.get(1)?;
        match props {
            Obj::Name(name) => {
                let Obj::Dict(c) = self.doc.at(res, b"Properties").ok()? else { return None };
                Some(c.get(name)?.clone())
            }
            other => Some(other.clone()),
        }
    }

    fn ocmd_visible(&mut self, dict: &Dict) -> Result<bool> {
        self.budget.work(READ)?;
        if let Some(ve) = dict.get(b"VE") {
            return self.ve_visible(ve);
        }
        let groups = self.doc.at(dict, b"OCGs")?;
        let flags: Vec<bool> = match &groups {
            Obj::Array(a) => a.iter().take(MAX_OCGS).map(|g| or_seen(self.oc_visible(g))).collect::<Result<_>>()?,
            Obj::Null => Vec::new(),
            // Sin resolver: un grupo se reconoce por su número de objeto.
            _ => vec![or_seen(self.oc_visible(dict.get(b"OCGs").unwrap_or(&groups)))?],
        };
        if flags.is_empty() {
            return Ok(true);
        }
        Ok(match self.doc.at(dict, b"P")?.as_name().unwrap_or(b"AnyOn") {
            b"AllOn" => flags.iter().all(|&v| v),
            b"AnyOff" => flags.iter().any(|&v| !v),
            b"AllOff" => flags.iter().all(|&v| !v),
            _ => flags.iter().any(|&v| v),
        })
    }

    fn ve_visible(&mut self, ve: &Obj) -> Result<bool> {
        self.budget.work(LOOK)?;
        if let Some(r) = ve.as_ref() {
            if let Some(&v) = self.layers.memo.get(&r.num) {
                return Ok(v);
            }
            if self.layers.depth >= MAX_NESTED || !self.layers.visiting.insert(r.num) {
                return Ok(true);
            }
            let v = self.oc_nested(|me| me.ve_visible_fresh(ve))?;
            self.layers.visiting.remove(&r.num);
            self.layers.memo.insert(r.num, v);
            return Ok(v);
        }
        self.oc_nested(|me| me.ve_visible_fresh(ve))
    }

    fn ve_visible_fresh(&mut self, ve: &Obj) -> Result<bool> {
        let resolved = self.doc.resolve(ve)?;
        if resolved.as_dict().is_some() {
            return self.oc_visible(ve);
        }
        let Some(list) = resolved.as_array() else { return Ok(true) };
        let op = list.first().map_or(Ok(Obj::Null), |o| self.doc.resolve(o))?;
        let Some(op) = op.as_name() else { return Ok(true) };
        match op {
            b"Not" => Ok(!self.ve_item(list.get(1))?),
            b"And" => {
                for item in list.iter().skip(1).take(MAX_OCGS) {
                    if !self.ve_item(Some(item))? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            b"Or" => {
                for item in list.iter().skip(1).take(MAX_OCGS) {
                    if self.ve_item(Some(item))? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            _ => Ok(true),
        }
    }

    fn ve_item(&mut self, item: Option<&Obj>) -> Result<bool> {
        let Some(item) = item else { return Ok(true) };
        // Lo ya visto se contesta sin volver a leer el objeto.
        if let Some(&v) = item.as_ref().and_then(|r| self.layers.memo.get(&r.num)) {
            return self.budget.work(LOOK).map(|()| v);
        }
        let resolved = self.doc.resolve(item)?;
        if resolved.as_array().is_some() { self.ve_visible(item) } else { self.oc_visible(item) }
    }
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

    fn draw(catalog: &str, page: &str, content: &str, extra: &[&str]) -> Vec<u8> {
        let doc = pdf(catalog, page, content, extra);
        let page = doc.page(0).unwrap();
        render(&doc, &page, 100, 100, &Options { k: Some(1) }).unwrap()
    }

    fn count(px: &[u8], color: [u8; 3]) -> usize {
        px.chunks(3).filter(|p| *p == color).count()
    }

    const RED: [u8; 3] = [255, 0, 0];
    const BLUE: [u8; 3] = [0, 0, 255];
    const GREEN: [u8; 3] = [0, 255, 0];

    #[test]
    fn off_layer_does_not_paint() {
        let px = draw(
            "/OCProperties << /OCGs [5 0 R] /D << /OFF [5 0 R] >> >>",
            "/MediaBox [0 0 100 100] /Resources << /Properties << /C 5 0 R >> >>",
            "1 0 0 rg 0 0 100 100 re f /OC /C BDC 0 0 1 rg 0 0 100 100 re f EMC",
            &["<< /Type /OCG /Name (C) >>"],
        );
        assert_eq!(count(&px, RED), 100 * 100);
        assert_eq!(count(&px, BLUE), 0);
    }

    #[test]
    fn ocmd_policies() {
        let extra = [
            "<< /Type /OCG /Name (A) >>",
            "<< /Type /OCG /Name (B) >>",
            "<< /Type /OCMD /OCGs [5 0 R 6 0 R] /P /AnyOn >>",
            "<< /Type /OCMD /OCGs [5 0 R 6 0 R] /P /AllOn >>",
        ];
        let px = draw(
            "/OCProperties << /OCGs [5 0 R 6 0 R] /D << /ON [5 0 R] /OFF [6 0 R] >> >>",
            "/MediaBox [0 0 100 100] /Resources << /Properties << /Any 7 0 R /All 8 0 R >> >>",
            "1 0 0 rg 0 0 100 100 re f /OC /Any BDC 0 1 0 rg 0 0 100 100 re f EMC /OC /All BDC 0 0 1 rg 0 0 100 100 re f EMC",
            &extra,
        );
        assert_eq!(count(&px, GREEN), 100 * 100);
        assert_eq!(count(&px, BLUE), 0);
    }

    #[test]
    fn ve_and_and_not() {
        let extra = [
            "<< /Type /OCG /Name (A) >>",
            "<< /Type /OCG /Name (B) >>",
            "<< /Type /OCMD /VE [/And 5 0 R [/Not 6 0 R]] >>",
        ];
        let px = draw(
            "/OCProperties << /OCGs [5 0 R 6 0 R] /D << /ON [5 0 R] /OFF [6 0 R] >> >>",
            "/MediaBox [0 0 100 100] /Resources << /Properties << /V 7 0 R >> >>",
            "1 0 0 rg 0 0 100 100 re f /OC /V BDC 0 0 1 rg 0 0 100 100 re f EMC",
            &extra,
        );
        assert_eq!(count(&px, BLUE), 100 * 100);
    }

    #[test]
    fn hidden_clip_and_state_still_apply() {
        let px = draw(
            "/OCProperties << /OCGs [5 0 R] /D << /OFF [5 0 R] >> >>",
            "/MediaBox [0 0 100 100] /Resources << /Properties << /C 5 0 R >> >>",
            "/OC /C BDC 0 0 40 100 re W n EMC 0 0 1 rg 0 0 100 100 re f",
            &["<< /Type /OCG /Name (C) >>"],
        );
        // El recorte oculto sigue vigente: solo la franja izquierda es azul.
        assert_eq!(count(&px, BLUE), 40 * 100);
    }

    #[test]
    fn nested_hidden_stays_hidden() {
        let extra = ["<< /Type /OCG /Name (A) >>", "<< /Type /OCG /Name (B) >>"];
        let px = draw(
            "/OCProperties << /OCGs [5 0 R 6 0 R] /D << /OFF [5 0 R] /ON [6 0 R] >> >>",
            "/MediaBox [0 0 100 100] /Resources << /Properties << /A 5 0 R /B 6 0 R >> >>",
            "1 0 0 rg 0 0 100 100 re f /OC /A BDC /OC /B BDC 0 0 1 rg 0 0 100 100 re f EMC EMC",
            &extra,
        );
        assert_eq!(count(&px, RED), 100 * 100);
        assert_eq!(count(&px, BLUE), 0);
    }

    #[test]
    fn form_and_annotation_oc() {
        let extra = [
            "<< /Type /OCG /Name (C) >>",
            "<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] /OC 5 0 R /Length 31 >>\nstream\n0 0 1 rg 0 0 100 100 re f\nendstream",
            "<< /Type /Annot /Subtype /Square /Rect [0 0 100 100] /OC 5 0 R /AP << /N 8 0 R >> >>",
            "<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] /Length 31 >>\nstream\n0 1 0 rg 0 0 100 100 re f\nendstream",
        ];
        let px = draw(
            "/OCProperties << /OCGs [5 0 R] /D << /OFF [5 0 R] >> >>",
            "/MediaBox [0 0 100 100] /Resources << /XObject << /F 6 0 R >> >> /Annots [7 0 R]",
            "1 0 0 rg 0 0 100 100 re f /F Do",
            &extra,
        );
        assert_eq!(count(&px, RED), 100 * 100);
        assert_eq!(count(&px, BLUE), 0);
        assert_eq!(count(&px, GREEN), 0);
    }

    /// La capa apagada puede estar en la apariencia y no en la anotación.
    #[test]
    fn appearance_oc() {
        let px = draw(
            "/OCProperties << /OCGs [5 0 R] /D << /OFF [5 0 R] >> >>",
            "/MediaBox [0 0 100 100] /Annots [6 0 R]",
            "1 0 0 rg 0 0 100 100 re f",
            &[
                "<< /Type /OCG /Name (C) >>",
                "<< /Type /Annot /Subtype /Stamp /Rect [0 0 100 100] /AP << /N 7 0 R >> >>",
                "<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] /OC 5 0 R /Length 31 >>\nstream\n0 0 1 rg 0 0 100 100 re f\nendstream",
            ],
        );
        assert_eq!(count(&px, RED), 100 * 100);
    }

    #[test]
    fn ve_cycle_finishes() {
        let extra = [
            "<< /Type /OCG /Name (C) >>",
            "<< /Type /OCMD /VE 7 0 R >>",
            "[/And 7 0 R 7 0 R 7 0 R 7 0 R 7 0 R 7 0 R 7 0 R 7 0 R]",
        ];
        let px = draw(
            "/OCProperties << /OCGs [5 0 R] /D << /BaseState /ON >> >>",
            "/MediaBox [0 0 100 100] /Resources << /Properties << /X 6 0 R >> >>",
            "/OC /X BDC 0 0 1 rg 0 0 100 100 re f EMC",
            &extra,
        );
        assert_eq!(count(&px, BLUE), 100 * 100);
    }

    /// Cien mil grupos en cadena, cada uno remitiendo al siguiente: ni agota la pila ni oculta nada.
    #[test]
    fn long_chain_keeps_the_stack() {
        for link in ["/OCGs {} 0 R", "/VE [/Not {} 0 R]"] {
            let chain: Vec<_> = (0..100_000)
                .map(|i| format!("<< /Type /OCMD {} >>", link.replace("{}", &(i + 6).to_string())))
                .collect();
            let chain: Vec<_> = chain.iter().map(String::as_str).chain(["<< /Type /OCG >>"]).collect();
            let px = draw(
                "/OCProperties << /OCGs [5 0 R] /D << >> >>",
                "/MediaBox [0 0 100 100] /Resources << /Properties << /C 5 0 R >> >>",
                "/OC /C BDC EMC 1 0 0 rg 0 0 100 100 re f",
                &chain,
            );
            assert_eq!(count(&px, RED), 100 * 100);
        }
    }

    #[test]
    fn base_state_off_hides_unlisted() {
        let px = draw(
            "/OCProperties << /OCGs [5 0 R] /D << /BaseState /OFF >> >>",
            "/MediaBox [0 0 100 100] /Resources << /Properties << /C 5 0 R >> >>",
            "1 0 0 rg 0 0 100 100 re f /OC /C BDC 0 0 1 rg 0 0 100 100 re f EMC",
            &["<< /Type /OCG /Name (C) >>"],
        );
        assert_eq!(count(&px, RED), 100 * 100);
        assert_eq!(count(&px, BLUE), 0);
    }

    #[test]
    fn indirect_names_and_usage() {
        let usage = "/Usage << /View << /ViewState /OFF >> /Print << /PrintState /OFF >> >>";
        let auto = |event: &str| format!("/AS [<< /Event /{event} /Category [/View /Print] /OCGs [5 0 R] >>]");
        for (conf, group, props, hidden) in [
            ("/BaseState 7 0 R", "", "/C 5 0 R", true),
            ("/OFF [5 0 R]", "", "/C << /Type /OCMD /OCGs [5 0 R 6 0 R] /P 8 0 R >>", true),
            ("", "", "/C << /Type /OCMD /VE [9 0 R 5 0 R] >>", true),
            (&auto("View"), usage, "/C 5 0 R", true),
            (&auto("Print"), usage, "/C 5 0 R", false),
            ("", usage, "/C 5 0 R", false),
        ] {
            let px = draw(
                &format!("/OCProperties << /OCGs [5 0 R 6 0 R] /D << {conf} >> >>"),
                &format!("/MediaBox [0 0 100 100] /Resources << /Properties << {props} >> >>"),
                "/OC /C BDC 0 0 1 rg 0 0 100 100 re f EMC",
                &[
                    &format!("<< /Type /OCG /Name (C) {group} >>"),
                    "<< /Type /OCG /Name (D) >>",
                    "/OFF",
                    "/AllOn",
                    "/Not",
                ],
            );
            assert_eq!(count(&px, BLUE), if hidden { 0 } else { 100 * 100 }, "{conf} {props}");
        }
    }
}
