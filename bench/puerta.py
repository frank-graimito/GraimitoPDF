#!/usr/bin/env python3
"""Puerta del banco: decide si un cambio entra.

  bench/puerta.py [--bin RUTA] [--ejes C,E,P,D,R,I] [--solo PATRÓN] [--ref NOMBRE]
                  [--guardar NOMBRE] [--breve] [--autotest]

Mide un adaptador (por defecto target/fast/graimito) con el mismo criterio que PDF Arena:
importa sus arneses y reutiliza el juicio; no reescribe umbrales. El corpus ya generado
vive en arena/out (semilla 714203). Los resultados van a results/ de este repo; no se
escribe nada en la arena.

C, E, P y D: 3 procesos a la vez, 4 GB y el tiempo límite de cada arnés.
R e I: máquina en exclusiva, con los mismos cerrojos que scripts/turno.py --medir.
Si ya nos lanzó turno.py (GRAIMITO_TURNO), no se vuelven a pedir: si no, habría interbloqueo.

D usa MuPDF, PDFium, Poppler y PDFKit cuando sus bloques están en caché: una página
se juzga con los tres que coincidan, igual que medir/reales.py. Si falta la caché,
compara con el dibujo de H1st0ry y lo dice.
Los monstruos que no están en arena/out salen como «no medido», nunca como aprobados.
"""
from __future__ import annotations

import argparse
import datetime
import fcntl
import fnmatch
import hashlib
import json
import math
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
_BENCH = os.path.dirname(os.path.abspath(__file__))
if _BENCH not in sys.path:
    sys.path.insert(0, _BENCH)
import jueces  # noqa: E402
# Otra copia de la arena, con el corpus de otra semilla: GRAIMITO_ARENA (scripts en ~/Projects/pdf-arena-ref/semilla.sh).
ARENA = os.environ.get('GRAIMITO_ARENA') or os.path.expanduser('~/Projects/pdf-arena-ref/arena')
H1ST0RY = os.path.join(ARENA, 'lectores', 'bin', 'h1st0ry')
RESULTS = os.path.join(REPO, 'results')
# Común a todos los worktrees: el corpus real (0,3 GB) y las mediciones con nombre (--guardar / --ref).
COMUN = os.path.expanduser('~/Projects/pdf-arena-ref/compartido.noindex')
BIN_DEFECTO = os.path.join(REPO, 'target', 'fast', 'graimito')
PY = os.path.expanduser('~/Projects/pdf-arena-ref/venv/bin/python')
A_LA_VEZ = 3
MEMORIA_GB = 4
EJES_TODOS = ('C', 'E', 'P', 'T', 'D', 'R', 'I')
F_SESIONES = 14  # todas menos abismo y malla
R_SESIONES = 16
RUIDO_TIEMPO = 0.15  # un tiempo empeora si sube más de un 15 % y al menos el mínimo
RUIDO_MIN_S = 0.005
RUIDO_DIF = 0.05
TOPE_CORPUS_GB = 1.5
PLAZAS = [f'/tmp/graimito-turno-{i}.lock' for i in range(2)]
PUERTA_LOCK = '/tmp/graimito-turno-puerta.lock'

# Cerrojos abiertos mientras dura el cronometraje; se sueltan al acabar el proceso.
_CERROJOS = []


def _importar_arena():
    medir = os.path.join(ARENA, 'medir')
    if medir not in sys.path:
        sys.path.insert(0, medir)
    if ARENA not in sys.path:
        sys.path.insert(0, ARENA)
    import arena
    import conformidad
    import corrientes
    import estabilidad
    import interactividad
    import paginas_corrientes
    import reales
    return arena, conformidad, corrientes, estabilidad, interactividad, paginas_corrientes, reales


arena, conformidad, corrientes, estabilidad, interactividad, paginas_corrientes, reales = _importar_arena()


def redirigir_rutas():
    """Las escrituras de los arneses van a results/, nunca a la arena."""
    os.makedirs(RESULTS, exist_ok=True)
    arena.RESULTADOS = os.path.join(RESULTS, 'arena.jsonl')
    arena.MEDICIONES = os.path.join(RESULTS, 'medidas', 'lectores')
    conformidad.RESULTADOS = os.path.join(RESULTS, 'conformidad.jsonl')
    estabilidad.RESULTADOS = os.path.join(RESULTS, 'estabilidad.jsonl')
    paginas_corrientes.RESULTADOS = os.path.join(RESULTS, 'paginas_corrientes.jsonl')
    interactividad.RESULTADOS = os.path.join(RESULTS, 'interactividad.jsonl')
    reales.DIR = os.path.join(COMUN, 'reales')
    reales.CORPUS = os.path.join(reales.DIR, 'pdfjs')
    reales.BLOQUES = os.path.join(reales.DIR, 'bloques')
    reales.RESULTADOS = os.path.join(RESULTS, 'reales.jsonl')
    reales.DOCS = os.path.join(RESULTS, 'docs')
    conformidad.DOCS = reales.DOCS
    estabilidad.DOCS = reales.DOCS
    paginas_corrientes.DOCS = reales.DOCS
    interactividad.DOCS = reales.DOCS
    arena.MEMORIA_GB = MEMORIA_GB
    paginas_corrientes.MEMORIA_GB = MEMORIA_GB
    paginas_corrientes.A_LA_VEZ = A_LA_VEZ
    reales.A_LA_VEZ = A_LA_VEZ


