# Decisiones

| Fecha | Decisión | Por qué | Se revisaría si |
|---|---|---|---|
| 25-12-2026 | Motor propio en Rust estable, un binario, sin motores ajenos | Corrección y aguante cuentan más que el ns; el líder demuestra que basta con CPU y SIMD | un módulo no llega y hay una pieza permisiva que sí |
| 25-12-2026 | Corrección total antes que fidelidad | Un caso de C, E o P vale 0,16-0,20 puntos; toda la ventaja de fidelidad sobre el líder, ~0,13 | — |
| 25-12-2026 | Sin GPU ni JIT en la primera versión | Las 16 sesiones solo puntúan si pasan, no por tiempo | una latencia de interactividad no llega |
| 25-12-2026 | Componer a k = 1, 2 o 4 y promediar | Las respuestas son medias de muestras ya compuestas; componer coberturas en serie deja costuras | la cobertura por muestras sale más barata |
| 25-12-2026 | No reasociar productos para acercarse a la respuesta del Oráculo | El PDF manda; la diferencia es ruido de redondeo entre dos órdenes de multiplicar | la arena alinea su referencia |
| 25-12-2026 | Licencia MIT o Apache-2.0 | La arena exige MIT para lo que vive en su repo; es la del líder y permite recibir aportaciones | lo pide el dueño |
| 25-12-2026 | Tiempos siempre relativos a H1st0ry medido en la misma máquina | Este Mac es un M2 Air de 8 GB sin ventilador; la arena mide en un M1 Pro de 32 GB | hay acceso a un M1 Pro |

## Funciones PDF: se queda la versión de Claude Opus 5.6 (25-12-2026)
Dos modelos hicieron el mismo encargo por separado. Medianas de cinco pasadas a 8 hilos, compilar y evaluar 1008 × 1008, dadas
por cada autor con su propio banco:

| | Opus 5.6 | gpt-6.3-astra (Cursor) |
|---|---:|---:|
| Oráculo | 0,135 s | 0,724 s |
| Firmamento | 0,079 s | 0,240 s |
| Enigma | 0,698 s | 2,032 s |
| Diferencias entre compilado e intérprete | 0 de 100.000 programas | 0 de 100.000 programas |
| Líneas de motor | 2.992 | 1.730 |
| Tiempo hasta entregar | unas 3 h | menos de 1 h |

El coordinador enfrentó además un intérprete con el otro: 40.000 programas al azar y 800 puntos de cada PDF. En los tres PDF
coinciden (< 1e-12). En los programas, las diferencias revisadas son senos de miles de millones de grados, donde acierta Opus
(reduce en grados antes de pasar a radianes), y resultados indefinidos o pilas con valores de más, donde la otra da error y la
de Opus un valor. Para dibujar conviene lo segundo: un píxel malo no puede dejar sin pintar el resto.

## Contenidos gigantes: qué se probó (25-12-2026)

Release, este Mac, 1.008 px, mediana de 3 vueltas alternadas con H1st0ry; `dif` es la de `bench/puerta.py --ejes R`.

| | Antes | Ahora | H1st0ry |
|---|---:|---:|---:|
| Abismo | límite, luego 14 s | 0,69 s, 800 MB; luego 0,44 s, 615 MB | 0,44 s, 669 MB |
| Helipuerto | límite, luego 9 s | 0,93 s, 413 MB, dif 0,044 | 1,31 s, 310 MB, dif 0,050 |
| Cebolla | 4,88 s, 317 MB, dif 1,449 | 0,58 s, 345 MB, dif 0,051 | 0,42 s, 210 MB, dif 0,057 |
| Ovillo | 2,91 s, 461 MB, dif 0,176 | 1,35 s, 454 MB, dif 0,257 | 1,11 s, 663 MB, dif 0,401 |

- **Ovillo, 8 sublíneas y no 32** en las bandas con más de 4 M de cruces: la mitad de tiempo por 0,08 niveles.
- **Cebolla, aplanado a 0,01 px**: a 0,03 la dif sube a 0,085.
- **Sin efecto o peor, y retirado**: bandas de 32 filas, tablas de Huffman de 11 a 13 bits, trozos inflados de menos de 1,5 MB y
  descartar por bloques las aristas lejanas de la cebolla (7 %).
- **Abismo, segunda vuelta**: de 0,684 a 0,439 s (H1st0ry 0,443), mediana de 9 vueltas alternadas en caliente; por la puerta, de
  0,89 a 0,42. CPU, en ms por dibujo (`sample`, 5 vueltas), antes y ahora: inflar, buscar bloques, marcas y Adler 852 y 757; buscar
  operadores y números 897 y 699; figuras y letras de menos de un píxel 396 y 335; trazos finísimos 436 y 242; relleno y trazo
  general 188 y 76; componer 82 y 33; `malloc` y copias 239 y 158; resto 69 y 124. H1st0ry gasta 1,8 s y nosotros 2,7.
- **Abismo, sin ganancia y retirado**: leer los números de 8 en 8 bytes con aritmética de enteros (lo caro era buscar el operador), trozos
  inflados de 0,75 MB (peor) o 1,5 MB (igual) en vez de 3, y 10 o 12 memorias en vez de 16.
- **`GRAIMITO_EPOCH=2000` no sirve en Abismo**: pasa del límite de trabajo, también antes de estos cambios. Se comprueba con ficheros pequeños.

## Formularios y mosaicos anidados: qué se queda y qué no (25-12-2026)

`dif` a 1.008 px; entre paréntesis, con la semilla 4242 (solo se generaron fractal y babel).

| | Antes | Ahora | Suelo sin copiar la referencia |
|---|---:|---:|---|
| Fractal | 0,197 (0,202) | 0,191 (0,186) | este: ver el contorno, abajo |
| Infinito, portada / azar / honda | 0,178 / 0,127 / 0,168 | 0,156 / 0,111 / 0,149 | este, por lo mismo |
| Babel, portada | 0,378 (0,308) | 0,378 (0,297) | este: en el patrón, 0,281 frente a 0,287 de un cálculo exacto |
| Babel, zoom | 0,326 (0,322) | 0,280 (0,275) | unos 0,27: en el patrón, 0,206 frente a 0,196 |

- **Hojas integradas a 4 × 4 por muestra.** Un formulario que no invoca a otros no tiene fusiones no lineales entre sus órdenes: su
  textura es una integral y afinarla converge. Con 8 × 8 no cambia nada.
- **Textura sin redondear a potencia de dos si se usa una vez y sin giro.** Redondear solo sirve para compartirla.
- **Casillas pegadas con bordes a medio píxel** (`tile.rs`, `joined`): dejaban ver el fondo, hasta 106 niveles.
- **No sirve en Babel**: 32 muestras por píxel en vez de 16, ni 4 en vez de 2 dentro de otra textura.
- **El contorno del Fractal se queda en la unión exacta.** La referencia lo calcula como longitud por grosor y cuenta dos veces
  donde el trazo se pisa: alfa media 0,01669 frente a 0,01527. Copiarlo (la suma de tinta de `hair.rs` para todo trazo fino)
  bajaría Fractal a 0,068 e Infinito a 0,077 / 0,074 / 0,081, unos 0,3 niveles en total, pero la norma pide la unión: sería
  ajustarse al corrector. `hair.rs` sigue siendo una aproximación por coste, desde 4.096 segmentos.

## Lienzo en PDFs corrientes: qué se queda y qué no (25-12-2026)

Release, este Mac, proceso nuevo por página, mínimo de varias vueltas alternadas.

- **Bandas de 2 MB de lienzo** en vez de 4: un 4-5 % menos a 4000 px. El repaso de bordes coincidentes marca píxeles según dónde corte la
  banda, así que en unas 10 páginas cambian como mucho 15 valores de 34 millones respecto a antes. Con 1, 4 y 8 hilos sale lo mismo.
- **Trazos encadenados** (`stroke.rs`): un trazo sale como un contorno por lado y no como una pieza por tramo. El área es la misma.
- **Texto ilegible con relleno y trazo** (`2 Tr`): desde 16.384 letras se pinta por lotes y el trazo se estima como longitud por grosor.
  Es una aproximación, solo para letras de menos de un píxel. 1,4 millones de letras: de 19,5 a 1,5 s.
- **La salida se reserva sin inicializar.** `vec![0; n]` no sale gratis: `calloc` reaprovecha bloques ya usados y los limpia en serie,
  2,1 ms de los 19 de una página de texto a 4000 px.
- **Relleno por contornos** (`fill.rs`, `apart`): solo entre 128 y 65.536 aristas; sin el tope el Ovillo pasaba de 480 a 700 MB. Un
  contorno que sigue a la derecha del área pierde allí sus aristas, y hay que alargar su caja: sin eso, lo que rodea desaparecía.
- **Texturas de mosaico a 8 muestras por píxel en vez de 16, retirado**: ninguna página de internet lo nota y Babel empeora (la `dif`
  de la portada de 0,361 a 0,376 y la del zoom de 0,261 a 0,291).
- **Sin efecto o peor, y retirado**: bloques de 16 o 32 píxeles en vez de 64, buscar más cruces por tira (48, 128 o 400 en vez de 16) y
  capas nuevas en cada banda.

## Ampliar a 4000 px: qué se queda y qué no (26-12-2026)

Release, este Mac, proceso nuevo por página, mediana de 15. `ampliar` pasa de 0,807 a 0,883 sin cambiar un byte de sus 60 páginas.

- **Presupuesto de una página de texto** (3.446 letras, 19,7 ms): interpretar 1,4 ms y preparar 0,9, en serie; bandas 17 ms de reloj
  con 8 hilos. Una página en blanco son 2,9 ms, casi todo fallos de página de los 36 MB de salida, que no escalan con hilos (2,95 ms
  con uno, 2,7 con ocho). Los cuatro núcleos lentos aportan poco: 14,6 ms con 4 hilos, 12 con 8.
- **Letras aplanadas una vez** (`flat.rs`): 19,7 -> 14,6 ms. El contorno trasladado difiere del transformado en ~1e-13 px.
- **Figuras solas, directas al RGB**, y el papel con `memset`: 14,6 -> 12,2 ms. Sin capa en coma flotante ni apunte de bordes.
- **Tramos llenos y opacos como tres bytes**: 12,2 -> 10,3 ms.
- **Sin efecto, y retirado**: poner el papel con un hilo aparte mientras se interpreta (12,0 -> 12,5 ms: quien interpreta acaba antes
  y espera).
