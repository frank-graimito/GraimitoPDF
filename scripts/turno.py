#!/usr/bin/env python3
"""Turno de máquina: evita que varios agentes compilen y midan a la vez en un Mac de 8 GB.

  scripts/turno.py [--medir] [--gb N] [--seg N] -- ORDEN...

Sin --medir ocupa una de las dos plazas (compilar, pruebas). Con --medir ocupa las dos: nadie más
trabaja mientras se cronometra. Corta la orden (y sus hijos) si pasa de --gb de memoria (3) o de --seg
segundos (1800, sin contar la espera). Devuelve el código de la orden; 124 por tiempo, 137 por memoria.
"""
import argparse, fcntl, os, signal, subprocess, sys, time

PLAZAS = [f'/tmp/graimito-turno-{i}.lock' for i in range(2)]


def coger(todas):
    fs = [open(p, 'a') for p in PLAZAS]
    puerta = open('/tmp/graimito-turno-puerta.lock', 'a')  # quien mide hace cola delante: no lo adelantan
    fcntl.flock(puerta, fcntl.LOCK_EX)
    if todas:
        for f in fs:
            fcntl.flock(f, fcntl.LOCK_EX)
        return fs
    while True:
        for f in fs:
            try:
                fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
                return [f]  # las demás se cierran al salir; la puerta, también
            except BlockingIOError:
                pass
        time.sleep(0.2)


def memoria(pgid):
    r = subprocess.run(['ps', '-axo', 'pgid=,rss='], capture_output=True, text=True).stdout
    return sum(int(k) for g, k in (l.split() for l in r.splitlines()) if int(g) == pgid) / 1048576


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--medir', action='store_true')
    p.add_argument('--gb', type=float, default=3)
    p.add_argument('--seg', type=float, default=1800)
    p.add_argument('orden', nargs=argparse.REMAINDER)
    a = p.parse_args()
    orden = a.orden[1:] if a.orden[:1] == ['--'] else a.orden
    if not orden:
        p.error('falta la orden')
    plazas = coger(a.medir)  # noqa: F841 (se suelta al acabar el proceso)
    # puerta.py mira GRAIMITO_TURNO para no volver a pedir los mismos cerrojos (si no, se bloquearía).
    env = dict(os.environ, PATH=os.path.expanduser('~/.cargo/bin') + ':' + os.environ.get('PATH', ''),
               GRAIMITO_TURNO='medir' if a.medir else '1')
    h = subprocess.Popen(orden, start_new_session=True, env=env)
    fin, motivo = time.monotonic() + a.seg, None
    try:
        while True:
            try:
                h.wait(0.5)
                break
            except subprocess.TimeoutExpired:
                motivo = 124 if time.monotonic() > fin else 137 if memoria(h.pid) > a.gb else None
                if motivo:
                    break
    except KeyboardInterrupt:
        motivo = 130
    if motivo:
        try:
            os.killpg(h.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        h.wait()
        print(f'turno: cortado ({"tiempo" if motivo == 124 else "memoria" if motivo == 137 else "interrumpido"})', file=sys.stderr)
        sys.exit(motivo)
    sys.exit(h.returncode if h.returncode >= 0 else 128 - h.returncode)


if __name__ == '__main__':
    main()