def instalar_binario(ruta):
    ruta = os.path.abspath(ruta)

    def comando(lector, fichero, prefijo, paginas):
        pags = [str(p) for p in paginas]
        return [ruta, fichero, str(arena.LADO), prefijo, *pags]

    arena.comando = comando
    return ruta


def casa(nombre, patron):
    if not patron:
        return True
    if any(c in patron for c in '*?[]'):
        return fnmatch.fnmatch(nombre, patron)
    return nombre == patron or fnmatch.fnmatch(nombre, patron)


def coger_exclusiva():
    """Los mismos cerrojos que turno.py --medir. Si ya estamos dentro de turno, no se piden."""
    if os.environ.get('GRAIMITO_TURNO'):
        if os.environ.get('GRAIMITO_TURNO') != 'medir':
            print('aviso: turno.py no pasó --medir; los tiempos de R e I pueden no valer',
                  file=sys.stderr)
        return
    fs = [open(p, 'a') for p in PLAZAS]
    puerta = open(PUERTA_LOCK, 'a')
    fcntl.flock(puerta, fcntl.LOCK_EX)
    for f in fs:
        fcntl.flock(f, fcntl.LOCK_EX)
    _CERROJOS.extend(fs + [puerta])


def huella_bin(ruta):
    with open(ruta, 'rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()[:12]


# --------------------------------------------------------------------------- ejes

def medir_c(binario, patron, breve):
    corpus = conformidad.CONFORME
    pruebas, semilla = conformidad.importar_pruebas(corpus)
    arena.LADO = arena._generar().lado_de(semilla)
    nombres = [n for n in pruebas if casa(n, patron)]
    if not nombres:
        return {'eje': 'C', 'n': 0, 'de': 0, 'casos': {}, 'no_medido': [], 'semilla': semilla}

    def uno(nombre):
        _, _, objetivo, _ = pruebas[nombre]
        pdf = os.path.join(corpus, nombre + '.pdf')
        return nombre, conformidad.una('lector', nombre, objetivo, pdf, conformidad.LIMITE, semilla)

    casos = {}
    with ThreadPoolExecutor(A_LA_VEZ) as ex:
        for nombre, r in ex.map(uno, nombres):
            casos[nombre] = r
            if not breve:
                print(f'  C {nombre} {r["clase"]}', file=sys.stderr, flush=True)
    bien = sum(1 for r in casos.values() if r and r.get('clase') == 'bien')
    return {'eje': 'C', 'n': bien, 'de': len(nombres), 'casos': casos, 'no_medido': [],
            'semilla': semilla, 'lado': arena.LADO}


def medir_e(binario, patron, breve):
    casos_h = estabilidad.importar_casos()
    arena.LADO = 1000  # estabilidad pide lado 1000, no el de la ronda
    nombres = [n for n in casos_h if casa(n, patron)]

    def uno(caso):
        pdf = os.path.join(estabilidad.HOSTIL, caso + '.pdf')
        return caso, estabilidad.una('lector', caso, pdf, estabilidad.LIMITE, False)

    casos = {}
    with ThreadPoolExecutor(A_LA_VEZ) as ex:
        for caso, r in ex.map(uno, nombres):
            casos[caso] = r
            if not breve:
                print(f'  E {caso} {r["estado"]}', file=sys.stderr, flush=True)
    ok = sum(1 for r in casos.values() if r and r.get('estado') == 'aguanta')
    return {'eje': 'E', 'n': ok, 'de': len(nombres), 'casos': casos, 'no_medido': [],
            'semilla': estabilidad.semilla_corpus()}


def medir_p(binario, patron, breve):
    corpus = paginas_corrientes.CORPUS
    with open(os.path.join(corpus, 'indice.json')) as f:
        indice = json.load(f)
    arena.LADO = indice['lado']
    paginas = indice['paginas']
    ids = [i for i in range(len(paginas)) if casa(f'p{i:02d}', patron) or casa(str(i), patron)]

    entera = 'pagina' in paginas_corrientes.dibujar.__code__.co_varnames  # la arena del 28-12: también lleva su límite

    def uno(i):
        clase, dif = paginas_corrientes.dibujar('lector', i, paginas[i] if entera else paginas[i]['umbral'], corpus)[:2]
        return i, {'clase': clase, 'dif': dif, 'umbral': paginas[i]['umbral']}

    casos = {}
    with ThreadPoolExecutor(A_LA_VEZ) as ex:
        for i, r in ex.map(uno, ids):
            casos[f'p{i:02d}'] = r
            if not breve:
                print(f'  P p{i:02d} {r["clase"]}', file=sys.stderr, flush=True)
    bien = sum(1 for r in casos.values() if r.get('clase') == 'bien')
    return {'eje': 'P', 'n': bien, 'de': len(ids), 'casos': casos, 'no_medido': [],
            'semilla': indice['semilla'], 'lado': indice['lado']}


def medir_t(binario, patron, breve):
    """Texto: cada página, letra a letra, con el juez de la arena."""
    import texto  # las copias de la arena anteriores al 30-12-2026 no lo traen
    corpus = texto.CORPUS
    with open(os.path.join(corpus, 'indice.json')) as f:
        indice = json.load(f)
    arena.LADO = indice['lado']
    ids = [p['n'] for p in indice['paginas'] if casa(f'p{p["n"]:02d}', patron)]

    def uno(i):
        estado, img, _ = texto.dibujar('lector', i, corpus)
        clase, bien, letras, mal = texto.juzgar(img, corpus, i)
        return i, {'clase': estado or clase, 'letras': letras, 'bien': bien, 'mal': mal}

    casos = {}
    with ThreadPoolExecutor(A_LA_VEZ) as ex:
        for i, r in ex.map(uno, ids):
            casos[f'p{i:02d}'] = r
            if not breve:
                print(f'  T p{i:02d} {r["clase"]} {r["mal"] or ""}', file=sys.stderr, flush=True)
    bien = sum(1 for r in casos.values() if r['clase'] == 'bien')
    return {'eje': 'T', 'n': bien, 'de': len(ids), 'casos': casos, 'no_medido': [],
            'semilla': indice['semilla'], 'lado': indice['lado']}


def _ocupa_gb(ruta):
    if not os.path.exists(ruta):
        return 0.0
    total = 0
    for dirpath, _, files in os.walk(ruta):
        for n in files:
            try:
                total += os.path.getsize(os.path.join(dirpath, n))
            except OSError:
                pass
    return total / 2**30


def asegurar_corpus_reales():
    """Baja pdf.js con reales.bajar. Antes dice cuánto ocupa; si pasa de 1,5 GB, se para."""
    dest = reales.CORPUS
    ya = os.path.isdir(os.path.join(dest, '.git')) and reales.pdfs()
    if ya:
        gb = _ocupa_gb(dest)
        print(f'D: corpus pdf.js ya está en {dest} ({gb:.2f} GB)', flush=True)
        if gb > TOPE_CORPUS_GB:
            raise SystemExit(f'el corpus ocupa {gb:.2f} GB (> {TOPE_CORPUS_GB} GB): hay que preguntar')
        return
    # Estimación conocida del clon parcial + PDFs (dosier 06): ~280 MB. Se comprueba después.
    print('D: el corpus pdf.js (commit fee7cd0, clon parcial + test/pdfs) ocupa unos 0,28 GB',
          flush=True)
    os.makedirs(reales.DIR, exist_ok=True)
    reales.bajar()
    gb = _ocupa_gb(dest)
    print(f'D: corpus bajado, {gb:.2f} GB en disco', flush=True)
    if gb > TOPE_CORPUS_GB:
        raise SystemExit(f'el corpus ocupa {gb:.2f} GB (> {TOPE_CORPUS_GB} GB): hay que preguntar')


def _bloques_h1st0ry(paginas, breve):
    """Dibujo de H1st0ry reducido a bloques, cacheado. Sustituto de los cuatro jueces."""
    os.makedirs(reales.BLOQUES, exist_ok=True)
    npz = os.path.join(reales.BLOQUES, 'h1st0ry.npz')
    meta = os.path.join(reales.BLOQUES, 'h1st0ry.json')
    huella = huella_bin(H1ST0RY)
    cache = {}
    if os.path.exists(npz) and os.path.exists(meta):
        with open(meta) as f:
            info = json.load(f)
        if info.get('binario') == huella:
            cache = reales.cargar_bloques('h1st0ry')
    faltan = [n for n in paginas if n not in cache]
    if not faltan:
        return cache
    if not os.path.isfile(H1ST0RY):
        raise SystemExit(f'falta el binario de H1st0ry en {H1ST0RY}')
    print(f'D: dibujando {len(faltan)} páginas con H1st0ry (sustituto de los jueces)', flush=True)
    previo = arena.comando
    instalar_binario(H1ST0RY)
    arena.LADO = reales.LADO
    rutas = reales.pdfs()

    def uno(n):
        return n, reales.dibujar('h1st0ry', rutas[n], reales.LIMITE)

    nuevos = {}
    with ThreadPoolExecutor(A_LA_VEZ) as ex:
        for n, r in ex.map(uno, faltan):
            nuevos[n] = r
            if not breve:
                print(f'  D-ref {n} {r[0] or ("ok" if r[3] is not None else "error")}',
                      file=sys.stderr, flush=True)
    arena.comando = previo
    import numpy as np
    juntos = dict(cache)
    for n, r in nuevos.items():
        if r[3] is not None:
            juntos[n] = r[3]
    np.savez_compressed(npz, **juntos)
    with open(meta, 'w') as f:
        json.dump({'binario': huella, 'n': len(juntos)}, f)
    return juntos


def _clase_d(clase, bloques, ref):
    if clase:
        return clase
    if bloques is None:
        return 'error'
    if ref is None:
        return 'error'
    if reales.distintos(bloques, ref) <= reales.UMBRAL:
        return 'bien'
    if bloques.std() < 1 <= ref.std():
        return 'blanco'
    return 'mal'


def medir_d(binario, patron, breve):
    asegurar_corpus_reales()
    with open(reales.JUZGADAS) as f:
        juzgadas = json.load(f)['paginas']
    paginas = [n for n in sorted(juzgadas) if casa(n, patron)]
    usar_jueces = jueces.hay_cache()
    jueces_bloques = jueces.cargar_bloques() if usar_jueces else None
    refs = None if usar_jueces else _bloques_h1st0ry(sorted(juzgadas), breve)
    if usar_jueces:
        print('D: juicio con MuPDF, PDFium, Poppler y PDFKit', flush=True)
    else:
        print('D: sin caché de los cuatro jueces; se usa el dibujo de H1st0ry', flush=True)
    instalar_binario(binario)
    arena.LADO = reales.LADO
    rutas = reales.pdfs()

    def uno(n):
        return n, reales.dibujar('lector', rutas[n], reales.LIMITE)

    casos = {}
    with ThreadPoolExecutor(A_LA_VEZ) as ex:
        for n, r in ex.map(uno, paginas):
            clase, s, error, bloques, px = r
            caso = {'clase': None, 's': s, 'error': error, 'px': px}
            if usar_jueces:
                trio = reales.trio(jueces_bloques, n)
                caso['clase'] = reales.juzgar('lector', n, clase, bloques, jueces_bloques) or 'sin-trio'
                if trio and bloques is not None:
                    caso['jueces'] = list(trio)
                    caso['dist'] = round(min(reales.distintos(bloques, jueces_bloques[j][n]) for j in trio), 4)
                    caso['tinta'] = round(min(reales.tinta(bloques, jueces_bloques[j][n]) for j in trio), 3)
                if caso['clase'] != 'bien':
                    caso['rasgos'] = jueces.rasgos_pdf(rutas[n])
            else:
                caso['clase'] = _clase_d(clase, bloques, refs.get(n))
            casos[n] = caso
            if not breve:
                print(f'  D {n} {caso["clase"]}', file=sys.stderr, flush=True)
    bien = sum(1 for r in casos.values() if r.get('clase') == 'bien')
    out = {'eje': 'D', 'n': bien, 'de': len(paginas), 'casos': casos, 'no_medido': [],
           'lado': reales.LADO, 'jueces': usar_jueces}
    if not usar_jueces:
        out['sustituto'] = 'H1st0ry (no son los cuatro jueces)'
    return out


def _pdf_monstruo(pdf):
    return os.path.join(arena.PDFS_DIR, f'singularidad_{pdf}.pdf')


def medir_r(binario, patron, breve):
    """R y F: sesiones cuyos PDF están en arena/out. Semilla = traducción fichero→ronda."""
    g = arena._generar()
    casos = {}
    no_medido = []
    f_casos = {}
    f_no = []
    carpeta = None
    for pdf, ses, pags in arena.SESIONES:
        clave = f'{pdf}:{ses}'
        if not casa(clave, patron) and not casa(pdf, patron):
            continue
        if not os.path.exists(_pdf_monstruo(pdf)):
            no_medido.append(clave)
            if pdf not in ('abismo', 'malla'):
                f_no.append(clave)
            continue
        semilla = arena.semilla_de(pdf)
        arena.LADO = g.lado_ronda(semilla)
        if carpeta is None:
            shutil.rmtree(os.path.join(arena.MEDICIONES, 'lector'), ignore_errors=True)  # solo se guarda la última
            os.makedirs(os.path.join(arena.MEDICIONES, 'lector'), exist_ok=True)
            carpeta = arena.carpeta_nueva('lector', semilla, huella_bin(binario))
        r = arena.sesion('lector', pdf, ses, pags, arena.LIMITE, carpeta)
        n = pags[0]
        clase, segs, motivo = arena.valor_paso(r, {}, 'pagina', n)
        img = None
        ppm = os.path.join(arena.ruta_medicion('lector', carpeta), f'{pdf}_p{n}.ppm')
        if os.path.exists(ppm):
            img = ppm
        dif = arena.diferencia(img, pdf, n, semilla) if img else None
        medidas = arena.otras_medidas(img, pdf, n, semilla) if img else None
        clase, motivo = arena.con_referencia(clase, motivo, pdf, dif, medidas)
        casos[clave] = {
            'clase': clase, 's': segs, 'motivo': motivo, 'dif': dif,
            'abrir': next((p.get('s') for p in r['pasos'] if p.get('paso') == 'abrir'), None),
            'real': r['real'], 'rss_mb': r['rss_mb'], 'estado': r['estado'],
            'semilla': semilla, 'lado': arena.LADO,
        }
        if pdf not in ('abismo', 'malla'):
            f_casos[clave] = casos[clave]
        if not breve:
            print(f'  R {clave} {clase} dif={dif} t={r["real"]}', file=sys.stderr, flush=True)
    ok = sum(1 for r in casos.values() if r.get('clase') == 'ok')
    return {
        'eje': 'R', 'n': ok, 'de': len(casos), 'casos': casos, 'no_medido': no_medido,
        'F': {'casos': f_casos, 'no_medido': f_no},
    }


def _correr_i(binario):
    """Scroll, salto y zoom con el pergamino; gigante solo si está el abismo."""
    interactividad.PERGAMINO = os.path.join(arena.PDFS_DIR, 'singularidad_pergamino.pdf')
    interactividad.ABISMO = os.path.join(arena.PDFS_DIR, 'singularidad_abismo.pdf')
    pergamino = interactividad.PERGAMINO
    abismo = interactividad.ABISMO
    if not os.path.exists(pergamino):
        return {'eje': 'I', 'n': 0, 'de': 0, 'casos': {}, 'no_medido': ['scroll', 'salto', 'zoom', 'gigante'],
                'nota': None}
    sem_p = arena.semilla_de_ruta(pergamino)
    g = arena._generar()
    lado = g.lado_ronda(sem_p)
    hay_ref = arena.ruta_referencia('pergamino', 1, sem_p) is not None
    dibujo = {}
    no_medido = []

    def mal(dif):
        return dif is None or dif > interactividad.UMBRAL_DIBUJO

    estado, pasos, difs = interactividad.correr(
        'lector', pergamino, interactividad.SCROLL_PAGS, lado, interactividad.LIMITE,
        lambda pre: {n: interactividad.dif_pergamino(f'{pre}_p{n}.ppm', n, sem_p)
                     for n in interactividad.SCROLL_PAGS} if hay_ref else {})
    if 1 in pasos and hay_ref and mal(difs.get(1)):
        dibujo['salto'] = {'pagina': 1, 'dif': difs.get(1)}
    peor = max((n for n in interactividad.SCROLL_PAGS[1:] if n in pasos and hay_ref and mal(difs.get(n))),
               key=lambda n: float('inf') if difs[n] is None else difs[n], default=None)
    if peor is not None:
        dibujo['scroll'] = {'pagina': peor, 'dif': difs[peor]}
    t = [pasos[n] * 1000 for n in interactividad.SCROLL_PAGS if pasos.get(n) is not None]
    salto_ms = round(t[0], 2) if t else None
    resto = sorted(t[1:])
    scroll_ms = round(resto[len(resto) // 2], 2) if resto else None

    e1, p1 = interactividad.correr('lector', pergamino, [1], lado, interactividad.LIMITE)
    e4, p4, d4 = interactividad.correr(
        'lector', pergamino, [1], 4 * lado, interactividad.LIMITE,
        lambda pre: interactividad.dif_pergamino(pre + '_p1.ppm', 1, sem_p, reducir=4) if hay_ref else None)
    if 1 in p4 and hay_ref and mal(d4):
        dibujo['zoom'] = {'pagina': 1, 'dif': d4}
    zoom1000 = round(p1[1] * 1000, 2) if p1.get(1) is not None else None
    _, p3 = interactividad.correr('lector', pergamino, [1], lado, interactividad.LIMITE)
    salto3 = round(p3[1] * 1000, 2) if p3.get(1) is not None else None
    zoom_ms = round(p4[1] * 1000, 2) if p4.get(1) is not None else None

    gigante_ms, gigante_estado = None, None
    if os.path.exists(abismo):
        sem_a = arena.semilla_de_ruta(abismo)
        lado_a = g.lado_ronda(sem_a)
        import referencia

        def testigo(pre):
            ppm = pre + '_p1.ppm'
            if not os.path.exists(ppm):
                return 'Dice que termina, pero no deja ningún dibujo'
            try:
                return arena.testigo_abismo(arena.leer_ppm(ppm), sem_a)
            except Exception as e:
                return f'testigo: {e}'

        eg, pg, tg = interactividad.correr('lector', abismo, [1], lado_a, interactividad.LIMITE, testigo)
        if tg and 1 in pg:
            dibujo['gigante'] = {'motivo': tg}
        gigante_ms = round(pg[1] * 1000, 2) if pg.get(1) is not None else None
        gigante_estado = eg
    else:
        no_medido.append('gigante')

    muestras = [salto_ms, zoom1000, salto3]
    muestras_ok = sorted(v for v in muestras if v is not None)
    salto = muestras_ok[len(muestras_ok) // 2] if muestras_ok else None
    lat = {'scroll': scroll_ms, 'salto': salto, 'zoom': zoom_ms, 'gigante': gigante_ms}
    notas = {}
    for k, (_, bueno, malo) in interactividad.SUBPRUEBAS.items():
        if k in no_medido:
            continue
        notas[k] = 0.0 if k in dibujo else interactividad.nota(lat[k], bueno, malo)
    media = sum(notas.values()) / len(notas) if notas else None
    casos = {k: {'ms': lat[k], 'nota': notas.get(k), 'dibujo': dibujo.get(k)} for k in notas}
    return {
        'eje': 'I', 'n': sum(1 for v in notas.values() if v > 0), 'de': len(notas),
        'casos': casos, 'no_medido': no_medido, 'nota': media, 'latencias': lat,
        'dibujo': dibujo, 'semilla': sem_p, 'lado': lado,
        'scroll_estado': estado, 'zoom_estado': e4, 'gigante_estado': gigante_estado,
        'hay_ref': hay_ref,
    }


def medir_i(binario, patron, breve):
    r = _correr_i(binario)
    if patron:
        r['casos'] = {k: v for k, v in r['casos'].items() if casa(k, patron)}
        r['no_medido'] = [k for k in r['no_medido'] if casa(k, patron)]
    if not breve:
        for k, v in r['casos'].items():
            print(f'  I {k} {v["ms"]} ms nota={v["nota"]}', file=sys.stderr, flush=True)
    return r


# --------------------------------------------------------------------------- nota e informe

def _frac_f(reg_r):
    if not reg_r:
        return None
    casos = (reg_r.get('F') or {}).get('casos') or {}
    if not casos:
        return None
    s = 0.0
    for c in casos.values():
        if c.get('clase') == 'ok' and c.get('dif') is not None:
            s += max(0.0, 1.0 - c['dif'] / 16.0)
    return s / len(casos)


def nota_estimada(ejes):
    """La fórmula de la arena desde el 30-12-2026, solo con lo medido: la media de Monstruos, Interactividad,
    Estabilidad y Conformidad, por Corrientes, por Texto y por PDFs reales."""
    def frac(eje, clave_n='n', clave_de='de'):
        r = ejes.get(eje)
        if not r or not r.get(clave_de):
            return None
        return r[clave_n] / r[clave_de]

    luce = [_frac_f(ejes.get('R')), (ejes.get('I') or {}).get('nota'), frac('E'), frac('C')]
    luce = [x for x in luce if x is not None]
    basico = [x for x in map(frac, 'PTD') if x is not None]
    if not luce and not basico:
        return None
    return round(100.0 * (sum(luce) / len(luce) if luce else 1.0) * math.prod(basico), 3)


def _fallos_eje(nombre, reg):
    if not reg:
        return []
    out = []
    if nombre == 'R':
        for k, c in sorted(reg.get('casos', {}).items()):
            if c.get('clase') != 'ok':
                out.append((k, c.get('motivo') or c.get('clase') or c.get('estado')))
        return out
    if nombre == 'F':
        casos = (reg.get('F') or {}).get('casos') or {}
        for k, c in sorted(casos.items()):
            if c.get('clase') != 'ok' or c.get('dif') is None:
                out.append((k, c.get('motivo') or 'sin dif'))
        return out
    if nombre == 'I':
        for k, c in sorted(reg.get('casos', {}).items()):
            if not c.get('nota'):
                mot = (c.get('dibujo') or {})
                out.append((k, mot.get('motivo') or mot.get('dif') or f'{c.get("ms")} ms'))
        return out
    campo = 'estado' if nombre == 'E' else 'clase'
    bueno = 'aguanta' if nombre == 'E' else ('ok' if nombre == 'R' else 'bien')
    for k, c in sorted(reg.get('casos', {}).items()):
        if not c:
            out.append((k, 'sin resultado'))
            continue
        val = c.get(campo)
        if val != bueno:
            mot = c.get('motivo') or c.get('error') or c.get('senal') or val
            if nombre == 'C' and c.get('dif') is not None:
                mot = f'{val} dif={c["dif"]}'
            if nombre == 'P' and c.get('dif') is not None:
                mot = f'{val} {c["dif"]}%'
            if nombre == 'T' and c.get('mal'):
                mot = f'{val} {c["mal"]}'
            if nombre == 'D':
                extra = []
                if c.get('jueces'):
                    extra.append(f'jueces {",".join(c["jueces"])}')
                if c.get('dist') is not None:
                    extra.append(f'dist {c["dist"]}')
                if c.get('rasgos'):
                    extra.append(','.join(c['rasgos']))
                if extra:
                    mot = f'{mot} ({"; ".join(extra)})'
            out.append((k, mot))
    return out


def linea_eje(nombre, reg):
    if not reg:
        return None
    if nombre == 'I':
        nota = reg.get('nota')
        lat = reg.get('latencias') or {}
        partes = []
        for k in ('scroll', 'salto', 'zoom', 'gigante'):
            if k in (reg.get('no_medido') or []):
                partes.append(f'{k} no medido')
            elif lat.get(k) is not None:
                partes.append(f'{k} {lat[k]:.2f} ms')
        extra = ('  ' + ', '.join(partes)) if partes else ''
        n, de = reg.get('n', 0), reg.get('de', 0)
        pct = f'{100 * nota:.2f}' if nota is not None else '?'
        faltan = [k for k, c in (reg.get('casos') or {}).items() if not c.get('nota')]
        cola = f'  faltan: {", ".join(faltan)}' if faltan else ''
        nomed = f'  no medido: {", ".join(reg["no_medido"])}' if reg.get('no_medido') else ''
        return f'I {pct}% ({n}/{de}){cola}{nomed}{extra}'
    if nombre == 'F':
        casos = (reg.get('F') or {}).get('casos') or {}
        no = (reg.get('F') or {}).get('no_medido') or []
        if not casos and not no:
            return None
        frac = _frac_f(reg)
        pct = f'{100 * frac:.2f}' if frac is not None else '?'
        suma = sum(c['dif'] for c in casos.values() if c.get('clase') == 'ok' and c.get('dif') is not None)
        nomed = f'  no medido: {", ".join(no)}' if no else ''
        return f'F {pct}%  suma_dif {suma:.3f} ({len(casos)}/{F_SESIONES}){nomed}'
    n, de = reg.get('n', 0), reg.get('de', 0)
    fallos = [k for k, _ in _fallos_eje(nombre, reg)]
    cola = f'  faltan: {", ".join(fallos[:15])}' if fallos else ''
    nomed = f'  no medido: {", ".join(reg["no_medido"])}' if reg.get('no_medido') else ''
    extra = ''
    if nombre == 'D':
        if reg.get('jueces'):
            extra = '  (jueces: MuPDF, PDFium, Poppler, PDFKit)'
        else:
            extra = '  (sustituto: dibujo de H1st0ry, no los cuatro jueces)'
    if nombre == 'R' and de:
        extra = f'  ({n}/{R_SESIONES} sesiones de la arena)'
    return f'{nombre} {n}/{de}{cola}{nomed}{extra}'


def informe_texto(reg, breve=False):
    """Texto determinista a partir de un registro ya medido (sin fechas)."""
    lineas = []
    ejes = reg.get('ejes') or {}
    for nombre in ('C', 'E', 'P', 'T', 'D', 'R', 'F', 'I'):
        fuente = ejes.get('R') if nombre == 'F' else ejes.get(nombre)
        lin = linea_eje(nombre, fuente)
        if lin:
            lineas.append(lin)
        if not breve and fuente:
            fallos = _fallos_eje(nombre, fuente if nombre != 'F' else ejes.get('R'))
            if nombre == 'F':
                fallos = _fallos_eje('F', ejes.get('R'))
            tope = None if nombre == 'D' else 15
            for k, mot in (fallos if tope is None else fallos[:tope]):
                lineas.append(f'  {nombre} {k}: {mot}')
            if nombre == 'D' and fallos:
                grupos = {}
                casos_d = (fuente or {}).get('casos') or {}
                for k, _ in fallos:
                    rasgos = (casos_d.get(k) or {}).get('rasgos') or ['sin-rasgo']
                    for rasgo in rasgos:
                        grupos.setdefault(rasgo, []).append(k)
                for rasgo in sorted(grupos):
                    pags = grupos[rasgo]
                    lineas.append(f'  D rasgo {rasgo} ({len(pags)}): {", ".join(pags)}')
    nota = reg.get('nota')
    if nota is not None:
        lineas.append(f'nota {nota:.3f}  (estimada con lo medido)')
    if reg.get('d_sustituto'):
        lineas.append('D: el criterio de bloques es el de la arena; la respuesta es el dibujo de H1st0ry, '
                      'sustituto de los cuatro jueces.')
    elif (reg.get('ejes') or {}).get('D', {}).get('jueces'):
        lineas.append('D: cada página se juzga con los tres de MuPDF, PDFium, Poppler y PDFKit que coinciden.')
    cmp_ = reg.get('comparacion')
    if cmp_:
        lineas.extend(cmp_)
    return '\n'.join(lineas) + ('\n' if lineas else '')


def _bueno(eje, caso):
    if not caso:
        return False
    if eje == 'E':
        return caso.get('estado') == 'aguanta'
    if eje == 'R':
        return caso.get('clase') == 'ok'
    if eje == 'I':
        return bool(caso.get('nota'))
    return caso.get('clase') == 'bien'


def comparar(actual, previo):
    """Qué pasa de bien a mal, dif y tiempos que empeoran más del ruido."""
    lineas = []
    empeora = False
    ea, ep = actual.get('ejes') or {}, previo.get('ejes') or {}
    for eje in ('C', 'E', 'P', 'D', 'R'):
        ca, cp = (ea.get(eje) or {}).get('casos') or {}, (ep.get(eje) or {}).get('casos') or {}
        for k in sorted(set(ca) & set(cp)):
            if _bueno(eje, cp[k]) and not _bueno(eje, ca[k]):
                lineas.append(f'empeora {eje} {k}: {cp[k].get("clase") or cp[k].get("estado")} → '
                              f'{ca[k].get("clase") or ca[k].get("estado")}')
                empeora = True
        if eje == 'R':
            for k in sorted(set(ca) & set(cp)):
                da, dp = ca[k].get('dif'), cp[k].get('dif')
                if da is not None and dp is not None and da > dp + RUIDO_DIF:
                    lineas.append(f'empeora F {k}: dif {dp} → {da}')
                    empeora = True
                ta, tp = ca[k].get('real'), cp[k].get('real')
                if ta is not None and tp is not None and ta > tp * (1 + RUIDO_TIEMPO) and ta - tp > RUIDO_MIN_S:
                    lineas.append(f'empeora R {k}: tiempo {tp:.3f}s → {ta:.3f}s')
                    empeora = True
    ia, ip = ea.get('I') or {}, ep.get('I') or {}
    la, lp = ia.get('latencias') or {}, ip.get('latencias') or {}
    for k in ('scroll', 'salto', 'zoom', 'gigante'):
        if la.get(k) is None or lp.get(k) is None:
            continue
        # latencias en ms
        if la[k] > lp[k] * (1 + RUIDO_TIEMPO) and (la[k] - lp[k]) > 1.0:
            lineas.append(f'empeora I {k}: {lp[k]:.2f} ms → {la[k]:.2f} ms')
            empeora = True
        ca, cp = (ia.get('casos') or {}).get(k), (ip.get('casos') or {}).get(k)
        if cp and ca and _bueno('I', cp) and not _bueno('I', ca):
            lineas.append(f'empeora I {k}: dibujo o nota')
            empeora = True
    if not lineas:
        lineas.append('sin empeorar respecto a la referencia')
    return lineas, empeora


def guardar_json(reg, nombre, comun=False):
    carpeta = os.path.join(COMUN, 'mediciones') if comun else RESULTS
    os.makedirs(carpeta, exist_ok=True)
    ruta = os.path.join(carpeta, f'{nombre}.json')
    with open(ruta, 'w') as f:
        json.dump(reg, f, ensure_ascii=False, indent=1, sort_keys=True)
        f.write('\n')
    return ruta


# --------------------------------------------------------------------------- autotest

LECTOR_BLANCO = r'''#!/usr/bin/env python3
import sys
lado, prefijo = int(sys.argv[2]), sys.argv[3]
pags = [int(x) for x in sys.argv[4:]] or [1]
print('{"paso":"abrir","s":0.0001,"paginas":%d}' % max(pags), flush=True)
cab = ('P6\n%d %d\n255\n' % (lado, lado)).encode()
cuerpo = b'\xff' * (lado * lado * 3)
for n in pags:
    with open('%s_p%d.ppm' % (prefijo, n), 'wb') as f:
        f.write(cab + cuerpo)
    print('{"paso":"pagina","n":%d,"s":0.0001,"pt":[200,200],"px":[%d,%d]}' % (n, lado, lado), flush=True)
'''

LECTOR_CIERRE = r'''#!/usr/bin/env python3
import os, signal
os.kill(os.getpid(), signal.SIGSEGV)
'''


def _escribir_lector(carpeta, nombre, fuente):
    ruta = os.path.join(carpeta, nombre)
    with open(ruta, 'w') as f:
        f.write(fuente)
    os.chmod(ruta, 0o755)
    return ruta


def autotest():
    """Blanco suspende, un cierre cuenta como cierre, el informe con los mismos datos no cambia."""
    redirigir_rutas()
    tmp = tempfile.mkdtemp(prefix='puerta_autotest_')
    try:
        blanco = _escribir_lector(tmp, 'blanco', LECTOR_BLANCO)
        cierre = _escribir_lector(tmp, 'cierre', LECTOR_CIERRE)
        instalar_binario(blanco)
        c = medir_c(blanco, 'base_devicergb', True)
        p = medir_p(blanco, 'p00', True)
        r = medir_r(blanco, 'guiones', True)
        if c['n'] != 0:
            raise SystemExit(f'autotest: el lector blanco aprobó C ({c["n"]}/{c["de"]})')
        if p['n'] != 0:
            raise SystemExit(f'autotest: el lector blanco aprobó P ({p["n"]}/{p["de"]})')
        if r['n'] != 0:
            raise SystemExit(f'autotest: el lector blanco aprobó R ({r["n"]}/{r["de"]})')
        instalar_binario(cierre)
        e = medir_e(cierre, 'arbol_ciclo', True)
        caso = next(iter(e['casos'].values()))
        if not caso or caso.get('estado') != 'cierre':
            raise SystemExit(f'autotest: el lector que se cae no cuenta como cierre ({caso})')
        reg = {
            'ejes': {'C': c, 'P': p, 'R': r, 'E': e},
            'nota': nota_estimada({'C': c, 'P': p, 'R': r, 'E': e}),
            'd_sustituto': False,
        }
        a = informe_texto(reg, breve=False)
        b = informe_texto(json.loads(json.dumps(reg, sort_keys=True)), breve=False)
        if a != b:
            raise SystemExit('autotest: repetir el informe con los mismos datos no da lo mismo')
        print(a, end='')
        print('autotest ok: blanco suspende, el cierre cuenta como cierre, el informe es estable')
        return 0
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# --------------------------------------------------------------------------- main

def medir(args):
    redirigir_rutas()
    binario = os.path.abspath(args.bin)
    if not os.path.isfile(binario) or not os.access(binario, os.X_OK):
        raise SystemExit(f'no está el binario {binario}')
    instalar_binario(binario)
    ejes_pedidos = [e.strip().upper() for e in args.ejes.split(',') if e.strip()]
    for e in ejes_pedidos:
        if e not in EJES_TODOS:
            raise SystemExit(f'eje desconocido: {e}')
    ejes = {}
    t0 = time.time()
    if 'C' in ejes_pedidos:
        print('midiendo C…', file=sys.stderr, flush=True)
        ejes['C'] = medir_c(binario, args.solo, args.breve)
    if 'E' in ejes_pedidos:
        print('midiendo E…', file=sys.stderr, flush=True)
        ejes['E'] = medir_e(binario, args.solo, args.breve)
    if 'P' in ejes_pedidos:
        print('midiendo P…', file=sys.stderr, flush=True)
        ejes['P'] = medir_p(binario, args.solo, args.breve)
    if 'T' in ejes_pedidos:
        print('midiendo T…', file=sys.stderr, flush=True)
        ejes['T'] = medir_t(binario, args.solo, args.breve)
    if 'D' in ejes_pedidos:
        print('midiendo D…', file=sys.stderr, flush=True)
        ejes['D'] = medir_d(binario, args.solo, args.breve)
        instalar_binario(binario)
    if 'R' in ejes_pedidos or 'I' in ejes_pedidos:
        coger_exclusiva()
    if 'R' in ejes_pedidos:
        print('midiendo R/F…', file=sys.stderr, flush=True)
        ejes['R'] = medir_r(binario, args.solo, args.breve)
    if 'I' in ejes_pedidos:
        print('midiendo I…', file=sys.stderr, flush=True)
        ejes['I'] = medir_i(binario, args.solo, args.breve)
    reg = {
        'fecha': datetime.datetime.now().isoformat(timespec='seconds'),
        'binario': binario,
        'huella': huella_bin(binario),
        'maquina': arena.maquina(),
        'ejes': ejes,
        'nota': nota_estimada(ejes),
        'd_sustituto': 'D' in ejes and not (ejes.get('D') or {}).get('jueces'),
        'segundos': round(time.time() - t0, 1),
        'memoria_gb': MEMORIA_GB,
    }
    empeora = False
    if args.ref:
        ruta_ref = os.path.join(COMUN, 'mediciones', f'{args.ref}.json')
        if not os.path.exists(ruta_ref):
            raise SystemExit(f'no está la referencia {ruta_ref}')
        with open(ruta_ref) as f:
            previo = json.load(f)
        lineas, empeora = comparar(reg, previo)
        reg['comparacion'] = lineas
        reg['ref'] = args.ref
    texto = informe_texto(reg, breve=args.breve)
    sys.stdout.write(texto)
    ruta = guardar_json(reg, args.guardar or 'ultimo', comun=bool(args.guardar))
    print(f'detalle {ruta}', file=sys.stderr)
    return 1 if empeora else 0


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--bin', default=BIN_DEFECTO)
    p.add_argument('--ejes', default=','.join(EJES_TODOS))
    p.add_argument('--solo', default=None)
    p.add_argument('--ref', default=None)
    p.add_argument('--guardar', default=None)
    p.add_argument('--breve', action='store_true')
    p.add_argument('--autotest', action='store_true')
    args = p.parse_args()
    if args.autotest:
        sys.exit(autotest())
    sys.exit(medir(args))


if __name__ == '__main__':
    main()