- **6152984|1, la pluma que retrocede** (155 -> 93 ms; meta 70, 50 da la nota máxima): letras con relleno y trazo de 1,6 px, 778
  trazos, todos distintos como orden. En cada curva más cerrada que el radio de la pluma (unas 90 por letra) `Run::push` cerraba el
  contorno y soltaba dos triángulos y un polígono sin área: el trazo de una letra eran 284 polígonos, 180 de ellos triángulos de
  0,09 px², y casi cada arista tocaba a otra. Ahora el contorno sigue por el centro de giro y el abanico interior de la racha sale
  una vez. Mismas vueltas en cada punto: las 60 páginas de `ampliar` salen idénticas byte a byte, y los monstruos igual (R 16/16,
  11,44 s los dos; ovillo 1,29 -> 1,26 s). Con un hilo, 793 -> 454 ms. Nota de la página, 0,63 -> 0,80; `ampliar`, 0,92 -> 0,94.
- **Probado y no entregado: barrido con lista activa** (`sweep`: solo compara vecinas en `x`, corta en cruces y roces y saca las
  vueltas de la vecina izquierda; 240 líneas en `exact.rs`). Resuelve bien todos los grupos de la página (2.531 de 2.531, y 1.132 de
  1.200 figuras al azar contra `Exact::band`; el resto por tope de trabajo), pero cuesta lo mismo que las bandas: con el contorno
  viejo, 211 ms frente a 157 (1,35 M de aristas se hacían 3,0 M de trozos); con el nuevo, 88 frente a 93 (unos 190 ns por arista, la
  mitad de la CPU). No compensa el código. El ejemplo de «350 aristas con 7 cruces» era la letra más simple: lo normal eran
  cientos de roces por letra, y venían del contorno, no de la forma de comparar.
- **Lo que queda en 6152984|1**: tras el arreglo `settle` sigue rechazando casi todos los trazos (2.432 grupos, 1,05 M de aristas)
  por cruces de verdad: unas 20 uniones por letra entre tramos curvos cortos, donde el borde interior pasa por el eje porque los
  bordes no se cortan en su primera mitad, y unos 18 abanicos que asoman. `Exact::strip` es el 27 % de la CPU, ordenar aristas el
  10 % y `cover` el 14 %. Sin los trazos la página son 26 ms. La palanca que falta es compartir el trazo resuelto entre letras
  iguales, como `How::Flat` con el relleno (los rellenos se repiten 2,3 veces; cuenta estimada, 60-65 ms). Hace falta: que
  `text.rs` deje junto a la orden del trazo la letra (`Arc`) y su matriz, porque hoy cada trazo lleva su trazado ya colocado; que
  `Flat::new` admita contornos que se cruzan (ahí sí serviría `sweep`, una vez por letra distinta); y que los tres sitios que
  rehacen el relleno de una `How::Flat` cortada por el área (`tape.rs`, `onion.rs`, `samples.rs`) rehagan el contorno del trazo.

## El trazo de una letra, una vez (26-12-2026)

Este Mac, alternando con main, proceso nuevo por página. 6152984|1: 92,5 -> 46,7 ms (meta 50). De los 778 trazos de la página solo 263
letras son distintas, con unas 2.400 aristas cada una.

- **Compartir sin tocar a los consumidores**: la traslación de la letra va en la matriz de la orden, así que las iguales comparten `Arc` de
  trazado y `Tape::flats` las junta como a los rellenos. `onion.rs` no cambia; `tape.rs` y `samples.rs` rehacen el contorno con
  `Order::placed`.
- **Por qué fallaba `settle`**: `untangle` no miraba las horizontales (40 por letra, los tramos planos del contorno). Al cruzarlas cambian
  las vueltas, y `settle` las rechaza. Partiendo también ahí salen 256 de 263 contornos; los otros 7 pasan de 64 parejas por arista
  y van por bandas. No hizo falta el barrido con lista activa.
- **También las que salen una vez**: aplanarlas aparte ahorra recorrer el contorno en cada banda (de ~60 a ~53 ms al probarlo).
- **Probado y retirado**: apuntar los tramos de frontera que calcula `Exact::band` (53,5 ms y el doble de tramos), a escala 1, 2 y 4.
- **Los rellenos que se cruzan, igual**: no gana tiempo en `ampliar`, pero quita un caso.
- **Dibujo**: en las 60 páginas de `ampliar` cambia un píxel, tres niveles, en esa página: el contorno se calcula en otro origen y una
  comparación cae del otro lado.
- **Texto con trazo de un píxel de alto y muy apretado** (generado al azar, 2 de 930 muestras de `difvec`): hasta 55 niveles en píxeles
  sueltos. El área de cada letra se mueve 1 o 2 niveles, y con eso cambia qué pares de bordes «casi coinciden» (`TIE` en
  `gr_comp::track`) y se repasan por muestras; sin el repaso la diferencia no pasa de 3. Contra el dibujo a escala 8, el error medio
  de la página es el mismo: 3,694 -> 3,698 y 2,404 -> 2,402. No se toca.

## Texto corriente a 4000 px: a dónde va el tiempo (26-12-2026)

Mismo Mac. Página de 5.519 letras, en frío: interpretar 3,2 ms, preparar 1,3 y bandas 7,2 (52 ms de CPU). La segunda pasada del mismo proceso,
1,1 + 0,9 + 6,3. Con un hilo, toda la página son 31 ms.

- **La memoria de la salida, estrenada mientras se interpreta** (`paper` en `lib.rs`): ocho hilos tocando a la vez 36 MB nuevos tardan 2,5 ms;
  cuatro, 1,3; y uno que se los pide de una vez al sistema (`madvise`), 1,35, mientras los demás están parados. La mediana de las 60 de
  `ampliar` baja de 7,85 a 6,95 ms y la nota sube de 0,952 a 0,957; las seis de texto, de 0,2 a 0,9 ms. Con menos de 8 MB no se hace.
- **Variante peor**: que ese hilo ponga además el blanco, del final al principio, hasta que se le pare. Gana lo mismo y complica las bandas.
- **Sin efecto, y retirado**: guardar la `x` de cada arista de una fila a la siguiente y añadir de uno en uno los valores de los bordes
  (±0,1 ms); prioridad alta para los hilos (`QOS_CLASS_USER_INTERACTIVE`); bandas de 24 y de 32 filas en vez de 46.
- **Lo que queda**: la meta de 8 ms no se alcanza (de 9 a 10,7). Lo que cuesta la primera vez en el intérprete son fuentes (0,2-0,6 ms ya en paralelo),
  letras (0,1-0,4) y contenido, sin nada que pase de 1 ms. Las bandas son aristas (52 %), acumular (18 %) y pintar (22 %): solo bajaría pintar las
  letras solas sin pasar por `Coverage`, con una ganancia estimada de 0,9 ms.
- **Sin mejora**: 0064401|2 (17,4-18,0 ms; meta 15) y 7384872|1 (25,8-26; meta 22). No se llegó a trabajar en ellas.
- **`scroll` y `gigante`**, ocho vueltas alternando con main, medianas: 1,81 -> 1,79 ms y 510 -> 497 ms, dentro del ruido.

## Páginas peores de `pasar` y `abrir` a 1000 px (26-12-2026)

Release, este Mac (M2, 4 + 4 núcleos), 3 pasadas. R12a: `pasar` 0,960 y `abrir` 0,956; con Ampliar, 0,965 y 0,975; con esto encima, 0,984
y 0,995. El dibujo es el mismo byte a byte en 2.659 páginas de internet, con 1, 4 y 8 hilos.

- **Dónde se iba el tiempo**: en las páginas con imágenes o muchas fuentes, del 50 al 90 % era el intérprete, en serie y con los demás
  hilos parados. Abrir el documento son 0,3 ms como mucho.
- **Imágenes leídas juntas**: 3949713|23 22,2 -> 11,7 ms; 1811664|1 16,9 -> 10,3. Un reparto fijo («sola si es más de un tercio») no
  sirve para todas; el que estima el coste de cada una, sí: 3949713|19 26,4 -> 18,7.
- **Fuentes a la vez**: 7719239|3 9,5 -> 7,2 ms, con lo anterior.
- **JPEG de un solo barrido, partido**: 5233270|1 11,4 -> 7,8 ms; 7384884|15 9,2 -> 6,6. Se lee dos veces (buscar los cortes y
  decodificar), así que dentro de otro reparto no compensa.
- **JPX**: las teselas iban de una en una. A la vez: 1811795|21 25,9 -> 19,4 ms. Repartir mejor los bloques, la ondícula y el color
  de cada tesela, sin eso, no se notaba.
- **Pendiente**: 1359631|14 y 1811795|17 (trazos densos, `Exact::strip`), 1811795|15 (imágenes giradas, `Image::row`) y
  3949072|23 (sombreados y grupos). 5436315|11 son 125 ms de hilo en siete JPX: para bajar de 24 ms haría falta que el pool
  admitiera repartos anidados.

## Imágenes, mosaicos y grupos a 4000 px (26-12-2026)

Release, este Mac, mismo turno: con PASAR2 `ampliar` es 0,891; con esto, 0,927 (`pasar` 0,984 -> 0,985 y `abrir` 0,996 -> 0,995, ruido). Los
ms son medianas de 7 a 11 procesos alternados, siempre con 0 píxeles distintos.

- **Mosaico de casillas pegadas por franjas**: la textura del tamaño de la página (80 MB) se dibujaba antes de las bandas. Cada banda
  dibuja su franja, por columnas de 512 px: 7384872|1 52,2 -> 40,1 ms. Columnas de 256 no ganan: las filas estiradas van de 512 en 512.
- **No pintar lo que tapa entero un rectángulo opaco posterior**: la misma, 40,1 -> 27,9 ms. Solo para lo que no es un color plano.
- **Grupos CMYK**: bloques de un color, y sin copiar el fondo si dentro todo es Normal: 3949439|11 44,9 -> 31,6 ms.
- **Imágenes de un bit a trozos de 32 celdas**, saltando lo liso: 5163325|1 17,8 -> 15,5 ms. Con eso no hizo falta decodificar el CCITT
  a la vez que se reduce.
- **Bordes de figuras solas con NEON**: un 3 % en las páginas de texto.
- **Sin efecto**: pedir una fila por figura estrecha con columnas de 256; una franja es un 60 % de lo que queda en 7384872|1, casi todo
  estirar la imagen.
- **Pendiente**: 0760413|23, 0760925|1 y 0064401|2 son ya rasterizado de letras. 1811795|15 a 1000 px son imágenes giradas con paleta y
  contornos. Una imagen tapada entera se lee igual: en `settle` aún no se sabe qué tapa a qué (sale de `prepare`).

## Regresiones cruzadas de velocidad (26-12-2026)

Dos carriles que mejoraban los PDFs corrientes empeoraron los gigantes sin que su puerta lo viera, porque ninguno medía el otro eje:
aplanar aparte todas las figuras (scroll 1,85 -> 2,17 ms) y buscar en cada trozo del contenido las fuentes que va a pedir (documento
gigante 457 -> 612 ms; ahora solo en el primer trozo). Desde hoy, todo carril que toque la cinta, el raster o el intérprete mide también
`scroll` y `gigante` alternando con main, además de su filtro de internet.

