//! Intérprete común para CharStrings Type 1 y Type 2, sin aplicar pistas.
use super::{Private, Program, byte, names, operand, take};
use gr_base::{Path, Point};

#[derive(Default)]
struct Pen {
    path: Path,
    at: Point,
    open: bool,
    stack: Vec<f64>,
    hints: usize,
    width: Option<f64>,
    bearing: f64,
    flex: Option<Vec<Point>>,
    results: Vec<f64>,
    storage: [f64; 32],
}

impl Program {
    pub(super) fn draw(&self, gid: u16) -> (Option<(Path, f64)>, u32) {
        const MOST: usize = 100_000;
        let mut left = MOST;
        let drawn = self.glyph(gid, &mut left, &mut Vec::new());
        (drawn, 32 + (MOST - left) as u32)
    }

    fn glyph(&self, gid: u16, work: &mut usize, active: &mut Vec<u16>) -> Option<(Path, f64)> {
        if active.len() >= 8 || active.contains(&gid) {
            return None;
        }
        active.push(gid);
        let i = usize::from(gid);
        let private = self.private.get(usize::from(*self.select.get(i).unwrap_or(&0)))?;
        let mut pen = Pen::default();
        let mut vm = Vm { font: self, private, work, active };
        vm.exec(&mut pen, self.data.get(self.glyphs.get(i)?.clone())?, 0)?;
        pen.close();
        active.pop();
        let m = private.matrix;
        let width = pen.width.unwrap_or(private.default) * m.a;
        let path = pen.path.transform(&m);
        let b = path.bounds();
        if !width.is_finite() || (!path.is_empty() && ![b.x0, b.y0, b.x1, b.y1].iter().all(|x| x.is_finite())) {
            return None;
        }
        Some((path, width))
    }
}

impl Pen {
    fn close(&mut self) {
        if self.open {
            self.path.close();
            self.open = false;
        }
    }
    fn delta(&mut self, x: f64, y: f64) -> Point {
        self.at.x += x;
        self.at.y += y;
        self.at
    }
    fn mov(&mut self, x: f64, y: f64) {
        self.delta(x, y);
        if self.flex.is_none() {
            self.close();
            self.path.move_to(self.at);
            self.open = true;
        }
    }
    fn line(&mut self, x: f64, y: f64) {
        let p = self.delta(x, y);
        self.path.line_to(p);
    }
    fn curve(&mut self, d: &[f64]) -> Option<()> {
        let &[a, b, c, d, e, f] = d else { return None };
        let p = self.delta(a, b);
        let q = self.delta(c, d);
        let r = self.delta(e, f);
        self.path.curve_to(p, q, r);
        Some(())
    }
    fn curves(&mut self, d: &[f64]) -> Option<()> {
        for chunk in d.chunks(6) {
            self.curve(chunk)?;
        }
        Some(())
    }
    fn lines(&mut self, d: &[f64]) -> Option<()> {
        for pair in d.chunks(2) {
            self.line(pair[0], *pair.get(1)?);
        }
        Some(())
    }

    fn other(&mut self) -> Option<()> {
        let op = self.stack.pop()? as i32;
        let n = self.stack.pop()? as usize;
        let at = self.stack.len().checked_sub(n)?;
        match op {
            1 => self.flex = Some(Vec::new()),
            2 => {
                let points = self.flex.as_mut()?;
                if points.len() >= 7 {
                    return None;
                }
                points.push(self.at);
            }
            0 => {
                let points = self.flex.take()?;
                let p = points.get(points.len().checked_sub(6)?..)?;
                self.path.curve_to(p[0], p[1], p[2]);
                self.path.curve_to(p[3], p[4], p[5]);
                self.results = vec![self.at.y, self.at.x];
            }
            _ => self.results = self.stack[at..].to_vec(),
        }
        self.stack.truncate(at);
        Some(())
    }

