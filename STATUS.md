# Estado de GraimitoPDF
- **Medida oficial** (v0.1.3, 26-12-2026, M1 Pro de 32 GB, semilla 937559943): **99,57 %, primera de 45** (Teseo 99,01, H1st0ry 98,82, Darkline 98,35).
  R 16/16, C 99/99, E 142/142 y fuzzing 150/150, P 320/320, D 794/795 y 2.428/2.429, Interactividad y Fidelidad 99 %. Las 16 sesiones suman 10,2 s y la que
  más memoria pide es Abismo, 528 MB. Las dos páginas de D que faltan son `standard_fonts` y `7132432|2`.
- **Fecha**: 26-12-2026. Rama `main`.
- **Hito**: 3b (PDFs corrientes) y la revisión del código nuevo, cerrados: versión 0.1.3, que respecto a la 0.1.2 solo cambia pruebas. Presentada
  a la arena el 26-12-2026.
- **Funciona**: todo el dibujo de la norma que piden los corpus: color, sombreados, imágenes, transparencia, mosaicos, texto (con las
  instrucciones TrueType), anotaciones, capas y cifrado con contraseña vacía.
- **Corrección** (reglas de la arena en be03e08, semilla 714203): R 16/16, C 99/99, E 142/142, P 320/320, D 790/795 de pdf.js y
  2.425/2.429 de internet. De las nueve que faltan, en ocho los tres jueces de aquí no coinciden; la otra (`7132432|2`) es el grosor de una
  línea fina y se queda.
- **PDFs de internet** (`bench/internet.py`, 3 pasadas, este Mac, que aquí mide casi como el oficial: H1st0ry 0,780 y 0,786):

  | | pasar | abrir | ampliar | media |
  |---|---:|---:|---:|---:|
  | GraimitoPDF, punto de partida | 0,790 | 0,811 | 0,594 | 0,731 |
  | H1st0ry 0.1.5 | 0,860 | 0,826 | 0,653 | 0,780 |
  | GraimitoPDF, 25-12 | 0,953 | 0,949 | 0,807 | 0,903 |
  | Teseo (publicado, el mejor) | 0,946 | 0,958 | 0,889 | 0,931 |
  | GraimitoPDF 0.1.0 | 0,985 | 0,995 | 0,959 | 0,980 |
  | **GraimitoPDF 0.1.1** | **0,988** | **0,997** | **0,991** | **0,992** |

  La 0.1.2 va igual de rápida: 0,988 las dos en tres vueltas alternadas de una pasada.

  Lo que falta: en `ampliar`, `0760413|23` (9,2 ms; pide 8) y `7384872|1`; en `pasar`, `1359631|14`, `1811795|15` y `1811795|17`.
- **Latencias de los gigantes** (el otro 1/4 de la Interactividad): scroll 1,5 ms, salto 3,2, zoom 7,3 y gigante 437 ms, un 0,976
  (mediana de tres vueltas alternadas con la 0.1.0: 1,6, 3,2, 7,6 y 458). Los
  límites, en un M1 Pro, son 2, 10, 15 y 300 ms; H1st0ry mide allí un 15-20 % más en el scroll y un 35 % menos en el gigante.
  La 0.1.2 en tres vueltas alternadas con la 0.1.1, con la máquina más ocupada (medianas): 1,8 / 3,4 / 9,4 / 514 ms frente a 1,7 / 3,4 / 10,4 / 569.
- **Revisión del código nuevo**: cuatro rondas independientes, 36 hallazgos confirmados y 34 arreglados (`DECISIONS.md`, revisiones 4 a 7). Los otros
  dos son costes aceptados. **Se sabe y se queda**: una máscara que declara 10^9 × 10^9 hace perder la página; tres PDF maliciosos de las
  reproducciones pasan de 900 MB y otro tarda 14 s.
- **Mismo dibujo con cualquier número de hilos**: hasta la 0.1.1 no se cumplía en contenidos de más de 96 MB de cinta. Desde la 0.1.2 los diez
  gigantes que la llenan salen iguales byte a byte con 1, 2 y 8 hilos, y con contenidos al azar pensados para eso (cinco semillas) no falla ninguno.
- **Documentos que nadie ha mirado**: otros 600 PDF de la misma colección pública, con dos sorteos propios: 1.513 páginas bien de
  1.520 juzgables (H1st0ry, 1.510). Las siete son líneas de menos de un píxel, que PDFium, Poppler y PDFKit engordan y MuPDF y
  nosotros no. Medido el 25-12.