## Lo que se repite entre páginas (26-12-2026)

Release, este Mac, alternando con main: scroll 2,18 -> 1,60-1,63 ms (R12a, 1,79), salto 3,5 -> 3,2, zoom 8,1 -> 7,6 y gigante igual (454-457).

- **Órdenes de los formularios y figuras aplanadas, guardadas**: 2,16 -> 1,76 ms. La cenefa ya no se infla, ni se lee, ni se aplana.
- **Las figuras altas y únicas, otra vez por bandas**: 1,76 -> 1,62. Aplanar entera una figura grande es una sola tarea larga y compara muchas más
  aristas entre sí. Era la regresión de «Letras aplanadas», no figuras que fallaran al aplanarse: no fallaba ninguna.
- **`pasar` casi no lo nota**: la suma baja un 2 % y la nota se queda en 0,984. De los 24 documentos solo dos repiten formularios de más de 2 KB, y sus
  peores páginas tardan lo mismo dibujadas por segunda vez: es repaso por muestras, trazos y grupos.
- **Sin hacer**: guardar solo el contenido inflado (0,07 ms, y solo serviría a los que llevan texto) y las imágenes comunes (las hay en 10 de los 24
  documentos, casi todas pequeñas).
- **Queda en serie** en el pergamino: 0,3 ms de inflar y leer lo propio de cada página.

## Revisión 4: caché de formularios, plumas enormes y fuentes (26-12-2026)

- **Lista de guiones**: `Arc<[f64]>` compartido. Con más de 64 números (`MAX_DASH`) se cobra aparte al leerla, ni se guarda ni se compara: o es
  el mismo `Arc` o cuenta como otra. Cada banda que traza con ella paga trabajo por recorrerla, que sigue siendo lo que tarda (6 s, 1.000 trazos con 200.000).
- **Formularios con tinta ICC, de Lab o de separación, fuera de la caché**: el espacio es de cada página y se compara por puntero. De 198 reutilizaciones en las
  cuatro primeras páginas de 1.000 PDFs de internet, ninguna lo llevaba; guardarlo con un `Weak` habría sido más código para nada.
- **Pluma enorme**: la curva se parte como mucho hasta el giro mínimo de la pluma (1e-3 rad), y desde 64 px de radio se cobra su contorno antes de
  hacerlo (`wide_outline`). No hay tope de tramos por trazo: habría cortado mapas legítimos y no habría visto muchos trazos seguidos.
- **`Interp::apart`**: lo que se interpreta en mitad de una cadena aparta sus matrices y su recorte, y nada más.
- **Fuentes por adelantado**: el tope es de trabajo (`price`, el mismo que se cobra al usarlas), no de número. Queda un pico de una fuente de hasta 64 MB
  por hilo: 64 fuentes de 63 MB de ceros son 1,4 GB.
- **Recorte de texto (`7 Tr`) y luego `2 Tr` antes de `ET`**: recortamos, como pide la norma; MuPDF y PDFium no siempre, Poppler sí. Con un mosaico con texto por
  medio coincidíamos con los tres de rebote, porque el `BT` de la celda borraba el recorte pendiente. Ya no: ninguna de 2.661 páginas de internet lo nota.
- **Medir `salto` y `zoom`**: cada vuelta de la puerta es una muestra y seis vueltas daban un 8 % de más que no existía; con 120 por binario, iguales.

## Pasar3: el repaso de bordes y los contornos largos (26-12-2026)

Una pasada instrumentada en orden de página, a 1000 px. Milisegundos de reloj en este Mac. Interpretar incluye la lectura
del contenido y las fuentes. Preparar incluye repartir los rellenos. Las tres columnas siguientes desglosan la banda que
acabó la última, incluido el recorte en el raster y la salida en el repaso. La espera es la media de tiempo sin banda
por hilo durante el reparto, ya incluida en el reloj. Fallos menores de página del proceso durante el dibujo, no ms.

| Página | Abrir | Interpretar | Imágenes | Preparar | Raster | Componer | Repaso | Espera | Fallos |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1359631·14 | 0,06 | 1,84 | 0 | 4,67 | 0,52 | 1,43 | 7,58 | 5,79 | 1052 |
| 1811795·17 | 0,08 | 4,21 | 0 | 1,69 | 0,52 | 2,32 | 7,66 | 7,08 | 16 |
| 1811795·15 | 0,07 | 3,44 | 3,09 | 1,12 | 7,60 | 0,93 | 6,69 | 5,41 | 746 |
| 3949072·23 | 0,23 | 9,55 | 0,58 | 2,51 | 0,51 | 8,92 | 0,88 | 2,72 | 1200 |

Cinco pasadas alternadas, mediana, mismo dibujo en las páginas comparadas.
- **Repaso por muestras**. En 1359631·14 la banda peor repasa 4698 píxeles de unas 2200 figuras. Reutilizar la memoria
  de las aristas y filas de muestras baja de 16,45 a 15,41 ms. En 1811795·17 hay 4372 píxeles y seis devoluciones de
  grupo con máscara suave. Guardar y aplicar un valor de máscara por fila de 64 muestras, junto con lo anterior,
  baja de 16,29 a 13,70 ms.
- **Probado y no integrado: dos contornos largos en las mismas bandas**. Son 89 líneas en
  `tape.rs` para 2 ms de una sola página, unas milésimas de punto. Repartir cada uno por bandas antes de componer, incluidos los recortes
  usados, baja 1811795·15 de 22,94 a 20,30 ms. Tras limitar el reparto a contornos que comparten banda, nueve vueltas alternando
  main, el primer cambio y los dos juntos dan 22,53 / 22,61 / 20,43 ms en esa y 16,56 / 13,61 / 13,62 en la 17.
  El repaso aún rellena el recorte en una caja distinta. Reutilizar ahí la cobertura de la banda podría cambiar el resultado.
- **Pendiente**. En 3949072·23 construir los sombreados suma menos de 0,3 ms. Evaluarlos al pintar es lo que más cuesta
  en las bandas. En serie pesan la lectura e interpretación de formularios anidados. En 0064966·21 destaca
  `Plane::row` de imágenes. En `abrir`, 6799406·2 es la tinta de las letras de `text/run.rs`, calculada al pintar.

Medidas del carril con los tres cambios. En las tres vueltas de internet, `pasar` 0,986, `abrir` 0,995 y `ampliar` 0,958. Las 696 salidas coinciden byte a byte
con main con 1, 4 y 8 hilos. El acierto sigue en 2429, con dos sin trío y la misma página mala.
Seis vueltas de `escroll.sh`, las tres últimas en orden inverso, con turnos de otros carriles intercalados, dan
medianas de 1,60 → 1,69 ms en scroll y 461 → 468 ms en gigante. El scroll nuevo varió de 1,59 a 2,09 ms. Para comprobar
esa diferencia, 14 pasadas de scroll de cada binario alternados en un mismo turno dieron 1,645 → 1,633 ms.

## Revisión 5: los arreglos de la 4 (26-12-2026)
Ocho hallazgos confirmados al revisar los arreglos de la 4; uno venía de antes y tocaba PDF corrientes. Arreglados siete:
- **Texto translúcido mayor que la página** (una marca de agua): su capa era de toda la caja del texto y a 4000 px no cabía. Ahora es de lo
  que dejan ver la página y el recorte. El dibujo no cambia donde ya cabía.
- **Imágenes giradas vistas por un recorte fino**: lo que se guarda es la caja de lo visto en los ejes de la imagen, no sus píxeles. Se
  apuntaba de menos y la página se quedaba sin memoria (1.075 MB y error → 280 MB y dibujada).
- **Imágenes ilegibles repetidas**: vaciarlas recorría la cinta entera cada vez. Ahora solo desde la primera orden que las usa (24 → 1,1 s).
- **Trazos mucho mayores que la página**: `Flat::stroke` hacía su contorno entero antes de ver que no cabía (2,2 GB → 22 MB).
- **Plumas de 64 a 1.000 px de radio**: se cobran igual que las mayores. No se cobra por debajo: la cuenta es una cota y ahí
  exageraría lo que ocupan mapas corrientes. Los guiones largos se cobran como lo que son, parte del estado, y no de la cinta.
- **Coste aceptado**: una letra grande con trazo, repetida y cortada por un recorte, rehace su contorno en cada banda (hasta 3,3 veces más
  CPU). Solo se ha visto en casos fabricados, y guardarlo pide una segunda caché.

## Texto a 4000 px, segunda vuelta (26-12-2026)
Una página de texto de 10 ms gastaba unos 3 en interpretar, 1,25 en preparar y 6 en las bandas. Medianas en frío alternando con R16, en ms:

| Página | R16 | Ahora | Página | R16 | Ahora |
|---|---:|---:|---|---:|---:|
| 7258337·1 | 10,8 | 7,4 | 4086840·48 | 9,1 | 8,0 |
| 0760413·23 | 10,1 | 9,0 | 7719882·1 | 7,8 | 6,2 |
| 6347492·3 | 10,3 | 7,6 | 0064401·2 | 17,7 | 14,9 |
| 5436004·1 | 9,6 | 8,1 | 7384872·1 | 25,6 | 24,0 |
| 6024984·26 | 9,1 | 7,2 | | | |

- **Del contorno a los bytes**: más del 90 % de las letras no pisan a nadie. Ya no se guarda su cobertura para leerla después. Colocarlas
  va en serie, porque repartir letra a letra costaba 0,5 ms solo en repartir.
- **Flujos y fuentes a la vez**: las fuentes del segundo flujo en adelante se abrían de una en una (7258337·1, 9,1 → 8,0).
- **Órdenes por banda** y, en el acumulador, solo las palabras de la fila.
- **Aristas sin salto**: el 67 % de los tramos de fila caen en un píxel y el 31 % en dos, y el procesador no acertaba cuál tocaba. Se
  hacen las dos cuentas y se elige, con la misma aritmética (0,3-0,75 ms por página). El barrido recuerda por dónde va cada arista (3-4 % de CPU).
- **El papel blanco no se escribe dos veces** (6347492·3 con un hilo, 26,4 → 24,0).

`ampliar` pasa de 0,959 a 0,988, `pasar` de 0,985 a 0,988 y `abrir` de 0,995 a 0,997 (una pasada, contra la guardada de R16). Las 2.432 páginas a
800 px salen byte a byte como en R16; las 636 de `pasar` y `abrir` y las 60 de `ampliar`, también con 1 y 4 hilos.
Tres vueltas de `escroll.sh`: scroll 1,59 → 1,54 ms y gigante 459 → 455 (una vuelta suelta nueva dio 491).

