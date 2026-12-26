//! Árbol de páginas, sin recursión: los hay de un millón de niveles.
use crate::lex::{is_delim, is_space};
use crate::obj::{Dict, Obj, Ref};
use crate::xref::Entry;
use crate::{Doc, Lexer, MAX_OBJSTM, SEEK, Token, lock};
use gr_base::{Error, Rect, Result, pool, try_vec};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

/// Hijos que puede mirar el recorrido completo (el que no se fía de /Count).
const MAX_WALK: usize = 1 << 23;
/// Niveles que se bajan leyendo cada nodo. Una rama más honda pide un `digest`: son objetos repartidos por
/// todo el fichero, y volver a inflar un object stream para sacar cada uno no acaba nunca.
const DEEP: u32 = 64;
/// Objetos que caben en un `digest`, y lo que se infla para hacerlo.
const MAX_DIGEST: (usize, u64) = (1 << 24, 16 * MAX_OBJSTM as u64);
/// Y de cada object stream: se inflan varios a la vez. Los mayores se quedan sin mirar.
const MAX_DIGESTED: usize = MAX_OBJSTM / 4;
const NO_PAGE: Error = Error::Syntax("la página no existe");

#[derive(Debug, Clone)]
pub struct Page {
    pub id: Ref,
    pub dict: Arc<Dict>,
    /// /Resources propios o heredados, sin resolver.
    pub resources: Obj,
    /// Zona visible en unidades de usuario: /CropBox ∩ /MediaBox, con `x0 < x1` e `y0 < y1`.
    pub bbox: Rect,
    /// 0, 90, 180 o 270, en el sentido de las agujas del reloj.
    pub rotate: u16,
    /// Tamaño de la unidad de usuario en 1/72 de pulgada.
    pub user_unit: f64,
}

/// Atributos que un nodo deja a sus descendientes.
#[derive(Clone, Default)]
struct Inherited {
    resources: Obj,
    media: Obj,
    crop: Obj,
    rotate: Obj,
}

impl Inherited {
    fn with(&self, d: &Dict) -> Inherited {
        let pick = |key: &[u8], old: &Obj| d.get(key).unwrap_or(old).clone();
        Inherited {
            resources: pick(b"Resources", &self.resources),
            media: pick(b"MediaBox", &self.media),
            crop: pick(b"CropBox", &self.crop),
            rotate: pick(b"Rotate", &self.rotate),
        }
    }
}

const KEYS: [&[u8]; 4] = [b"Resources", b"MediaBox", b"CropBox", b"Rotate"];

/// Lo que el descenso necesita de un nodo con uno o dos hijos, o de una hoja. Todo a cero: no se sabe, hay
/// que leerlo.
#[derive(Clone, Copy, Default)]
struct Brief {
    /// Números de objeto; 0 si solo hay uno, y `kids[0] == 0` en una hoja.
    kids: [u32; 2],
    /// Hojas que dice tener debajo.
    count: u32,
    /// Bit `i`: trae `KEYS[i]`.
    keys: u32,
}