- **Otras semillas**: con la 0.1.2 y las reglas de hoy, 550127 da C 99/99, E 142/142 y P 320/320. Con versiones y reglas anteriores (E de 127), otras siete
  (31337, 8675309, 27182818, 4242, 161803, 602214 y 137035), también completas. Se generan con `semilla.sh` y se miden con `GRAIMITO_ARENA`.
- **Comprobar**: `scripts/turno.py -- cargo test --workspace --profile fast` (338 pruebas), las 23 de
  `cargo test -p gr-codecs -- --ignored` (con `GRAIMITO_PY`, un Python con Pillow) y `bench/puerta.py --autotest`.
- **Entrada hostil** (0.1.2): 111 PDF de fuentes maliciosas sin fallos (el peor, 1,7 s y error limpio); 2.680 PDF estropeados a partir de 1.707,
  sin pánicos, señales ni cuelgues; 504 imágenes estropeadas, iguales con 1, 3 y 8 hilos. Un PDF que pinta de verdad muchas letras de 900 puntos
  cuesta de 3 a 11 s: es trabajo, no un cuelgue.
- **Orden de las páginas**: 369 documentos y 2.236 páginas dan el mismo dibujo seguidas, al revés y sueltas.
- **Pruebas diferenciales** de la 0.1.2: 810 dibujos vectoriales y 120 imágenes iguales byte a byte antes y después del último arreglo.
- **Sanitizers** (26-12-2026, sobre la 0.1.2): AddressSanitizer con 1.931 PDF estropeados, 80 imágenes y 111 PDF de fuentes maliciosas, sin
  errores; ThreadSanitizer con 135 PDF y 8 hilos solo avisa de los `OnceLock` de la biblioteca estándar, que va sin instrumentar
  (uno de los 135 no acaba a tiempo).
- **Instalación**: `cargo install --git ... --locked` funciona con Rust 1.101.0 y con 1.100.1.
- **Portabilidad**: `cargo check --target x86_64-unknown-linux-gnu` pasa; no se ha ejecutado fuera de macOS.
- **Monstruos** (release, este Mac, semilla 714203; H1st0ry entre paréntesis). Pasan las 16 vistas:

  | | s | MB | dif |
  |---|---:|---:|---:|
  | Abismo | 0,49 (0,56) | 460 (648) | sin referencia |
  | Babel, portada | 0,54 (1,06) | 34 (75) | 0,361 (0,408) |
  | Babel, zoom | 0,56 (0,75) | 120 (605) | 0,261 (0,495) |
  | Cebolla | 0,58 (0,42) | 267 (210) | 0,051 (0,057) |
  | Enigma | 0,90 (1,34) | 82 (77) | 0,022 (0,049) |
  | Firmamento | 0,14 (0,09) | 31 (49) | 0,033 (0,050) |
  | Fractal | 0,23 (0,58) | 291 (460) | 0,185 (0,225) |
  | Gigapixel | 1,97 (6,1-6,5) | 126 (1.200-1.850) | 0,020 |
  | Guiones | 0,17 (0,03) | 96 (21) | 0,028 (0,045) |
  | Helipuerto | 0,90 (1,31) | 377 (310) | 0,040 (0,050) |
  | Infinito, portada | 0,33 | 292 | 0,146 |
  | Infinito, página al azar | 0,71 | 267 | 0,104 |
  | Infinito, página honda | 0,66 | 420 | 0,141 |
  | Malla | 1,75 (0,99) | 209 (746) | sin referencia |
  | Oráculo | 0,44 (0,14) | 28 (43) | 0,337 (0,367) |
  | Ovillo | 1,29 (1,11) | 370 (663) | 0,254 (0,401) |

  Las 16 suman 11,6 s y ninguna pasa de 465 MB (con el `arena.py medir` de la arena, 12,5 s): la meta interna de memoria (500 MB) se cumple y la de tiempo (3 s), no. La suma de `dif`
  de las 14 vistas con referencia es **1,98** (H1st0ry, 3,70 publicado): 0,18 puntos de nota.
- **Procedencia**: `NOTICE.md` y los de cada crate. Comparado por ventanas de 25 tokens con H1st0ry, el único motor leído, coincide el 1,2 %;
  los tramos largos mirados son tablas de las normas.
- **Próxima acción**: esperar la revisión y la medida oficial de la v0.1.3. Su receta se ha probado con el `arena.py` de hoy: compila con el Rust de
  la arena, dibuja lo mismo byte a byte y pasa las 16 sesiones.
- **Sin hacer**: fuentes CMYK directas dentro de grupos.
