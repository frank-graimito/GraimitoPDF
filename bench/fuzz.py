#!/usr/bin/env python3
"""Fuzz de la tubería entera: estropea PDF del corpus y exige un final limpio (dibujo o error), sin pánico, señal ni espera.

  bench/fuzz.py BIN [--seg 60] [--semilla 1] [--par 4] [--guardar DIR]

La mitad de las muestras se estropea con los flujos abiertos (números, nombres, operadores, trozos repetidos): ahí es donde
se llega al intérprete; la otra mitad, byte a byte sobre el fichero original, que ejercita filtros, códecs y xref.
Cada muestra depende solo de (semilla, índice). Conviene un binario con `overflow-checks` y `debug-assertions`.
"""
import argparse, glob, os, random, re, resource, shutil, subprocess, sys, tempfile, time

import pymupdf as fitz  # solo para abrir los flujos de las muestras; el motor no lo usa

RAIZ = os.environ.get('GRAIMITO_ARENA') or os.path.expanduser('~/Projects/pdf-arena-ref/arena')
LIMITE_S, LIMITE_MB, TOPE = 20, 1500, 400_000
FICHA = re.compile(rb'-?\d+\.?\d*|/[A-Za-z0-9]+|[A-Za-z*\']{1,3}(?=\s)')
RAROS = [b'0', b'-1', b'1e38', b'-2147483648', b'4294967295', b'9223372036854775807', b'0.0000001', b'65536', b'1000000',
         b'-0', b'nan', b'null', b'[]', b'<<>>', b'()', b'/X', b'1 0 R', b'99999 0 R', b'q', b'Q', b'BT', b'Do', b'W n', b'']


def corpus():
    fs = [f for d in ('conforme', 'corrientes', 'hostil') for f in glob.glob(f'{RAIZ}/out/{d}/**/*.pdf', recursive=True)]
    fs += glob.glob(os.path.expanduser('~/Projects/pdf-arena-ref/compartido.noindex/reales/pdfjs/**/*.pdf'), recursive=True)
    return sorted({os.path.realpath(f) for f in fs if os.path.getsize(f) < TOPE})


def abierto(ruta):
    try:
        with fitz.open(ruta) as d:
            b = d.tobytes(expand=255, garbage=0)
        return b if len(b) < 4 * TOPE else None
    except Exception:
        return None


def mutar(ruta, r):
    b = abierto(ruta) if r.random() < .5 else None
    if b is None:
        b = bytearray(open(ruta, 'rb').read())
        for _ in range(1 << r.randrange(7)):
            i = r.randrange(max(1, len(b)))
            c = r.randrange(4)
            if c == 0: b[i:i + 1] = bytes([r.randrange(256)])
            elif c == 1: b[i:i + 1] = bytes([(b[i] if i < len(b) else 0) ^ 1 << r.randrange(8)])
            elif c == 2: del b[i:i + r.randrange(1, 64)]
            else: b[i:i] = b[i:i + r.randrange(1, 64)]
        return bytes(b)
    fichas = [m.span() for m in FICHA.finditer(b)]
    if not fichas: return b
    for a, z in sorted(r.sample(fichas, min(len(fichas), 1 << r.randrange(5))), reverse=True):
        c = r.randrange(5)
        if c < 2: nuevo = r.choice(RAROS)
        elif c == 2: nuevo = b[slice(*r.choice(fichas))]  # otra ficha del mismo fichero: suele tener el tipo que toca
        elif c == 3: nuevo = (b[a:z] + b' ') * r.choice((2, 50, 3000))
        else: nuevo = b''
        b = b[:a] + nuevo + b[z:]
    return b


def main():
    p = argparse.ArgumentParser(); p.add_argument('bin'); p.add_argument('--seg', type=float, default=60)
    p.add_argument('--semilla', type=int, default=1); p.add_argument('--par', type=int, default=4)
    p.add_argument('--guardar', default=os.path.expanduser('~/Projects/pdf-arena-ref/compartido.noindex/fuzz'))
    o = p.parse_args(); fs = corpus(); os.makedirs(o.guardar, exist_ok=True)
    if not fs: sys.exit('sin corpus')
    fitz.TOOLS.mupdf_display_errors(False)
    tmp = tempfile.mkdtemp(prefix='fuzz-'); vivos, n, malos, dibujadas, t0 = {}, 0, 0, 0, time.time()
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    while vivos or time.time() - t0 < o.seg:
        while len(vivos) < o.par and time.time() - t0 < o.seg:
            r = random.Random(f'{o.semilla}-{n}'); orig = r.choice(fs); f = f'{tmp}/{n}.pdf'
            open(f, 'wb').write(mutar(orig, r)); sal = open(f'{tmp}/{n}.txt', 'wb')
            q = subprocess.Popen([o.bin, f, '400', f'{tmp}/{n}', '1'], stdout=sal, stderr=sal, env={**os.environ, 'GRAIMITO_THREADS': '2'})
            vivos[q.pid] = (n, orig, time.time(), q); n += 1
        pid, est, uso = os.wait4(-1, os.WNOHANG)
        if pid:
            i, orig, t, q = vivos.pop(pid); q.returncode = est
            txt = open(f'{tmp}/{i}.txt', 'rb').read().decode('utf8', 'replace'); mb = uso.ru_maxrss / (1 << 20 if sys.platform == 'darwin' else 1 << 10)
            que = (f'señal {est & 127}' if est & 127 else 'pánico' if 'error interno' in txt or 'panicked' in txt
                   else f'{mb:.0f} MB' if mb > LIMITE_MB else '')
            dibujadas += '"pagina","n"' in txt and '"error"' not in txt
            if que:
                malos += 1; d = f'{o.guardar}/{o.semilla}-{i}.pdf'; shutil.copy(f'{tmp}/{i}.pdf', d)
                m = re.search(r'error interno[^"]*|panicked at[^\n]*', txt)
                print(f'{que:10} {time.time() - t:5.1f} s {os.path.basename(orig)[:30]:30} {d} {m.group(0)[:140] if m else ""}', flush=True)
            for g in glob.glob(f'{tmp}/{i}[._]*'): os.remove(g)
            continue
        for i, orig, t, q in vivos.values():
            if time.time() - t > LIMITE_S: q.send_signal(14)  # sale arriba como «señal 14»: espera
        time.sleep(.002)
    shutil.rmtree(tmp); print(f'{n} muestras de {len(fs)} PDF en {time.time() - t0:.0f} s: {dibujadas} dibujadas, {malos} malas')
    sys.exit(bool(malos))


if __name__ == '__main__':
    main()