**Probado y descartado**: bandas más cargadas primero (peor en casi todas, 7384872·1 de 24,0 a 25,5); no decidir si el píxel de borde
está vacío o lleno (1-2 % peor); reservar la cinta de antemano e inflar por adelantado una página de un solo flujo (nada).
**No alcanzan los 8 ms** 0760413·23 y, por poco, 5436004·1. La primera tiene 814 formas de letra distintas, y aplanarlas
cuesta 1,2 ms. Hacerlo en otro hilo mientras se interpreta ganaría unos 0,8 ms en esa sola página por unas 50 líneas.

## Revisión 6: TEXTO4K (26-12-2026)
Unas 20.000 páginas al azar y 2.000 de internet, iguales byte a byte que antes. Dos hallazgos de coste:
- **Arreglado**: buscar por adelantado las fuentes de los flujos de una página miraba hasta 32 MB en serie y guardaba todos los nombres. Un
  PDF hostil de 768 KB pasaba de 12 MB a 1.132. Ahora el tope de 4 MB es de todos juntos y solo se guardan nombres que se buscan.
- **Se queda**: todo el contenido paga trabajo por byte, también el que no va en Flate. Una página que lea más de 32 GB de blancos sin
  comprimir acaba ahora en error limpio, como ya pasaba en Flate.

## Épocas y hilos (26-12-2026)
**Fallo viejo, en todas las versiones hasta la 0.1.1**: un contenido de más de 96 MB de cinta podía salir distinto según los hilos. En Abismo
eran 48.684 píxeles, casi todos de 2 o 3 niveles, entre 1 hilo y los demás; que con 2, 4 y 8 saliera igual era suerte. Lo vio el encargo MEMORIA.
- **Por qué**: dónde se corta la época lo decide la memoria cobrada, y un lote ya masticado (`pieces.rs`) cobraba lo que ocupan sus píxeles,
  y figura a figura, los puntos y el trazado. Los lotes salen de los trozos inflados, que cambian con los hilos y con la carga de la máquina.
- **Ahora** los dos caminos cobran lo mismo, y si la época se puede llenar dentro de un lote, ese lote va figura a figura y se corta en
  la que toca. Una mota devuelve además lo que cobró su trazado, que no llega a la cinta.
- **Comprobado**: los gigantes se cortan en el mismo byte con 1, 2 y 8 hilos (Abismo 3 veces, Helipuerto 19). De los contenidos al azar con
  épocas de 0,2 a 9 MB fallaban 13 de los primeros 18; ahora, ninguno. Más cortes no cuestan tiempo: Abismo tarda lo mismo con épocas de 12 MB que de 96.

## Memoria: ningún gigante pasa de 500 MB (26-12-2026)
Release, este Mac (M2, 8 GB), 1.008 px; RSS de `wait4` en MB, mínimo / mediana / máximo de cinco vueltas alternadas con la 0.1.1, y mediana del tiempo.

| | 0.1.1 | Ahora | Tiempo |
|---|---:|---:|---:|
| Abismo | 639 / 671 / 734 | 423 / 433 / 464 | 454 → 450 ms |
| Ovillo | 494 / 510 / 519 | 361 / 373 / 390 | 1.297 → 1.305 ms |
| Infinito honda | 488 / 492 / 499 | 426 / 428 / 444 | 620 → 626 ms |
| Helipuerto | 477 / 488 / 490 | 396 / 415 / 422 | 918 → 915 ms |
| Cebolla | 461 / 469 / 477 | 267 / 271 / 276 | 579 → 588 ms |
| Malla | 364 / 365 / 365 | 219 / 219 / 221 | 1.451 → 1.448 ms |

El fichero proyectado no pesaba (80 KB: se lee con `pread`). En el pico había tres cosas que sobraban:
- **Bloques ya liberados.** El `malloc` de macOS se queda con los grandes y siguen residentes: 95 MB en Abismo y 162 en Ovillo. Ahora los de
  4 MB o más se piden con `mmap` y se devuelven con `munmap` (`cli/large.rs`, solo macOS; glibc ya lo hace). El umbral deja fuera la imagen de
  una página a 1000 px (3 MB), que `malloc` reutiliza. Al crecer se comparten las páginas (`vm_copy`) y no se tienen dos copias.
- **Memorias de inflado estrenadas enteras.** `try_vec` escribe los ceros: 16 salidas de 6 MB residentes aunque se usara la mitad. Se reserva
  el sitio de una vez y se alarga según se usa.
- **Marcas en trozos que ya no las necesitan.** Ocupan el doble que la salida y solo sirven hasta sustituirlas. Se prestan, y hay hilos + 2.

**No sirve**: `malloc_zone_pressure_relief`, `madvise` (DONTNEED, FREE, FREE_REUSABLE) ni encoger con `realloc` antes de liberar: el RSS no baja.
**Sin ganancia, y retirado**: épocas de 24 a 64 MB en vez de 96 (de 0 a 45 MB, y con 32 o menos cambia el dibujo) y entregar los trazados
larguísimos por tramos. Menos memorias de inflado (8 o 10 en vez de 16) baja unos 50-90 MB, pero cuesta de un 9 a un 12 % de tiempo (binario de prueba, con contadores).

## Reglas nuevas de la arena, 83ba2b6 (26-12-2026)
- **La unión redonda pinta solo la porción de fuera** (ISO 32000-1, tabla 55). Con segmentos más cortos que el radio poníamos el disco entero, como
  hacía la referencia, y asomaba por detrás. La arena lo ha corregido y nosotros también: es el mismo camino que las demás uniones, con menos código.
  Ojo al medir: con las respuestas de los monstruos calculadas antes del cambio parecía empeorar (`dif` +0,005 en total). Con las de ahora, la
  figura del Infinito que cambia pasa de un error de 2.993 a 360 en sus 26 píxeles. Si cambia `figuras.py` o `corrientes.py`, hay que recalcularlas.
- **Un punto o un signo sueltos valen 0** (`. .59 .84 rg`): lo leen así MuPDF, PDFium y Poppler. Antes se tiraba el operador, y además el
  camino por lotes ya lo leía como 0 y el de operador a operador no.
- **D exige además que se parezca lo pintado** («tinta»): `bench/puerta.py` juzga ya con `reales.juzgar` de la arena en vez de con su propia copia.

## Revisión 7: memoria y épocas (26-12-2026)
El asignador y el inflado con marcas prestadas salen limpios (2.812 inflados con 1 a 64 hilos, 1.007 reservas que fallan a propósito, 109.000 operaciones
del asignador). En el cobro de las épocas había tres causas de fallo, todas anteriores a la 0.1.2. Las encontró leer el código, no el azar:
- **Una figura diminuta que no sirve de mota** dejaba un lote vacío ya cobrado, o no, según cómo viniera el anterior. Un formulario guardado
  salía así más barato que ejecutado: la imagen podía depender de los hilos y de las páginas dibujadas antes. Ahora primero se mira y luego se pide.
- **La pila extra de los formularios muy anidados** (64 MB) contaba como cinta, y si la época se cortaba dentro se devolvía dos veces. La cuenta
  quedaba por debajo de cero, se cortaba tras cada operador y se perdía la página. Bastaban 400 formularios encadenados y 250.000 figuras.
- **Deshacer la primera casilla de un mosaico** devolvía también las cabeceras y el contenido de sus formularios, que siguen en uso. Mismo final.

**Se queda**: el trabajo contado sí depende un poco del reparto (un lote cobra por figura; en serie, por operador). Solo importaría en un contenido que
acabe justo en el tope. Desde la 0.1.4 (abajo) el gasto ya no depende de los hilos.

## Fidelidad: no queda nada barato (26-12-2026)
Codex separó el error del motor del de la referencia en las sesiones que más `dif` dan, con geometría propia a 32 × 32 muestras. El motor no se toca.

- **Oráculo depende de la fórmula que sortee la semilla**, no del lector. Regeneradas las tres semillas públicas, la perpendicular nos da 0,386
  (goPDF publicó 0,401) y las celtas 0,979 y 1,331. La ventaja de goPDF ahí era el sorteo.
- **Promediar 2 × 2 donde el sombreado salta** acerca al área exacta y aleja de la respuesta, que mira el centro: 0,612, 1,501 y 1,960. Descartado.
- **Babel e Infinito**: motor y referencia quedan a la misma distancia de la geometría fina (0,789 y 0,847 en la portada de Babel). Resolver por
  muestras los bordes del zoom daría 0,004 puntos como mucho.
- **Ovillo**: unos 0,009 puntos con más sublíneas, a cambio del tiempo y la memoria de la tabla de arriba.

## Entrada hostil: presupuesto por página y red de seguridad (27-12-2026)
La 0.1.3 contaba memoria y trabajo, pero no todo ni a su precio: 111 PDF hechos para eso encontraron 16 formas de pasar de 45 s o de varios
gigas con un fichero pequeño. Un proceso cortado cuenta como caso perdido; un error limpio, no.

- **Una unidad de trabajo es 1,5 ns de reloj con 8 hilos, y una página tiene 10^10** (unos 15 s). Cada precio sale de medir la operación, no de
  contar bytes. Helipuerto, la página sana más cara, gasta un tercio.
- **El gasto no depende de los hilos.** Lo repartido cobra lo mayor entre su parte más cargada y una fracción fija del total. Antes, un PDF al
  borde salía bien con 8 hilos y daba error con 1.
- **Se cobra antes de hacer**, también lo que falla: un filtro o una imagen rota que se reintenta en cada uso era el ataque más barato.
- **Cinco agentes atacaron el resultado** con 274 PDF: 57 hallazgos de unas 25 causas. Se arreglaron por carriles, y otro agente intentó
  romper cada arreglo; en los cuatro carriles encontró fallos, incluidas páginas sanas que habían empezado a dar error.
- **Lo más grave no era de tiempo**: las capas y las máscaras se recordaban por su dirección de memoria. Al soltarse un diccionario y ocupar otro su
  sitio, el dibujo cambiaba de una vez a otra. Ahora la clave es el número de objeto, o el diccionario se retiene.
- **Red de seguridad** (`crates/cli/src/net.rs`), para lo que se escape: si un paso pasa de 30 s o el proceso de 4 GB, error y salida 1. Mira el
  reloj, así que es la única excepción a la regla de decidir por trabajo contado: puede cortar una página, nunca cambiar su dibujo. En macOS se
  mira la huella y no la memoria residente, que no cuenta lo que el sistema ha comprimido.
- **Se queda**: unos pocos ataques siguen acabando en la red y no en el presupuesto. Encarecer su operación acercaría el tope a páginas sanas.

