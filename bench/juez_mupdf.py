#!/usr/bin/env python3
"""Adaptador mínimo de MuPDF (PyMuPDF) con el protocolo de la arena.

  juez_mupdf.py FICHERO LADO_PX PREFIJO PAGINA [PAGINA...]

Dibuja cada página con el lado mayor a LADO_PX, fondo blanco, anotaciones y
suavizado, en PREFIJO_pN.ppm. Por stdout, una línea JSON por paso.
"""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time

import pymupdf


def evento(obj):
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + '\n')
    sys.stdout.flush()


def descifrar_vacio(fichero):
    """Si el PDF abre con contraseña vacía, deja una copia descifrada."""
    qpdf = shutil.which('qpdf')
    if not qpdf:
        return None, None
    tmp = tempfile.mkdtemp(prefix='juez_mupdf_')
    dest = os.path.join(tmp, 'd.pdf')
    r = subprocess.run([qpdf, '--decrypt', '--password=', fichero, dest],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if r.returncode == 0 and os.path.isfile(dest):
        return dest, tmp
    shutil.rmtree(tmp, ignore_errors=True)
    return None, None


def guardar_ppm(ruta, pix):
    w, h, n = pix.width, pix.height, pix.n
    muestras = pix.samples
    if n == 3:
        rgb = muestras
    elif n == 1:
        rgb = bytes(b for v in muestras for b in (v, v, v))
    else:
        rgb = bytearray(w * h * 3)
        for i in range(w * h):
            rgb[i * 3:i * 3 + 3] = muestras[i * n:i * n + 3]
        rgb = bytes(rgb)
    with open(ruta, 'wb') as f:
        f.write(f'P6\n{w} {h}\n255\n'.encode('ascii'))
        f.write(rgb)


def main():
    if len(sys.argv) < 5:
        print(f'uso: {sys.argv[0]} FICHERO LADO_PX PREFIJO PAGINA [PAGINA...]', file=sys.stderr)
        return 2
    fichero, prefijo = sys.argv[1], sys.argv[3]
    lado = int(sys.argv[2])
    evento({'paso': 'motor', 'nombre': 'MuPDF', 'version': pymupdf.version[1]})

    t = time.monotonic()
    tmp = None
    try:
        doc = pymupdf.open(fichero)
        if doc.needs_pass:
            doc.authenticate('')
        if doc.needs_pass:
            doc.close()
            claro, tmp = descifrar_vacio(fichero)
            if not claro:
                evento({'paso': 'abrir', 'error': 'hace falta contraseña'})
                return 1
            doc = pymupdf.open(claro)
        n = doc.page_count
    except Exception as e:
        evento({'paso': 'abrir', 'error': str(e)[:160]})
        if tmp:
            shutil.rmtree(tmp, ignore_errors=True)
        return 1
    evento({'paso': 'abrir', 's': time.monotonic() - t, 'paginas': n})

    fallos = 0
    for arg in sys.argv[4:]:
        p = int(arg)
        if p < 1 or p > n:
            evento({'paso': 'pagina', 'n': p, 'error': 'la página no existe'})
            fallos += 1
            continue
        t = time.monotonic()
        try:
            page = doc[p - 1]
            r = page.bound()
            w, h = r.width, r.height
            escala = lado / (w if w > h else h)
            pix = page.get_pixmap(
                matrix=pymupdf.Matrix(escala, escala),
                colorspace=pymupdf.csRGB,
                alpha=False,
                annots=True,
            )
        except Exception as e:
            evento({'paso': 'pagina', 'n': p, 'error': str(e)[:160]})
            fallos += 1
            continue
        evento({'paso': 'pagina', 'n': p, 's': time.monotonic() - t,
                'pt': [w, h], 'px': [pix.width, pix.height]})
        try:
            guardar_ppm(f'{prefijo}_p{p}.ppm', pix)
        except Exception:
            fallos += 1
    doc.close()
    if tmp:
        shutil.rmtree(tmp, ignore_errors=True)
    return 1 if fallos else 0


if __name__ == '__main__':
    sys.exit(main())
