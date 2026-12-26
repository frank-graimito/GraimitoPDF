Implementación propia de DEFLATE y zlib según RFC 1951 y 1950 (tablas de longitudes y distancias,
códigos canónicos, Adler-32). Estrategia de trozos especulativos con marcadores descrita en el
dosier interno 03_monstruos, §2.1. Filtros PDF según ISO 32000-2 §7.4 y dosier 04_conformidad §1.2.

Brotli según RFC 7932 (J. Alakuijala y Z. Szabadka, julio de 2016, IETF Trust,
https://www.rfc-editor.org/rfc/rfc7932.txt). Datos normativos del apéndice A en
src/brotli/dictionary.bin (122784 bytes, CRC-32 5136cb04), apéndice B en transforms.rs
(121 transformaciones, CRC-32 3d965f81) y §7.1 en context.bin (Lut0, Lut1 y Lut2 con
CRC-32 8e91efb7, d01a32f4 y 0dd7a0d6). Tablas de códigos y longitudes de §§3–6 y 9.
No se incorpora código de otros decodificadores.
Los ejemplos comprimidos de las pruebas se generaron localmente con Python zlib
y la utilidad brotli. Esta última solo se utiliza en pruebas comparativas si está instalada.
