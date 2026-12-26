#!/usr/bin/env python3
"""Adaptador mínimo de PDFium (pypdfium2) con el protocolo de la arena.

  juez_pdfium.py FICHERO LADO_PX PREFIJO PAGINA [PAGINA...]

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

import pypdfium2 as pdfium
from pypdfium2 import raw


def evento(obj):
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + '\n')
    sys.stdout.flush()


def descifrar_vacio(fichero):
    """Si el PDF abre con contraseña vacía, deja una copia descifrada."""
    qpdf = shutil.which('qpdf')
    if not qpdf:
        return None, None
    tmp = tempfile.mkdtemp(prefix='juez_pdfium_')
    dest = os.path.join(tmp, 'd.pdf')
    r = subprocess.run([qpdf, '--decrypt', '--password=', fichero, dest],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if r.returncode == 0 and os.path.isfile(dest):
        return dest, tmp
    shutil.rmtree(tmp, ignore_errors=True)
    return None, None


def encajar(w, h, lado):
    if w >= h:
        wpx, hpx = lado, int(lado * h / w + 0.5)
    else:
        hpx, wpx = lado, int(lado * w / h + 0.5)
    return max(1, wpx), max(1, hpx)


def guardar_ppm(ruta, bitmap):
    arr = bitmap.to_numpy()
    h, w = arr.shape[:2]
    # PDFium entrega BGRA; el adaptador de la arena pasa a RGB igual.
    if arr.ndim == 2:
        rgb = bytes(b for v in arr.reshape(-1) for b in (int(v), int(v), int(v)))
    elif arr.shape[2] >= 3:
        if bitmap.rev_byteorder:
            rgb = arr[:, :, :3].tobytes()
        else:
            rgb = arr[:, :, 2::-1].tobytes()
    else:
        raise ValueError('formato de bitmap no soportado')
    with open(ruta, 'wb') as f:
        f.write(f'P6\n{w} {h}\n255\n'.encode('ascii'))
        f.write(rgb)


def version_pdfium():
    try:
        v = pdfium.PDFIUM_INFO
        return str(v)
    except Exception:
        return getattr(pdfium, 'V_LIBPDFIUM', '?')


def main():
    if len(sys.argv) < 5:
        print(f'uso: {sys.argv[0]} FICHERO LADO_PX PREFIJO PAGINA [PAGINA...]', file=sys.stderr)
        return 2
    fichero, prefijo = sys.argv[1], sys.argv[3]
    lado = int(sys.argv[2])
    evento({'paso': 'motor', 'nombre': 'PDFium', 'version': version_pdfium()})

    t = time.monotonic()
    tmp = None
    try:
        try:
            doc = pdfium.PdfDocument(fichero)
        except Exception:
            try:
                doc = pdfium.PdfDocument(fichero, password='')
            except Exception:
                claro, tmp = descifrar_vacio(fichero)
                if not claro:
                    raise
                doc = pdfium.PdfDocument(claro)
        n = len(doc)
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
        bitmap = None
        try:
            page = doc[p - 1]
            w, h = page.get_size()
            wpx, hpx = encajar(w, h, lado)
            bitmap = pdfium.PdfBitmap.new_native(
                wpx, hpx, raw.FPDFBitmap_BGRA, rev_byteorder=False)
            bitmap.fill_rect((255, 255, 255, 255), 0, 0, wpx, hpx)
            raw.FPDF_RenderPageBitmap(
                bitmap.raw, page.raw, 0, 0, wpx, hpx, 0, raw.FPDF_ANNOT)
        except Exception as e:
            evento({'paso': 'pagina', 'n': p, 'error': str(e)[:160]})
            fallos += 1
            if bitmap is not None:
                bitmap.close()
            continue
        evento({'paso': 'pagina', 'n': p, 's': time.monotonic() - t,
                'pt': [w, h], 'px': [wpx, hpx]})
        try:
            guardar_ppm(f'{prefijo}_p{p}.ppm', bitmap)
        except Exception:
            fallos += 1
        bitmap.close()
    doc.close()
    if tmp:
        shutil.rmtree(tmp, ignore_errors=True)
    return 1 if fallos else 0


if __name__ == '__main__':
    sys.exit(main())
