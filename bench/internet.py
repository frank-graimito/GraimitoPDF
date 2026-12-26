#!/usr/bin/env python3
"""Los PDFs de internet de la arena (medir/internet.py): 2.432 páginas de PDFs reales y 3/4 de Interactividad, con las
funciones y la fórmula oficiales. El corpus y los jueces viven en la copia de la arena (GRAIMITO_ARENA2).

  internet.py jueces                          dibuja lo juzgable con los cuatro jueces (una vez)
  internet.py medir NOMBRE BIN [--solo acierto|reloj] [--veces N] [--filtro REGEX]   REGEX sobre «prueba|documento»
  internet.py ver NOMBRE [NOMBRE2] [--peores N]   notas, páginas mal y dónde se pierde más, frente a otro

`reloj` se lanza con `scripts/turno.py --medir`. Los ms del maduro son los del M1 Pro oficial, así que la nota de aquí solo
se compara con la de otro lector medido aquí.
"""
import argparse, collections, json, os, re, sys, time
ARENA = os.environ.get('GRAIMITO_ARENA2') or os.path.expanduser('~/Projects/pdf-arena-ref/arena2')
SALIDA = os.path.expanduser('~/Projects/pdf-arena-ref/compartido.noindex/internet')
sys.path[:0] = [os.path.join(ARENA, 'medir'), ARENA]
import arena, internet, reales  # noqa: E402

C = internet.corpus()
internet.A_LA_VEZ = 3      # procesos a la vez al comprobar el acierto: este Mac tiene 8 GB


def con(ruta):
    ruta = os.path.abspath(ruta)
    if not os.path.exists(ruta):
        raise SystemExit(f'no existe {ruta}')
    arena.comando = lambda _l, fich, pre, pags: [ruta, fich, str(arena.LADO), pre, *map(str, pags)]


def jueces(a):
    for j in a.cuales or reales.JUECES:
        t = time.time()
        con(os.path.join(arena.BIN, j))
        if not os.path.exists(os.path.join(internet.BLOQUES, j + '-acierto.npz')):
            internet._guardar(j + '-acierto', {q: b for q, (_, b) in internet.acierto(j, C['juzgadas']).items() if b is not None})
        if not os.path.exists(os.path.join(internet.BLOQUES, j + '-ampliar.npz')):
            _, dib, _ = internet.reloj(j, C['sesiones'], 1)
            for p, d in dib.items():
                internet._guardar(f'{j}-{p}', d)
        print(f'{j} {time.time() - t:.0f} s', flush=True)


def medir(a):
    con(a.bin)
    if a.filtro:        # solo parte: vale para comparar dos binarios, no como nota
        dentro = lambda p, i: re.search(a.filtro, f'{p}|{i}')
        C['juzgadas'] = {i: k for i, k in C['juzgadas'].items() if dentro('acierto', i)}
        C['sesiones'] = {p: [s for s in ss if dentro(p, s[0])] for p, ss in C['sesiones'].items()}
    os.makedirs(SALIDA, exist_ok=True)
    f = f'{SALIDA}/{a.nombre}.json'
    r = json.load(open(f)) if os.path.exists(f) else {}
    if a.solo != 'reloj':
        j, cuenta, fallos = internet._jueces('acierto'), collections.Counter(), {}
        for q, (clase, dib) in internet.acierto('lector', C['juzgadas']).items():
            v = reales.juzgar('lector', q, clase, dib, j)
            cuenta[v or 'sin trío'] += 1
            if v not in ('bien', None):
                fallos[q] = v
        r.update(cuenta=cuenta, fallos=fallos)
    if a.solo != 'acierto':
        ms, dib, _ = internet.reloj('lector', C['sesiones'], a.veces)
        r.update(ms=ms, mal={})
        for p in internet.PRUEBAS:
            j = internet._jueces(p)
            r['mal'][p] = {q: v for q in C['velocidad'][p]
                           if (v := reales.juzgar('lector', q, None, dib[p].get(q), j)) not in ('bien', None)}
    json.dump(r, open(f, 'w'))
    a.otro, a.peores = None, 0
    ver(a)


def ver(a):
    r = json.load(open(f'{SALIDA}/{a.nombre}.json'))
    o = json.load(open(f'{SALIDA}/{a.otro}.json')) if a.otro else None
    if 'cuenta' in r:
        print('acierto', r['cuenta'], ' '.join(f'{q}:{v}' for q, v in r['fallos'].items())[:1500])
    if 'ms' not in r:
        return
    for p, v in C['velocidad'].items():     # lo que se midió, y con lo que también tiene el otro
        C['velocidad'][p] = {q: m for q, m in v.items() if q in r['ms'].get(p, {}) and (not o or q in o['ms'].get(p, {}))}
    n = internet.puntuar(r, C)
    if o:
        n2 = internet.puntuar(o, C)
        print(a.otro.ljust(9), '  '.join('%s %.3f (%s/%s ms)' % (p, x['nota'], x['mediana'], x['p90']) for p, x in n2.items()),
              ' suma ms', {p: [round(sum(x['ms'][p][q] for q in v)) for x in (r, o)] for p, v in C['velocidad'].items()})
    print('internet %.4f ' % (sum(x['nota'] for x in n.values()) / 3), '  '.join(
        '%s %.3f (%s/%s ms, %d mal)' % (p, x['nota'], x['mediana'], x['p90'], x['mal']) for p, x in n.items()))
    for p in internet.PRUEBAS if a.peores else ():
        v = C['velocidad'][p]
        ns = sorted((0.0 if q in r['mal'][p] or q not in r['ms'][p] else internet.nota_pagina(r['ms'][p][q], m), q) for q, m in v.items())
        print(p, 'mal:', r['mal'][p])
        for k, q in ns[:a.peores]:
            print('  %-12s nota %.2f  %7.1f ms  maduro %.1f%s' % (q, k, r['ms'][p].get(q, -1), v[q], '  otro %.1f' % o['ms'][p].get(q, -1) if o else ''))


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    s = ap.add_subparsers(dest='orden', required=True)
    j = s.add_parser('jueces'); j.set_defaults(fn=jueces); j.add_argument('cuales', nargs='*')
    m = s.add_parser('medir'); m.set_defaults(fn=medir)
    m.add_argument('nombre'); m.add_argument('bin'); m.add_argument('--solo', choices=['acierto', 'reloj']); m.add_argument('--veces', type=int, default=3); m.add_argument('--filtro')
    v = s.add_parser('ver'); v.set_defaults(fn=ver)
    v.add_argument('nombre'); v.add_argument('otro', nargs='?'); v.add_argument('--peores', type=int, default=10)
    a = ap.parse_args()
    a.fn(a)


if __name__ == '__main__':
    main()
