# GraimitoPDF

> I've had to work hard every day of my life and what do I have to show for it? This PDF Reader and this haircut.

Lector de PDF con motor propio en Rust, sin MuPDF, PDFium ni ninguna otra dependencia: solo la biblioteca estándar. Dibuja páginas a PPM con el
protocolo de [PDF Arena](https://pdf-arena.com/), donde la 0.1.5 hace un 99,67 % (27-12-2026).

```sh
cargo install --git https://github.com/frank-graimito/GraimitoPDF.git --tag v0.1.6 --locked graimito
graimito fichero.pdf 1008 salida 1 2   # páginas 1 y 2, con 1008 px de lado mayor: salida_p1.ppm y salida_p2.ppm
```

Hace falta Rust 1.100 o posterior. Se desarrolla y se mide en macOS; para Linux compila, pero no se ha probado.

## Qué sabe hacer

- **Dibujo**: rellenos y trazos de área exacta, recortes, sombreados de los siete tipos, mosaicos, los 16 modos de fusión, grupos y máscaras suaves.
- **Texto**: TrueType (con sus instrucciones), CFF, Type 1 y Type 3. Si el PDF no trae la fuente, usa la del sistema o las que lleva dentro.
- **Imágenes**: JPEG, JPEG 2000, JBIG2 y CCITT, con códecs propios.
- **Ficheros**: Flate en paralelo, LZW, Brotli, cifrado con contraseña vacía, anotaciones, capas y reparación de documentos rotos.
- **El dibujo es el mismo con cualquier número de hilos**: lo que sale en él nunca se decide por el reloj.
- **Entrada hostil**: memoria y trabajo contados por página. Ante un fichero malicioso da un error limpio en vez de colgarse. Lo que se escape a esa cuenta lo corta una red de seguridad a los 30 s o los 4 GB.

No es un visor con ventana, no edita ni extrae texto.

## Cómo va

Resultados oficiales de la 0.1.5 en PDF Arena, medidos por la arena el 27-12-2026, con las pruebas de ese día, en un M1 Pro de 32 GB.

| Prueba | Resultado |
|---|---:|
| **Nota** | **99,67 %** |
| Monstruos: las 16 sesiones | 16/16 |
| Conformidad | 101/101 |
| Ficheros hostiles | 152/152 y 150/150 de fuzzing |
| PDFs corrientes generados | 320/320 |
| Páginas de la colección de pdf.js | 795/795 |
| Páginas de PDFs de internet | 2.429/2.429 |
| Interactividad | 99 % |
| Fidelidad | 99 % |
| Tiempo de las 16 sesiones | 12,8 s |
| Memoria máxima en las 16 | 818 MB |

Lo que falta para el 100 % es velocidad (el documento gigante tarda 402 ms y la arena pide 300) y fidelidad en las letras muy pequeñas y en las rayas
que se cruzan miles de veces.

La 0.1.6, todavía sin medir allí, pasa, abre y amplía páginas más deprisa, tarda menos en el documento gigante y da el tono exacto en los dientes más
finos que el píxel, uno de los dos atajos que anotó el autor de la arena. El otro sigue pendiente: donde se cruzan los guiones más finos que el píxel
de un trazo con cientos de miles, el tono sale más claro de la cuenta.

Son unas 50.000 líneas de Rust en 12 crates, más 9.200 de pruebas (468). El detalle, con lo que falla y lo que falta, está en [STATUS.md](STATUS.md).

```sh
cargo test --workspace                                                  # 442; hace falta python3
GRAIMITO_PY=python GRAIMITO_JBIG2=pdf-arena/jbig2 \
  cargo test -p gr-codecs -- --ignored                                  # otras 23: Python con Pillow y la carpeta jbig2 de la arena
```

## Cómo se ha hecho

El proyecto nació en parte para aprender a usar bien [Orca](https://github.com/stablyai/orca), que lanza y coordina agentes de programación en
paralelo. El código lo han escrito agentes; una persona ha puesto el objetivo, los límites y las decisiones importantes. De la primera línea a la
v0.1.3 ha pasado poco más de un día.

1. **El prompt.** Un documento de contexto (reglas de la arena, metas, qué no se puede hacer) y un encargo: que un agente, Claude Code, llevara la
   dirección técnica en bucle y preguntara solo lo importante.
2. **Los encargos.** Ese agente coordinador ha escrito unos 50, uno por problema. Casi todos llevan lo mismo: la medida de partida, la meta con un número,
   qué leer antes, qué ficheros tocar, qué se probó ya sin éxito, cómo comprobarlo y cuándo parar. «No se puede, y por esto» también es una respuesta válida.
3. **Orca.** Cada encargo es un trabajador con su rama y su *worktree*, hasta cuatro a la vez, con Claude, Codex o Cursor. Al acabar avisa al
   coordinador, que lee el cambio, pasa las pruebas y lo integra. Una cola propia ([scripts/turno.py](scripts/turno.py)) reparte la máquina, para que
   nadie compile mientras otro mide.
4. **Modelos compitiendo.** En las funciones PostScript, dos modelos hicieron el mismo encargo por separado y se quedó el más rápido, tras enfrentar
   uno con otro en 40.000 programas al azar.
5. **Revisión.** Cuatro rondas de agentes que buscan fallos en el código nuevo y otros que intentan refutarlos: 36 confirmados, 34 arreglados y dos
   aceptados. Es lo que más ha servido.
6. **Ataque.** Para la 0.1.4, cinco agentes fabricaron 274 PDF pequeños que agotaran el tiempo o la memoria: 57 hallazgos. Otros lo arreglaron por
   partes, y un revisor por parte intentó romper el arreglo. Los cuatro lo consiguieron, y hubo una segunda vuelta.

El repositorio se publica con el trabajo ya integrado; las ramas de los agentes no se suben.

## Reglas de la casa

- **Nada de reconocer la prueba**: ni semillas, ni nombres de fichero, ni documentos concretos. Cada atajo comprueba una propiedad de los datos y, si no
  se cumple, sigue el camino general.
- **Nada de código ajeno**: toda idea, tabla o dato de otros está apuntado en [NOTICE.md](NOTICE.md); entre ellos, los de H1st0ry PDF (MIT o Apache-2.0).
- **Los intentos fallidos también se guardan**, con sus números, en [DECISIONS.md](DECISIONS.md).

## Más

- [ARCHITECTURE.md](ARCHITECTURE.md): módulos, contratos y reglas numéricas.
- [ROADMAP.md](ROADMAP.md): plan y criterios para cerrar cada parte.
- [AGENTS.md](AGENTS.md): las instrucciones que siguen los agentes.

## Licencia

MIT o Apache-2.0, a elección de quien lo use. Las fuentes que lleva dentro, Liberation y Noto, van con la SIL Open Font License 1.1.