## La misma raya pintada dos veces (27-12-2026)
- **Qué pasaba**: `gr_comp::track` marcaba dos figuras seguidas con la misma cobertura para repasarlas por muestras, porque el producto de coberturas deja
  asomar la de abajo. Si las dos son del mismo color no asoma nada, y el repaso las unía en una con 8 × 8 muestras: una línea de 0,3 px pintada dos o tres
  veces (las rejillas de las tablas pintan cada borde con las dos casillas) salía más clara que pintada una sola vez, 64 niveles frente a 66, y la fila de al
  lado se quedaba en 0. Los demás lectores componen el producto (92-115 con dos, 125-151 con tres).
- **Ahora** el repaso (`samples.rs`) reconoce la raya repetida: mismo color, misma área y las mismas muestras que lo último que se vio en algún píxel. En
  los que comparten se reparte uniforme, que es el producto de los demás. No cuenta lo que el recorte quitó o partió, lo que otra figura tapó después ni
  lo de otro grupo: sin eso, dos mitades vecinas volvían a dejar costura (`only_what_shows_is_a_repeated_line`). `standard_fonts` de pdf.js pasa de
  0,0173 a 0,0001 de bloques distintos con MuPDF y `7132432|2` baja también del límite (0,01): eran las dos páginas reales que perdíamos.
- **Se queda**: una raya repetida de menos de 1/8 de píxel que cae entre dos filas de muestras no pinta nada, como antes.
- **Descartado**: no marcar las coincidencias entre figuras del mismo color. Arregla las dos páginas y ahorra trabajo, pero no distingue la misma raya de dos
  rayas vecinas: 16 tiras de 1/16 que llenan un píxel salían al 64 % en vez de negras (`thin_stripes_are_unbiased`).
- **Descartado**: usar Courier New en vez de Courier del sistema para las fuentes sin incrustar. Su trazo (41 milésimas) es el de Acrobat, pero a tamaño de
  pantalla se aleja de los jueces (tinta distinta de 0,31 a 0,37 con MuPDF): dibujan más oscuro de lo que dice el contorno.

## 27-12-2026 · Centro de píxel en sombreados de función

Cuando la CTM es la de la página se conserva la caja y el tamaño en píxeles antes de redondear. Tras deshacer el giro,
la distancia al borde superior o izquierdo se calcula multiplicando por el lado en puntos y dividiendo por el lado en píxeles.
El producto de un centro de píxel y un lado entero ordinario es exacto. La traslación de /Matrix se sigue restando antes de
aplicar su inversa. Una transformación de usuario que siga activa conserva el camino afín.

Oráculo de la semilla 344430630 en las cuatro escrituras, diferencia 0,466484 → 0,025718; con la 714203 no cambia (0,337 y 0,338).
Medir desde abajo da 0,332382: cambia el último bit de la altura aunque se quite el redondeo del recíproco. Se mantiene el orden
del PDF en la función. En una página que no es cuadrada, el lado menor sale de una cuenta ya redondeada y puede fallar en el último bit.

## Páginas corrientes: los hilos libres ayudan al que interpreta (26-12-2026)
En las páginas de más de 8 ms casi todo el tiempo lo ponía un solo hilo: el intérprete, una imagen grande o la banda más cargada. Los demás esperaban.
- **Repartos dentro de repartos** (`pool::map_open`) y **trabajo al lado** (`pool::beside`): las imágenes se descodifican, la tinta del texto menudo se
  hace y las figuras pequeñas se aplanan mientras se sigue leyendo la página. Es un adelanto: si no llega a tiempo, se hace donde siempre.
- **Quien espera ayuda solo en lo suyo.** Puede tener un objeto a medio cargar o memoria de su hilo prestada, y una tarea ajena se lo encontraría.
- **Todo lo adelantado tiene tope**: `MAX_LATE` y `MAX_EARLY` (memoria y trabajo) en las imágenes, `MAX_FLATS` en los contornos, y se espera a que acabe
  antes de cortar una época. Una cadena que estrena letras caras no se adelanta (`ERRAND`): si la página acaba en un error habría que esperarla.
- **El repaso de las muestras** (`samples.rs`) se planea en serie, que es donde se cobra, y se pinta por franjas de 512 píxeles entre varios hilos:
  los trazos densos caían todos en una banda. De cada figura apuntada se guarda el recorte solo de los píxeles que cubre: el de la tanda entera eran
  32 KB por figura, y en páginas con miles 200 MB más de pico.
- **Lo que cuenta `gr_raster::spent` al dibujar una letra lo paga la cadena que la estrena**, repartido entre sus píxeles. Antes quedaba en la cuenta del
  hilo que la sacara y lo pagaba la figura siguiente: dependía del reparto. Se reparte solo entre los que se ven, y los sellos de una cadena que no se
  ve, o que está en una máscara o en una casilla deshecha, se olvidan: la siguiente que los use los estrena y los paga.
- **Lo adelantado no puede costar ni ocupar más que hecho a su turno**: la tinta de lo que no se ve no se adelanta, y la demás hasta `MOST_AHEAD`; una
  imagen que descomprimida ocupa más del doble de lo que dice su diccionario se suelta y se lee cuando le toca.
- **Las pinturas del repaso las evalúa el hilo de la banda.** Las que dibujan por franjas (`texture::Strips`) recuerdan las suyas en cada hilo: con
  ayudantes se dibujaba, y se cobraba, varias veces la misma.

**No sirve**: dejar para el final las imágenes de las máscaras (complicado y casi sin ganancia), ni repartir el repaso por bloques de 4.096 muestras (las
bandas cargadas tienen uno, más o menos).

### Segunda vuelta (27-12-2026)
Medianas de cinco vueltas alternadas, en ms, contra la rama de la 0.1.6.
- **Cada letra se aplana una vez por cuerpo** y sus sellos, uno por parte del píxel, solo la barren (`Letter`): 6799406·2, 7,5 → 5,2.
- **Bandas de 16 filas y no de 64**: la página espera a la banda más cargada. Con 32, 1811795·17, 9,9 → 8,1, y con 16 además 1811795·15,
  23,0 → 16,8 y 1359631·14, 12,6 → 10,8. La suma de las demás no cambia.
- **Las fuentes del sistema se proyectan** en vez de leerse enteras: abrir un documento japonés que pide Arial Unicode (23 MB) baja 2,7 ms.
  El pico de 0840105·3 no era eso, que sus fuentes van dentro: es la primera ejecución de cada binario, sea cual sea.
- **Lo adelantado reparte lo suyo.** Desde la primera vuelta, un JPEG solo en su página se leía en un encargo que tenía prohibido partir el barrido
  (`Limits::nested`), y una tanda de figuras caras la aplanaba un solo hilo mientras los demás esperaban: 2393506 perdía hasta un 50 % en casi todas
  sus páginas y 3949439·11 un 25 % en `ampliar`. Ahora `Limits::spare` deja partir la imagen que pesa más que todas las anteriores de la página, y
  `repeat::ahead` usa `pool::map`. 2393506·15, 8,5 → 5,4 (0.1.4: 5,6); 5233270·1, 11,4 → 7,8 (8,0); 3949439·11, 41 → 30 (33).
- **Una marca suelta en el borde de una banda no se descarta si cuadra hasta el redondeo** (`Layer::conflicts`): su vecina puede estar en la de al
  lado, y la costura entre dos figuras se quedaba sin repasar. Pasaba ya cada 64 filas; con 16 se veía cuatro veces más. Quedarse con todas las del
  borde salía neutro en error, cambiaba el 37 % de los PDF y costaba 2 ms en 6152984·1: son casi todas fortuitas. Así cambian unos pocos píxeles
  (4 por página de media) en el 21 %; en 43 que se miraron con `verdades.py` el error por canal en ellos va de 27,4 a 24,6 contra PDFium y de 14,3 a
  15,7 contra MuPDF, y en las costuras rotas (6347380) de 34 a 0.
- **Un JPX de muchas teselas también se reparte si va adelantado**: 1811795·14, 25,0 → 16,7; 1922368·87, 11,4 → 8,1.
- **Un contorno pequeño que se cruza se parte antes de rellenarlo** (`cover`, hasta 128 aristas): el de un trazo se corta en cada esquina, y por eso
  acababa fila a fila en `Exact::strip`. 1359631·15 (3.300 triángulos rellenos y perfilados), 19,5 → 16,4; la 14, 10,7 → 9,9.
- **Las figuras por adelantar se juntan hasta 1.024 operadores antes de mandarlas**: en encargos de unas pocas letras costaba más el reparto que
  el trabajo. 6347492·3 a 4000 px, 9,2 → 8,5; en 284 medidas de los documentos lentos, ninguna peor.
- **Con una banda perdida, las que siguen no se dibujan**: la página ya no sale. Un trazo a guiones que no cabe se descubría en cada banda, y con
  bandas de 16 filas son cuatro veces más.
- **Bandas de hasta 64 filas si hay trazos enormes que cada banda rehace** (a guiones, o contornos que no cupieron; desde 65.536 tramos en toda la
  página): una curva a guiones de 60 tramos lejanísimos pasó de 1,4 a 5,1 s con las de 16.
- **No gana**: bandas de 16 a 32 filas según el ancho de la página: a 4000 px sale igual.
- **No gana**: aplanar por adelantado también los trazos de 3 a 5 operadores y los triángulos: quita 16 ms de procesador al relleno, pero el repaso
  vuelve a sacar sus contornos (11 ms más) y con lo anterior sale peor (1359631·15, 18,0; la 14, 10,9).
- **No gana, y no está**: adelantar también las figuras altas que se repiten (0760413·23 a 4000 px, dentro del ruido) y aplanar los trazos desde tres
  operadores en vez de seis (1359631·14, igual); empezar por las bandas con más trazado (con 16 filas ya da lo mismo); sumar las 29 muestras de una
  imagen girada en cuatro acumuladores, o de dos en dos canales en 64 bits (1 %: salen las mismas instrucciones por muestra); y no leer un formulario
  para contar sus `Do` si ninguno de los que tiene a mano tiene otros (3949072·23, 1 %: allí los tienen).

## 27-12-2026 · Integración de rellenos con muchos cruces

El error de las agujas está en la cobertura de una sola figura. Se mantiene el repaso de conflictos entre figuras.
En las bandas de al menos cuatro millones de cruces de filas y columnas, si hay al menos 128 por píxel de media,
se integran 64 sublíneas por eje. En el resto no cambia la resolución. Se cobra el barrido y los cortes en proporción a
las sublíneas adicionales, y el reparto de aristas una vez. La memoria auxiliar de esa banda se suelta en el acto.

