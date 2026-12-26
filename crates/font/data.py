"""Regenera las tablas locales. Solo se usa al actualizar los datos, no en cargo."""
import ast
from hashlib import sha256
from importlib.metadata import distribution
from io import BytesIO
from pathlib import Path
import re
from struct import pack
import subprocess
import tarfile
import zipfile

from fontTools import agl, cffLib
from fontTools.ttLib import TTFont
from fontTools.ttLib.standardGlyphOrder import standardGlyphOrder

out = Path(__file__).parent / "data"
out.mkdir(exist_ok=True)
debian = "https://deb.debian.org/debian/pool/main/"
digests = {
    "fonts-liberation2_2.1.5-1_all.deb": "35ffaa54f117e633e89a5da89af235a073b34dbe582726fbf6989568f7fd9bda",
    "fonts-noto-core_20201225-2_all.deb": "97978d09b68445fcf85342b106cd2e812d7813e3d5626f9884a5f344c3a55973",
    "reportlab-4.4.4-py3-none-any.whl": "299b3b0534e7202bb94ed2ddcd7179b818dcda7de9d8518a57c85a58a1ebaadb",
    "poppler-data_0.4.12.orig.tar.gz": "c835b640a40ce357e1b83666aabd95edffa24ddddd49b8daff63adb851cdab74",
}


def download(url):
    data = subprocess.check_output(["curl", "-fsSL", url])
    if sha256(data).hexdigest() != digests[url.split("/")[-1]]:
        raise ValueError(url)
    return data


def fonts(package, prefix):
    deb = download(debian + package)
    data = subprocess.check_output(["tar", "-xOf", "-", "data.tar.xz"], input=deb)
    with tarfile.open(fileobj=BytesIO(data)) as src:
        for item in src:
            name = Path(item.name).name
            if name.startswith(prefix) and name.endswith(".ttf"):
                buf = src.extractfile(item).read()
                (out / name).write_bytes(buf)
                print(name, len(buf), TTFont(BytesIO(buf))["name"].getDebugName(0))
            if name == "copyright" and prefix == "Liberation":
                (out / "OFL.txt").write_bytes(src.extractfile(item).read().split(b"Files: debian/")[0])


fonts("f/fonts-liberation2/fonts-liberation2_2.1.5-1_all.deb", "Liberation")
fonts("f/fonts-noto/fonts-noto-core_20201225-2_all.deb", ("NotoSansSymbols2-", "NotoSansSymbols-Regular", "NotoSansMath-"))
wheel = download("https://files.pythonhosted.org/packages/57/66/e040586fe6f9ae7f3a6986186653791fb865947f0b745290ee4ab026b834/reportlab-4.4.4-py3-none-any.whl")
rl = zipfile.ZipFile(BytesIO(wheel))
(out / "ReportLab.txt").write_bytes(rl.read("reportlab-4.4.4.dist-info/licenses/LICENSE"))
ft = distribution("fonttools")
for item in ft.files:
    if item.name == "LICENSE":
        (out / "FontTools.txt").write_bytes(ft.locate_file(item).read_bytes())
    if item.name == "LICENSE.external":
        text = ft.locate_file(item).read_text().split("FontTools includes Adobe AGL")[1]
        (out / "AGL.txt").write_text("Copyright 2002-2019 Adobe (http://www.adobe.com/).\n"
                                     "FontTools includes Adobe AGL" + text.split("FontTools includes", 1)[0])


def table(key):
    # Solo literales de datos, nunca ejecutar código del paquete.
    tree = ast.parse(rl.read("reportlab/pdfbase/_fontdata_" + key + ".py"))
    return next(ast.literal_eval(i.value) for i in tree.body if isinstance(i, ast.Assign))


enc = [table("enc_" + k) for k in ("standard", "winansi", "macroman", "macexpert", "symbol", "zapfdingbats", "pdfdoc")]
widths = [table("widths_" + k) for k in (
    "helvetica", "helveticabold", "helveticaoblique", "helveticaboldoblique",
    "timesroman", "timesbold", "timesitalic", "timesbolditalic",
    "courier", "courierbold", "courieroblique", "courierboldoblique", "symbol", "zapfdingbats")]
