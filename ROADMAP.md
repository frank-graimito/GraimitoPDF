# Hoja de ruta

Cada carril se cierra con pruebas propias y pasa por `bench/puerta.py` antes de integrarse.

| Hito | Carriles | Se cierra cuando |
|---|---|---|
| 1. Cimientos | base ✔ · banco · filtros · funciones · códecs · núcleo (doc + intérprete + adaptador) · rasterizador · compositor · fuentes | el PDF de dos páginas sale píxel a píxel; cada módulo pasa sus vectores |
| 2. Cobertura | color y sombreados · patrones e imágenes · anotaciones · cifrado | C 99/99, P 320/320, E 127/127, D contra los jueces |
| 3. Monstruos | contenido e inflate por épocas · recortes perezosos · mosaicos · mallas · tinta | 16/16 y las 4 latencias con ≥ 30 % de margen sobre el líder medido aquí |
| 3b. PDFs corrientes | jueces y medición propia (`bench/internet.py`) · abrir · texto y fuentes · imágenes y zoom a 4000 px | 2.432/2.432 páginas y ≥ 0,95 en pasar, abrir y ampliar con la fórmula de la arena |
| 4. Generalización | 5 semillas nuevas, PDFs parecidos pero distintos, ASan, fuzz | ninguna regresión; mismo dibujo con 1, 4 y 8 hilos |
| 5. Fidelidad | grupos, babel, ovillo, conflación | suma de dif < 2,3 (o < 1,5, según la fórmula que toque) |
| 6. Candidatura | instalación limpia con `cargo install --git`, ficha, receta, licencias, borrador | **OK expreso del dueño antes de abrir el PR** |
