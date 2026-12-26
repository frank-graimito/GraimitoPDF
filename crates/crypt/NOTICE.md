Implementación propia de lectura del gestor Standard a partir de ISO 32000-2 §7.6.3
y el dosier interno 04_conformidad §2.7 (relleno y derivación). MD5 según RFC 1321,
SHA-2 según FIPS 180-4, AES según FIPS 197. Constantes calculadas con senos para
MD5 y raíces de primos para SHA-2. Vectores públicos de RFC 6229 y NIST SP 800-38A §F.2.
tests/qpdf.txt contiene únicamente campos y datos de prueba de cinco PDF sintéticos
generados localmente con qpdf (R2 a R6, usuario vacío). No se requiere qpdf al ejecutar las pruebas.
