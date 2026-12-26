# Procedencia de gr-font

El lector y los intérpretes son propios. Referencias de formato: ISO 32000-1:2008, §9 y anexo D;
OpenType (Microsoft, tablas sfnt, cmap, head, hhea, hmtx, loca, glyf, maxp, post, fpgm, prep, cvt,
juego de instrucciones TrueType e Instructing TrueType Glyphs); Apple TrueType Reference Manual
(Instruction Set, Graphics State, Font Engine); Adobe Type 1
Font Format y notas técnicas Adobe 5014 (CMap), 5176 (CFF) y 5177 (Type 2). Equivalentes Unicode
de piezas de construcción de Symbol: bloques Mathematical Operators y Miscellaneous Technical.

## Programas de fuente incluidos sin modificar
Propuesta: Liberation Sans, Serif y Mono (regular, negrita, cursiva y negrita cursiva) para las
familias Helvetica, Times y Courier; Sans para Symbol, Noto Sans Symbols 2 para ZapfDingbats y
respaldo de signos con Symbols y Math. Las métricas de las catorce estándar son independientes.
Los 15 TTF ocupan **5.865.060 bytes** en el binario. Licencia íntegra común:
[SIL Open Font License 1.1](data/OFL.txt). Al distribuir el binario se deben adjuntar este aviso
y las licencias enlazadas. No se redistribuye ninguna fuente de macOS.
Si están instaladas, las catorce estándar se leen de Helvetica, Times, Courier, Symbol y Zapf
Dingbats del sistema, y sin ellas se usan las incluidas. El CJK sin incrustar sale de
Arial Unicode si está instalada; en otro caso no hay sustituta.

- Liberation Fonts 2.1.5, Debian `fonts-liberation2_2.1.5-1_all.deb` (4.359.164 bytes).
  Digitized data copyright (c) 2010 Google Corporation with Reserved Font Names Arimo, Tinos and
  Cousine. Copyright (c) 2012 Red Hat, Inc. with Reserved Font Name Liberation.
- Noto, Debian `fonts-noto-core_20201225-2_all.deb` (1.505.896 bytes).
  Noto Sans Symbols: Copyright 2016 Google LLC. All Rights Reserved.
  Noto Sans Symbols 2: Copyright 2017 Google Inc. All Rights Reserved.
  Noto Sans Math: Copyright 2018 Google LLC. All Rights Reserved.

## Tablas
- Adobe Glyph List, incluidos los nombres de Zapf Dingbats: [BSD de Adobe](data/AGL.txt).
  Repertorios post y CFF y datos AGL obtenidos con [fontTools 4.69.1, MIT](data/FontTools.txt).
  `names.bin` guarda el primer escalar por nombre; `encoding.bin`, índices de nombres.
- Codificaciones Standard, WinAnsi, MacRoman, MacExpert, Symbol, ZapfDingbats y PDFDoc, y
  anchos de las 14 estándar: datos de [ReportLab 4.4.4, BSD](data/ReportLab.txt), rueda de PyPI.
  `widths.bin` contiene pares de índice y ancho. No se incorpora código de ReportLab.
- CMaps de Adobe, [BSD de tres cláusulas](data/CMap.txt), directorios `cMap/Adobe-*` de la
  distribución de datos `poppler-data_0.4.12.orig.tar.gz` de Debian. Solo recursos Adobe;
  sin código de Poppler. `cjk.bin` (442.434 bytes de índices y espacios) y `pages.bin`
  (1.345.472 bytes, páginas deduplicadas de 32 CID o escalares). Los mapas verticales
  conservan `usecmap`. Los cinco ficheros binarios de tablas suman 1.917.197 bytes.

`data.py` contiene los orígenes, versiones y SHA-256 de los cuatro archivos descargados.
El intérprete TrueType se ha comparado con FreeType 2.13.2 (freetype-py, versión 35 del intérprete),
usado solo como programa: ni se ha leído su código ni se ha copiado nada. De esa comparación salen
las tolerancias que no están en las especificaciones (`hint.rs`).
Regeneración opcional desde la raíz: `scripts/turno.py -- ~/Projects/pdf-arena-ref/venv/bin/python crates/font/data.py`.
Cargo no descarga datos ni requiere Python. `reference.py` usa fontTools solo como oráculo
de pruebas con Noto Sans local, las sustitutas y fuentes de macOS.
