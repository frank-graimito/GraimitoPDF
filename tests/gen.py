#!/usr/bin/env python3
"""Genera los PDF de prueba del adaptador y la imagen que deben dar, calculada aquí y no por el motor.

    gen.py DIRECTORIO

Deja en DIRECTORIO:
  base.pdf        dos páginas de distinto tamaño y orientación, rectángulos solapados, referencias
                  indirectas (/Length, /Contents, /Resources, /MediaBox) y MediaBox heredado
  variante.pdf    lo mismo con otros números de objeto y otro orden físico
  esperado_L_pN.ppm   la página N con el lado mayor a L píxeles
  referencia.pdf  la segunda página es un objeto que no existe
  ciclo.pdf       el árbol de páginas solo se contiene a sí mismo
  profundo.pdf    una página al fondo de un árbol de 200.000 niveles

Solo biblioteca estándar. La imagen esperada es cobertura exacta por área con aritmética racional; las
coordenadas y los colores están elegidos para que ningún canal caiga cerca de un empate de redondeo, y eso
se comprueba al generar.
"""
import os
import sys
from fractions import Fraction as F
from math import ceil, floor

SIDES = (400, 200)

# Una página: caja y rectángulos en orden de pintado. Cada rectángulo: matrices `cm` previas como
# (sx, sy, tx, ty), color en quintos (0..5 → 0, 0.2 … 1) y `x y ancho alto` en espacio de usuario.
# A las dos escalas de cada página (2 y 1; 1 y 0,5) los bordes de los rectángulos que se solapan caen en
# límites de píxel; los de borde fraccionario están aislados y solo cortan píxeles en un eje.
PAGES = [
    {
        "box": (0, 0, 200, 100),
        "rects": [
            ([], (1, 2, 3), "20 10 80 60"),
            ([], (5, 0, 0), "60 40 80 50"),
            ([("2", "2", "0", "0"), ("1", "1", "5", "2.5")], (0, 4, 0), "50 20 20 10"),
            ([], (1, 1, 5), "160.25 10 20.5 30"),
            ([], (5, 1, 1), "10 80.25 30 10.5"),
        ],
    },
    {
        "box": (50, 50, 150, 450),
        "rects": [
            ([], (0, 0, 5), "60 60 60 200"),
            ([], (5, 5, 0), "80 200 60 100"),
            ([("1", "1", "10", "20"), ("2", "2", "0", "0")], (2, 2, 2), "30 120 20 40"),
            ([], (1, 1, 5), "60.5 350 21 40"),
            ([], (5, 1, 1), "110 400.5 20 31"),
        ],
    },
]


def content(page):
    out = []
    for cms, color, rect in page["rects"]:
        out.append("q")
        out += ["%s 0 0 %s %s %s cm" % (sx, sy, tx, ty) for sx, sy, tx, ty in cms]
        out.append("%s rg" % " ".join("%g" % (c / 5) for c in color))
        out.append("%s re f" % rect)
        out.append("Q")
    return out


def expected(page, side):
    """PPM de la página con el lado mayor a `side`: cada rectángulo tapa lo anterior según su área."""
    x0, y0, x1, y1 = page["box"]
    wpt, hpt = x1 - x0, y1 - y0
    if wpt >= hpt:
        w, h = side, max(1, int(side * hpt / wpt + 0.5))
    else:
        w, h = max(1, int(side * wpt / hpt + 0.5)), side
    sx, sy = F(w, wpt), F(h, hpt)
    img = [[255, 255, 255] for _ in range(w * h)]  # canales de 0 a 255, enteros o racionales
    for cms, color, rect in page["rects"]:
        ax, ay, bx, by = F(1), F(1), F(0), F(0)  # CTM: x → ax·x + bx
        for m in cms:  # cada `cm` se aplica antes que lo acumulado
            mx, my, tx, ty = map(F, m)
            ax, ay, bx, by = ax * mx, ay * my, ax * tx + bx, ay * ty + by
        x, y, rw, rh = map(F, rect.split())
        ux = sorted((ax * x + bx, ax * (x + rw) + bx))
        uy = sorted((ay * y + by, ay * (y + rh) + by))
        dx = [(u - x0) * sx for u in ux]
        dy = [(y1 - u) * sy for u in reversed(uy)]  # la y del dispositivo baja

        def overlap(lo, hi, n):
            cells = range(max(0, floor(lo)), min(n, ceil(hi)))
            return [(i, min(hi, i + 1) - max(lo, i)) for i in cells]

        ink = [51 * c for c in color]
        for j, cy in overlap(dy[0], dy[1], h):
            for i, cx in overlap(dx[0], dx[1], w):
                c = cx * cy
                px = img[j * w + i]
                px[:] = ink if c == 1 else [v + (k - v) * c for v, k in zip(px, ink)]
    out = bytearray(b"P6\n%d %d\n255\n" % (w, h))
    for px in img:
        for v in px:
            n = floor(v + F(1, 2))
            assert abs(v - n) < F(1, 4), "canal demasiado cerca de un empate de redondeo: %s" % v
            out.append(n)
    return bytes(out)


