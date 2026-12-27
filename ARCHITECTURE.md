# Arquitectura

```
fichero ─ doc ──────────────► render (intérprete) ──► cinta de órdenes ──► bandas en paralelo ──► RGB8 ─► PPM
          │ filters, crypt     │ font, codecs, psfn      figura · pintura     raster → Coverage
          └ objetos, páginas   └ color, sombreado,       · estado · recorte   comp   → Rgba f32
                                 patrones, imágenes
```

| Crate | Contenido | Depende de |
|---|---|---|
| `gr-base` | geometría f64, `Path`, `Coverage`, `Paint`, `pool`, `Budget`, `Error`. **Contrato congelado** | — |
| `gr-filters` | Flate en serie y en paralelo, predictores, LZW, ASCII85, ASCIIHex, RunLength, Brotli | base |
| `gr-crypt` | cifrado estándar V1-V5 | base |
| `gr-psfn` | funciones 0, 2, 3 y 4: intérprete f64 de referencia y compilador vectorial idéntico bit a bit | base |
| `gr-raster` | rellenos por área exacta, trazos, guiones, tinta subpíxel | base |
| `gr-comp` | 16 modos de fusión, grupos, knockout, máscaras suaves | base |
| `gr-paint` | espacios de color, sombreados 1-7, mallas, imágenes como `Paint`; todo con especificaciones planas | base, psfn |
| `gr-codecs` | DCT, CCITT, JBIG2, JPX | base |
| `gr-font` | TrueType, CFF, Type 1, CMaps, codificaciones, métricas, sustitutas | base |
| `gr-doc` | objetos, xref (tabla, flujo, híbrida, reparación), object streams, árbol de páginas | base, filters, crypt |
| `gr-render` | intérprete, estado gráfico, patrones, anotaciones; rellena las especificaciones de los demás | todos |
| `graimito` | adaptador de la arena (`crates/cli`) | base, doc, render |

## Contratos (`crates/base`)
- **`Coverage`**: tramos por fila; un tramo está lleno (`FULL`) o lleva un f32 por píxel. La producen `raster` y los
  recortes; la consume `comp`.
- **`Paint`**: `row(x, y, out)` da RGBA premultiplicado con la muestra en el centro del píxel. La implementan color plano,
  sombreados, imágenes y patrones. No puede depender de cómo se reparta la página.
- **`Path`** en f64. **`Matrix`**: `cm` es `m.then(&ctm)`.
- **`pool::run/map`**: hilos persistentes; anidado se ejecuta en serie. `map_open` sí reparte dentro de otro reparto, para pocas tareas de tamaños
  muy distintos. `beside` va haciendo en los hilos libres lo que apunte el que interpreta: es solo un adelanto, y **no puede cambiar ni el
  dibujo, ni el error, ni lo que se cobra**. Quien espera ayuda solo en lo que cuelga de su propio reparto.
  `awaited` le dice a macOS que alguien espera a ese hilo; no se hereda, así que la llama cada hilo que lee o dibuja al empezar.
- **`Budget`**: memoria y trabajo contados por página. Una unidad es nanosegundo y medio. Los códecs (`*_counted`) dicen los
  nanosegundos que han costado, salga o no la imagen, y `Loader::pay` los cobra una vez por imagen, sin mirar qué hilo la leyó.
  Una función cuesta lo que ejecuta en 256 puntos fijos (`Function::weigh`), y una pintura, lo que diga `Paint::cost`.

## Reglas numéricas
1. Matrices, funciones y sombreados en **f64, sin FMA y sin reasociar**: se evalúa en el orden en que lo escribe el PDF.
2. Color acumulado en f32 premultiplicado; se cuantiza una sola vez, al final: `floor(255·v + 0,5)`. DeviceRGB no se
   linealiza. Texturas intermedias en f16 o más, nunca en 8 bits.
3. Cobertura = área exacta según la regla de relleno. Las líneas finas no se engordan. Trazo de longitud cero: disco con
   remate redondo; nada con remate plano o cuadrado.
