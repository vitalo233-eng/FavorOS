# Reads the WinRT metadata into types.json: interfaces (iid, methods with types, required interfaces), classes, enums, structs, delegates.
import dnfile,struct,uuid,json,sys
pe=dnfile.dnPE(sys.argv[1]); T=pe.net.mdtables
td=T.TypeDef.rows; tr=T.TypeRef.rows; ts=T.TypeSpec.rows
def nm(r): return (str(r.TypeNamespace)+"."+str(r.TypeName)).lstrip(".")
def cint(b,p):
    x=b[p]
    if x<0x80: return x,p+1
    if x<0xc0: return ((x&0x3f)<<8)|b[p+1],p+2
    return ((x&0x1f)<<24)|(b[p+1]<<16)|(b[p+2]<<8)|b[p+3],p+4
P={1:"void",2:"bool",3:"char16",4:"i8",5:"u8",6:"i16",7:"u16",8:"i32",9:"u32",10:"i64",11:"u64",12:"f32",13:"f64",14:"string",0x1c:"object",0x18:"intptr"}
def tok(v):
    t,i=v&3,v>>2
    return nm(td[i-1]) if t==0 else nm(tr[i-1]) if t==1 else sig(bytes(ts[i-1].Signature.value),0)[0]
def sig(b,p):
    e=b[p]; p+=1
    if e in P: return P[e],p
    if e in (0x11,0x12): v,p=cint(b,p); return ("V:" if e==0x11 else "C:")+tok(v),p
    if e==0x10: s,p=sig(b,p); return "&"+s,p
    if e==0x1d: s,p=sig(b,p); return "[]"+s,p
    if e==0x13: v,p=cint(b,p); return "!%d"%v,p
    if e in (0x1f,0x20): v,p=cint(b,p); return sig(b,p)
    if e==0x15:
        k=b[p]; v,p=cint(b,p+1); n,p=cint(b,p); a=[]
        for _ in range(n): s,p=sig(b,p); a.append(s)
        return "G:"+tok(v)+"<"+",".join(a)+">",p
    raise Exception(hex(e))
def cidx(c):
    r=c.row; return r
out={}
rows={id(r):nm(r) for r in td}
for r in td:
    n=nm(r)
    if n=="<Module>": continue
    ext=nm(r.Extends.row) if r.Extends and r.Extends.row is not None else ""
    fl=r.struct.Flags
    kind="interface" if fl&0x20 else {"System.Enum":"enum","System.ValueType":"struct","System.MulticastDelegate":"delegate","System.Attribute":"attr"}.get(ext,"class")
    o={"kind":kind,"ext":ext,"impl":[],"methods":[],"fields":[],"attrs":[]}
    for m in r.MethodList or []:
        m=m.row
        b=bytes(m.Signature.value); p=1; c,p=cint(b,p); ret,p=sig(b,p); a=[]
        for _ in range(c): s,p=sig(b,p); a.append(s)
        pn={}; 
        for q in m.ParamList or []: q=q.row; pn[q.Sequence]=(str(q.Name),q.struct.Flags if hasattr(q.struct,'Flags') else 0)
        o["methods"].append({"name":str(m.Name),"ret":ret,"args":a,"pn":[pn.get(i+1,("p%d"%i,0)) for i in range(c)]})
    for f in r.FieldList or []:
        f=f.row; o["fields"].append([str(f.Name),sig(bytes(f.Signature.value),1)[0]])
    out[n]=o
def rn(c):
    r=c.row
    return nm(r) if hasattr(r,'TypeName') else sig(bytes(r.Signature.value),0)[0]
ifs=[]
for i in T.InterfaceImpl.rows: 
    c=nm(i.Class.row); out[c]["impl"].append(rn(i.Interface)); ifs.append(i)
for c in T.CustomAttribute.rows:
    p=c.Parent.row; t=c.Type.row
    cl=getattr(t,'Class',None); an=nm(cl.row) if cl is not None and cl.row is not None else "?"
    v=bytes(c.Value.value)
    if hasattr(p,'Extends'):
        n=nm(p)
        if an.endswith("GuidAttribute"): out[n]["iid"]=str(uuid.UUID(bytes_le=v[2:18]))
        elif an.split(".")[-1] in("StaticAttribute","ActivatableAttribute","ComposableAttribute"):
            l=v[2]; s=v[3:3+l].decode('latin1') if l<0x80 else ""
            out[n]["attrs"].append([an.split(".")[-1],s])
    elif an.endswith("DefaultAttribute") and hasattr(p,'Interface'):
        out[nm(p.Class.row)]["default"]=rn(p.Interface)
    elif an.endswith("OverloadAttribute") and hasattr(p,'ImplFlags') and hasattr(p,'Rva'):
        p._ov=v[3:3+v[2]].decode()
    
for r in td:
    n=nm(r)
    if n in out:
        for m,d in zip(r.MethodList or [],out[n]["methods"]):
            if hasattr(m.row,'_ov'): d["ov"]=m.row._ov
for k in T.Constant.rows:
    p=k.Parent.row
    if hasattr(p,'Signature'): p._c=struct.unpack("<i",bytes(k.Value.value)[:4].ljust(4,b"\0"))[0]
for r in td:
    n=nm(r)
    if n in out and out[n]["kind"]=="enum":
        out[n]["values"]={str(f.row.Name):getattr(f.row,'_c',None) for f in r.FieldList or []}
json.dump(out,open(sys.argv[2],"w"))
print(len(out))
