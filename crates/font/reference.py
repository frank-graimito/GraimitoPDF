"""Oráculo de pruebas: emite los puntos nativos (incluidos los de control) y avances."""
from fontTools.ttLib import TTFont
from fontTools.pens.recordingPen import RecordingPen
import struct
import sys

font = TTFont(sys.argv[1])
order = font.getGlyphOrder()
glyf = font.get("glyf")
glyphs = font.getGlyphSet()
scale = 1000 / font["head"].unitsPerEm
write = sys.stdout.buffer.write
write(struct.pack(">I", len(order)))
for name in order:
    width = font["hmtx"][name][0] * scale
    if glyf is not None:
        pts, ends, flags = glyf[name].getCoordinates(glyf)
        write(struct.pack(">dII", width, len(pts), len(ends)))
        for (x, y), flag in zip(pts, flags):
            write(struct.pack(">ddB", x, y, flag & 1))
        for end in ends:
            write(struct.pack(">I", end + 1))
    else:
        pen = RecordingPen()
        glyphs[name].draw(pen)
        write(struct.pack(">dI", width, len(pen.value)))
        for op, points in pen.value:
            write(bytes([{"moveTo": 0, "lineTo": 1, "curveTo": 2, "closePath": 3}[op]]))
            for x, y in points:
                write(struct.pack(">dd", x * scale, y * scale))
