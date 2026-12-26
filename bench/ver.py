#!/usr/bin/env python3
"""Monta dibujos en un PNG, para mirarlos a ojo.

  bench/ver.py PDF [página] [--bin RUTA] [--salida PNG]

Si el PDF es del corpus real (eje D) y hay caché de los jueces, enseña nuestro
dibujo, los tres que juzgan la página y la diferencia. Si no, esperado |
obtenido | diferencia: la respuesta de la arena si el PDF es un monstruo o una
página corriente; si no, el dibujo de H1st0ry. Lo obtenido, del binario (por
defecto target/fast/graimito).
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile

import numpy as np
from PIL import Image

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
_BENCH = os.path.dirname(os.path.abspath(__file__))
if _BENCH not in sys.path:
    sys.path.insert(0, _BENCH)
import jueces  # noqa: E402

ARENA = os.path.expanduser('~/Projects/pdf-arena-ref/arena')
COMUN = os.path.expanduser('~/Projects/pdf-arena-ref/compartido.noindex')
H1ST0RY = os.path.join(ARENA, 'lectores', 'bin', 'h1st0ry')
BIN_DEFECTO = os.path.join(REPO, 'target', 'fast', 'graimito')
RESULTS = os.path.join(REPO, 'results')
CORPUS_REAL = os.path.join(COMUN, 'reales', 'pdfjs', 'test', 'pdfs')


def _arena():
    medir = os.path.join(ARENA, 'medir')
    if medir not in sys.path:
        sys.path.insert(0, medir)
    if ARENA not in sys.path:
        sys.path.insert(0, ARENA)
    import arena
    return arena


def _reales():
    _arena()
    import reales
    reales.DIR = os.path.join(COMUN, 'reales')
    reales.CORPUS = os.path.join(reales.DIR, 'pdfjs')
    reales.BLOQUES = os.path.join(reales.DIR, 'bloques')
    return reales


def leer_ppm(ruta):
    arena = _arena()
    return arena.leer_ppm(ruta)


def correr(binario, pdf, lado, pagina, dest):
    prefijo = os.path.join(dest, 'v')
    cmd = [binario, pdf, str(lado), prefijo, str(pagina)]
    subprocess.run(cmd, cwd=dest, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                   timeout=90, check=False)
    ppm = f'{prefijo}_p{pagina}.ppm'
    if not os.path.exists(ppm):
        raise SystemExit(f'{binario} no dejó dibujo de la página {pagina}')
    return leer_ppm(ppm)


def correr_juez(nombre, pdf, lado, pagina, dest):
    prefijo = os.path.join(dest, nombre)
    cmd = jueces.comando(nombre, pdf, lado, prefijo, [pagina])
    if cmd is None:
        raise SystemExit(f'no está el juez {nombre}')
    subprocess.run(cmd, cwd=dest, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                   timeout=90, check=False)
    ppm = f'{prefijo}_p{pagina}.ppm'
    if not os.path.exists(ppm):
        raise SystemExit(f'{nombre} no dejó dibujo de la página {pagina}')
    return leer_ppm(ppm)


def es_corpus_real(pdf):
    real = os.path.realpath(pdf)
    raiz = os.path.realpath(CORPUS_REAL)
    return real.startswith(raiz + os.sep) and real.endswith('.pdf')


def esperado(pdf, pagina, lado, tmp):
    arena = _arena()
    base = os.path.basename(pdf)
    # Página corriente: p00.pdf junto a p00.ppm
    ppm_lado = os.path.splitext(pdf)[0] + '.ppm'
    if os.path.exists(ppm_lado):
        return leer_ppm(ppm_lado)
    if base.startswith('singularidad_') and base.endswith('.pdf'):
        mon = base[len('singularidad_'):-4]
        try:
            semilla = arena.semilla_de_ruta(pdf)
        except SystemExit:
            semilla = None
        if semilla is not None:
            ref = arena.ruta_referencia(mon, pagina, semilla)
            if ref:
                return leer_ppm(ref)
    if os.path.isfile(H1ST0RY):
        return correr(H1ST0RY, pdf, lado, pagina, tmp)
    raise SystemExit('no hay respuesta esperada ni binario de H1st0ry')


def _igualar(a, b):
    arena = _arena()
    x, y = arena.encajar_como(a, b)
    if x.shape != y.shape:
        h = min(x.shape[0], y.shape[0])
        w = min(x.shape[1], y.shape[1])
        x, y = x[:h, :w], y[:h, :w]
    return x, y


def panel(esp, obt):
    a, b = _igualar(obt, esp)
    dif = np.abs(a.astype(np.int16) - b.astype(np.int16)).astype(np.uint8)
    vis = np.clip(dif.astype(np.int16) * 4, 0, 255).astype(np.uint8)
    hueco = np.full((a.shape[0], 8, 3), 255, np.uint8)
    return np.concatenate([b, hueco, a, hueco, vis], axis=1)


def panel_d(nuestro, dibujos_jueces):
    """nuestro | juez1 | juez2 | juez3 | diferencia respecto al juez más cercano."""
    piezas = [nuestro]
    mejor, mejor_d = dibujos_jueces[0], None
    reales = _reales()
    alto = nuestro.shape[0]
    for img in dibujos_jueces:
        a, b = _igualar(img, nuestro)
        if a.shape[0] != alto:
            # recorta o rellena al alto de nuestro dibujo para poder concatenar
            if a.shape[0] > alto:
                a = a[:alto]
            else:
                pad = np.full((alto - a.shape[0], a.shape[1], 3), 255, np.uint8)
                a = np.concatenate([a, pad], axis=0)
        piezas.append(a)
        d = float(np.abs(a.astype(np.int16) - nuestro[:a.shape[0], :a.shape[1]].astype(np.int16)).mean())
        if mejor_d is None or d < mejor_d:
            mejor, mejor_d = a, d
    n, m = _igualar(nuestro, mejor)
    dif = np.abs(n.astype(np.int16) - m.astype(np.int16)).astype(np.uint8)
    vis = np.clip(dif.astype(np.int16) * 4, 0, 255).astype(np.uint8)
    piezas.append(vis)
    # misma altura
    h = min(p.shape[0] for p in piezas)
    piezas = [p[:h] for p in piezas]
    hueco = np.full((h, 8, 3), 255, np.uint8)
    out = piezas[0]
    for p in piezas[1:]:
        out = np.concatenate([out, hueco, p], axis=1)
    return out


def trio_de(pdf, pagina):
    reales = _reales()
    nombre = os.path.splitext(os.path.basename(pdf))[0]
    if jueces.hay_cache() and pagina == 1:
        bloques = jueces.cargar_bloques()
        c = jueces.trio(bloques, nombre, reales)
        if c:
            return list(c)
    with open(reales.JUZGADAS) as f:
        info = json.load(f)['paginas'].get(nombre)
    if info:
        return list(info['jueces'])
    return list(jueces.JUECES[:3])


def lado_de(pdf):
    arena = _arena()
    base = os.path.basename(pdf)
    if es_corpus_real(pdf):
        return 800
    if base.startswith('singularidad_'):
        try:
            semilla = arena.semilla_de_ruta(pdf)
            return arena._generar().lado_ronda(semilla)
        except SystemExit:
            return 1008
    if '/corrientes/' in pdf.replace('\\', '/') or os.path.exists(os.path.splitext(pdf)[0] + '.ppm'):
        return 512
    if '/conforme/' in pdf.replace('\\', '/'):
        return 1008
    return 800


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('pdf')
    p.add_argument('pagina', nargs='?', type=int, default=1)
    p.add_argument('--bin', default=BIN_DEFECTO)
    p.add_argument('--salida', default=None)
    args = p.parse_args()
    pdf = os.path.abspath(args.pdf)
    if not os.path.exists(pdf):
        raise SystemExit(f'no está {pdf}')
    lado = lado_de(pdf)
    os.makedirs(RESULTS, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='ver_') as tmp:
        obt_dir = os.path.join(tmp, 'obt')
        os.makedirs(obt_dir)
        if not os.path.isfile(args.bin):
            raise SystemExit(f'no está el binario {args.bin}')
        obt = correr(args.bin, pdf, lado, args.pagina, obt_dir)
        if es_corpus_real(pdf):
            jueces.asegurar_binarios()
            trio = trio_de(pdf, args.pagina)
            dibujos = []
            for j in trio:
                d = os.path.join(tmp, j)
                os.makedirs(d)
                dibujos.append(correr_juez(j, pdf, lado, args.pagina, d))
            img = panel_d(obt, dibujos)
        else:
            esp_dir = os.path.join(tmp, 'esp')
            os.makedirs(esp_dir)
            esp = esperado(pdf, args.pagina, lado, esp_dir)
            img = panel(esp, obt)
    salida = args.salida or os.path.join(RESULTS, 'ver.png')
    Image.fromarray(img).save(salida)
    print(salida)


if __name__ == '__main__':
    main()
