# Estado de GraimitoPDF
- **Medida oficial** (v0.1.6, vuelta a medir el 30-12-2026 con las reglas nuevas, M1 Pro de 32 GB): **97,809 %**, segunda (emiPDF 1.2.0 97,918, Tizona 0.1.3
  97,790, ZigZagPdf 0.2.5 97,648, H1st0ry 0.1.13 97,205). Texto 175/177, Conformidad 235/239, Estabilidad 277/277, Corrientes 408/408, PDFs reales 99,856, Monstruos
  98,072 e Interactividad 99,880. Con las reglas del 28-12 era un 99,835 %.
- **Fecha**: 30-12-2026. Rama `main`.
- **Hito**: versión 0.1.7: las dos páginas de Texto y tres de las cuatro pruebas de Conformidad que faltaban, los grupos repetidos fundidos punto a punto y las tiras
  de imagen de menos de un píxel (`DECISIONS.md`, «0.1.7: las reglas del 30-12-2026»).
- **La 0.1.7, medida aquí** (M2 de 8 GB, casos de la arena en 3e543aaf, semilla 344430630): Texto 177/177, Conformidad 238/239, Estabilidad 277/277, Corrientes 408/408.
  Con otras dos semillas: 736113116 y 271828182, Texto, Conformidad y Estabilidad dan lo mismo. PDFs reales: las 3.216 páginas de siempre, bien, y 600 PDF al
  azar de la misma colección, 1.330 páginas de 1.330. Monstruos 98,9 (los `dif` suman 2,87 a 1000 px; la 0.1.6, 6,03
  aquí y 4,94 en la medida oficial). Interactividad, igual que la 0.1.6 en tres vueltas alternadas. Con la fórmula de la arena sale entre un 99,4 y un 99,6
- **Funciona**: todo el dibujo de la norma que piden los corpus: color, sombreados, imágenes, transparencia, mosaicos, texto (con las
  instrucciones TrueType), anotaciones, capas y cifrado con contraseña vacía.
- **Corrección** (reglas de la arena en 677daf0, semilla oficial 344430630): C 101/101, E 152/152, P 320/320 y D 3.216 de las 3.216 páginas que los
  jueces de aquí permiten juzgar (en otras ocho no coinciden tres). R 16/16 con la semilla 714203.
- **PDFs de internet** (`bench/internet.py`, 3 pasadas, este Mac, que aquí mide casi como el oficial: H1st0ry 0,780 y 0,786):

  | | pasar | abrir | ampliar | media |
  |---|---:|---:|---:|---:|
  | GraimitoPDF, punto de partida | 0,790 | 0,811 | 0,594 | 0,731 |
  | H1st0ry 0.1.5 | 0,860 | 0,826 | 0,653 | 0,780 |
  | GraimitoPDF, 25-12 | 0,953 | 0,949 | 0,807 | 0,903 |
  | Teseo (publicado, el mejor) | 0,946 | 0,958 | 0,889 | 0,931 |
  | GraimitoPDF 0.1.0 | 0,985 | 0,995 | 0,959 | 0,980 |
  | **GraimitoPDF 0.1.1** | **0,988** | **0,997** | **0,991** | **0,992** |

  La 0.1.6, con la fórmula de la arena y alternada con la 0.1.5 y Tizona 0.1.3 en la misma tanda: pasar 0,998 (0,975 y 0,997), abrir 1,000 (0,995 y
  0,995), ampliar 0,994 (0,983 y 0,991).

  Lo que falta: en `ampliar`, `0760413|23` (9,2 ms; pide 8) y `7384872|1`; en `pasar`, `1359631|14`, `1811795|15` y `1811795|17`.
- **Latencias de los gigantes** (el otro 1/4 de la Interactividad): scroll 1,5 ms, salto 3,2, zoom 7,3 y gigante 437 ms, un 0,976
  (mediana de tres vueltas alternadas con la 0.1.0: 1,6, 3,2, 7,6 y 458). Los
  límites, en un M1 Pro, son 2, 10, 15 y 300 ms; H1st0ry mide allí un 15-20 % más en el scroll y un 35 % menos en el gigante.
  La 0.1.4 en dos vueltas alternadas con la 0.1.3: 1,6 / 3,1 / 7,4 / 466 ms frente a 1,7 / 3,4 / 7,6 / 457.
- **Revisión del código nuevo**: cuatro rondas independientes hasta la 0.1.3, 36 hallazgos confirmados y 34 arreglados (`DECISIONS.md`, revisiones
  4 a 7), y para la 0.1.4 un ataque con 57 y otra revisión de cada arreglo. Para la 0.1.6, seis rondas
  y 48 hallazgos («Revisión de la 0.1.6»). **Se sabe y se queda**: una máscara que declara 10^9 × 10^9 hace perder
  la página.
- **Mismo dibujo con cualquier número de hilos**: hasta la 0.1.1 no se cumplía en contenidos de más de 96 MB de cinta. Desde la 0.1.2 los diez
  gigantes que la llenan salen iguales byte a byte con 1, 2 y 8 hilos, y con contenidos al azar pensados para eso (cinco semillas) no falla ninguno.
- **Documentos que nadie ha mirado**: otros 600 PDF de la misma colección pública, con dos sorteos propios: 1.513 páginas bien de
  1.520 juzgables (H1st0ry, 1.510). Las siete son líneas de menos de un píxel, que PDFium, Poppler y PDFKit engordan y MuPDF y
  nosotros no. Medido el 25-12.
- **Otras semillas**: con las reglas de hoy, 730291 (0.1.4) y 550127 (0.1.2) dan C 99/99, E 142/142 y P 320/320. Con versiones y reglas anteriores (E de 127), otras siete
  (31337, 8675309, 27182818, 4242, 161803, 602214 y 137035), también completas. Se generan con `semilla.sh` y se miden con `GRAIMITO_ARENA`.