    fn arithmetic(&mut self, op: u8) -> Option<()> {
        let s = &mut self.stack;
        let flag = |v: bool| f64::from(u8::from(v));
        let result = match op {
            3 | 4 | 10 | 11 | 12 | 15 | 24 => {
                let b = s.pop()?;
                let a = s.pop()?;
                match op {
                    3 => flag(a != 0. && b != 0.),
                    4 => flag(a != 0. || b != 0.),
                    10 => a + b,
                    11 => a - b,
                    12 => a / b,
                    15 => flag(a == b),
                    _ => a * b,
                }
            }
            5 => flag(s.pop()? == 0.),
            9 => s.pop()?.abs(),
            14 => -s.pop()?,
            18 => {
                s.pop()?;
                return Some(());
            }
            20 => {
                let i = s.pop()? as usize;
                *self.storage.get_mut(i)? = s.pop()?;
                return Some(());
            }
            21 => *self.storage.get(s.pop()? as usize)?,
            22 => {
                let b = s.pop()?;
                let a = s.pop()?;
                let y = s.pop()?;
                let x = s.pop()?;
                if a <= b { x } else { y }
            }
            23 => 0.5,
            26 => s.pop()?.sqrt(),
            27 => *s.last()?,
            28 => {
                let i = s.len().checked_sub(2)?;
                s.swap(i, i + 1);
                return Some(());
            }
            29 => {
                let i = s.pop()? as usize;
                *s.iter().rev().nth(i)?
            }
            30 => {
                let by = s.pop()? as i64;
                let n = s.pop()? as usize;
                let start = s.len().checked_sub(n)?;
                if n > 0 {
                    s[start..].rotate_right(by.rem_euclid(n as i64) as usize);
                }
                return Some(());
            }
            _ => return None,
        };
        if !result.is_finite() {
            return None;
        }
        s.push(result);
        Some(())
    }

    fn flex(&mut self, op: u8, args: &[f64]) -> Option<()> {
        match (op, args) {
            (34, &[a, b, c, d, e, f, g]) => self.curves(&[a, 0., b, c, d, 0., e, 0., f, -c, g, 0.]),
            (35, d) if d.len() == 13 => self.curves(&d[..12]),
            (36, &[a, b, c, d, e, f, g, h, i]) => self.curves(&[a, b, c, d, e, 0., f, 0., g, h, i, -(b + d + h)]),
            (37, d) if d.len() == 11 => {
                let x: f64 = d[..10].iter().step_by(2).sum();
                let y: f64 = d[1..10].iter().step_by(2).sum();
                let (a, b) = if x.abs() > y.abs() { (d[10], -y) } else { (-x, d[10]) };
                self.curve(&d[..6])?;
                self.curve(&[d[6], d[7], d[8], d[9], a, b])
            }
            _ => None,
        }
    }
}