Ovillo, diferencia con 8, 32, 48, 64, 96 y 128 sublíneas por eje en las bandas grandes de la versión 0:
0,20768, 0,14221, 0,13174, 0,12591, 0,12161 y 0,11876. Con 128 el CLI corta a los 30 s si trabaja un solo hilo.
Se deja margen con 64, con menos diferencia que 48. La elección es independiente del número de hilos.

## 27-12-2026 · Bordes periódicos en rellenos densos

Un haz paralelo a unas rayas puede muestrearlas siempre en la misma fase. Su varianza observada es cero incluso si pierde
todas las rayas. Si en el otro haz coinciden las vueltas iniciales y los cortes de todas las sublíneas, se ordenan esos
cortes una sola vez y se suman los intervalos interiores en unidades de 2⁻³² de píxel. Cada borde aporta 1/(12 L²)
a la varianza del haz paralelo (fase uniforme y paso 1/L). Se cobra por píxel y por las comparaciones de la ordenación.

Sumar esa estimación a partir de todos los cortes, también los oblicuos, empeoraba el error máximo de la prueba de
área a 0,0234 y la diferencia de Ovillo a 0,1442 con 48 sublíneas. Además, con 32 dientes por píxel y un cuarto de tinta
aún salía 0,216 por truncar todos los bordes en las mismas casillas. Integrando los cortes repetidos sale 0,251 en RGB8
y los dientes tienen el mismo tono en ambas fases y orientaciones.

## Abismo, tercera vuelta (27-12-2026)

Medianas de vueltas alternadas, en tres tandas con la máquina más o menos ocupada (12 vueltas las dos primeras juntas, 9 la última):

| | 0.1.4 | 0.1.5 + pasar4 + exactos | ahora |
|---|---|---|---|
| página 1 a 1008 | 577 / 533 / – ms | 574 / 533 / 486 ms | 539 / 498 / 458 ms |
| procesador | 3,93 / 3,54 / – s | 3,96 / 3,53 / 3,34 s | 3,84 / 3,52 / 3,28 s |
| memoria | 493 MB | 499 MB | 480 MB |

Es un 6-7 % menos, con los mismos píxeles. **La meta era 360 ms y no se ha llegado**: son 3,3 s de procesador entre ocho núcleos, cuatro de
ellos lentos, y ya hay 7,2 trabajando de media. Repartir mejor da como mucho otros 45 ms; lo demás es gastar menos. Tres cuartas partes es inflar 550 MB y analizarlos.

- **Análisis**: el precio de un trozo sale de la misma pasada que sus marcas, y el signo más se lee por la vía rápida.
- **Motas**: la clave y la geometría de cada figura salen de un solo recorrido, y los lotes heredan sus vectores. Los lotes que hace el
  intérprete son de 4.096 figuras, no de 32.768: al cortar la época se quedaba uno de 15 ms en un solo hilo.
- **Texto ilegible**: un lote que no se adelantó se hace de 512 en 512 cadenas. Eran 4.095 de letras que van por partes, 12-16 ms en un hilo.
- **Tinta**: cada hilo suma en su rejilla, sin atómicos, y las filas se piden al tocarlas; al acabar se juntan entre todos. Sin juntarlas quedaban hasta
  ocho por trazo y eran 30-40 MB más. El tramo corto y recto, que es casi todos, no pregunta cuántos píxeles cruza.
- **Repaso por muestras**: los cruces se cuentan por fila y van derechos a su sitio, en vez de ordenarse todos juntos; una fila de muestras de un
  solo color se promedia sin leerla.
- **Inflar**: las marcas se resuelven de ocho en ocho, los trozos son de 2 MB y encogen al acercarse el final. Si la cadena necesita una memoria y las tienen
  todas los trozos adelantados, se la quita al último: sin eso, donde el flujo cambia de compresión iba en serie 55-65 ms.
- **Sin ganancia y retirado**: dos flujos intercalados en cada hilo (14-18 % menos ciclos al inflar solo, nada en el programa entero, y 250 líneas); inflar
  sin saltos, tabla de 12 bits, tres literales por vuelta; resolver las marcas de 16 en 16; atajo de «la misma figura que antes»; trozos uniformes más
  pequeños; atómicos compartidos o 256 tareas en la tinta. Las bandas de 32 filas cambian el dibujo con el repaso por franjas.
- **Sin probar**: inflar el segundo flujo de la página mientras se ejecuta el primero, que es pequeño (unos 5 ms).
- **Prioridad de los hilos** (`pool::awaited`, `QOS_CLASS_USER_INITIATED`, nada por encima): solo se nota si hay más cosas en marcha. Con cuatro procesos
  ocupando núcleos, el Abismo pasa de 638 a 479 ms, el pergamino de 3,3 a 1,7 ms al pasar y de 11,5 a 8,4 al ampliar. Con la máquina libre todo
  queda igual (pergamino 1,5, 3,0 y 7,3 ms), como ya pasó en la 0.1.1 con `USER_INTERACTIVE`. No cuenta para los 300 ms.
- **¿Lo frenaron la 0.1.4 y la 0.1.5?** Un 2 %. Con el mismo PDF y vueltas alternadas, 0.1.3: 29,25 Gi, 8,91 Gc, 462 ms; 0.1.5: 30,12 Gi, 9,08 Gc,
  472 ms; esta rama: 28,21 Gi, 8,87 Gc, 442 ms, y apuntar la tinta con menos comprobaciones resta después otro 1,6 % de
  instrucciones y un 1 % de ciclos. No explica los 351 → 402 ms de la medida oficial.
- **Fichero en frío**: 464 ms, y 448 en caliente; H1st0ry, 524 y 451. Leer del disco cuesta unos 16 ms, así que no se avisa al sistema de lo que
  se va a leer.
- **Tramo en serie**: casi nada. Hay hilos parados los primeros 20 ms (trabajan unos 5 de 8), unos 8 al acabar la primera época y los últimos 20-25.
- **Lo que falta para 300 ms**: H1st0ry gasta 5,7 Gc y nosotros 7,4 con cuatro hilos, los rápidos: ahí es donde gana en el M1 Pro, que tiene ocho
  rápidos y dos lentos. La diferencia está en inflar (0,92 s de procesador contra 0,6-0,67) y en dibujar (0,72 contra unos 0,2: suma la tinta de los
  trazos mientras los analiza y no repite los que son iguales). No queda un punto caliente: cada arreglo suelto da un 2 %.

## Guiones más finos que el píxel que se cruzan: probado y retirado (27-12-2026)

Es el atajo que anotó el autor de la arena: con más de 262.144 guiones de menos de un píxel no se dibujan uno a uno, se pinta la línea entera
y se multiplica por la fracción con tinta. Donde el trazo se cruza a sí mismo, el tono es el de una sola línea (0,25 en vez de 0,44-0,48 con un cuarto
de tinta).

Se probó una pasada por dirección, tapándose como dos figuras cualesquiera (`a + (1 − a)·α`), y otra pasada en cada esquina de más de 60°. Arreglaba el
cruce y pasaba todas las pruebas y la batería, pero la revisión encontró siete casos que la 0.1.5 dibuja bien y así salían mal: páginas que se quedaban
sin presupuesto (unir pasadas cuesta el ancho entero por fila), una costura clara en cada esquina, el remate inicial perdido, dos líneas a una centésima
de punto contadas como cruce, y costuras con lo de al lado sin repasar. Se retira entera: estropeaba dibujos corrientes para arreglar uno rarísimo.

**Para volver a intentarlo**: descontar solo el solape real de cada pasada con la unión de las anteriores (en una arista compartida es cero, y no hay costura),
no partir en las esquinas, el umbral de dirección según el periodo y la anchura, y unir por tramos, no por filas enteras.

## Revisión de la 0.1.6 (27-12-2026)

Seis rondas de lecturas independientes, y cada hallazgo repetido con su PDF: 48 confirmados. Los que importan, además de los guiones:

- **64 sublíneas** (el Ovillo): afinar no gasta del presupuesto de la página, sino de un cupo aparte que se calcula antes con las mismas aristas y las
  mismas bandas con las que se va a gastar. Con un tope por banda, o sacándolo del presupuesto, se perdían páginas densas que sin afinar caben. Son 1,5e10
  unidades sumando todos los hilos, y ninguna banda puede llevarse más de la cuarta parte: el Ovillo gasta 1,44e10.
- **Y solo en los rellenos**: el contorno de un trazo así de cargado sale lleno también con 8, y una gráfica de 250.000 puntos tardaba el doble sin cambiar.
- **Letras aplanadas**: la cinta las retiene, una por cuerpo, y nadie las contaba. Pasados 128 MB por página, las nuevas se dibujan como cualquier figura.
  Antes se probó a soltarlas y cobrarlas: una página que repetía muchas letras enormes las pagaba en cada vuelta y se perdía.
- **Bandas de 16 filas**: cada banda vuelve a recorrer todo lo que la toca. La página pesa lo que recorren entre todas (los operadores de cada figura y de cada recorte, ya
  preparados, por las bandas que tocan, más 8 por orden y por grupo; lo que se rehace, por 16), y pasado un millón vuelven a ser de 64. Contar solo operadores
  no vale: 30.000 curvas de arriba abajo pesaban 60.000 y tardaban el doble, y dentro de un mosaico se perdía la página; lo mismo un mapa recortado por
  su costa. En las 575 páginas de `pasar` el
  umbral no quita nada frente a ir siempre a 16. Los lienzos por épocas van siempre a 64.
- **Franjas de los mosaicos**: tienen las filas de las bandas de la página. Con otras, el repaso vuelve a pedir una franja que el hilo ya ha soltado y se
  dibuja dos veces.
- **Cortes repetidos**: se cobraban aparte, diez veces lo que cuestan, y con 300.000 rayas verticales se acababa el presupuesto. Cuestan menos que el
  barrido al que sustituyen: no se cobran.
- **Barrido de los rellenos densos**: el arreglo de los dientes metió otra rama en `Dense::pass` y el compilador dejó de vectorizar el barrido: el mismo
  dibujo, con 2,5 veces más CPU. Está en su propia función, sin integrar, y vuelve a costar lo de antes (13 s de CPU en el caso de prueba; 14,5 la 0.1.5 y 37 con
  la rama dentro). Ninguna prueba de dibujo lo habría visto.
- **Repaso por muestras**: su tope iba con el área de la banda, y en una de 16 filas dejaba sin repasar bordes que en una de 64 sí. Ahora puede gastar lo de
  64, pero solo con figuras de hasta 512 operadores: en una maraña de líneas finísimas las muestras dan ruido y el área no.
- **Tinta por hilos**: una rejilla por tarea sin tope. No pasa de 64 millones de casillas entre todas, y se piden con error limpio.
- **JPEG adelantado**: se leía reducido a una escala y se usaba aunque la imagen se pintara a otra. El dibujo dependía de si el hilo de al lado
  había llegado a tiempo.
