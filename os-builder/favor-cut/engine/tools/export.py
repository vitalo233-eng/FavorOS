#!/usr/bin/env python3
"""export.py live.npz OUT-BASE : the small network as an ncnn model with half-precision weights."""
import struct, sys, numpy as np
d, out = dict(np.load(sys.argv[1])), sys.argv[2]
n = len([k for k in d if k.startswith('body') and k.endswith('weight')])
L, W, last = ['Input in 0 1 in', 'Split s 1 2 in in0 in1'], open(out + '.bin', 'wb'), 'in0'
for name in ['head', *(f'body.{i}' for i in range(n)), 'tail']:
    w, b, to = d[name + '.weight'], d[name + '.bias'], name.replace('.', '')
    L.append(f'Convolution {to} 1 1 {last} {to} 0={w.shape[0]} 1={w.shape[2]} 3={2 if name == "head" else 1} 4=1 5=1 6={w.size}' + ('' if name == 'tail' else ' 9=1'))
    raw = w.astype('<f2').tobytes()
    W.write(struct.pack('<I', 0x01306B47) + raw + b'\0' * (-len(raw) % 4) + b.astype('<f4').tobytes())
    last = to
L += [f'PixelShuffle ps 1 1 {last} ps 0=4', 'Interp up 1 1 in1 up 0=2 1=2.0 2=2.0', 'BinaryOp add 2 1 ps up out 0=0']
blobs = {b for l in L for f in [l.split()] for b in f[4:4 + int(f[2]) + int(f[3])]}
open(out + '.param', 'w').write(f'7767517\n{len(L)} {len(blobs)}\n' + '\n'.join(L) + '\n')