struct Vm<'a> {
    font: &'a Program,
    private: &'a Private,
    work: &'a mut usize,
    active: &'a mut Vec<u16>,
}
impl Vm<'_> {
    fn seac(&mut self, p: &mut Pen, args: &[f64]) -> Option<()> {
        let (x, y, b, a) = match *args {
            [x, y, b, a] => (x, y, b, a),
            [sb, x, y, b, a] => (x + p.bearing - sb, y, b, a),
            _ => return None,
        };
        for (code, dx, dy) in [(b, 0., 0.), (a, x, y)] {
            let gid = *self.font.names.get(names::encoded("", code as u8))?;
            let (path, _) = self.font.glyph(gid, self.work, self.active)?;
            let mut inverse = self.private.matrix.invert()?;
            inverse.e += dx;
            inverse.f += dy;
            p.path.append(&path.transform(&inverse));
        }
        Some(())
    }

    /// `true` propaga endchar incluso si se encontró dentro de una subrutina.
    fn exec(&mut self, p: &mut Pen, mut s: &[u8], depth: usize) -> Option<bool> {
        if depth > 16 {
            return None;
        }
        let t1 = self.font.type1;
        while !s.is_empty() {
            *self.work = self.work.checked_sub(1)?;
            if p.stack.len() > 96 {
                return None;
            }
            let op = byte(&mut s)?;
            match op {
                28 | 32..=255 => {
                    let v = operand(op, &mut s)?;
                    p.stack.push(if op == 255 && !t1 { v / 65536. } else { v });
                    continue;
                }
                10 | 29 => {
                    let subrs = if op == 10 { &self.private.subrs } else { &self.font.global };
                    let bias = if t1 {
                        0
                    } else if subrs.len() < 1240 {
                        107
                    } else if subrs.len() < 33900 {
                        1131
                    } else {
                        32768
                    };
                    let i = (p.stack.pop()? as i32).checked_add(bias)?;
                    let code = self.font.data.get(subrs.get(i as usize)?.clone())?;
                    if self.exec(p, code, depth + 1)? {
                        return Some(true);
                    }
                    continue;
                }
                11 => return Some(false),
                12 => {
                    let esc = byte(&mut s)?;
                    match (t1, esc) {
                        // dotsection sobrevive en CFF convertidas desde Type 1.
                        (_, 0) | (true, 1 | 2) => p.stack.clear(),
                        (true, 6) => {
                            let args = std::mem::take(&mut p.stack);
                            self.seac(p, &args)?;
                            return Some(true);
                        }
                        (true, 7) => {
                            let &[x, y, w, _] = p.stack.as_slice() else { return None };
                            p.at = Point { x, y };
                            p.bearing = x;
                            p.width = Some(w);
                            p.stack.clear();
                        }
                        (true, 16) => p.other()?,
                        (true, 17) => p.stack.push(p.results.pop()?),
                        (true, 33) => {
                            p.at.y = p.stack.pop()?;
                            p.at.x = p.stack.pop()?;
                        }
                        (false, 34..=37) => {
                            let mut args = std::mem::take(&mut p.stack);
                            p.flex(esc, &args)?;
                            args.clear();
                            p.stack = args;
                        }
                        _ => p.arithmetic(esc)?,
                    }
                    continue;
                }
                _ => {}
            }
            let mut args = std::mem::take(&mut p.stack);
            if !t1 && p.width.is_none() && matches!(op, 1 | 3 | 4 | 14 | 18..=23) {
                let extra = match op {
                    4 | 22 => args.len() > 1,
                    21 => args.len() > 2,
                    _ => args.len() % 2 == 1,
                };
                p.width = Some(if extra { self.private.nominal + args.remove(0) } else { self.private.default });
            }
            let d = args.as_slice();
            match op {
                1 | 3 | 18 | 19 | 20 | 23 => {
                    p.hints += d.len() / 2;
                    if matches!(op, 19 | 20) {
                        take(&mut s, p.hints.div_ceil(8))?;
                    }
                }
                // Con operandos de sobra mandan los últimos: es una pila.
                4 => p.mov(0., *d.last()?),
                5 => p.lines(d)?,
                6 | 7 => {
                    for (i, &v) in d.iter().enumerate() {
                        if (i % 2 == 0) == (op == 6) {
                            p.line(v, 0.);
                        } else {
                            p.line(0., v);
                        }
                    }
                }
                8 => p.curves(d)?,
                9 if t1 => p.close(),
                13 if t1 => {
                    let &[x, w] = d else { return None };
                    p.at.x = x;
                    p.bearing = x;
                    p.width = Some(w);
                }
                14 => {
                    if !t1 && !d.is_empty() {
                        self.seac(p, d)?;
                    }
                    return Some(true);
                }
                21 => {
                    let &[.., x, y] = d else { return None };
                    p.mov(x, y);
                }
                22 => p.mov(*d.last()?, 0.),
                24 => {
                    let (a, b) = d.split_at(d.len().checked_sub(2)?);
                    p.curves(a)?;
                    p.lines(b)?;
                }
                25 => {
                    let (a, b) = d.split_at(d.len().checked_sub(6)?);
                    p.lines(a)?;
                    p.curve(b)?;
                }
                26 | 27 => {
                    let mut extra = if d.len() % 2 == 1 { d[0] } else { 0. };
                    for chunk in d[d.len() % 2..].chunks(4) {
                        let &[a, b, c, e] = chunk else { return None };
                        if op == 26 {
                            p.curve(&[extra, a, b, c, 0., e])?;
                        } else {
                            p.curve(&[a, extra, b, c, e, 0.])?;
                        }
                        extra = 0.;
                    }
                }
                30 | 31 => {
                    let mut horizontal = op == 31;
                    let mut rest = d;
                    while !rest.is_empty() {
                        let &[a, b, c, e, ..] = rest else { return None };
                        rest = &rest[4..];
                        let extra = if rest.len() == 1 {
                            let x = rest[0];
                            rest = &[];
                            x
                        } else {
                            0.
                        };
                        if horizontal {
                            p.curve(&[a, 0., b, c, extra, e])?;
                        } else {
                            p.curve(&[0., a, b, c, e, extra])?;
                        }
                        horizontal = !horizontal;
                    }
                }
                _ => return None,
            }
            args.clear();
            p.stack = args;
        }
        Some(false)
    }
}
