"""Compara los códecs con Pillow (OpenJPEG, libjpeg, libtiff) sobre todos los flujos JPX, DCT y CCITT del corpus real.

  scripts/turno.py -- ~/Projects/pdf-arena-ref/venv/bin/python crates/codecs/examples/reales.py [--solo PATRÓN] [-v]

Saca cada flujo codificado con PyMuPDF (solo como lector de objetos), lo decodifica con el ejemplo `reales` de
este crate y con Pillow como caja negra, y cuenta: exacto, ±1, distinto, error nuestro, error de Pillow. Sin
pérdida tiene que salir exacto; con pérdida, a 1 nivel. No sube nada al repositorio: trabaja en /tmp/gr-codecs2.
"""
import argparse, base64, fnmatch, glob, io, json, os, re, struct, subprocess, sys, warnings, zlib

warnings.simplefilter('ignore')
import numpy as np
from PIL import Image, ImageFile

Image.MAX_IMAGE_PIXELS = None
REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
PDFS = os.path.expanduser('~/Projects/pdf-arena-ref/compartido.noindex/reales/pdfjs/test/pdfs')
TMP = '/tmp/gr-codecs2'
CODECS = {'JPXDecode': 'jpx', 'DCTDecode': 'dct', 'DCT': 'dct', 'CCITTFaxDecode': 'ccitt', 'CCF': 'ccitt'}


def extraer():
    """Flujos codificados de todos los PDF, a TMP/flujos, con su manifiesto. Se hace una vez."""
    import fitz
    fitz.TOOLS.mupdf_display_errors(False)
    fitz.TOOLS.mupdf_display_warnings(False)
    os.makedirs(f'{TMP}/flujos', exist_ok=True)
    filas = []
    for ruta in sorted(glob.glob(f'{PDFS}/*.pdf')):
        nombre = os.path.basename(ruta)[:-4]
        try:
            doc = fitz.open(ruta)
            if doc.needs_pass:
                doc.authenticate('')
            n = doc.xref_length()
        except Exception:
            continue
        for x in range(1, n):
            try:
                if not doc.xref_is_stream(x):
                    continue
                clave = lambda k: doc.xref_get_key(x, k)
                tipo, f = clave('Filter')
                if tipo == 'name':
                    filtros = [f[1:]]
                elif tipo == 'array':
                    filtros = [t[1:] for t in f.strip('[]').split() if t.startswith('/')]
                else:
                    continue
                if not filtros or filtros[-1] not in CODECS:
                    continue
                datos = doc.xref_stream_raw(x)
                for g in filtros[:-1]:
                    if g in ('FlateDecode', 'Fl'):
                        datos = zlib.decompressobj().decompress(datos)
                    elif g in ('ASCII85Decode', 'A85'):
                        datos = base64.a85decode(datos.strip().removeprefix(b'<~'), adobe=False) if not datos.strip().endswith(b'~>') \
                            else base64.a85decode(b'<~' + datos.strip().removeprefix(b'<~'), adobe=True)
                    elif g in ('ASCIIHexDecode', 'AHx'):
                        datos = bytes.fromhex(datos.decode('latin1').split('>')[0])
                    else:
                        raise ValueError(g)
                # Parámetros del último filtro.
                tp, dp = clave('DecodeParms')
                if tp == 'null':
                    tp, dp = clave('DP')
                parms = {}
                if tp == 'xref':  # indirecto
                    dp = doc.xref_object(int(dp.split()[0]), compressed=True)
                    tp = 'array' if dp.lstrip().startswith('[') else 'dict'
                if tp in ('dict', 'array'):
                    if tp == 'array':  # el último diccionario del array
                        trozos = re.findall(r'<<.*?>>|null', dp)
                        dp = trozos[len(filtros) - 1] if len(trozos) >= len(filtros) else ''
                    for k, v in re.findall(r'/(\w+)\s*(-?[\d.]+|true|false)', dp):
                        parms[k] = v
                cod = CODECS[filtros[-1]]
                fich = f'{nombre}__{x}.{cod}'
                with open(f'{TMP}/flujos/{fich}', 'wb') as s:
                    s.write(datos)
                num = lambda k, d: int(float(clave(k)[1])) if clave(k)[0] in ('int', 'real') else d
                # Componentes que espera el espacio de color del PDF (0: no se sabe) y si es indexado.
                cs = clave('ColorSpace')[1]
                m = re.fullmatch(r'(\d+) 0 R', cs)
                if m:
                    cs = doc.xref_object(int(m[1]), compressed=True)
                indexado = bool(re.match(r'\[\s*/(Indexed|I)\b', cs))
                m = re.match(r'\[\s*/ICCBased\s+(\d+) 0 R', cs)
                quiere = {'/DeviceGray': 1, '/DeviceRGB': 3, '/DeviceCMYK': 4}.get(cs, 0)
                if m and doc.xref_get_key(int(m[1]), 'N')[0] == 'int':
                    quiere = int(doc.xref_get_key(int(m[1]), 'N')[1])
                elif re.match(r'\[\s*/(CalGray|Separation)', cs):
                    quiere = 1
                elif re.match(r'\[\s*/(CalRGB|Lab)', cs):
                    quiere = 3
                elif re.match(r'\[\s*/DeviceN\s*\[', cs):
                    quiere = cs[cs.index('[', 1):cs.index(']')].count('/')
                filas.append(dict(
                    fich=fich, cod=cod, w=num('Width', 0), h=num('Height', 0), bpc=num('BitsPerComponent', 0),
                    cs=cs[:60], quiere=quiere, indexado=indexado, smaskindata=num('SMaskInData', 0),
                    mask=clave('ImageMask')[1] == 'true', parms=parms))
            except Exception as e:
                print('extraer', nombre, x, repr(e)[:80], file=sys.stderr)
    json.dump(filas, open(f'{TMP}/flujos.json', 'w'))
    return filas