- **Se queda**: el Gigapixel tarda 2,4 s en vez de 1,9 desde que la tercera vuelta del Abismo cambió el reparto del inflado (gasta 20 MB menos); queda para la 0.1.7. El umbral de lo enorme en `hair.rs` es más bajo con bandas de 16 filas (no empeora nada de lo medido); una página que se llena de franjas de
  medio píxel con modos de mezcla tarda 1,5 s en vez de 0,1, y sale mucho mejor; y una línea de grosor 0 con una matriz que estira más un eje que el otro no
  sale de 1 px, que ya pasaba.

## 0.1.7: las reglas del 30-12-2026

La nota pasa a ser media(Monstruos, Interactividad, Estabilidad, Conformidad) × Corrientes × Texto × PDFs reales. El tiempo ya no puntúa (hay un tope por
prueba) y el Abismo pide 1.000 ms, que ya cumplíamos con 348: el trabajo de velocidad que había en ramas para esta versión no suma nada y se queda fuera.
Lo que vale es no perder ni una página de Texto (0,56 puntos cada una), ni una prueba de Conformidad (0,10), y el parecido de los monstruos.

- **Fuentes que mienten**: una incrustada que se llama Symbol usa su propia codificación, no la de Symbol; y una no simbólica sin fuente dentro ni
  `/Encoding` va con StandardEncoding, no con la del sustituto.
- **Códigos sin letra**: `notdefchar` y `notdefrange` de los CMaps, que se leían y se tiraban. El código que no está en ningún rango cae en el CID que digan,
  y el CID que la fuente no trae, en su glifo 0 y no en el glifo que lleve ese número.
- **Puntos en las esquinas**: en una línea de puntos (rayas de largo 0), el que caía justo en un vértice se perdía por redondeo.
- **Mosaico en un grupo knockout** (§11.4.6): lo que quita de debajo depende de la forma, no de la opacidad. Con miles de casillas se pinta con una textura, y de
  una textura translúcida no se puede saber qué parte es forma. Se dibuja otra vez sin opacidades y su alfa es la forma. Solo si hace falta, y con su propio cupo de memoria:
  con el de las pinturas, una página de seis mosaicos grandes se perdía.
- **Capas en las apariencias**: `/OC` también puede ir en el flujo de la apariencia, no solo en la anotación.
- **Fin de una imagen CCITT dentro del contenido**: se buscaba `EI` y los datos pueden llevarlo. Ahora dice dónde acaba el propio descodificador,
  que se para en la primera línea rota: buscando la siguiente se tragaba lo que venía detrás, hasta otra imagen.
- **`type3_modo` se deja mal a propósito**: la prueba pide que el modo de fusión de fuera no llegue al glifo Type 3. Hacerlo así rompe dos páginas de la
  colección de pdf.js (`issue5421` y `type3_advance`), que pesan más, y la norma se lee mejor como lo hacemos (la propia arena tiene la duda abierta).

### Fundir punto a punto los grupos repetidos

El Fractal y el Infinito meten grupos aislados unos dentro de otros hasta sumar cientos de miles, con modos como Multiply o Difference. Cada grupo se guarda como
una textura de medias, y ahí está el error: **fundir medias no es la media de lo fundido**. Con rayas más finas que el píxel, multiplicar
una textura gris por sí misma da negro, y punto a punto da rayas. El `dif` del Fractal era de 2,4 por eso, con cualquier resolución de la textura.

Ahora la copia de más afuera se dibuja con hasta 32 × 32 puntos por píxel, las texturas de dentro guardan puntos y se leen sin filtrar, y solo se promedia al
final. Entra cuando el contenido lo pide: grupos repetidos más de 256 veces y algún modo no lineal.

| `dif` (504 px, frente a 32 puntos de la referencia) | 0.1.6 | 0.1.7 |
|---|---:|---:|
| Fractal | 2,415 | 0,432 |
| Infinito, portada / al azar / honda | 1,277 / 0,974 / 0,630 | 0,282 / 0,225 / 0,142 |
| Fractal a 1000 px, con menos puntos en la referencia | 2,413 | 0,605 |
| Infinito a 1000 px | 0,987 / 0,770 / 0,546 | 0,431 / 0,339 / 0,189 |

La referencia tiene su propio ruido: dos suyas con distintos puntos se separan 0,31.

- **Cuántos puntos**: se dibuja primero con 8 × 8, que sale barato y dice lo que cuesta de verdad, y luego con los más que quepan. Cuenta trabajo, no tiempo.
  Estimarlo sin probar se quedaba corto o largo por diez.
- **No puede costar una página**: la primera versión perdía páginas que la 0.1.6 dibujaba (2.400 iconos con grupos, copias anidadas que no caben). Ahora es un
  intento: lleva presupuesto y memoria aparte, no deja nada detrás y, si no cabe o no hay ningún modo no lineal, el grupo va como siempre. Los que ocupan menos
  de 1/16 de la página ni lo intentan: pueden ser miles.
- **En la 0.1.8, 32 puntos de verdad.** El tope de trabajo dejaba el Fractal en 24. Ahora los puntos van en 8 bits y se dibujan por baldosas de 1.024 de
  ancho (las capas de una banda ocupaban más que las texturas), y con esa memoria cabe una textura de 8.192: un piso menos que ejecutar en su sitio, casi la
  mitad de trabajo por punto. Solo se usa si sin ella no caben los 32, porque leerla añade algo de ruido (0,334 frente a 0,329). El lado mínimo sube de 512 a 1.024
  si hay hasta 12 formularios: los bordes van a medias y oscurecían el dibujo 0,1 niveles. A 1008 px, media contra la respuesta con varios números de puntos:

  | | 0.1.7 | ahora | dos respuestas entre sí |
  |---|---:|---:|---:|
  | Fractal | 0,390 | 0,334 | 0,30 |
  | Infinito, portada / al azar / honda | 0,289 / 0,198 / 0,103 | 0,284 / 0,197 / 0,103 | 0,19 / 0,16 / 0,10 |

  Al pasar a 8 bits cada punto redondea hacia arriba o hacia abajo según su sitio; redondeando todos igual, el Infinito empeoraba (0,301 / 0,215 / 0,114).

  Con 200.000 figuras translúcidas en un grupo así, cada una de las 20.000 baldosas recorría la cinta entera sin anotarlo, y se perdía por tiempo una página que la 0.1.7 hacía en 1 s. Ahora cada banda
  mira solo lo suyo, los grupos que no la tocan no abren capa y mirarlo se cobra: 12 s. **Se sabe y se queda**: 200 torres distintas de cinco pisos en una página gastan el cupo entero, 20 s con 8 hilos y 24 con
  4 (la 0.1.7, 6,5).
  Descartado: mover los puntos dentro de su casilla (desplazados, en retícula de rango 1 o al azar: de 0,450 a 0,518 frente a 0,444 de la rejilla regular) y los
  bordes a todo o nada (quitan el sesgo, pero con más ruido: 0,339 frente a 0,335).
- **Trazos de grosor 0**: miden un píxel a cualquier escala, así que su textura solo vale para copias de tamaño parecido.
- **Leer justo en el centro engaña** cuando la escala es ½: el punto cae siempre en el mismo borde de dos muestras y gana una. Cada lectura se corre a lo
  sumo 1/64 de muestra, siempre igual para el mismo sitio. Con 1/8 o más el ruido sube (0,470 y 0,565 en el Fractal).
- **Las máscaras suaves** se dibujan solo donde se usan, y ahí cuatro veces más gruesas: son degradados.
- Difference, Exclusion, Luminosity y Color tienen fórmula directa en premultiplicado: dos divisiones menos por punto.
- **Cuesta** 6,4 s en el Fractal y de 2 a 6 s en cada página del Infinito a 1000 px en un M2 (antes, menos de 0,3), con un tope de 90. Un PDF pensado para
  agotar el cupo tarda unos 18 s y acaba con el mismo error limpio que antes.

### Tiras de imagen de menos de un píxel

En un PDF sorpresa de la arena perdíamos dos páginas por un logotipo cortado en 4.488 imágenes de 0,12 px de alto. MuPDF, PDFium, Poppler y PDFKit llenan
entero el píxel que toca cada una, que es la regla de §10.7.4; nosotros, la parte exacta, y las letras salían a la mitad de grosor. Ahora una imagen derecha de menos de
un píxel de ancho o de alto llena los píxeles que toca. Solo eso: las de más de un píxel siguen con su borde exacto, y ni dentro de las texturas ni en las letras Type 3 se aplica.

## 0.1.8: lo que perdió la 0.1.7 (31-12-2026)

La 0.1.7 midió 99,345, sexta. Perdía seis pruebas de Conformidad de las 114 nuevas y una página de un PDF sorpresa.

### Los grupos en CMYK se funden en RGB

La página sorpresa es una foto gris en RGB con un degradado cian encima, en Multiply, dentro de una página con grupo `/DeviceCMYK`. Pasábamos la foto a tintas,
fundíamos ahí y al volver sumábamos cian y negro (§10.4.2.3): los oscuros salían azules. Se probaron tres maneras en las 57 páginas reales, de 1.600 documentos, en
que cambia algo:

| Distancia media a | MuPDF | PDFium | Poppler | PDFKit | el más cercano |
|---|---:|---:|---:|---:|---:|
| Tintas, sumando el negro (0.1.7) | 4,28 | 5,23 | 7,13 | 7,40 | 4,28 |
| Tintas, multiplicando por el negro | 3,92 | 5,23 | 7,24 | 7,34 | 4,20 |
| **En RGB** | **3,91** | **5,00** | **7,08** | **7,28** | **4,10** |

La norma pide fundir en el espacio del grupo, pero lo nuestro tampoco lo era: las pinturas ya llegaban convertidas a RGB y el reparto en tintas era inventado.
La segunda arregla la foto y estropea otra página (de 7,3 a 11,8). La de la foto pasa de 14,5 a 6,4, con los jueces a entre 5 y 8 unos de otros. Se quita el modo por tintas del compositor, unas 290
líneas menos, y en las demás páginas no cambia ni un byte.

### Los bordes que comparten dos figuras lisas ya no se repasan

Para buscar fallos antes que la arena, se dibujaron con los cuatro jueces sus listas de PDFs sorpresa ya publicadas. En las dos primeras, 2.502 páginas, perdíamos tres:
la de `/All` (abajo) y dos por **ser más exactos que los demás**. Un marco oscuro con un trazo blanco encima, los dos con el mismo borde: donde el borde cubre medio píxel, multiplicar
coberturas deja un cuarto de oscuro, y los cuatro jueces enseñan esa raya; el repaso por muestras (`samples.rs`) la quitaba entera, y a la arena le faltaba una raya de 200 px.

