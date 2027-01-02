# Procedencia

GraimitoPDF es código propio. Aquí se apunta toda idea, tabla o dato tomado de otros.

- **PDF Arena** (MIT): el protocolo del adaptador y el banco de pruebas. La resolución de las texturas de formularios repetidos
  (4 muestras por píxel, potencia de dos) coincide con la de su cálculo de respuestas.
  Las notas de Oráculo de otros lectores que cita `DECISIONS.md` salen de sus resultados públicos (`medir/resultados.jsonl` y `docs/datos.js`, 3377830).
- **H1st0ry PDF** (MIT o Apache-2.0): leído como referencia de arquitectura; sin código copiado. Ideas: composición por
  bandas y repetición a 4 × 4 cuando coinciden muchos bordes. De su inflado en paralelo se leyeron las cabeceras (qué reparte y cómo) para comparar.
- **RFC 1950, 1951 y 7932** (IETF): formatos zlib, DEFLATE y Brotli, con el diccionario y las tablas normativas de Brotli.
  Detalle y sumas de control en `crates/filters/NOTICE.md`.
- **ISO 32000-1:2008, §§ 11.3–11.6** (Adobe, edición de libre descarga): fórmulas de fusión, grupos y máscaras. Detalle en
  `crates/comp/NOTICE.md`.
- **PDF Arena** (MIT), otra vez: la idea de medir los paths masivos con sublíneas en las dos direcciones y ponderarlas por su
  varianza. Implementación propia en `crates/raster/src/dense.rs`.
- **Fuentes y tablas de texto** (`crates/font`): Liberation 2.1.5 y Noto (SIL OFL 1.1), Adobe Glyph List y CMaps de Adobe
  (BSD), datos de fontTools (MIT) y ReportLab (BSD). Autores, versiones y licencias íntegras en `crates/font/NOTICE.md` y
  `crates/font/data/*.txt`; van con el binario.
- **Color** (`crates/paint`): perfiles ICC.1:2010, sRGB, Bradford y una tabla CMYK calculada de un perfil SWOP con licencia CC0
  (saucecontrol/Compact-ICC-Profiles). Detalle en `crates/paint/NOTICE.md`.
- **stb_image** (Sean Barrett, dominio público o MIT): la forma sin valores absolutos del predictor Paeth, que compara `3c − a − b`
  con el menor y el mayor de `a` y `b`. Escrita de nuevo en `crates/filters/src/predictor_neon.rs`.
- **simdjson** (Geoff Langdale y Daniel Lemire, «Parsing Gigabytes of JSON per Second»): la idea de clasificar el texto en mapas
  de un bit por byte y buscar en ellos antes de leer nada. Implementación propia en `crates/render/src/marks.rs`.

- **Huffman en paralelo por autosincronización** (Klein y Wiseman, «Parallel Huffman Decoding with Applications to JPEG Files»,
  2003): la idea de empezar a leer un JPEG por varios sitios. Implementación propia en `crates/codecs/src/dct.rs`.
- **Retículas de rango uno** (Korobov; método de dominio público): el reparto de los puntos con que se reduce una imagen
  girada. El tamaño y el salto, 29 y 12, salen de un barrido propio.
- **OpenJPEG** (BSD-2): el dato de que no admite más de 32 cambios de progresión (POC) por tesela, para elegir nuestro tope de
  64. Sin código suyo.
- **PDF Arena** (MIT), `medir/referencia.py`: la idea de mirar los mosaicos anidados en 16 × 16 puntos por píxel, con el color medio de la celda
  cuando ya no se distingue. Implementación propia en `crates/render/src/dots.rs`.
- **PDF Arena** (MIT), `medir/referencia.py`: la idea de fundir los grupos punto a punto y promediar solo al final. Que otros lectores ya lo hacían se supo por el
  texto de las PR de Nova y Fiuu-Boom; no se ha leído su código. Implementación propia en `crates/render/src/nested.rs` y `texture.rs`.
- **PDF Arena** (MIT), `medir/conforme_fallos.py` y el texto público de las PR 203 a 241: qué partes de la norma suelen fallar en otros lectores, para
  escribir pruebas propias de las mismas clases. No se ha leído el código de esos lectores.