names = sorted(set(agl.LEGACY_AGL2UV).union(*widths, *enc, standardGlyphOrder, cffLib.cffStandardStrings) - {None})
ids = {name: i for i, name in enumerate(names)}
ids[None] = ids[".notdef"]
with (out / "names.bin").open("wb") as dst:
    buf = bytearray()
    for name in names:
        u = agl.toUnicode(name, isZapfDingbats=name in enc[5])
        dst.write(pack(">IIB", len(buf), ord(u[0]) if u else 0, len(name)))
        buf.extend(name.encode())
    dst.write(buf)
    print("nombres", len(names))
with (out / "widths.bin").open("wb") as dst:
    for metrics in widths:
        for name in sorted(set().union(*widths)):
            dst.write(pack(">HH", ids[name], metrics.get(name, 0)))
    print("métricas", dst.tell() // 56)
with (out / "encoding.bin").open("wb") as dst:
    for seq in enc + [standardGlyphOrder, cffLib.cffStandardStrings, cffLib.cffISOAdobeStrings,
                      cffLib.cffIExpertStrings, cffLib.cffExpertSubsetStrings]:
        print(dst.tell() // 2, len(seq))
        for name in seq:
            dst.write(pack(">H", ids[name]))


def ranges(text, kind):
    for group in re.findall(r"begin" + kind + r"(.*?)end" + kind, text, re.S):
        for row in group.splitlines():
            fields = re.findall(r"<(\w+)>|(\d+)", row)
            if fields:
                yield [int(h, 16) if h else int(d) for h, d in fields], len(fields[0][0]) // 2


def cmaps():
    archive = download(debian + "p/poppler-data/poppler-data_0.4.12.orig.tar.gz")
    notices = set()
    blocks = {}
    pages = bytearray()
    with tarfile.open(fileobj=BytesIO(archive)) as src, (out / "cjk.bin").open("wb") as dst:
        for item in sorted(src.getmembers(), key=lambda i: i.name):
            name = Path(item.name).name
            if "/cMap/Adobe-" not in item.name or not item.isfile():
                continue
            reverse = name.startswith("Adobe-") and name.endswith("-UCS2")
            if not reverse and not (name.endswith(("-H", "-V")) or name in ("H", "V")):
                continue
            text = src.extractfile(item).read().decode("latin1")
            if "begincid" not in text and not reverse:
                continue
            notices.update(re.findall(r"%%Copyright: (Copyright .*reserved\.)", text))
            notice = "\n".join(re.findall(r"%%Copyright: ?([^\n]*)", text))
            assert "Redistribution" in notice
            parent = re.search(r"/(\S+)\s+usecmap", text)
            collection = Path(item.name).parent.name
            dst.write(f"{name} {parent[1] if parent else '-'} {collection}\n".encode())
            spaces = list(ranges(text, "codespacerange"))
            dst.write(pack(">B", len(spaces)))
            for (lo, hi), n in spaces:
                dst.write(pack(">BII", n, lo, hi))
            # Compartir páginas de 32 valores entre codificaciones, sin expandir en ejecución.
            rows = {n: {} for n in range(1, 5)}
            kind = "bf" if reverse else "cid"
            for single in (True, False):
                for fields, n in ranges(text, kind + ("char" if single else "range")):
                    lo, hi, value = (fields[0], *fields) if single else fields
                    if reverse and value > 65535:
                        data = value.to_bytes((value.bit_length() + 15) // 16 * 2, "big")
                        value = ord(data.decode("utf-16-be", "replace")[0])
                    for code in range(lo, hi + 1):
                        rows[n].setdefault(code >> 5, [0] * 32)[code & 31] = value + code - lo
            for size in range(1, 5):
                dst.write(pack(">I", len(rows[size])))
                for page, values in sorted(rows[size].items()):
                    buf = pack(">32I" if reverse else ">32H", *values)
                    if buf not in blocks:
                        blocks[buf] = len(pages)
                        pages.extend(buf)
                    dst.write(pack(">II", page, blocks[buf]))
        print("CJK", dst.tell(), len(pages))
    (out / "pages.bin").write_bytes(pages)
    (out / "CMap.txt").write_text("\n".join(sorted(notices)) + "\n\nRedistribution" + notice.split("Redistribution", 1)[1])


cmaps()
for path in out.glob("*.txt"):
    path.write_text("\n".join(s.rstrip() for s in path.read_text().splitlines()).rstrip() + "\n")
