#!/usr/bin/env python3
"""Los cuatro jueces de D: MuPDF, PDFium, Poppler y PDFKit.

  bench/jueces.py cachear     # dibuja el corpus real una vez y guarda los bloques
  bench/jueces.py consenso    # compara nuestro trío con medir/reales_corpus.json

Los bloques viven junto a los de H1st0ry, en compartido.noindex/reales/bloques.
Una página se juzga con tres jueces que coincidan, igual que medir/reales.py.
"""
from __future__ import annotations

import hashlib
import itertools
import json
import os
import stat
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ARENA = os.path.expanduser('~/Projects/pdf-arena-ref/arena')
COMUN = os.path.expanduser('~/Projects/pdf-arena-ref/compartido.noindex')
BIN_JUECES = os.path.join(ARENA, 'lectores.noindex', 'bin')
PY = os.path.expanduser('~/Projects/pdf-arena-ref/venv/bin/python')
BLOQUES = os.path.join(COMUN, 'reales', 'bloques')
JUECES = ('mupdf', 'pdfium', 'poppler', 'pdfkit')
A_LA_VEZ = 3
ADAPT_PY = {
    'mupdf': os.path.join(REPO, 'bench', 'juez_mupdf.py'),
    'pdfium': os.path.join(REPO, 'bench', 'juez_pdfium.py'),
}

# Marcas que se buscan en los bytes del PDF (también dentro de nombres de filtro).
RASGOS = (
    ('cifrado', (b'/Encrypt',)),
    ('jpeg', (b'/DCTDecode',)),
    ('jpx', (b'/JPXDecode',)),
    ('jbig2', (b'/JBIG2Decode',)),
    ('ccitt', (b'/CCITTFaxDecode',)),
    ('jbig2-globals', (b'/JBIG2Globals',)),
    ('type0', (b'/Type0', b'/CIDFontType0', b'/CIDFontType2')),
    ('type3', (b'/Type3',)),
    ('truetype', (b'/FontFile2', b'/TrueType')),
    ('cff', (b'/FontFile3', b'/CIDFontType0C', b'/OpenType')),
    ('type1', (b'/FontFile ', b'/FontFile/', b'/FontFile\n', b'/FontFile\r')),
    ('tounicode', (b'/ToUnicode',)),
    ('annot', (b'/Annots',)),
    ('acroform', (b'/AcroForm',)),
    ('ap', (b'/AP',)),
    ('sMask', (b'/SMask',)),
    ('grupo', (b'/Group',)),
    ('sombreado', (b'/Shading',)),
    ('patron', (b'/Pattern',)),
    ('icc', (b'/ICCBased',)),
    ('cmyk', (b'/DeviceCMYK',)),
    ('rotacion', (b'/Rotate',)),
    ('xfa', (b'/XFA',)),
    ('ocg', (b'/OCProperties', b'/OCG')),
)


def _importar_reales():
    medir = os.path.join(ARENA, 'medir')
    if medir not in sys.path:
        sys.path.insert(0, medir)
    if ARENA not in sys.path:
        sys.path.insert(0, ARENA)
    import arena
    import reales
    reales.DIR = os.path.join(COMUN, 'reales')
    reales.CORPUS = os.path.join(reales.DIR, 'pdfjs')
    reales.BLOQUES = BLOQUES
    return arena, reales


def _huella_fichero(ruta):
    h = hashlib.sha256()
    with open(ruta, 'rb') as f:
        for trozo in iter(lambda: f.read(1 << 16), b''):
            h.update(trozo)
    return h.hexdigest()[:12]


def _escribir_envoltorio(nombre, destino):
    adapt = ADAPT_PY[nombre]
    cuerpo = f'#!/bin/sh\nexec "{PY}" "{adapt}" "$@"\n'
    with open(destino, 'w') as f:
        f.write(cuerpo)
    os.chmod(destino, os.stat(destino).st_mode | stat.S_IEXEC)


def asegurar_binarios():
    """Deja en lectores.noindex/bin un ejecutable por juez, si se puede."""
    os.makedirs(BIN_JUECES, exist_ok=True)
    faltan = []
    for nombre in ('mupdf', 'pdfium'):
        dest = os.path.join(BIN_JUECES, nombre)
        if not os.path.isfile(ADAPT_PY[nombre]):
            faltan.append(nombre)
            continue
        _escribir_envoltorio(nombre, dest)
    for nombre in ('poppler', 'pdfkit'):
        dest = os.path.join(BIN_JUECES, nombre)
        if not (os.path.isfile(dest) and os.access(dest, os.X_OK)):
            faltan.append(nombre)
    return faltan