- **Comprobar**: `scripts/turno.py -- cargo test --workspace --profile fast` (453 pruebas), las 26 de
  `cargo test -p gr-codecs -- --ignored` (con `GRAIMITO_PY`, un Python con Pillow) y `bench/puerta.py --autotest`.
- **Entrada hostil** (0.1.7): 645 PDF de ataque, ninguno en señal; el peor tarda 22,5 s y dos paran por memoria (4,1 GB), como antes. De 2.112 estropeados al azar, y al menos
  otros 1.888 hechos contra el código nuevo, ninguno se cae. **Se sabe y se queda**: uno (`DeviceN` con números estropeados) gasta 30 s sin que el presupuesto lo
  cuente y acaba con el error limpio de tiempo; la 0.1.6 hace lo mismo.
- **Entrada hostil** (0.1.6): los mismos 637 PDF, ninguno en señal; los dos que pasan de 30 s con la máquina ocupada dan a solas el mismo error y en
  el mismo tiempo que la 0.1.5. De los 155 casos que dejaron las revisiones de la 0.1.6 no se pierde ninguno y tres se dibujan por primera vez. **Con la 0.1.4**: de los 637 PDF que dejaron los ataques, 392 se dibujan y 245 dan un error limpio; ninguno acaba en señal. Repetidos a solas
  los 26 más caros, el más lento tarda 23 s y dos llegan a la red de seguridad, los dos por memoria (4,1 GB). Con la máquina ocupada otros ocho
  pasan de 30 s y los corta el reloj. De 1.578 PDF estropeados al azar, ninguno se cuelga ni se cae.
- **Orden de las páginas**: 414 documentos y 2.525 páginas dan el mismo dibujo seguidas, al revés y sueltas (0.1.4).
- **Pruebas diferenciales** de la 0.1.4 con la 0.1.3: 3.456 PDF, 690 dibujos vectoriales y 120 imágenes al azar iguales byte a byte. Solo cambia
  `funciones_abanico`, un PDF hostil que antes daba error y ahora se dibuja.
- **Sanitizers** (27-12-2026, sobre la 0.1.4): AddressSanitizer con 1.336 PDF estropeados, 120 imágenes y las fuentes maliciosas, sin errores;
  ThreadSanitizer con 135 PDF y 8 hilos solo avisa de los `OnceLock` de la biblioteca estándar, que va sin instrumentar.
- **Instalación**: `cargo install --git ... --locked` funciona con Rust 1.101.0 y con 1.100.1.
- **Portabilidad**: `cargo check --target x86_64-unknown-linux-gnu` pasa; no se ha ejecutado fuera de macOS.
- **Monstruos** (medidos con la 0.1.4, release, este Mac, semilla 714203; H1st0ry entre paréntesis). La 0.1.5 tarda y ocupa lo mismo; la 0.1.6,
  salvo el Ovillo (3,97 s, dif 0,156), el Gigapixel (2,37 s) y el Abismo (0,43 s, 443 MB). Pasan las 16 vistas:

  | | s | MB | dif |
  |---|---:|---:|---:|
  | Abismo | 0,49 (0,56) | 455 (648) | sin referencia |
  | Babel, portada | 0,56 (1,06) | 33 (75) | 0,361 (0,408) |
  | Babel, zoom | 0,55 (0,75) | 117 (605) | 0,261 (0,495) |
  | Cebolla | 0,61 (0,42) | 274 (210) | 0,051 (0,057) |
  | Enigma | 0,90 (1,34) | 82 (77) | 0,022 (0,049) |
  | Firmamento | 0,13 (0,09) | 31 (49) | 0,033 (0,050) |
  | Fractal | 0,24 (0,58) | 295 (460) | 0,185 (0,225) |
  | Gigapixel | 1,90 (6,1-6,5) | 127 (1.200-1.850) | 0,020 |
  | Guiones | 0,20 (0,03) | 97 (21) | 0,028 (0,045) |
  | Helipuerto | 0,90 (1,31) | 392 (310) | 0,040 (0,050) |
  | Infinito, portada | 0,33 | 284 | 0,146 |
  | Infinito, página al azar | 0,68 | 255 | 0,104 |
  | Infinito, página honda | 0,64 | 401 | 0,141 |
  | Malla | 1,76 (0,99) | 209 (746) | sin referencia |
  | Oráculo | 0,46 (0,14) | 29 (43) | 0,337 (0,367) |
  | Ovillo | 1,25 (1,11) | 360 (663) | 0,254 (0,401) |

  Las 16 suman 11,6 s (la 0.1.3, 13,1 en la misma tanda) y ninguna pasa de 460 MB: la meta interna de memoria (500 MB) se cumple y la de tiempo (3 s), no. La suma de `dif`
  de las 14 vistas con referencia es **1,98** (H1st0ry, 3,70 publicado): 0,18 puntos de nota.
- **Procedencia**: `NOTICE.md` y los de cada crate. Comparado por ventanas de 25 tokens con H1st0ry, el único motor leído, coincide el 1,2 %;
  los tramos largos mirados son tablas de las normas.
- **Próxima acción**: lo que diga la medida oficial de la 0.1.7. Cobrar el `DeviceN` que gasta 30 s. Quedan `type3_modo` (se falla a propósito) y el parecido del Fractal, el Infinito, Babel y el Ovillo.
  Las ramas de velocidad que se empezaron para la 0.1.7 no puntúan con las reglas nuevas y no se integran.
- **Sin hacer**: fundir por tintas los grupos DeviceCMYK; van en RGB («0.1.8» en `DECISIONS.md`).