impl Brief {
    fn new(d: &Dict) -> Option<Brief> {
        let keys = (0..4).filter(|&i| d.get(KEYS[i]).is_some()).map(|i| 1 << i).sum();
        if is_leaf(d) {
            return Some(Brief { kids: [0; 2], count: 1, keys });
        }
        let count = u32::try_from(d.int(b"Count")?).ok()?;
        let num = |o: &Obj| o.as_ref().filter(|r| r.r#gen == 0 && r.num > 0).map(|r| r.num);
        let kids = match d.get(b"Kids")?.as_array()? {
            [a] => [num(a)?, 0],
            [a, b] => [num(a)?, num(b)?],
            _ => return None,
        };
        Some(Brief { kids, count, keys })
    }

    /// El del objeto que empieza en `pos`, y los bytes que ha habido que recorrer.
    fn read(data: &[u8], pos: usize) -> (Option<Brief>, usize) {
        let (mut lx, mut seen) = (Lexer::new(data, pos), 0);
        let mut b = Brief::scan(&data[lx.pos..], &mut seen);
        if b.is_none() {
            let from = lx.pos;
            // Lo que no sea un diccionario no hace falta leerlo entero.
            let first = lx.token();
            if first == Token::DictOpen
                && let Ok(Obj::Dict(d)) = lx.object_from(first, true)
            {
                b = Brief::new(&d);
            }
            seen += lx.pos - from;
        }
        (b, seen)
    }

    /// Lo mismo que `new` sin construir el diccionario, que con millones de objetos es casi todo el tiempo.
    /// `None` en cuanto hay algo que no sea un nombre, un entero, una referencia, una lista de todo eso o, sin
    /// mirar lo que llevan, una cadena entre paréntesis o un diccionario. Deja en `i` hasta dónde ha llegado.
    fn scan(d: &[u8], i: &mut usize) -> Option<Brief> {
        let skip = |i: &mut usize| {
            while d.get(*i).is_some_and(|&c| is_space(c)) {
                *i += 1;
            }
            d.get(*i).copied()
        };
        let name = |i: &mut usize| {
            let start = *i + 1;
            *i = start + d[start..].iter().position(|&c| is_space(c) || is_delim(c))?;
            Some(&d[start..*i]).filter(|n| !n.contains(&b'#'))
        };
        let int = |i: &mut usize| {
            let start = *i;
            let mut v = 0u32;
            while let Some(c) = d.get(*i).filter(|c| c.is_ascii_digit()) {
                v = v.checked_mul(10)?.checked_add((c - b'0') as u32)?;
                *i += 1;
            }
            (*i > start && d.get(*i).is_some_and(|&c| is_space(c) || is_delim(c))).then_some(v)
        };
        // Tras un entero, ` 0 R`.
        let refers = |i: &mut usize| {
            let mut at = *i;
            let hit = skip(&mut at) == Some(b'0') && int(&mut at) == Some(0) && skip(&mut at) == Some(b'R');
            let hit = hit && d.get(at + 1).is_some_and(|&c| is_space(c) || is_delim(c));
            if hit {
                *i = at + 1;
            }
            hit
        };
        let string = |i: &mut usize| {
            let mut depth = 0;
            loop {
                match d.get(*i)? {
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    b'\\' => *i += 1,
                    _ => {}
                }
                *i += 1;
                if depth == 0 {
                    return Some(());
                }
            }
        };
        if !d.starts_with(b"<<") {
            return None;
        }
        *i += 2;
        let (mut b, mut kids, mut count) = (Brief::default(), None, None);
        let (mut page, mut parent) = (None, false);
        loop {
            match skip(i)? {
                b'/' => {}
                b'>' if d.get(*i + 1) == Some(&b'>') => break,
                _ => return None,
            }
            let key = name(i)?;
            // Clave repetida: vale la última, sea lo que sea.
            match key {
                b"Type" => page = None,
                b"Count" => count = None,
                b"Kids" => (kids, parent) = (None, true),
                _ => {}
            }
            if let Some(k) = KEYS.iter().position(|&k| k == key) {
                b.keys |= 1 << k;
            }
            match skip(i)? {
                b'/' => {
                    let v = name(i)?;
                    if key == b"Type" {
                        page = match v {
                            b"Page" => Some(true),
                            b"Pages" => Some(false),
                            _ => None,
                        };
                    }
                }
                b'(' => string(i)?,
                b'<' => {
                    let mut depth = 0;
                    loop {
                        *i += match (d.get(*i)?, d.get(*i + 1)?) {
                            (b'<', b'<') => {
                                depth += 1;
                                2
                            }
                            (b'>', b'>') => {
                                depth -= 1;
                                2
                            }
                            (b'(', _) => {
                                string(i)?;
                                0
                            }
                            (b'<' | b'>' | b'%', _) => return None,
                            _ => 1,
                        };
                        if depth == 0 {
                            break;
                        }
                    }
                }
                b'[' => {
                    *i += 1;
                    let (mut all, mut n) = ([0u32; 2], 0);
                    loop {
                        match skip(i)? {
                            b']' => break,
                            b'/' if key != b"Kids" => {
                                name(i)?;
                                continue;
                            }
                            _ => {}
                        }
                        let v = int(i)?;
                        if refers(i) && v > 0 && n < 2 {
                            all[n] = v;
                        } else if key == b"Kids" {
                            return None;
                        }
                        n += 1;
                    }
                    *i += 1;
                    if key == b"Kids" {
                        kids = Some(all).filter(|k| k[0] > 0);
                    }
                }
                _ => {
                    let v = int(i)?;
                    let direct = !refers(i);
                    if key == b"Count" {
                        count = direct.then_some(v);
                    }
                }
            }
        }
        if page.unwrap_or(!parent) {
            return Some(Brief { count: 1, ..b });
        }
        Some(Brief { kids: kids?, count: count?, ..b })
    }
}

/// Una hoja es una página; un nodo con /Kids no, diga lo que diga /Type.
fn is_leaf(d: &Dict) -> bool {
    match d.name(b"Type") {
        Some(b"Page") => true,
        Some(b"Pages") => false,
        _ => d.get(b"Kids").is_none(),
    }
}

impl Doc {
    /// Páginas que dice tener el documento.
    pub fn page_count(&self) -> usize {
        self.count
    }