def tiff_ccitt(datos, p, alto):
    """Envuelve un flujo CCITT en un TIFF mínimo para que lo lea libtiff."""
    k = int(p.get('K', 0))
    cols = int(p.get('Columns', 1728))
    comp, opts = (4, 0) if k < 0 else (3, (1 if k > 0 else 0) | (4 if p.get('EncodedByteAlign') == 'true' else 0))
    etiquetas = [(256, 4, cols), (257, 4, alto), (258, 3, 1), (259, 3, comp), (262, 3, 0), (273, 4, 8 + 2 + 12 * 9 + 4),
                 (278, 4, alto), (279, 4, len(datos)), (292 if comp == 3 else 293, 4, opts)]
    ifd = struct.pack('<H', len(etiquetas)) + b''.join(
        struct.pack('<HHI', t, ty, 1) + (struct.pack('<HH', v, 0) if ty == 3 else struct.pack('<I', v)) for t, ty, v in etiquetas
    ) + struct.pack('<I', 0)
    return b'II*\0' + struct.pack('<I', 8) + ifd + datos


def pillow(f, datos, tam=None):
    """(ancho, alto, comps, bytes) según Pillow, o lanza."""
    if f['cod'] == 'ccitt':
        alto = int(f['parms'].get('Rows', 0)) or f['h']
        im = Image.open(io.BytesIO(tiff_ccitt(datos, f['parms'], alto)))
        im.load()
        a = np.asarray(im.convert('L')) > 127  # WhiteIsZero ya resuelto: True = blanco
        return im.width, im.height, 1, a
    ImageFile.LOAD_TRUNCATED_IMAGES = f['cod'] == 'dct'  # un JPEG cortado se dibuja hasta donde llega
    im = Image.open(io.BytesIO(datos))
    # Si nosotros bajamos de resolución por memoria, Pillow igual (y no carga la imagen entera).
    k = next((k for k in range(1, 6) if tam == tuple(-(-v >> k) for v in im.size)), 0)
    if f['cod'] == 'jpx' and k and tam != im.size:
        im.reduce = k
    im.load()
    return im


_docs = {}


