use gr_base::{Coverage, Error, FULL, IRect, Result, Span, try_vec};

/// Producto por subpíxel. Si el intérprete dispone de la intersección geométrica,
/// debe rasterizarla una sola vez para conservar la correlación de los bordes.
pub fn product(a: &Coverage, b: &Coverage) -> Result<Coverage> {
    combine(a, b, false)
}

/// Suma saturada para piezas contiguas de una misma pintura opaca. Las áreas
/// parciales deben ser disjuntas: si se solapan hace falta unir la geometría
/// antes del rasterizado. Dos áreas escalares no codifican ese solapamiento.
pub fn union(a: &Coverage, b: &Coverage) -> Result<Coverage> {
    combine(a, b, true)
}

const LIMIT: Error = Error::Limit("cobertura de banda");

fn combine(a: &Coverage, b: &Coverage, add: bool) -> Result<Coverage> {
    let area = if !add {
        a.area.intersect(b.area)
    } else if a.area.is_empty() {
        b.area
    } else if b.area.is_empty() {
        a.area
    } else {
        IRect::new(
            a.area.x0.min(b.area.x0),
            a.area.y0.min(b.area.y0),
            a.area.x1.max(b.area.x1),
            a.area.y1.max(b.area.y1),
        )
    };
    if area.height() > super::MAX_SAMPLES {
        return Err(LIMIT);
    }
    let mut out = Coverage { area, rows: try_vec(area.height() + 1, 0)?, spans: Vec::new(), values: Vec::new() };
    let mut row = 0;
    runs(area, a, Some(b), add, |x, y, n, p, q| {
        let j = (y as i64 - area.y0 as i64) as usize;
        out.rows[row + 1..j + 1].fill(out.spans.len() as u32);
        row = j;
        let at = match (p, q) {
            (None, None) => FULL,
            _ => {
                let start = out.values.len();
                if n > super::MAX_SAMPLES - start {
                    return Err(LIMIT);
                }
                out.values.try_reserve(n).map_err(|_| LIMIT)?;
                match (p, q) {
                    (Some(a), Some(b)) => {
                        out.values.extend(a.iter().zip(b).map(|(&a, &b)| if add { (a + b).min(1.) } else { a * b }))
                    }
                    (Some(v), _) | (_, Some(v)) => out.values.extend_from_slice(v),
                    _ => unreachable!(),
                }
                if out.values[start..].iter().all(|&v| v == 1.) {
                    out.values.truncate(start);
                    FULL
                } else {
                    start as u32
                }
            }
        };
        if out.spans.len() >= super::MAX_SAMPLES {
            return Err(LIMIT);
        }
        out.spans.try_reserve(1).map_err(|_| LIMIT)?;
        out.spans.push(Span { x, len: n as u32, at });
        Ok(())
    })?;
    out.rows[row + 1..].fill(out.spans.len() as u32);
    Ok(out)
}

fn row(c: &Coverage, y: i32) -> Result<&[Span]> {
    if y < c.area.y0 || y >= c.area.y1 {
        return Ok(&[]);
    }
    let i = (y as i64 - c.area.y0 as i64) as usize;
    let r = c.rows.get(i..=i + 1).ok_or(LIMIT)?;
    c.spans.get(r[0] as usize..r[1] as usize).ok_or(LIMIT)
}

fn values(c: &Coverage, s: Span, x: i64, n: usize) -> Result<Option<&[f32]>> {
    if s.at == FULL {
        return Ok(None);
    }
    let start = s.at as usize + (x - s.x as i64) as usize;
    Ok(Some(c.values.get(start..start + n).ok_or(LIMIT)?))
}

// Barrido de dos listas ordenadas sin materializar el recorte. Cada paso llega
// al inicio o al final de algún tramo. None en un tramo emitido significa FULL.
pub(super) fn runs(
    area: IRect,
    a: &Coverage,
    b: Option<&Coverage>,
    add: bool,
    mut emit: impl FnMut(i32, i32, usize, Option<&[f32]>, Option<&[f32]>) -> Result<()>,
) -> Result<()> {
    if area.is_empty() {
        return Ok(());
    }
    let end = |s: &Span| s.x as i64 + s.len as i64;
    for y in area.y0..area.y1 {
        let mut left = row(a, y)?;
        let Some(b) = b else {
            for s in left {
                let x = s.x.max(area.x0) as i64;
                let stop = end(s).min(area.x1 as i64);
                if stop > x {
                    let n = (stop - x) as usize;
                    emit(x as i32, y, n, values(a, *s, x, n)?, None)?;
                }
            }
            continue;
        };
        let mut right = row(b, y)?;
        // Un recorte con muchos tramos no se recorre entero por cada figura pequeña.
        if right.first().is_some_and(|s| end(s) <= area.x0 as i64) {
            right = &right[right.partition_point(|s| end(s) <= area.x0 as i64)..];
        }
        let mut x = area.x0 as i64;
        while x < area.x1 as i64 {
            let mut stop = area.x1 as i64;
            let mut active = |spans: &mut &[Span]| {
                while spans.first().is_some_and(|s| end(s) <= x) {
                    *spans = &spans[1..];
                }
                let s = *spans.first()?;
                if s.x as i64 > x {
                    stop = stop.min(s.x as i64);
                    None
                } else {
                    stop = stop.min(end(&s));
                    Some(s)
                }
            };
            let pair = (active(&mut left), active(&mut right));
            let n = (stop - x) as usize;
            match pair {
                (Some(l), Some(r)) => {
                    let (p, q) = (values(a, l, x, n)?, values(b, r, x, n)?);
                    if add && (p.is_none() || q.is_none()) {
                        emit(x as i32, y, n, None, None)?;
                    } else {
                        emit(x as i32, y, n, p, q)?;
                    }
                }
                (Some(l), None) if add => emit(x as i32, y, n, values(a, l, x, n)?, None)?,
                (None, Some(r)) if add => emit(x as i32, y, n, values(b, r, x, n)?, None)?,
                _ => {}
            }
            x = stop;
        }
    }
    Ok(())
}
