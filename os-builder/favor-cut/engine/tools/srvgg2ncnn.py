#!/usr/bin/env python3
"""srvgg2ncnn.py IN.npz OUT-BASE : SRVGGNetCompact (Real-ESRGAN) as an ncnn model with half-precision weights."""
import sys, struct, numpy as np
d=dict(np.load(sys.argv[1])); out=sys.argv[2]
idx=sorted({int(k.split('.')[1]) for k in d}); L=[]; W=open(out+'.bin','wb'); blobs=2; prev='in0'
def half(a):
    W.write(struct.pack('<I',0x01306B47)); b=a.astype('<f2').tobytes(); W.write(b+b'\0'*(-len(b)%4))
L.append('Input in 0 1 in'); L.append('Split s 1 2 in in0 in1')
for i in idx:
    w=d[f'body.{i}.weight']
    if w.ndim==4:
        o,c,k,_=w.shape; L.append(f'Convolution c{i} 1 1 {prev} b{i} 0={o} 1={k} 4={k//2} 5=1 6={w.size}'); half(w); W.write(d[f'body.{i}.bias'].astype('<f4').tobytes()); last=o
    else:
        L.append(f'PReLU p{i} 1 1 {prev} b{i} 0={w.size}'); W.write(w.astype('<f4').tobytes())
    prev=f'b{i}'
s=int((last/3)**.5)
L.append(f'PixelShuffle ps 1 1 {prev} ps 0={s}'); L.append(f'Interp up 1 1 in1 up 0=1 1={s}.0 2={s}.0'); L.append('BinaryOp add 2 1 ps up out 0=0')
names=set()
for l in L:
    f=l.split(); n=int(f[2]); m=int(f[3]); names|=set(f[4:4+n+m])
open(out+'.param','w').write('7767517\n%d %d\n'%(len(L),len(names))+'\n'.join(L)+'\n')
print(out,'scale',s,'convs',sum(l.startswith('Conv') for l in L))