4. **Sin conflación**: dos figuras opacas del mismo color que comparten un borde no dejan costura; los recortes se
   intersecan como regiones, no multiplicando alfas. Mecanismo: la página se compone a escala **k = 1, 2 o 4** por eje, con
   área exacta dentro de cada subpíxel, y se promedia al final. `k` sale del trabajo contado y de cuántos bordes coinciden
   en los mismos píxeles, igual para cualquier PDF.
5. Grupos, knockout, forma separada de opacidad y máscaras suaves están en el estado gráfico desde el principio.
6. Sin topes silenciosos: o se dibuja entero o se devuelve error.
7. Memoria: nunca la lista completa de operaciones ni una imagen gigante inflada; se trabaja por épocas y por bandas.

## Contenidos gigantes
- **Lectura** (`filters/deflate/ahead.rs`, `render/pieces.rs`): el flujo se infla a trozos en hilos propios, sin barreras, y
  cada trozo se analiza en el hilo que lo acaba, suponiendo dónde empieza el primer operador. El análisis solo vale si ahí
  acababa el trozo anterior; si no, se lee en serie. Mientras, el hilo que llama ejecuta en orden lo ya analizado.
  Las memorias son contadas: si a la cadena le falta una, se la quita al último trozo inflado a ciegas, que se repetirá.
- **Análisis** (`render/marks.rs`): un bit por byte y clase (blanco, fin de palabra, punto, letra), de 64 en 64; primero se
  busca el operador y después se leen sus números, de dos en dos.
- **Suposición** (`Guess` en `pieces.rs`): el que analiza conoce la última matriz, grosor y fuente que dejó el intérprete y
  reduce ya los lotes a píxeles. Quien los recibe comprueba que eran los suyos; si no, ejecuta esos bytes como siempre, y
  tras ocho fallos se deja de suponer.
- **Épocas** (`render/epochs.rs`, `Canvas` en `tape.rs`): al pasar de 96 MB la cinta se dibuja sobre capas que persisten y se
  vacía. Grupos, máscaras y recortes abiertos siguen en la época siguiente.
- **Lotes** (`render/specks.rs`, `render/text/tiny.rs`): las figuras, trazos y letras que caben en un píxel se suman con su área exacta y una máscara
  de 16 × 16 para unir las seguidas del mismo color. Un trazo de miles de tramos finísimos es tinta por píxel (`raster/hair.rs`):
  cada hilo suma en su rejilla y al acabar se juntan. `Pending` une los lotes seguidos, así que uno largo de texto se hace a trozos.
- **Recortes encadenados** (`render/onion.rs`): desde ocho rellenos opacos que tapan enteros su recorte, el recorte pasa a ser
  muestras de 8 × 8 que solo menguan, y cada una recibe el color que tenía al morir.
- El reparto en trozos e hilos conserva el dibujo (`GRAIMITO_THREADS`): un lote cobra lo mismo que sus figuras una a una, para que la
  época se corte en el mismo operador. Al cambiar el corte (`GRAIMITO_EPOCH`),
- **Bloques grandes** (`cli/large.rs`): en macOS, los de 4 MB o más van directos al sistema y vuelven a él al soltarlos; `malloc` se los queda y
  cuentan como memoria del proceso. `try_vec` estrena lo que pide: para reservar sin ocupar, `try_reserve` y alargar según se usa.
- El reparto en trozos e hilos conserva el dibujo (`GRAIMITO_THREADS`). Al cambiar el corte (`GRAIMITO_EPOCH`),
  los bordes compartidos entre épocas o dentro de un grupo abierto al corte pueden quedar sin repaso a escala 1.
- **Capa por bloques** (`comp/lib.rs`, `flat`): cada 64 píxeles seguidos de un solo color guardan ese color y no se escriben hasta
  que algo los pinta a medias. Quien lea `pixels` tiene que pasar antes por `touch`. Cada hilo reutiliza las capas de su banda anterior.
- **Relleno grande** (`raster/fill.rs`, `Split`): se separa en grupos de contornos que no se tocan, y cada banda solo barre los suyos.
- **Letras aplanadas** (`raster/flat.rs`, `How::Flat`): una figura pequeña (6 a 512 órdenes, hasta 1024 px) se aplana una
  vez por contorno compartido y parte lineal de la matriz; cada aparición barre esas aristas desplazadas. Si el área la corta por un
  lado, o no se deja, va por `fill` como las demás. Si se cruza, sus aristas se parten antes por
  los cruces (`untangle`). Igual con los trazos sin guiones (`Flat::stroke`). Para que las letras iguales compartan trazo, `text.rs` deja en el trazado solo
  la parte lineal de la matriz de la letra y pasa la traslación a la de la orden.
