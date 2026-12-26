#!/usr/bin/env python3
"""Genera cmyk.bin (9⁴ colores RGB de 8 bits) a partir de un perfil ICC de imprenta con tabla A2B0 `mft2` a Lab.

    python3 -I cmyk.py CGATS001Compat-v2-micro.icc cmyk.bin

Procedencia del perfil y cálculo: ../NOTICE.md. Hace falta numpy.
"""
import itertools
import struct
import sys

import numpy as np

N = 9
data = open(sys.argv[1], "rb").read()
tags = [struct.unpack_from(">4sII", data, 132 + 12 * i) for i in range(struct.unpack_from(">I", data, 128)[0])]
table = next(data[o : o + n] for name, o, n in tags if name == b"A2B0")
assert data[16:24] == b"CMYKLab " and table[:4] == b"mft2" and table[8:10] == b"\4\3", "perfil no previsto"
g, (n_in, n_out) = table[10], struct.unpack_from(">HH", table, 48)
u = np.frombuffer(table[52:], ">u2").astype(float)
curves, u = u[: 4 * n_in].reshape(4, n_in) / 65535, u[4 * n_in :]
grid, out = u[: g**4 * 3].reshape(g, g, g, g, 3) / 65535, u[g**4 * 3 :][: 3 * n_out].reshape(3, n_out)

# Curvas de entrada, rejilla multilineal y curvas de salida (ICC.1:2010, §10.8).
q = np.array(list(itertools.product(np.linspace(0, 1, N), repeat=4)))
x = np.stack([np.interp(q[:, k], np.linspace(0, 1, n_in), curves[k]) for k in range(4)], 1) * (g - 1)
i = np.minimum(x.astype(int), g - 2)
lab = 0
for corner in itertools.product((0, 1), repeat=4):
    w = np.where(np.array(corner) == 1, x - i, 1 - (x - i)).prod(1)
    lab = lab + w[:, None] * grid[tuple((i + corner).T)]
lab = np.stack([np.interp(lab[:, k], np.linspace(0, 1, n_out), out[k]) for k in range(3)], 1)

# Lab de 16 bits (v2) → XYZ relativo a D50 → sRGB lineal con Bradford → sRGB. Colorimétrico relativo: papel = blanco.
L, a, b = lab[:, 0] * 100 / 65280, lab[:, 1] / 256 - 128, lab[:, 2] / 256 - 128
f = np.stack([(L + 16) / 116 + a / 500, (L + 16) / 116, (L + 16) / 116 - b / 200], 1)
xyz = np.where(f > 6 / 29, f**3, 108 / 841 * (f - 4 / 29)) * [0.9642, 1, 0.8249]
m = np.array([[3.1338561, -1.6168667, -0.4906146], [-0.9787684, 1.9161415, 0.0334540], [0.0719453, -0.2289914, 1.4052427]])
rgb = np.clip(xyz @ m.T / (m @ [0.9642, 1, 0.8249]), 0, 1)
rgb = np.where(rgb <= 0.0031308, 12.92 * rgb, 1.055 * rgb ** (1 / 2.4) - 0.055)
open(sys.argv[2], "wb").write(np.round(255 * rgb).astype(np.uint8).tobytes())