def build(objs, ids, order):
    """Fichero con xref clásica. objs: {nombre: (texto con {nombre} por referencia, flujo o None)}."""
    ref = {name: "%d 0 R" % n for name, n in ids.items()}
    out = bytearray(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")
    at = {}
    for name in order:
        text, stream = objs[name]
        at[ids[name]] = len(out)
        out += ("%d 0 obj\n%s\n" % (ids[name], text.format(**ref))).encode()
        if stream is not None:
            out += b"stream\n" + stream + b"\nendstream\n"
        out += b"endobj\n"
    start, size = len(out), max(at) + 1
    out += b"xref\n0 %d\n" % size
    for n in range(size):
        out += b"%010d 00000 n \n" % at[n] if n in at else b"0000000000 65535 f \n"
    out += ("trailer\n<< /Size %d /Root %s >>\nstartxref\n%d\n%%%%EOF\n" % (size, ref["catalog"], start)).encode()
    return bytes(out)


def scene():
    first, second = ("\n".join(content(p)).encode() for p in PAGES)
    cut = first.index(b"\nq", len(first) // 2)  # la primera página reparte su contenido en dos flujos
    box = " ".join(map(str, PAGES[1]["box"]))
    return {
        "catalog": ("<< /Type /Catalog /Pages {pages} >>", None),
        "pages": ("<< /Type /Pages /Kids [{page1} {page2}] /Count 2 /MediaBox {box} >>", None),
        "box": ("[%s]" % " ".join(map(str, PAGES[0]["box"])), None),
        "page1": ("<< /Type /Page /Parent {pages} /Contents [{c1a} {c1b}] /Resources {res} >>", None),
        "page2": ("<< /Type /Page /Parent {pages} /MediaBox [%s] /Contents {c2} /Resources {res} >>" % box, None),
        "res": ("<< /ProcSet [/PDF] >>", None),
        "c1a": ("<< /Length {len1a} >>", first[:cut]),
        "len1a": (str(cut), None),
        "c1b": ("<< /Length %d >>" % len(first[cut:]), first[cut:]),
        "c2": ("<< /Length {len2} >>", second),
        "len2": (str(len(second)), None),
    }


def deep(levels):
    """Una página al fondo de `levels` nodos /Pages encadenados."""
    out = bytearray(b"%PDF-1.4\n")
    at = []

    def obj(text):
        at.append(len(out))
        out.extend(b"%d 0 obj\n%s\nendobj\n" % (len(at), text))

    obj(b"<< /Type /Catalog /Pages 2 0 R >>")
    obj(b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 20 10] >>")
    for n in range(3, levels + 2):
        obj(b"<< /Type /Pages /Parent %d 0 R /Kids [%d 0 R] /Count 1 >>" % (n - 1, n + 1))
    obj(b"<< /Type /Page /Parent %d 0 R >>" % (levels + 1))
    start = len(out)
    out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(at) + 1)
    out += b"".join(b"%010d 00000 n \n" % a for a in at)
    out += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(at) + 1, start)
    return bytes(out)


def main(out):
    os.makedirs(out, exist_ok=True)

    def save(name, data):
        with open(os.path.join(out, name), "wb") as f:
            f.write(data)

    objs = scene()
    names = list(objs)
    ids = {name: i + 1 for i, name in enumerate(names)}
    save("base.pdf", build(objs, ids, names))
    # Otros números (salteados y al revés) y otro orden físico (páginas y contenido antes que el catálogo).
    shuffled = sorted(names, key=lambda n: n[::-1])
    save("variante.pdf", build(objs, {name: 40 - 3 * i for i, name in enumerate(names)}, shuffled))
    for side in SIDES:
        for n, page in enumerate(PAGES, 1):
            save("esperado_%d_p%d.ppm" % (side, n), expected(page, side))

    broken = dict(objs, pages=("<< /Type /Pages /Kids [{page1} 99 0 R] /Count 2 /MediaBox {box} >>", None))
    save("referencia.pdf", build(broken, ids, names))
    cyclic = dict(objs, pages=("<< /Type /Pages /Kids [{pages}] /Count 2 /MediaBox {box} >>", None))
    save("ciclo.pdf", build(cyclic, ids, names))
    save("profundo.pdf", deep(200_000))


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    main(sys.argv[1])