    pub(crate) fn count_pages(&self) -> Result<usize> {
        let root = self.get(self.pages)?;
        let Obj::Dict(d) = &root else { return Err(Error::Syntax("sin árbol de páginas")) };
        match d.int(b"Count") {
            _ if is_leaf(d) => Ok(1),
            Some(n) if n > 0 => Ok(usize::try_from(n).unwrap_or(usize::MAX)),
            // Sin /Count de fiar se cuenta a mano.
            _ => self.walk(usize::MAX).map(|r| r.err().unwrap_or(0)),
        }
    }

    /// Página `index` (desde 0). Baja guiándose por /Count, sin tocar más que su rama; si los /Count no
    /// cuadran, recorre el árbol en orden.
    pub fn page(&self, index: usize) -> Result<Page> {
        // Cada página estrena cuenta: lo que dibuja no depende de las de antes.
        self.turn.fetch_add(1, Relaxed);
        self.spent.store(0, Relaxed);
        match self.descend(index)? {
            Some(p) => Ok(p),
            None => self.walk(index)?.map_err(|_| NO_PAGE),
        }
    }

    /// `None` si los /Count no llevan a ninguna parte.
    fn descend(&self, index: usize) -> Result<Option<Page>> {
        let (mut id, mut left, mut inh) = (self.pages, index, Inherited::default());
        let mut node = self.get(id)?; // la raíz se guarda: puede llevar un millón de hijos
        // Detección de ciclos de Brent: sin memoria, aunque la rama tenga un millón de nodos.
        let (mut mark, mut lap, mut steps) = (id.num, 1u64, 0u64);
        let mut cycle = |num: u32| {
            if num == mark {
                return Err(Error::Syntax("árbol de páginas en ciclo"));
            }
            steps += 1;
            if steps == lap {
                (mark, lap, steps) = (num, lap * 2, 0);
            }
            Ok(())
        };
        let (mut depth, mut briefs) = (0u32, Vec::new());
        loop {
            depth = depth.saturating_add(1);
            if depth == DEEP {
                briefs = self.digest()?;
            }
            // Lo que se sabe se baja sin leer nada; de lo saltado cuenta, por atributo, el último que lo trae.
            let brief = |num: u32| briefs.get(num as usize).copied().unwrap_or_default();
            let (at, mut last) = (id, [(0u64, 0u32); 4]);
            let mut leap = 0u64;
            loop {
                let b = brief(id.num);
                // Con tantas hojas como hijos, abajo se mira además que cada hijo lleve una.
                if b.kids[0] == 0 || b.count <= 2 {
                    break;
                }
                let first = brief(b.kids[0]).count as usize;
                let (kid, skip) = if left < first { (b.kids[0], 0) } else { (b.kids[1], first) };
                if first == 0 || kid == 0 || left - skip >= brief(kid).count as usize {
                    break;
                }
                leap += 1;
                for (_, l) in last.iter_mut().enumerate().filter(|(i, _)| b.keys >> i & 1 == 1) {
                    *l = (leap, id.num);
                }
                left -= skip;
                id = Ref { num: kid, r#gen: 0 };
                cycle(kid)?;
            }
            if id != at {
                last.sort_unstable();
                for (_, num) in last.into_iter().filter(|l| l.0 > 0) {
                    if let Obj::Dict(d) = &self.peek(Ref { num, r#gen: 0 })? {
                        inh = inh.with(d);
                    }
                }
                node = self.peek(id)?;
            }
            let Obj::Dict(d) = &node else { return Ok(None) };
            inh = inh.with(d);
            if is_leaf(d) {
                return Ok((left == 0).then(|| self.make_page(id, d.clone(), &inh)));
            }
            let kids = self.at(d, b"Kids")?;
            let Some(kids) = kids.as_array() else { return Ok(None) };
            // Hojas bajo `kid` según su propio diccionario.
            let weigh = |kid: &Obj| -> Result<Option<(Ref, Obj, usize)>> {
                let Some(r) = kid.as_ref() else { return Ok(None) };
                let o = self.peek(r)?;
                let n = match o.as_dict() {
                    Some(k) if is_leaf(k) => 1,
                    Some(k) => k.int(b"Count").and_then(|n| usize::try_from(n).ok()).unwrap_or(usize::MAX),
                    None => usize::MAX,
                };
                Ok((n != usize::MAX).then_some((r, o, n)))
            };
            let mut next = None;
            if kids.len() > 4096 && d.int(b"Count") == i64::try_from(kids.len()).ok() && left < kids.len() {
                // Solo en nodos enormes suponemos una hoja por hijo para no leer hasta un millón.
                // Un hijo vacío podría compensar a otro con dos hojas: en los demás se pesan en orden.
                next = weigh(&kids[left])?.filter(|k| k.2 == 1);
                left = 0;
            } else {
                for kid in kids {
                    let Some(k) = weigh(kid)? else { return Ok(None) };
                    if left < k.2 {
                        next = Some(k);
                        break;
                    }
                    left -= k.2;
                }
            }
            let Some((r, o, _)) = next else { return Ok(None) };
            cycle(r.num)?;
            (id, node) = (r, o);
        }
    }

    /// Los nodos y hojas que hay en object streams, por número de objeto. Se inflan todos una vez, en
    /// paralelo, y no se guardan.
    // ponytail: ni con la xref reconstruida ni desde `walk`; ahí un árbol hondo y desordenado sigue siendo lento.
    fn digest(&self) -> Result<Vec<Brief>> {
        if self.scan.get().is_some() {
            return Ok(Vec::new());
        }
        let end = self.sections.iter().map(|s| s.end()).max().unwrap_or(0).min(MAX_DIGEST.0);
        let mut seen = try_vec(end, false)?;
        self.sections.iter().for_each(|s| s.object_streams(&mut seen));
        let streams: Vec<u32> = (0..end as u32).filter(|&n| seen[n as usize]).collect();
        let mut all = lock(&self.objstms);
        (all.open, all.size) = Default::default();
        drop(all);
        let out = Mutex::new(try_vec(end, Brief::default())?);
        let total = AtomicU64::new(0);
        // Lo que falle o no quepa queda sin saber: el resultado es el mismo, solo que más despacio.
        pool::map(streams.len(), |i| {
            if total.load(Relaxed) > MAX_DIGEST.1 {
                return;
            }
            let mut work = 0;
            let os = self.read_objstm(streams[i], MAX_DIGESTED, &mut work);
            total.fetch_add(work, Relaxed);
            let Ok(Some(os)) = os else { return };
            let seek = SEEK * (self.sections.len() * os.index.len()) as u64;
            if os.data.len() >= MAX_DIGESTED || total.fetch_add(seek, Relaxed) + seek > MAX_DIGEST.1 {
                return;
            }
            // Los miembros van uno tras otro, y cada uno se lee a lo sumo dos veces. Si se pisan, se deja.
            let mut left = 2 * os.data.len();
            let mut found = Vec::new();
            for (k, &(num, off)) in (0u32..).zip(&os.index) {
                if self.lookup(num) != Some(Entry::In(streams[i], k)) {
                    continue;
                }
                let (b, n) = Brief::read(&os.data, os.first.saturating_add(off as usize));
                found.extend(b.map(|b| (num, b)));
                let Some(rest) = left.checked_sub(n) else { break };
                left = rest;
            }
            let mut out = lock(&out);
            for (num, b) in found {
                if let Some(o) = out.get_mut(num as usize) {
                    *o = b;
                }
            }
        });
        Ok(out.into_inner().unwrap_or_else(|e| e.into_inner()))
    }

    /// Recorrido en orden de todo el árbol, sin fiarse de /Count. Devuelve la página `index` o, si no
    /// hay tantas, cuántas hay. Un nodo interior que reaparece (ciclo, o árbol que no es un árbol) se omite.
    fn walk(&self, index: usize) -> Result<std::result::Result<Page, usize>> {
        let mut seen = HashSet::new();
        let mut stack: Vec<(Arc<[Obj]>, usize, Arc<Inherited>)> = Vec::new();
        let (mut leaves, mut work) = (0usize, 0usize);
        let mut enter = |r: Option<Ref>, inh: &Inherited, stack: &mut Vec<_>| -> Result<Option<Page>> {
            work += 1;
            if work > MAX_WALK {
                return Err(Error::Limit("árbol de páginas"));
            }
            let Some(r) = r else { return Ok(None) };
            let node = self.peek(r)?;
            let Obj::Dict(d) = &node else { return Ok(None) };
            let inh = inh.with(d);
            if is_leaf(d) {
                leaves += 1;
                return Ok((leaves - 1 == index).then(|| self.make_page(r, d.clone(), &inh)));
            }
            if seen.insert(r.num)
                && let Obj::Array(kids) = self.at(d, b"Kids")?
            {
                stack.push((kids, 0, Arc::new(inh)));
            }
            Ok(None)
        };
        if let Some(p) = enter(Some(self.pages), &Inherited::default(), &mut stack)? {
            return Ok(Ok(p));
        }
        while let Some((kids, i, inh)) = stack.last_mut() {
            let Some(kid) = kids.get(*i) else {
                stack.pop();
                continue;
            };
            *i += 1;
            let (kid, inh) = (kid.as_ref(), inh.clone());
            if let Some(p) = enter(kid, &inh, &mut stack)? {
                return Ok(Ok(p));
            }
        }
        drop(enter);
        Ok(Err(leaves))
    }

    fn make_page(&self, id: Ref, dict: Arc<Dict>, inh: &Inherited) -> Page {
        // Un atributo roto es como si faltara.
        let get = |o: &Obj| self.resolve(o).unwrap_or_default();
        let rect = |o: &Obj| {
            let a = get(o);
            let a = a.as_array().filter(|a| a.len() == 4)?;
            let v: Vec<f64> = a.iter().filter_map(|n| get(n).as_f64()).filter(|v| v.is_finite()).collect();
            let &[a, b, c, d] = &v[..] else { return None };
            let r = Rect { x0: a.min(c), y0: b.min(d), x1: a.max(c), y1: b.max(d) };
            (!r.is_empty()).then_some(r)
        };
        let media = rect(&inh.media).unwrap_or(Rect { x0: 0.0, y0: 0.0, x1: 612.0, y1: 792.0 });
        let crop = rect(&inh.crop).map(|c| Rect {
            x0: c.x0.max(media.x0),
            y0: c.y0.max(media.y0),
            x1: c.x1.min(media.x1),
            y1: c.y1.min(media.y1),
        });
        let turns = get(&inh.rotate).as_f64().filter(|v| v.is_finite()).map_or(0, |v| (v / 90.0).round() as i64);
        let unit = dict.get(b"UserUnit").and_then(|o| get(o).as_f64()).filter(|&u| u.is_finite() && u > 0.0);
        Page {
            id,
            resources: inh.resources.clone(),
            bbox: crop.filter(|c| !c.is_empty()).unwrap_or(media),
            rotate: (turns.rem_euclid(4) * 90) as u16,
            user_unit: unit.unwrap_or(1.0),
            dict,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cien mil miembros dentro de una misma cadena de un mega: leerlos todos son cien mil millones de pasos.
    #[test]
    fn overlapping_members_are_not_digested() {
        let head: String = (0..100_000).map(|i| format!("{} {} ", 10_000 + i, i % 100)).collect();
        let body = [b"<</A(".repeat(30), vec![b'a'; 1 << 20], b")".repeat(30)].concat();
        let mut d = crate::tests::packed(&[(100_000, head, body)], &[]);
        let data = (0..100_000u32).flat_map(|i| [&[2, 10][..], &i.to_be_bytes()].concat()).collect();
        let dict = Lexer::new(b"<</W[1 1 4]/Index[10000 100000]>>", 0).object(true).unwrap();
        d.sections.push(crate::xref::stream(dict.as_dict().unwrap(), data).unwrap());
        let now = std::time::Instant::now();
        assert!(d.digest().is_ok());
        assert!(now.elapsed().as_secs() < 5); // leyéndolos todos, dos minutos
    }

    #[test]
    fn brief_scan_agrees_with_the_parser() {
        let look = |b: Option<Brief>| b.map(|b| (b.kids, b.count, b.keys));
        let full = |s: &str| match Lexer::new(s.as_bytes(), 0).object(true) {
            Ok(Obj::Dict(d)) => look(Brief::new(&d)),
            _ => None,
        };
        // Los que se leen por la vía rápida, y los que ha de dejar pasar.
        for (s, fast) in [
            ("<</Type/Pages/Kids[7 0 R 8 0 R]/Count 12/Parent 3 0 R>>", true),
            ("<< /Count 5\n/Kids [ 7 0 R ] /Type /Pages /Rotate 90 /MediaBox [0 0 5 5] >>", true),
            ("<</Type/Page/Contents 9 0 R/Resources 4 0 R/CropBox[1 2 3 4]>>", true),
            ("<</Type/Page/Contents[9 0 R 10 0 R 11 0 R]>>", true),
            ("<</Type/Pages/Count 1/Count 9/Kids[1 0 R]>>", true),
            ("<</Type/Pages/Kids[7 0 R 8 0 R 9 0 R]/Count 12>>", false),
            ("<</Type/Pages/Kids[7 1 R]/Count 12>>", false),
            ("<</Type/Pages/Kids[7 0 R]/Count 12 0 R>>", false),
            ("<</Type/Pages/Kids 7 0 R/Count 12>>", false),
            ("<</Type/Pages/Kids[7 0 R]/Count -1>>", false),
            ("<</Type/Pages/Kids[7 0 R]/Count 99999999999>>", false),
            ("<</Type/P#61ge>>", false),
            ("<</Kids[7 0 R]/Count 2>>", true),
            ("<</Type/Rara/Kids[7 0 R]/Count 2>>", true),
            ("<</Type/Page/Type/Rara/Kids[7 0 R]/Count 2>>", true),
            ("<</Font<</F 2 0 R/G<</H[1 2]>>>>/XObject << >>>>", true),
            ("<</Type/Page/X<</Type/Pages>>>>", true),
            ("<</Type/Page/X<</T(>>)>>>>", true),
            ("<</Type/Page/X<</T<3e>>>>>", false),
            ("<</Type/Page/X<</Y 1>>", false),
            ("<</Type/Page/MediaBox[0 0 1.5 2]>>", false),
            ("<</Type/Page/T(a>>b)>>", true),
            ("<</Type/Page/T(a(>>)\\)b\\\\)/Type/Pages/Count 3/Kids[1 0 R]>>", true),
            ("<</Type/Pages/Kids[7 0 R]/Count 1/T(a\\)>>", false),
            ("<</Type/Page/Kids[7 0 R]/Count(3)>>", true),
            ("<</Dest[4 0 R/Fit]/Title(a b)/Next 3 0 R>>", true),
            ("<</Type/Pages/Count 3/Kids[1 0 R/Fit]>>", false),
            ("<</Type/Page/Type 5/Kids[7 0 R]/Count 4>>", true),
            ("<</Type/Pages/Kids[7 0 R]/Count 4/Count(3)>>", false),
            ("<</Type/Pages/Kids[7 0 R]/Count 1", false),
            ("<</Type/Pages/Kids[7 0 R]/Count 1>", false),
            ("12", false),
            ("", false),
        ] {
            let scan = look(Brief::scan(s.as_bytes(), &mut 0));
            assert_eq!(scan.is_some(), fast, "{s}");
            assert!(!fast || scan == full(s), "{s}");
            assert_eq!(look(Brief::read(s.as_bytes(), 0).0), full(s), "{s}");
        }
    }
}