def comando(juez, fichero, lado, prefijo, paginas):
    pags = [str(p) for p in paginas]
    if juez in ADAPT_PY:
        return [PY, ADAPT_PY[juez], fichero, str(lado), prefijo, *pags]
    exe = os.path.join(BIN_JUECES, juez)
    if os.path.isfile(exe) and os.access(exe, os.X_OK):
        return [exe, fichero, str(lado), prefijo, *pags]
    return None


def hay_cache():
    return all(os.path.isfile(os.path.join(BLOQUES, j + '.npz')) for j in JUECES)


def cargar_bloques():
    import numpy as np
    out = {}
    for j in JUECES:
        ruta = os.path.join(BLOQUES, j + '.npz')
        out[j] = dict(np.load(ruta)) if os.path.isfile(ruta) else {}
    return out


def _meta_ruta(juez):
    return os.path.join(BLOQUES, juez + '.json')


def _huella_juez(juez):
    if juez in ADAPT_PY:
        return _huella_fichero(ADAPT_PY[juez])
    exe = os.path.join(BIN_JUECES, juez)
    return _huella_fichero(exe) if os.path.isfile(exe) else None


def cache_valida(juez):
    npz = os.path.join(BLOQUES, juez + '.npz')
    meta = _meta_ruta(juez)
    if not (os.path.isfile(npz) and os.path.isfile(meta)):
        return False
    try:
        with open(meta) as f:
            info = json.load(f)
    except (OSError, ValueError):
        return False
    return info.get('huella') == _huella_juez(juez) and info.get('n', 0) > 0


def dibujar_juez(juez, nombres, breve=False, merge=False):
    """Dibuja la primera página de esos PDFs y guarda los bloques. Devuelve {nombre: bloques}."""
    arena, reales = _importar_reales()
    arena.LADO = reales.LADO
    arena.MEMORIA_GB = 4
    rutas = reales.pdfs()
    previo = arena.comando

    def cmd(lector, fichero, prefijo, paginas):
        return comando(juez, fichero, arena.LADO, prefijo, paginas)

    arena.comando = cmd
    os.makedirs(BLOQUES, exist_ok=True)

    def uno(n):
        return n, reales.dibujar(juez, rutas[n], reales.LIMITE)

    juntos = {}
    if merge:
        ruta_npz = os.path.join(BLOQUES, juez + '.npz')
        if os.path.isfile(ruta_npz):
            import numpy as np
            juntos = dict(np.load(ruta_npz))
    t0 = time.time()
    ok = 0
    with ThreadPoolExecutor(A_LA_VEZ) as ex:
        for n, r in ex.map(uno, nombres):
            if r and r[3] is not None:
                juntos[n] = r[3]
                ok += 1
            if not breve:
                clase = None if not r else (r[0] or ('ok' if r[3] is not None else 'error'))
                print(f'  {juez} {n} {clase}', file=sys.stderr, flush=True)
    arena.comando = previo
    import numpy as np
    np.savez_compressed(os.path.join(BLOQUES, juez + '.npz'), **juntos)
    with open(_meta_ruta(juez), 'w') as f:
        json.dump({'huella': _huella_juez(juez), 'n': len(juntos),
                   'lado': reales.LADO, 'juez': juez}, f)
    print(f'{juez}: {ok} de {len(nombres)} en {time.time() - t0:.0f} s', flush=True)
    return juntos


def paginas_corpus():
    _, reales = _importar_reales()
    nombres = {n for n in reales.pdfs() if not reales.excluido(n)}
    if os.path.isfile(reales.JUZGADAS):
        with open(reales.JUZGADAS) as f:
            nombres.update(json.load(f).get('paginas') or {})
    return sorted(nombres)


def cachear(breve=False, forzar=False):
    asegurar_binarios()
    nombres = paginas_corpus()
    print(f'corpus: {len(nombres)} páginas a dibujar', flush=True)
    for j in JUECES:
        if comando(j, 'x.pdf', 800, 'x', [1]) is None:
            raise SystemExit(f'no está el juez {j}')
        if not forzar and cache_valida(j):
            ya = cargar_bloques()[j]
            faltan = [n for n in nombres if n not in ya]
            if not faltan:
                print(f'{j}: caché válida', flush=True)
                continue
            print(f'{j}: faltan {len(faltan)} páginas en caché', flush=True)
            dibujar_juez(j, faltan, breve=breve, merge=True)
            continue
        print(f'dibujando {len(nombres)} páginas con {j}', flush=True)
        dibujar_juez(j, nombres, breve=breve)
    return cargar_bloques()