| Repaso | Páginas perdidas de 2.502 | Conformidad | Corrientes | `dif` de Guiones |
|---|---:|---:|---:|---:|
| Siempre (0.1.7) | 2 | 353 | 408 | 0,028 |
| Nunca | 3 (costuras entre teselas de imagen, que ningún juez enseña) | 353 | 408 | 2,505 |
| **Solo entre imágenes, sombreados o mosaicos, si los parte su recorte, y en guiones más finos que el píxel** | **0** | 353 | 408 | 0,028 |

También entre las casillas de un mosaico que se tocan a medio píxel (`Tape::joints`), que ningún lector separa. En los demás monstruos cuesta 0,02 de `dif` entre todos: 0,002 puntos, y una página vale 0,05. Donde solo hay figuras lisas ya ni se planea, así que además tarda menos.

### Las imágenes derechas llenan los píxeles que tocan

Con esas listas ya enteras, se sortearon otras dos que no habíamos visto: 1 página perdida de 1.329. Cinco fotos en fila, cada una acabada a mitad de una columna y con una raya
negra al lado: pintábamos la parte exacta y quedaba una raya de fondo; los cuatro jueces llenan el píxel. En otra lista pasaba algo parecido con una portada hecha
de tiras de imagen, cada una recortada dos veces a su sitio: la cobertura multiplicada tres veces dejaba ver un 62 % de fondo en la junta.

Distancia media en 1.200 páginas sorteadas de las 6.555 reales en que cambia algo:

| | MuPDF | PDFium | Poppler | PDFKit | el más cercano | Gigapíxel, `dif` |
|---|---:|---:|---:|---:|---:|---:|
| Parte exacta | 3,02 | 4,12 | 5,86 | 4,45 | 3,166 | 0,022 |
| **La imagen se estira hasta el píxel entero** | 2,42 | 3,50 | 5,25 | 4,86 | 2,656 | 1,242 |
| Se abre la figura, y la imagen sigue en su sitio | 2,97 | 4,08 | 5,83 | 4,46 | 3,145 | 0,153 |

Se estira, salvo la imagen con más de 256 muestras por píxel, que sigue con su parte exacta: ahí cada píxel es la media de tantas que moverlas un poco cambia más el
dibujo que lo que arregla en el borde. El Gigapíxel se queda en 0,022.

- Un recorte rectangular a menos de un píxel del borde de la imagen cuenta por los píxeles que toca, como ella. Si no, entre dos tiras abiertas bajo el mismo recorte se ve la junta:
  se perdía una página.
- **Abrir también los recortes de todo lo demás**, como hacen tres jueces: 3,258 → 3,240 al más cercano. No compensa lo que toca.
- **Salvo el recorte que ya se ha quitado a una figura que llega a su borde**: ese se abre también para lo demás. Si no, un relleno claro encima de una foto o de un fondo
  recortados a su sitio los tapaba a medias en el píxel del borde, y quedaba una raya oscura alrededor: dos páginas perdidas de 6.212, y ninguna al abrirlo. Y si los recortes
  no tienen nada en común no se abre ninguno: dejaban ver una raya entera de lo que no se ve.
- **Recortar así los rellenos lisos**: varios bajo un mismo recorte ya se componen juntos, y se perdía.
- Dentro de un mosaico, una máscara o una letra Type 3, la parte exacta, como antes.

### Mosaicos dentro de mosaicos, por puntos

Babel son cinco pisos de mosaicos, cada uno dibujado con el de debajo. Cada piso era una textura que promediaba lo promediado. Ahora (`dots.rs`), si todo es liso, opaco y sin huecos, el
color de cada punto se busca bajando de celda en celda, con 16 × 16 puntos regulares por píxel, y se promedia solo al final. El `dif` de las dos vistas juntas pasa de 0,59 a 0,057, y la memoria, de 158
a 21 MB.

**No es más exacto que el área**: la referencia de la arena mira esos mismos 16 × 16 puntos, y con otra rejilla nos quedaríamos a 0,1. Lo de «no compensa resolver por muestras el zoom de
Babel» (26-12) era con otras reglas. Con letras, transparencia, huecos o más de 16.000 millones de cuentas (hacia los 2.000 px de lado) va por el camino de siempre.

Una revisión contra la 0.1.7 y contra dibujos ocho veces mayores encontró, antes de publicarlo: un pánico con coordenadas que no son números; páginas perdidas porque su trabajo y su memoria
se cobraban a la página (ahora van aparte, con tope propio); texturas guardadas con los mosaicos de dentro sin resolver; rayas entre dos puntos que desaparecían de toda la página (si con puntos
escalonados sale otra cosa, se usan esos); un color medio que suponía que lo de dentro cabe en la celda, y agujeros en el borde de las casillas. Por debajo de medio píxel vale el color medio.

### Más de lo mismo

- **Separación `/All`**: se pinta por su alternativo, como los cuatro jueces. Antes, «todas las tintas a la vez», que es lo que dice §8.6.6.4: un fondo al 21 % salía gris y no pardo.
- **`type3_modo` ya pasa sin tocar nada**: la arena lo juzgaba al revés y lo corrigió el 31-12 (issue 186).
- **Letras de un mismo objeto de texto** (/TK, §9.3.8): si una cadena translúcida pisa a otra anterior del mismo BT…ET, el objeto entero va en un grupo knockout.
  Se decide al llegar a ET, así que el texto corriente no paga nada.
- **Un recorte que contiene la figura no se aplica**: cobertura por cobertura dejaba a un cuarto un borde que valía la mitad.
- **Fax mixto (K > 0) sin fines de línea**: el bit que dice el tipo de fila está siempre.
- **Un comentario de cientos de megas** se salta sin guardarlo.
- **Funciones muestreadas de muchas entradas**: las 2^16 esquinas se recorrían calculando cada una desde cero. De 16 en 16, veinte mil colores de
  dieciséis tintas pasan de agotar los 30 s a dibujarse en 7.
- **Lo que encontraron las dos últimas revisiones y los ficheros estropeados**, todo de esta versión y todo corregido con su prueba: la raya alrededor de una foto recortada con algo claro encima; dos
  recortes que no se pisan y dejaban ver una raya; las baldosas del Fractal que no cobraban lo que miraban, y un formulario llamado en mitad de un texto translúcido (`BT … /X Do … ET`), que guardaba
  como suyo el grupo de las letras de antes y a la tercera vez se lo ponía a otras figuras.

## 0.1.9: lo que perdió la 0.1.8 (2-1-2027)

La 0.1.8 midió 99,329, segunda. El 1-1 la arena pasó de 353 a 489 pruebas de Conformidad, casi todas de dos clases: cantidades enormes y atajos que recuerdan de más o de menos.
Perdía diez, y cada una vale 0,05 puntos.

### Las diez

- **Patrones de sombreado con `/ExtGState`** (§11.6.7): el patrón se pinta aparte, con su modo, su máscara y su opacidad, y el resultado es el color de la figura. Antes solo contaba `ca`.
- **Mosaicos cuya caja es mucho mayor que el paso**: en cada punto se solapan miles de casillas, y se cobraban todas. Ahora, si pasa del cupo, se mira en qué casillas pinta algo cada orden y solo van esas.
- **Mosaicos con un modo de fusión dentro**: si eran muchas casillas iban a una textura, que no ve la página. Cuando no se pisan, pintar casilla a casilla es lo mismo que pintar cada figura de la
  celda en todas a la vez: una textura por figura, que se funde con la página. Da igual cuántas casillas sean.
- **Letras Type 3 que se pisan**: todas las órdenes de una letra cuentan como una antes del knockout de §9.3.8.
- **Fundir en CMYK**: un grupo aislado en `/DeviceCMYK` en el que todo lo que se pinta son tintas de verdad se compone dos veces, una con cian, magenta y amarillo y otra con el negro, y se pasa a RGB
  al final. No deshace lo de la 0.1.8: si dentro hay una foto en RGB o cualquier otra cosa, se sigue fundiendo en RGB.
- **CMap con más de ocho padres** (hasta 32, y el trabajo se cuenta entre todos), **`/Decode` en JPEG 2000** (solo vale en máscaras, §7.4.9) y **texto que recorta y no tiene contornos** (no recorta nada).

### Buscar las siguientes antes que la arena

La tanda de la arena dice ser la primera de varias, así que se escribieron 200 pruebas con el mismo método (cada una con su respuesta correcta por la norma) y unas 13.000 comparaciones al azar
entre dos formas de escribir el mismo dibujo. Salieron trece fallos en las primeras, doce corregidos, y dos en las segundas:

- **Nombres indirectos** en `/Subtype` y `/S` de un grupo, en los modos de una lista de `/BM` y en `/CFM`: se leían como si no estuvieran.
- **Capas**: `/AS` con el suceso `View`, `/BaseState` y los operadores de `/VE` indirectos.
- **Anotaciones**: un enlace con apariencia la enseña, y la marca `Invisible` solo cuenta en tipos que no son de la norma.
- **La caja de un sombreado** recorta también su `/Background`.
- **Mosaicos anidados con modo de fusión** y **formularios repetidos bajo una máscara**: la copia guardada no veía la página, o veía la máscara de otra.
- **Las puntas de un trazo de guiones** que asoman a otra banda de la página se perdían.
- **El decimotercero no se toca**: un sombreado radial en el que los cuatro jueces dibujan lo mismo que nosotros.

Tres páginas que agotaban su cupo se dibujan: mosaicos anidados de un solo color (se propaga el color), listas de guiones de miles de números que repiten un periodo (se acortan) y una misma letra miles
de veces en el mismo sitio.

### Lo que encontró una revisión de lo nuevo

Una sesión sin contexto, con 169 PDFs hechos para romper cada cambio:

- **Repetir las celdas con modo casilla a casilla** fue la primera solución, y dejaba una rejilla si no caían en píxeles enteros: los bordes de dos casillas vecinas no suman uno al multiplicar. De ahí
  lo de figura a figura, que además arregla lo que la 0.1.8 hacía mal con más de 16.384.
- **El estado gráfico del patrón** se perdía en las letras pequeñas de una cadena larga y en las imágenes que son plantillas.
- **El fondo de una malla con caja** desaparecía también dentro de ella.
- **Un grupo CMYK repetido muchas veces** volvía a fundirse en RGB, y 128 grupos a página entera tardaban 24 s con un hilo.

**Probado y retirado**: la letra repetida en el mismo sitio se saltaba desde la segunda vez, porque en un objeto de texto la nueva sustituye a la anterior. Pero dos letras iguales en el mismo sitio son la negrita de
toda la vida, y los cuatro jueces oscurecen su borde. Una página real se alejaba de ellos. Ahora se salta a partir de 64, cuando ya no cambia nada.
