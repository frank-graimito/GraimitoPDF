# GraimitoPDF

Lector de PDF con motor propio en Rust, sin MuPDF, PDFium ni ninguna otra dependencia. Dibuja páginas a PPM con el protocolo
de [PDF Arena](https://pdf-arena.com/), donde quiere competir; todavía no se ha presentado.

```sh
cargo build --release
./target/release/graimito fichero.pdf 1008 salida 1 2   # salida_p1.ppm y salida_p2.ppm
```

Cómo está hecho: [ARCHITECTURE.md](ARCHITECTURE.md). Estado: [STATUS.md](STATUS.md). Plan: [ROADMAP.md](ROADMAP.md).

Licencia: MIT o Apache-2.0, a elección de quien lo use.
