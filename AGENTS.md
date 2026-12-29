# GraimitoPDF — reglas para agentes

Motor PDF propio en Rust para competir en [PDF Arena](https://github.com/devruso-php-caca/pdf-arena). Sin MuPDF, PDFium
ni otros motores. Documentación y comentarios en español; identificadores en inglés.

**Objetivo**: corrección total (R 16/16, C 101/101, E 152/152, P 320/320, D 3.224/3.224) y la mejor Interactividad, que desde
el 25-12-2026 es 3/4 PDFs corrientes de internet (pasar, abrir y ampliar) y 1/4 pergamino y Abismo; después, más fidelidad que
nadie. Un caso perdido de C, E o P cuesta más que toda la fidelidad que queda por ganar. Metas
internas: 16 sesiones en < 3 s y < 500 MB en un M1 Pro.

## Dónde está cada cosa
- `ARCHITECTURE.md`: módulos, contratos, reglas numéricas. **Léelo antes de escribir código.**
- `ROADMAP.md`: carriles y criterios. `STATUS.md`: estado comprobado. `DECISIONS.md`: qué se decidió y por qué.
- `~/Projects/pdf-arena-ref/` (fuera de git): `arena/` (copia de la arena; **no la modifiques**), `arena2/` (las reglas nuevas y los PDFs de internet; igual), `arena/out/` (corpus y
  respuestas, semilla local 714203), `h1st0ry/` (el líder, MIT/Apache) y `dossiers/*.md`: el análisis ya hecho. Lee solo
  el dosier que cite tu encargo; no releas las fuentes de la arena.

## Reglas
1. **Nada de reconocer la arena**: ni semillas, ni nombres de fichero, ni documentos concretos de la lista de internet, ni la forma en que escribe `generar.py`. Una ruta
   rápida se elige por elemento, comprobando una propiedad general de los datos, y sin ella el camino general también
   tiene que acabar bien.
2. **Procedencia**: no copies código. No abras el de Teseo (su licencia nos excluye) ni el de motores AGPL (kret,
   KriptaPDF, ZigZag, Legio, COBOL, reader-core, Cove). Toda idea, tabla o dato ajeno se apunta en `NOTICE.md`.
3. **Entrada hostil siempre**: aritmética comprobada con lo que venga del fichero, `gr_base::try_vec` para tamaños leídos,
   nada de recursión sin tope, bucles acotados. Error limpio, nunca pánico ni señal. `unsafe` solo con `// SAFETY:`.
4. **Determinismo**: mismo dibujo con 1, 4 y 8 hilos (`GRAIMITO_THREADS`). Decide por trabajo contado, nunca por reloj.
5. Sin dependencias externas salvo que el encargo lo diga. Código mínimo: nada de abstracciones para después.
6. Toca solo los ficheros de tu carril. `crates/base` es un contrato: si no te vale, pregunta al coordinador.

## Máquina (Mac de 8 GB compartido con otros agentes)
- **Todo lo que compile, pruebe o mida va por `scripts/turno.py`**: `scripts/turno.py -- cargo test -p gr-raster --profile fast`.
  Para cronometrar, `scripts/turno.py --medir -- ...`. Nunca lances un lector sin él: corta por memoria y tiempo.
- `--profile fast` a diario; `--release` solo para medir. No generes `gigapixel`, `infinito`, `malla`, `abismo` ni
  `helipuerto`: los gestiona el coordinador.
- Python con numpy: `~/Projects/pdf-arena-ref/venv/bin/python`.

## Economía
Salidas de órdenes recortadas (`| tail`), nada de volcar ficheros enteros. No relances lo que ya está medido.

## Al terminar
`cargo fmt --all`, `clippy` sin avisos en tu crate y pruebas en verde. Commit en tu rama con mensaje en español y las líneas
de atribución de tu herramienta; **no hagas push ni PR**: integra el coordinador. Informe final de ≤ 25 líneas: qué
funciona, cómo se comprobó (orden y resultado), números, qué falta y qué salió mal.

## Machine Resource Coordination

This machine is shared with other projects and is managed by Chronos,
the central machine resource coordinator.

You MUST request authorization from Chronos before executing:

- Performance benchmarks
- Load and stress tests
- Intensive test suites
- Large compilations
- CPU-intensive workloads
- Memory-intensive workloads
- Disk-intensive workloads
- Any operation that may interfere with another project's measurements

Wait for an explicit GRANTED response before starting.

If your request is QUEUED, continue working on compatible lightweight
tasks such as code review, implementation, documentation, planning or
research.

Prepare everything necessary before requesting exclusive access.

Once granted:

- Start the workload promptly.
- Maintain the required heartbeat.
- Report unexpected resource contention.
- Release the allocation immediately after completion.
- Report completion even when the workload fails.

Never bypass Chronos.
Never assume the machine is available.
Never hold exclusive access while reasoning, editing or planning.

Respect all scheduling decisions and project priorities.

To reach Chronos: `orca orchestration send --to bot:Chronos --type question --subject '<project>: <workload>' --body '<command, expected duration, resources needed>'`
