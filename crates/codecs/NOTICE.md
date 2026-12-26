Implementación propia de los códecs de imagen, escrita a partir de las normas.

- **ITU-T T.81 | ISO/IEC 10918-1** (JPEG): marcadores, Huffman, DCT secuencial y
  progresiva, aproximación sucesiva, tablas típicas del anexo K.
- **ITU-T T.4 y T.6**: códigos MH de carrera, modos bidimensionales y EOFB.
- **ITU-T T.88 | ISO/IEC 14492** (JBIG2): segmentos, plantillas, MQ-coder
  (tabla E.1) y tablas Huffman B.1–B.15.
- **ITU-T T.800 | ISO/IEC 15444-1** (JPEG 2000): cajas JP2, marcadores, paquetes,
  árboles de etiquetas, EBCOT, DWT 5/3 y 9/7, RCT e ICT.
- **ISO 32000-1 §7.4.6–7.4.9**: parámetros de DecodeParms (CCITT, DCT, JBIG2, JPX).
- JPEG: para dar las mismas muestras que libjpeg (lo que usan los demás lectores y
  con lo que se compara) se siguen cuatro decisiones suyas, tomadas de su
  documentación pública y de su comportamiento como caja negra, sin incorporar
  código: la IDCT entera de Loeffler, Ligtenberg y Moschytz (ICASSP 1989) con 13
  bits de fracción y 2 de guarda entre pasadas; el sobremuestreo triangular
  «fancy» de croma (h2v1, h2v2 y h1v2), con sus redondeos alternos y la repetición
  de la última muestra real en los bordes; la conversión YCbCr→RGB de JFIF en
  punto fijo de 16 bits; y que tres componentes llamados «R», «G» y «B», sin JFIF
  ni Adobe, no llevan transformación de color.
- JPEG, velocidad: dos ideas conocidas de stb_image (Sean Barrett, dominio público o
  MIT) y de libjpeg-turbo (licencia tipo BSD), escritas de nuevo sin mirar su código:
  una tabla que da de una vez el código de Huffman de un coeficiente AC y su valor
  cuando caben en el prefijo, y sacar la imagen ya reducida de la propia IDCT (su
  «scaled IDCT»; aquí, sumando las salidas de cada pasada antes de redondear). De
  libjpeg, como caja negra documentada, también qué hacer con una marca de reinicio
  que no es la que toca (una o dos por delante: se perdieron tramos; una o dos por
  detrás: se ignora).
- JPEG 2000: la reconstrucción en el punto medio del intervalo de cuantificación
  es la recomendada por T.800 (E.1.1.2, r = 1/2). Las tablas de contextos se
  derivan de las tablas D.1 a D.3. OpenJPEG (vía Pillow) y MuPDF solo se usan
  como cajas negras para comparar salidas.
- CCITT: aceptar fines de línea aunque /EndOfLine no los anuncie es la lectura
  tolerante que pide ISO 32000-1 (tabla 11) y la que hacen los lectores con los
  que se compara.
- `examples/reales.py` compara con Pillow (OpenJPEG, libjpeg-turbo, libtiff) y con
  MuPDF, llamados como programas; los PDF del corpus real (pdf.js, Apache 2.0) no
  se suben al repositorio.
- Los 111 flujos JBIG2 de las pruebas se leen de la copia local de la arena
  (SerenityOS, BSD de dos cláusulas); no se suben al repositorio.

No se incorpora código de otros decodificadores.