def trio(jueces, nombre, reales):
    return reales.trio(jueces, nombre)


def consenso_nuestro(jueces=None):
    _, reales = _importar_reales()
    if jueces is None:
        jueces = cargar_bloques()
    paginas = {}
    for n in paginas_corpus():
        c = trio(jueces, n, reales)
        if c:
            paginas[n] = list(c)
    return paginas


def comparar_consenso():
    _, reales = _importar_reales()
    with open(reales.JUZGADAS) as f:
        oficial = json.load(f)['paginas']
    nuestro = consenso_nuestro()
    ofi, nue = set(oficial), set(nuestro)
    comunes = sorted(ofi & nue)
    solo_ofi = sorted(ofi - nue)
    solo_nue = sorted(nue - ofi)
    trio_distinto = [n for n in comunes if set(oficial[n]['jueces']) != set(nuestro[n])]
    informe = {
        'oficial': len(ofi),
        'nuestro': len(nue),
        'coinciden': len(comunes) - len(trio_distinto),
        'mismo_conjunto': len(comunes),
        'trio_distinto': trio_distinto,
        'solo_oficial': solo_ofi,
        'solo_nuestro': solo_nue,
    }
    return informe, oficial, nuestro


def rasgos_pdf(ruta):
    try:
        with open(ruta, 'rb') as f:
            datos = f.read(8 << 20)
    except OSError:
        return ['ilegible']
    hallados = [nombre for nombre, marcas in RASGOS if any(m in datos for m in marcas)]
    return hallados or ['sin-rasgo']


def explicar_desacuerdo(nombre, jueces, reales, oficial, nuestro):
    """Por qué una página no se juzga igual: falta de dibujo o jueces que no coinciden."""
    dibujan = [j for j in JUECES if nombre in jueces[j]]
    faltan = [j for j in JUECES if nombre not in jueces[j]]
    pares = []
    for a, b in itertools.combinations(dibujan, 2):
        d = reales.distintos(jueces[a][nombre], jueces[b][nombre])
        pares.append(f'{a}-{b}={d:.4f}')
    partes = [f'dibujan {",".join(dibujan) or "nadie"}']
    if faltan:
        partes.append(f'sin dibujo {",".join(faltan)}')
    if pares:
        partes.append('dist ' + ' '.join(pares))
    if nombre in oficial:
        partes.append('oficial ' + ','.join(oficial[nombre]['jueces']))
    if nombre in nuestro:
        partes.append('nuestro ' + ','.join(nuestro[nombre]))
    return '; '.join(partes)


def imprimir_comparacion():
    _, reales = _importar_reales()
    jueces = cargar_bloques()
    informe, oficial, nuestro = comparar_consenso()
    print(f'oficial {informe["oficial"]}  nuestro {informe["nuestro"]}  '
          f'mismo conjunto {informe["mismo_conjunto"]}  '
          f'mismo trío {informe["coinciden"]}')
    rutas = reales.pdfs()
    if informe['solo_oficial']:
        print('solo en el oficial:')
        for n in informe['solo_oficial']:
            print(f'  {n}: {explicar_desacuerdo(n, jueces, reales, oficial, nuestro)}')
            print(f'    rasgos: {", ".join(rasgos_pdf(rutas[n]))}')
    if informe['solo_nuestro']:
        print('solo en el nuestro:')
        for n in informe['solo_nuestro']:
            print(f'  {n}: {explicar_desacuerdo(n, jueces, reales, oficial, nuestro)}')
            print(f'    rasgos: {", ".join(rasgos_pdf(rutas[n]))}')
    if informe['trio_distinto']:
        print(f'trío distinto ({len(informe["trio_distinto"])}):')
        for n in informe['trio_distinto']:
            print(f'  {n}: oficial {",".join(oficial[n]["jueces"])}  '
                  f'nuestro {",".join(nuestro[n])}')
    return informe


def main():
    if len(sys.argv) < 2 or sys.argv[1] not in ('cachear', 'consenso'):
        print(__doc__, file=sys.stderr)
        return 2
    if sys.argv[1] == 'cachear':
        breve = '--breve' in sys.argv
        forzar = '--forzar' in sys.argv
        cachear(breve=breve, forzar=forzar)
        imprimir_comparacion()
        return 0
    if not hay_cache():
        raise SystemExit('no hay caché de los cuatro jueces; corre bench/jueces.py cachear')
    imprimir_comparacion()
    return 0


if __name__ == '__main__':
    sys.exit(main())
