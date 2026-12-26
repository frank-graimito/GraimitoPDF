# Procedencia de `gr-paint`

Implementación propia de ISO 32000-1:2008, §§ 8.6 (color), 8.7.4 (sombreados) y 8.9 (imágenes). Sin código de otros motores.

- **CMYK** (`src/cmyk.bin`, 9⁴ colores sRGB): calculado con `src/cmyk.py` a partir del perfil `CGATS001Compat-v2-micro.icc`
  de [saucecontrol/Compact-ICC-Profiles](https://github.com/saucecontrol/Compact-ICC-Profiles), dedicado al dominio público
  (**CC0 1.0**); describe la impresión SWOP de los datos CGATS TR 001. 8.464 bytes, SHA-256
  `73e1ba37d2bad5bab2a964f40a9eed96209666efc067c3322626214bbef234a0`. No se distribuye el perfil, solo la tabla.
  Cálculo: tabla A2B0 (colorimétrica; curvas de entrada, rejilla de 6⁴ multilineal, curvas de salida) → Lab D50 → XYZ →
  sRGB con el papel como blanco, recortado a [0, 1] y redondeado a 8 bits. Frente al perfil completo, con 60.000 mezclas al
  azar: media 1,5 niveles, máxima 26. Ningún valor está tomado ni ajustado de la salida de otro lector: con los cuatro
  jueces solo se ha comparado el resultado.
- [ICC.1:2010](https://www.color.org/specification/ICC1v43_2010-12.pdf) (International Color Consortium), §§ 6.3, 10.5, 10.8–10.10 y 10.16. Se usaron las codificaciones de PCS Lab y XYZ, las curvas y los formatos de tablas mft1, mft2 y mAB. La rejilla sRGB se calcula a partir del perfil del propio documento.
- **IEC 61966-2-1** (sRGB) y matriz de adaptación de **Bradford**: constantes públicas, en la forma que publica B. Lindbloom.
