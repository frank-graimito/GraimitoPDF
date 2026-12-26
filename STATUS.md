# Estado de GraimitoPDF
- **Fecha**: 26-12-2026. Rama `main`.
- **Hito**: 3b (PDFs corrientes) y la revisión del código nuevo, cerrados: versión 0.1.2. Sin presentar en la arena.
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
- **Revisión del código nuevo**: cuatro rondas independientes, 36 hallazgos confirmados y 34 arreglados (`DECISIONS.md`, revisiones 4 a 7). Los otros
  dos son costes aceptados. **Se sabe y se queda**: una máscara que declara 10^9 × 10^9 hace perder la página; tres PDF maliciosos de las
  reproducciones pasan de 900 MB y otro tarda 14 s.
- **Mismo dibujo con cualquier número de hilos**: hasta la 0.1.1 no se cumplía en contenidos de más de 96 MB de cinta. Desde la 0.1.2 los diez
  gigantes que la llenan salen iguales byte a byte con 1, 2 y 8 hilos, y con contenidos al azar pensados para eso (cinco semillas) no falla ninguno.
- **Documentos que nadie ha mirado**: otros 600 PDF de la misma colección pública, con dos sorteos propios: 1.513 páginas bien de
  1.520 juzgables (H1st0ry, 1.510). Las siete son líneas de menos de un píxel, que PDFium, Poppler y PDFKit engordan y MuPDF y
  nosotros no. Medido el 25-12.
- **Otras semillas** (31337, 8675309, 27182818, 4242, 161803, 602214 y, con la 0.1.1, 137035): C 99/99, E 127/127 y P 320/320 en las siete. Se generan con `semilla.sh` y
  se miden con `GRAIMITO_ARENA`.
- **Comprobar**: `scripts/turno.py -- cargo test --workspace --profile fast` (357 pruebas) y `bench/puerta.py --autotest`.
- **Entrada hostil**: 111 PDF de fuentes maliciosas sin fallos (el peor, 2,1 s y error limpio); fuzz de la 0.1.1 con 2.776 PDF
  estropeados a partir de 1.693, sin pánicos, señales ni cuelgues (4.002 más con la 0.1.0); 456 imágenes estropeadas, iguales con 1, 3 y 8 hilos. Un PDF que pinta de
  verdad muchas letras de 900 puntos cuesta de 3 a 11 s: es trabajo, no un cuelgue.
- **Orden de las páginas**: 414 documentos y 2.525 páginas dan el mismo dibujo seguidas, al revés y sueltas.
- **Pruebas diferenciales** de la 0.1.1 contra la 0.1.0: unas 20.000 páginas al azar (letras, trazos, grupos, máscaras, muchos flujos), 1.140
  dibujos vectoriales y 160 imágenes, iguales byte a byte con 1 y 8 hilos.
- **Sanitizers** (26-12-2026, sobre la 0.1.1): AddressSanitizer con los 2.776 PDF estropeados, 80 imágenes y 111 PDF de fuentes maliciosas, sin
  errores; ThreadSanitizer con 135 PDF y 8 hilos solo avisa de los `OnceLock` de la biblioteca estándar, que va sin instrumentar (uno de los
  135 no acaba a tiempo).
- **Instalación**: `cargo install --git ... --locked` funciona con Rust 1.101.0 y con 1.100.1.
- **Portabilidad**: `cargo check --target x86_64-unknown-linux-gnu` pasa; no se ha ejecutado fuera de macOS.
- **Monstruos** (release, este Mac, semilla 714203; H1st0ry entre paréntesis). Pasan las 16 vistas:

  | | s | MB | dif |
  |---|---:|---:|---:|
  | Abismo | 0,49 (0,56) | 631 (648) | sin referencia |
  | Babel, portada | 0,58 (1,06) | 34 (75) | 0,361 (0,408) |
  | Babel, zoom | 0,56 (0,75) | 126 (605) | 0,261 (0,495) |
  | Cebolla | 0,71 (0,42) | 458 (210) | 0,051 (0,057) |
  | Enigma | 0,91 (1,34) | 100 (77) | 0,022 (0,049) |
  | Firmamento | 0,14 (0,09) | 29 (49) | 0,033 (0,050) |
  | Fractal | 0,23 (0,58) | 290 (460) | 0,185 (0,225) |
  | Gigapixel | 1,87 (6,1-6,5) | 174 (1.200-1.850) | 0,020 |
  | Guiones | 0,17 (0,03) | 96 (21) | 0,028 (0,045) |
  | Helipuerto | 0,88 (1,31) | 434 (310) | 0,040 (0,050) |
  | Infinito, portada | 0,32 | 358 | 0,146 |
  | Infinito, página al azar | 0,70 | 284 | 0,104 |
  | Infinito, página honda | 0,64 | 466 | 0,141 |
  | Malla | 1,72 (0,99) | 347 (746) | sin referencia |
  | Oráculo | 0,43 (0,14) | 28 (43) | 0,337 (0,367) |
  | Ovillo | 1,23 (1,11) | 506 (663) | 0,254 (0,401) |

  Las 16 suman 11,6 s y el máximo de memoria es el de Abismo: las metas internas (3 s y 500 MB) siguen sin cumplirse. La suma de `dif`
  de las 14 vistas con referencia es **1,98** (H1st0ry, 3,70 publicado): 0,18 puntos de nota.
- **Procedencia**: `NOTICE.md` y los de cada crate. Comparado por ventanas de 25 tokens con H1st0ry, el único motor leído, coincide el 1,2 %;
  los tramos largos mirados son tablas de las normas.
- **Próxima acción**: presentar la v0.1.2, pendiente del permiso del dueño. Su receta se ha probado con el `arena.py` de hoy: compila con el Rust de
  la arena, dibuja lo mismo byte a byte y pasa las 16 sesiones.
- **Sin hacer**: fuentes CMYK directas dentro de grupos.