- **Figuras solas, directas al RGB** (`Tape::lone`, `comp::paint_last`): a escala 1 el papel se pone con un `memset` por banda, y una
  figura de color plano y modo Normal cuya caja no pisa la de ninguna otra de la banda se escribe en la salida sin pasar por la capa.
  `Layer::direct` apunta esos píxeles, y `resolve_over_paper` ya no los toca. Es la misma cuenta que por la capa, byte a byte.
  Si además es una letra aplanada y lo que hay debajo es de un solo color, va del contorno a los bytes sin guardar su cobertura
  (`Flat::each` → `comp::Direct`). El blanco del papel no se vuelve a escribir.
- **Órdenes por banda** (`Prepared::index`): cada banda recorre solo las que la tocan. El índice tiene tope, y las que darían error o no
  tienen caja van en todas, así que el resultado y el error son los de recorrer la cinta entera.
- **Página en varios flujos** (`Interp::page`): los pequeños se inflan a la vez, de 32 en 32, y sus fuentes se abren juntas. Se
  interpretan en su orden y se cobra lo mismo con cualquier número de hilos.
- **Imágenes juntas** (`render/image.rs`, `Interp::settle`): interpretar una imagen solo mira su diccionario; la cinta lleva un hueco
  (`Late`) y al acabar la página, o la época, se leen todas. Las que más cuestan van de una en una y repartidas por dentro, y el
  resto, una por hilo. Las de más de 32 MB, siempre solas. Igual con las fuentes que nombra el contenido (`open_fonts`).
  Se hace igual con un hilo, porque **lo que se cobra y dónde se corta la época no puede depender de cuántos haya**. Con `Limits::nested`
  los códecs se reparten la memoria de uno solo; a la que no le llega su parte se la lee después, sola y sin haber cobrado nada.
  Se leen antes de acabar la página si lo que cobrarían pasa de lo que ocupa la página en coma flotante (`late_limit`).
  La que no se puede leer se queda sin trazado. Las de las anotaciones se leen en el sitio: su error es solo de ellas.
- **JPEG sin marcas de reinicio** (`codecs/dct.rs`, `cuts`): cada hilo lee desde un byte cualquiera y el trozo anterior sigue hasta pasar
  por un bit donde el siguiente también empezó una MCU. Si alguno no casa, se lee seguido. `Limits::nested` lo evita dentro de un reparto.

## Lo que se repite de una página a otra
`render/repeat.rs`, dos cachés de proceso con tope que se vacían enteras al llenarse. Nada de lo que guardan cambia el dibujo ni los límites:
- **Formularios**: si uno solo pinta trazados de tinta lisa y hereda colores de dispositivo (se mira operador a operador), se guardan sus órdenes, recortes y marcas con todo lo
  que heredó. Vuelven a la cinta cuando hereda lo mismo bit a bit, y se cobra el trabajo y el máximo de memoria que costó ejecutarlo.
- **Figuras aplanadas** (`How::Flat`): las de un trazado que tiene alguien más que la cinta, una fuente o un formulario guardado.
- Una figura más alta que una banda y que sale una sola vez no se aplana entera: cada banda rellena lo suyo. Las de un formulario guardado
  cuentan siempre como únicas (`Tape::single`), porque ejecutarlo las habría hecho nuevas.

## Formularios repetidos
Un formulario que se dibuja muchas veces a escala parecida se guarda como textura f16 con una resolución de 4 muestras por
píxel, redondeada a potencia de dos (64 a 2048), y se reduce con pirámide y filtro bilineal. La elección coincide con la que
usa la arena para calcular su respuesta y con la de H1st0ry; se dice aquí para que conste. Vale para cualquier PDF. Lo que no
invoca a otros formularios se integra con 4 × 4 muestras por cada una de su textura, y lo que se usa una sola vez y sin giro no
se redondea a potencia de dos.
