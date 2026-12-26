"""Oráculo de pruebas. Los registros salen por una tubería, sin archivos intermedios."""
import base64, random, shutil, struct, subprocess, sys, zlib

def lzw(raw, early, copies=1):
    # Cada grupo empieza con clear, por lo que también se puede repetir sin realinear.
    words = []
    def reset():
        return {bytes([x]): x for x in range(256)}, 258, 9
    table, free, width = reset()
    words.append('100000000')
    token = b''
    for value in raw:
        char = bytes([value])
        if token+char in table:
            token += char
            continue
        words.append(format(table[token],f'0{width}b'))
        if free + early == 1<<width and width<12:
            width += 1
        if free==4096:
            words.append(format(256,f'0{width}b'))
            table, free, width = reset()
        else:
            table[token+char] = free
            free += 1
        token = char
    if token:
        words.append(format(table[token],f'0{width}b'))
        if free + early == 1<<width and width<12:
            width+=1
    bits=''.join(words)
    # El clear de cada repetición se lee con la anchura final de la anterior.
    chunk=format(256,f'0{width}b')+bits[9:]
    def packed(s):
        return int(s,2).to_bytes(len(s)//8,'big')
    tail=format(257,f'0{width}b')
    if copies==1:
        s=bits+tail
        return packed(s+'0'*(-len(s)%8))
    # Ocho repeticiones ocupan un número entero de bytes, también si el grupo no lo hace.
    # Preceder la secuencia con clears de 9 bits para alinear los grupos centrales.
    k=(-len(bits))%8
    head='100000000'*k+bits
    suffix=chunk*((copies-1)%8)+tail
    return packed(head)+packed(chunk*8)*((copies-1)//8)+packed(suffix+'0'*(-len(suffix)%8))

def emit(kind,data):
    sys.stdout.buffer.write(struct.pack('<BI',kind,len(data)))
    sys.stdout.buffer.write(data)
rng=random.Random(13790)
for pattern in [b"El texto comprimido de una pagina.\n",None,b'\0',b'abcdaba']:
    for n in [0,1,32767,32768,32769]:
        x=rng.randbytes(n) if pattern is None else (pattern*(n//len(pattern)+1))[:n]
        emit(0,x)
        for level in [0,1,6,9]:
            z=zlib.compress(x,level)
            emit(1,z)
            emit(1,z[2:-4])
        fixed=zlib.compressobj(6,zlib.DEFLATED,-15,8,zlib.Z_FIXED)
        emit(1,fixed.compress(x)+fixed.flush())
        for e in [0,1]:
            emit(2+e,lzw(x,e))
        emit(4,base64.a85encode(x)+b'~>')
        if shutil.which('brotli'):
            for q in [0,4,11]:
                emit(5,subprocess.check_output(['brotli','-c','-q',str(q)],input=x))
    base=rng.randbytes(32768) if pattern is None else (pattern*32768)[:32768]
    x=base*2049
    emit(0,x)
    emit(1,zlib.compress(x,1))
    emit(3,lzw(base,1,2049))
    del x
x=rng.randbytes(12_000_000).translate(bytes(i%6 for i in range(256)))
emit(0,x)
emit(1,zlib.compress(x,1))
if shutil.which('brotli'):
    emit(5,subprocess.check_output(['brotli','-c','-q','5'],input=x))