def mupdf(f, w, h, c, nuestra):
    """Segundo testigo para JPX, donde Pillow no llega (submuestreo, LA de 16 bits): el mapa de MuPDF."""
    import fitz
    nombre, x = f['fich'].rsplit('.', 1)[0].rsplit('__', 1)
    try:
        doc = _docs.setdefault(nombre, fitz.open(f'{PDFS}/{nombre}.pdf'))
        pm = fitz.Pixmap(doc, int(x))
        if (pm.width, pm.height, pm.n) != (w, h, c):
            return f' mupdf {pm.width}x{pm.height}x{pm.n}'
        d = np.abs(np.frombuffer(pm.samples, dtype=np.uint8).reshape(h, w, c).astype(np.int16) - nuestra)
        return f' mupdf máx {int(d.max())} >1: {(d > 1).mean() * 100:.2f}%'
    except Exception as e:
        return ' mupdf: ' + repr(e)[:40]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--solo', default='*')
    ap.add_argument('--extraer', action='store_true')
    ap.add_argument('-v', action='store_true')
    ap.add_argument('--perfil', default='fast')
    a = ap.parse_args()
    filas = extraer() if a.extraer or not os.path.exists(f'{TMP}/flujos.json') else json.load(open(f'{TMP}/flujos.json'))
    filas = [f for f in filas if fnmatch.fnmatch(f['fich'], a.solo)]
    print(len(filas), 'flujos', {c: sum(f['cod'] == c for f in filas) for c in ('jpx', 'dct', 'ccitt')}, flush=True)
    os.makedirs(f'{TMP}/salida', exist_ok=True)
    with open(f'{TMP}/manifiesto.tsv', 'w') as m:
        for f in filas:
            p = f['parms']
            b = lambda k, d: int(p.get(k, 'true' if d else 'false') == 'true')
            m.write('\t'.join(map(str, [
                f['cod'], f'{TMP}/flujos/{f["fich"]}', f'{TMP}/salida/{f["fich"]}.raw', int(float(p.get('K', 0))),
                int(float(p.get('Columns', 1728))), int(float(p.get('Rows', 0))) or f['h'], b('EndOfLine', False),
                b('EncodedByteAlign', False), b('EndOfBlock', True), b('BlackIs1', False),
                int(float(p.get('ColorTransform', -1))), f.get('quiere', 0), int(f.get('indexado', False))])) + '\n')
    subprocess.run(['cargo', 'build', '-q', '--profile', a.perfil, '-p', 'gr-codecs', '--example', 'reales'], check=True, cwd=REPO)
    r = subprocess.run([f'{REPO}/target/{a.perfil}/examples/reales', f'{TMP}/manifiesto.tsv'], capture_output=True, text=True)
    nuestro = dict(l.split('\t', 1) for l in r.stdout.splitlines())
    if r.returncode:
        print('el ejemplo acabó con', r.returncode, r.stderr[-300:])
    cuenta = {}
    for f in filas:
        datos = open(f'{TMP}/flujos/{f["fich"]}', 'rb').read()
        est = nuestro.get(f'{TMP}/flujos/{f["fich"]}', 'sin resultado')
        try:
            ref = pillow(f, datos, tuple(int(v) for v in est.split()[1:3]) if est.startswith('ok') else None)
        except Exception as e:
            ref = None
            err_ref = repr(e)[:60]
        if not est.startswith('ok'):
            res = 'error ambos' if ref is None else 'ERROR nuestro'
            det = est
        else:
            _, w, h, c, ms = est.split()
            w, h, c = int(w), int(h), int(c)
            crudo = np.fromfile(f'{TMP}/salida/{f["fich"]}.raw', dtype=np.uint8)
            det = f'{w}x{h}x{c} {ms}ms'
            if ref is None:
                res, det = 'solo nuestro', det + ' pillow: ' + err_ref
            elif f['cod'] == 'ccitt':
                rw, rh, _, blanco = ref
                bits = np.unpackbits(crudo.reshape(h, -1), axis=1)[:, :w].astype(bool)
                # Nuestro mapa ya está en el convenio del PDF (0 negro salvo BlackIs1).
                if f['parms'].get('BlackIs1') == 'true':
                    bits = ~bits
                if (rw, rh) != (w, h):
                    res, det = 'DISTINTO tamaño', det + f' pillow {rw}x{rh}'
                else:
                    mal = int((bits != blanco).sum())
                    res = 'exacto' if mal == 0 else 'DISTINTO'
                    det += f' {mal} px'
            else:
                modo = ref.mode
                if (ref.width, ref.height) != (w, h):
                    res, det = 'DISTINTO tamaño', det + f' pillow {ref.width}x{ref.height} {modo}'
                else:
                    nuestra = crudo.reshape(h, w, c).astype(np.int16)
                    if f.get('indexado') and modo in ('P', 'L') and c == 1:
                        # Índices: Pillow los entrega desplazados a 8 bits.
                        p_ = np.asarray(ref)
                        k = next((k for k in range(8) if (p_ >> k == crudo.reshape(h, w)).all()), None)
                        ref = Image.fromarray(p_ >> k if k is not None else p_)
                    elif modo == 'P':
                        ref = ref.convert('RGBA' if 'transparency' in ref.info else 'RGB')
                    elif modo in ('I;16', 'I;16B', 'I;16L', 'I'):
                        ref = Image.fromarray((np.asarray(ref).astype(np.uint32) >> 8).astype(np.uint8))
                    elif modo == 'YCbCr':
                        ref = ref.convert('RGB')
                    elif modo == 'CMYK' and f['cod'] == 'dct' and 'adobe' in ref.info:
                        # Pillow invierte el CMYK de Adobe; en un PDF eso lo hace /Decode.
                        ref = Image.fromarray(255 - np.asarray(ref), 'CMYK')
                    r_ = np.asarray(ref).astype(np.int16)
                    r_ = r_.reshape(h, w, -1)
                    if r_.shape[2] != c:
                        res, det = 'DISTINTO canales', det + f' pillow {modo}'
                    else:
                        d = np.abs(nuestra - r_)
                        mx = int(d.max())
                        res = 'exacto' if mx == 0 else '±1' if mx <= 1 else 'DISTINTO'
                        det += f' {modo} máx {mx} media {d.mean():.3f} >1: {(d > 1).mean() * 100:.2f}%'
                    if f['cod'] == 'jpx' and res != 'exacto':
                        det += mupdf(f, w, h, c, nuestra)
        cuenta.setdefault((f['cod'], res), []).append(f['fich'])
        if a.v or res.isupper() or res.split()[0].isupper():
            print(f'{res:18} {f["fich"]:50} {det}  [{f["cs"]} smid={f["smaskindata"]} {f["parms"]}]')
    for (c, res), v in sorted(cuenta.items()):
        print(f'{c:6} {res:18} {len(v)}')


main()
