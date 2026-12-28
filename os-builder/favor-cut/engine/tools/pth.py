#!/usr/bin/env python3
"""pth.py IN.pth OUT.npz : tensors of a PyTorch checkpoint without PyTorch and without running its pickle's code."""
import sys, zipfile, pickle, io, collections
import numpy as np
T={'FloatStorage':np.float32,'HalfStorage':np.float16,'LongStorage':np.int64}
class Storage: pass
def load(p):
    z=zipfile.ZipFile(p); root=[n for n in z.namelist() if n.endswith('data.pkl')][0][:-8]
    class U(pickle.Unpickler):
        def find_class(s,m,n):
            if (m,n)==('collections','OrderedDict'): return collections.OrderedDict
            if m=='torch' and n in T: return T[n]
            if (m,n)==('torch._utils','_rebuild_tensor_v2'):
                def r(st,off,size,stride,*a):
                    x=st[off:]
                    return np.array(np.lib.stride_tricks.as_strided(x,size,[k*x.itemsize for k in stride]))
                return r
            raise pickle.UnpicklingError(f'{m}.{n} is not allowed')
        def persistent_load(s,i): return np.frombuffer(z.read(root+'data/'+i[2]),i[1])
    return U(io.BytesIO(z.read(root+'data.pkl'))).load()
if __name__=='__main__':
    d=load(sys.argv[1]); d=d.get('params_ema') or d.get('params') or d
    for k,v in d.items(): print(k,v.shape,v.dtype)
    np.savez(sys.argv[2],**d)
