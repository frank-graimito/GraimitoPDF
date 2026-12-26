#!/usr/bin/env python3
"""Saca de un PDF la primera función de tipo 4 suelta: escribe SALIDA con una línea «Domain | Range» y el programa.

  python3 -I programa.py ENTRADA.pdf SALIDA.ps

Solo para medir: busca los flujos a mano, sin leer la tabla de objetos.
"""
import re
import sys
import zlib

data = open(sys.argv[1], 'rb').read()
for m in re.finditer(rb'\bobj\s*(<<(?:(?!endobj).)*?>>)\s*stream\r?\n', data, re.S):
    head = m[1]
    if not re.search(rb'/FunctionType\s*4\b', head):
        continue
    body = data[m.end():]
    code = zlib.decompressobj().decompress(body) if b'FlateDecode' in head else body[:body.index(b'endstream')]
    lists = [' '.join(re.search(rb'/' + k + rb'\s*\[([^]]*)\]', head)[1].decode().split()) for k in (b'Domain', b'Range')]
    open(sys.argv[2], 'wb').write(' | '.join(lists).encode() + b'\n' + code)
    break
else:
    sys.exit('no hay ninguna función de tipo 4')
