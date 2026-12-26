"""Ejecutar desde la raíz con scripts/turno.py --medir -- python3 crates/filters/examples/speed.py"""
import os, random, subprocess, tempfile, time, zlib
subprocess.run(['cargo','build','--release','-p','gr-filters','--example','speed'],check=True)
with tempfile.NamedTemporaryFile() as f:
    rng=random.Random(93807)
    alphabet=bytes(i%6 for i in range(256))
    z=zlib.compressobj(1)
    for _ in range(600):
        f.write(z.compress(rng.randbytes(1_000_000).translate(alphabet)))
    f.write(z.flush())
    f.seek(0)
    data=f.read()
    print(len(data),'bytes comprimidos',flush=True)
    t=time.perf_counter()
    d=zlib.decompressobj()
    n=sum(len(d.decompress(data[i:i+65536])) for i in range(0,len(data),65536))
    elapsed=time.perf_counter()-t
    assert n==600_000_000 and d.eof
    print('Python zlib %.3f s %.1f MB/s'%(elapsed,600/elapsed),flush=True)
    del data
    for mode,workers in [('serial',1),('parallel',1),('parallel',4),('parallel',8)]:
        subprocess.run(['/usr/bin/time','-l','target/release/examples/speed',f.name,mode],
                       env=dict(os.environ,GRAIMITO_THREADS=str(workers)),check=True)
