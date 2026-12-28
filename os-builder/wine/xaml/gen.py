#!/usr/bin/env python3
"""Generates generated.h / generated.c of windows.ui.xaml.dll from types.json (see meta.py).

Properties, events, static dependency properties, constructors and collections are the same for every
class and come from the metadata; a method that needs real behaviour is written by hand in the other
sources of the dll under the name <Interface>_<Method>, the generator then only declares it.
usage: gen.py types.json classes.txt outdir handwritten.c..."""
import json,sys,re,uuid,hashlib
T=json.load(open(sys.argv[1])); out=sys.argv[3]
want=[l.split("#")[0].strip() for l in open(sys.argv[2])]; want=[w for w in want if w]
src="".join(open(f).read() for f in sys.argv[4:])
own=set(re.findall(r"\b(I\w+_get_\w+)_\(",src))
hand=set(re.findall(r"^HRESULT WINAPI (I\w+)\(",src,re.M))
W="Windows.UI.Xaml."
def short(n): return n.split("<")[0].split("`")[0].split(".")[-1]
# ---- type signatures and the ids of parameterized interfaces
B={"bool":"b1","char16":"c2","u8":"u1","i16":"i2","u16":"u2","i32":"i4","u32":"u4","i64":"i8","u64":"u8","f32":"f4","f64":"f8","string":"string","object":"cinterface(IInspectable)"}
def split(a):
    r=[];d=0;c=""
    for ch in a:
        if ch=="," and not d: r.append(c);c="";continue
        d+=(ch=="<")-(ch==">"); c+=ch
    return r+[c] if c else r
def garg(t): n,a=t[2:].split("<",1); return n,split(a[:-1])
def tsig(t):
    if t in B: return B[t]
    if t=="C:System.Object": return B["object"]
    if t=="V:System.Guid": return "g16"
    if t[:2]=="G:": n,a=garg(t); return "pinterface({%s};%s)"%(T[n]["iid"],";".join(map(tsig,a)))
    n=t[2:]; o=T[n]
    if o["kind"]=="enum": return "enum(%s;%s)"%(n,"u4" if o["fields"][0][1]=="u32" else "i4")
    if o["kind"]=="struct": return "struct(%s;%s)"%(n,";".join(tsig(f[1]) for f in o["fields"]))
    if o["kind"]=="delegate": return "delegate({%s})"%o["iid"]
    if o["kind"]=="interface": return "{%s}"%o["iid"]
    d=o["default"]; return "rc(%s;%s)"%(n,tsig(d if d[:2]=="G:" else "C:"+d))
NSP=uuid.UUID("11f47ad5-7b73-42c0-abae-878b1e16adee")
def piid(n,args):
    s="pinterface({%s};%s)"%(T[n]["iid"],";".join(map(tsig,args)))
    h=bytearray(hashlib.sha1(NSP.bytes+s.encode()).digest()[:16]); h[6]=h[6]&0xf|0x50; h[8]=h[8]&0x3f|0x80
    return uuid.UUID(bytes=bytes(h))
COL="Windows.Foundation.Collections."
# properties with fixed values
COLORS=dict(x.split("=") for x in """AliceBlue=f0f8ff AntiqueWhite=faebd7 Aqua=00ffff Aquamarine=7fffd4 Azure=f0ffff Beige=f5f5dc Bisque=ffe4c4 Black=000000 BlanchedAlmond=ffebcd
Blue=0000ff BlueViolet=8a2be2 Brown=a52a2a BurlyWood=deb887 CadetBlue=5f9ea0 Chartreuse=7fff00 Chocolate=d2691e Coral=ff7f50 CornflowerBlue=6495ed
Cornsilk=fff8dc Crimson=dc143c Cyan=00ffff DarkBlue=00008b DarkCyan=008b8b DarkGoldenrod=b8860b DarkGray=a9a9a9 DarkGreen=006400 DarkKhaki=bdb76b
DarkMagenta=8b008b DarkOliveGreen=556b2f DarkOrange=ff8c00 DarkOrchid=9932cc DarkRed=8b0000 DarkSalmon=e9967a DarkSeaGreen=8fbc8f DarkSlateBlue=483d8b
DarkSlateGray=2f4f4f DarkTurquoise=00ced1 DarkViolet=9400d3 DeepPink=ff1493 DeepSkyBlue=00bfff DimGray=696969 DodgerBlue=1e90ff Firebrick=b22222
FloralWhite=fffaf0 ForestGreen=228b22 Fuchsia=ff00ff Gainsboro=dcdcdc GhostWhite=f8f8ff Gold=ffd700 Goldenrod=daa520 Gray=808080 Green=008000
GreenYellow=adff2f Honeydew=f0fff0 HotPink=ff69b4 IndianRed=cd5c5c Indigo=4b0082 Ivory=fffff0 Khaki=f0e68c Lavender=e6e6fa LavenderBlush=fff0f5
LawnGreen=7cfc00 LemonChiffon=fffacd LightBlue=add8e6 LightCoral=f08080 LightCyan=e0ffff LightGoldenrodYellow=fafad2 LightGreen=90ee90
LightGray=d3d3d3 LightPink=ffb6c1 LightSalmon=ffa07a LightSeaGreen=20b2aa LightSkyBlue=87cefa LightSlateGray=778899 LightSteelBlue=b0c4de
LightYellow=ffffe0 Lime=00ff00 LimeGreen=32cd32 Linen=faf0e6 Magenta=ff00ff Maroon=800000 MediumAquamarine=66cdaa MediumBlue=0000cd
MediumOrchid=ba55d3 MediumPurple=9370db MediumSeaGreen=3cb371 MediumSlateBlue=7b68ee MediumSpringGreen=00fa9a MediumTurquoise=48d1cc
MediumVioletRed=c71585 MidnightBlue=191970 MintCream=f5fffa MistyRose=ffe4e1 Moccasin=ffe4b5 NavajoWhite=ffdead Navy=000080 OldLace=fdf5e6
Olive=808000 OliveDrab=6b8e23 Orange=ffa500 OrangeRed=ff4500 Orchid=da70d6 PaleGoldenrod=eee8aa PaleGreen=98fb98 PaleTurquoise=afeeee
PaleVioletRed=db7093 PapayaWhip=ffefd5 PeachPuff=ffdab9 Peru=cd853f Pink=ffc0cb Plum=dda0dd PowderBlue=b0e0e6 Purple=800080 Red=ff0000
RosyBrown=bc8f8f RoyalBlue=4169e1 SaddleBrown=8b4513 Salmon=fa8072 SandyBrown=f4a460 SeaGreen=2e8b57 SeaShell=fff5ee Sienna=a0522d Silver=c0c0c0
SkyBlue=87ceeb SlateBlue=6a5acd SlateGray=708090 Snow=fffafa SpringGreen=00ff7f SteelBlue=4682b4 Tan=d2b48c Teal=008080 Thistle=d8bfd8 Tomato=ff6347
Turquoise=40e0d0 Violet=ee82ee Wheat=f5deb3 White=ffffff WhiteSmoke=f5f5f5 Yellow=ffff00 YellowGreen=9acd32""".split())
NAMES={"IHashAlgorithmNamesStatics":{n:n.upper() for n in("Md5","Sha1","Sha256","Sha384","Sha512")},
 "ISymmetricAlgorithmNamesStatics":{a+b+c:{"TripleDes":"3DES"}.get(a,a.upper())+"_"+b.upper()+("_PKCS7" if c else "") for a in("Des","TripleDes","Rc2","Aes") for b in("Cbc","Ecb","Gcm","Ccm") for c in("","Pkcs7")}|{"Rc4":"RC4"}}
def guid(u):
    f=u.bytes_le; a=int.from_bytes(f[:4],"little"); b=int.from_bytes(f[4:6],"little"); c=int.from_bytes(f[6:8],"little")
    return "{ 0x%08x, 0x%04x, 0x%04x, { %s } }"%(a,b,c,", ".join("0x%02x"%x for x in f[8:]))
# ---- C types
structs=[]
P={"bool":"boolean","char16":"WCHAR","u8":"BYTE","i16":"INT16","u16":"UINT16","i32":"INT32","u32":"UINT32","i64":"INT64","u64":"UINT64","f32":"FLOAT","f64":"DOUBLE","string":"HSTRING","object":"void *","intptr":"INT_PTR"}
def ctype(t):
    if t in P: return P[t]
    if t[:2]=="V:":
        n=t[2:]
        if n=="System.Guid": return "GUID"
        if T[n]["kind"]=="enum": return "INT32"
        s="struct xt_"+short(n)
        if n not in structs:
            for f in T[n]["fields"]: ctype(f[1])
            structs.append(n)
        return s
    if t[:2] in("C:","G:"): return "void *"
    raise Exception(t)
def decl(t,n):
    if t[0]=="&": return decl1(ctype(t[1:]),"*"+n)
    if t[:2]=="[]": return "UINT32 %s_len, %s"%(n,decl1(ctype(t[2:]),"*"+n))
    return decl1(ctype(t),n)
def decl1(c,n): return c+n if c.endswith("*") else c+" "+n
def isobj(t): return t=="object" or t[:2]=="G:" or (t[:2]=="C:")
KIND={"bool":"XT_BOOL","i32":"XT_INT32","u32":"XT_UINT32","i64":"XT_INT64","u64":"XT_UINT64","f32":"XT_FLOAT","f64":"XT_DOUBLE","string":"XT_STRING"}
types={}
def xtype(t):
    """index into xaml_types[]"""
    if t in types: return types[t][0]
    types[t]=None
    c=ctype(t)
    if t in KIND: k=KIND[t]
    elif isobj(t): k="XT_OBJECT"
    elif t in P: k="XT_STRUCT"
    elif T.get(t[2:],{}).get("kind")=="enum": k="XT_ENUM"
    else: k="XT_STRUCT"
    nm=t[2:] if t[1:2]==":" else t
    iid=uuid.UUID(int=0)
    if t[:2]=="G:":
        n,a=garg(t); iid=piid(n,a) if not any("!" in x for x in a) else iid
    elif k=="XT_OBJECT" and t!="object":
        o=T[nm]; d=o.get("default")
        if o["kind"]=="class" and d: iid=piid(*garg(d)) if d[:2]=="G:" else uuid.UUID(T[d]["iid"])
        elif "iid" in o: iid=uuid.UUID(o["iid"])
    elif k in("XT_ENUM","XT_STRUCT") and t!="V:System.Guid": iid=piid("Windows.Foundation.IReference`1",[t])
    if t in plain: nm=plain[t]
    types[t]=(sum(1 for v in types.values() if v),k,c,nm,iid)
    return types[t][0]
# ---- classes: everything named in classes.txt, with the bases
classes=[]
def addc(n):
    if n in classes or n not in T or T[n]["kind"]!="class": return
    if T[n]["ext"] not in("","System.Object"): addc(T[n]["ext"])
    classes.append(n)
for w in want: addc(w)
for n in list(classes):                          # collections and objects that a getter has to create
    for i in T[n]["impl"]:
        if i[:2]=="G:": continue
        ms={m["name"] for m in T[i]["methods"]}
        for m in T[i]["methods"]:
            r=m["ret"]
            if m["name"].startswith("get_") and "put_"+m["name"][4:] not in ms and r.startswith("C:"+W) and r.endswith("Collection"): addc(r[2:])
plain={}                                         # vectors without a class of their own, by type
for n in list(classes):
    for i in T[n]["impl"]:
        if i[:2]=="G:" or i.startswith("Windows.Foundation.") or n.startswith(W): continue
        for m in T[i]["methods"]:
            r=m["ret"]
            if m["name"].startswith("get_") and r[:2]=="G:" and garg(r)[0] in(COL+"IVector`1",COL+"IVectorView`1") and garg(r)[1][0][:2] in("C:","ob"):
                c="Favor.Vector%d"%(len(plain)+1)
                if r not in plain: plain[r]=c; T[c]={"kind":"class","ext":"","impl":[r],"default":r,"attrs":[],"methods":[],"fields":[]}; classes.append(c)
props={}
def prop(n): return props.setdefault(n,len(props)+1)
def asyncop(r):
    """an asynchronous operation: indexes of its own type and of the one of the result"""
    if r=="C:Windows.Foundation.IAsyncAction": return xtype(r),"NULL"
    if r[:2]=="G:" and garg(r)[0]=="Windows.Foundation.IAsyncOperation`1": return xtype(r),"&xaml_types[%d]"%xtype(garg(r)[1][0])
body=[]; ifs={}; protos=[]; rets=[]; todo=0
def fname(i,m):
    s=short(i); c=[x for x in T[i]["methods"] if x["name"]==m["name"]]
    n=m.get("ov") or m["name"]
    if len(c)>1 and not m.get("ov"): n+=str(c.index(m)+1) if c.index(m) else ""
    return s+"_"+n
def iface(i,role,cls):
    """role: instance, static, compose, activate. Returns the C name of the interface description."""
    if i in ifs: return ifs[i]
    s=short(i); o=T[i]; names=[]
    ms={m["name"] for m in o["methods"]}
    table=[]
    for m in o["methods"]:
        f=fname(i,m); fn=f if f in hand else "fn_"+f; names.append(fn); a=[]
        for k,t in enumerate(m["args"]): a.append((t,m["pn"][k][0].rstrip("_")))
        a=[(t,"arg_"+n) for t,n in a]
        d=", ".join(["void *iface"]+[decl(t,n) for t,n in a]+([("UINT32 *result_len, " + decl1(ctype(m["ret"][2:]),"**result")) if m["ret"][:2]=="[]" else decl1(ctype(m["ret"]),"*result")] if m["ret"]!="void" else []))
        pre="HRESULT WINAPI %s( %s )"%(fn,d); n=m["name"]; r=m["ret"]
        gets=n.startswith("get_"); 
        if gets and not m["args"] and r!="void" and r[:2]!="[]":
            pn=n[4:]
            if role!="static" or not pn.endswith("Property"): table.append((pn,r,"put_"+pn in ms))
        if f in hand:
            protos.append(pre+";")
            if r!="void" and r[:2]!="[]": rets.append("#define RT_%s (&xaml_types[%d])"%(f,xtype(r)))
            if asyncop(r): rets.append("#define RV_%s (%s)"%(f,asyncop(r)[1]))
            for t,x in a:
                if isobj(t): rets.append("#define AT_%s_%s (&xaml_types[%d])"%(f,x[4:],xtype(t)))
            continue
        if n.startswith("add_"): b="return xaml_add_event( iface, %d, arg_handler, result );"%prop(n[4:]); b=b.replace("arg_handler",a[0][1])
        elif n.startswith("remove_"): b="return xaml_remove_event( iface, %d, %s.Value );"%(prop(n[7:]),a[0][1])
        elif role=="static" and gets and n.endswith("Property") and "DependencyProperty" in r:
            b="return xaml_get_dp( &xaml_class_%s, %d, result );"%(short(cls),prop(n[4:-8]))
        elif s=="IColorsStatics" and gets:
            c=COLORS.get(n[4:],"ffffff"); b="static const struct xt_Color color = { 0x%s, 0x%s, 0x%s, 0x%s };\n    *result = color;\n    return S_OK;"%("00" if n=="get_Transparent" else "ff",c[:2],c[2:4],c[4:])
        elif s in NAMES and gets:
            c=NAMES[s][n[4:]]; b='return WindowsCreateString( L"%s", %d, result );'%(c,len(c))
        elif gets and not m["args"]:
            b="return xaml_get_property( iface, %d, &xaml_types[%d], result );"%(prop(n[4:]),xtype(r))
        elif n.startswith("put_") and len(a)==1:
            b="return xaml_put_property( iface, %d, &xaml_types[%d], &%s );"%(prop(n[4:]),xtype(a[0][0]),a[0][1])
        elif role=="static" and n[:3] in("Get","Set") and "get_"+n[3:]+"Property" in ms and a and isobj(a[0][0]):
            k=prop(short(cls)+"."+n[3:])
            if n[:3]=="Get": b="return xaml_get_property( %s, %d, &xaml_types[%d], result );"%(a[0][1],k,xtype(r))
            else: b="return xaml_put_property( %s, %d, &xaml_types[%d], &%s );"%(a[0][1],k,xtype(a[1][0]),a[1][1])
        elif role in("compose","activate"):
            extra=a[:-2] if role=="compose" else a
            b="HRESULT hr = xaml_create( &xaml_class_%s, %s, result );"%(short(cls),"%s, %s"%(a[-2][1],a[-1][1]) if role=="compose" else "NULL, NULL")
            for t,x in extra:
                if t[0] in "&[": continue
                b+="\n    if (SUCCEEDED(hr)) xaml_put_property( *result, %d, &xaml_types[%d], &%s );"%(prop(x[4].upper()+x[5:]),xtype(t),x)
            b+="\n    return hr;"
        else:
            op=asyncop(r)
            quiet="Overrides" in s or "CausalityTracer" in s
            b=""
            if r!="void":
                if r[:2]=="[]": b+="*result_len = 0; "
                b+="memset( result, 0, sizeof(*result) );\n    "
            if op and not quiet: b='FIXME( "%s: stub\\n" );\n    return xaml_async( &xaml_types[%d], %s, E_NOTIMPL, NULL, result );'%(f,*op)
            elif r=="void" and not quiet and i.startswith("Windows.UI.") and not i.startswith(W): b='FIXME( "%s: ignored\\n" );\n    return S_OK;'%f
            else: b+="return S_OK;" if quiet else 'FIXME( "%s: stub\\n" );\n    return E_NOTIMPL;'%f
            if not quiet: todo_add(f)
        body.append("static %s\n{\n    %s\n}\n"%(pre,b))
        if f in own:
            q=pre.replace(fn+"(",f+"_(",1); protos.append(q+";"); body.append("%s\n{\n    return %s( iface, result );\n}\n"%(q,fn))
    vt="static const void *const vtbl_%s[] =\n{\n    XAML_IINSPECTABLE_METHODS,\n%s};\n"%(s,"".join("    %s,\n"%x for x in names))
    tab="static const struct xaml_prop props_%s[] = { %s };\n"%(s,", ".join("{ %d, %d, %d }"%(prop(p),xtype(t),w) for p,t,w in table)) if table else ""
    body.append("%s%sstatic const struct xaml_iface iface_%s = { %s, vtbl_%s, %s, \"%s\" };\n"%(vt,tab,s,guid(uuid.UUID(o["iid"])),s,"props_%s, ARRAY_SIZE(props_%s)"%(s,s) if table else "NULL, 0",s))
    ifs[i]="iface_"+s
    return ifs[i]
stubs=[]
def todo_add(f): stubs.append(f)
cdecl=[]; cdef=[]; VEC=[]
for c in classes:
    o=T[c]; s=short(c); inst=[]; stat=[]; vec="NULL"; flags=[]
    d=o.get("default")
    order=([d] if d else [])+[i for i in o["impl"] if i!=d]
    for i in order:
        if i[:2]=="G:":
            n,a=garg(i)
            if n in(COL+"IVector`1",COL+"IVectorView`1") and isobj(a[0]):
                g=lambda x:guid(piid(COL+x,a))
                if vec=="NULL":
                    VEC.append("static const struct xaml_vector_ids vector_%s =\n{\n    %s,\n    %s,\n    %s,\n    %s,\n    %s,\n    %s, %d\n};\n"%(s,*[g(x) for x in("IVector`1","IVectorView`1","IIterable`1","IIterator`1","IObservableVector`1")],guid(uuid.UUID(tsigiid(a[0]))) if False else "&xaml_types[%d]"%xtype(a[0]),n.endswith("View`1"))); vec="&vector_"+s
            continue
        if i.startswith("Windows.Foundation.") or i.startswith("Windows.UI.Composition."): continue
        if i in T and "iid" in T[i]: inst.append(iface(i,"instance",c))
    act=False
    for k,v in o["attrs"]:
        if k=="ActivatableAttribute" and v not in T: act=True
        elif v in T: stat.append(iface(v,{"StaticAttribute":"static","ComposableAttribute":"compose","ActivatableAttribute":"activate"}[k],c))
    cdecl.append("extern const struct xaml_class xaml_class_%s;"%s)
    L=lambda n,l:"static const struct xaml_iface *const %s_%s[] = { %s };\n"%(n,s,", ".join("&"+x for x in l)) if l else ""
    base=o["ext"]; b="&xaml_class_"+short(base) if base in classes else "NULL"
    cdef.append(L("inst",inst)+L("stat",stat)+"const struct xaml_class xaml_class_%s =\n{\n    L\"%s\", %s,\n    %s, %d,\n    %s, %d,\n    %s, %d\n};\n"%(s,c,b,"inst_"+s if inst else "NULL",len(inst),"stat_"+s if stat else "NULL",len(stat),vec,act))
# ---- output
def enum_names(t):
    if t[:2]!="V:" or T.get(t[2:],{}).get("kind")!="enum": return "NULL"
    return 'L"%s"'%"".join("%s=%d;"%(k,v) for k,v in T[t[2:]]["values"].items() if v is not None)
h="/* Generated by os-builder/wine/xaml/gen.py, do not edit. */\n\n"
H=h+"".join("struct xt_%s\n{\n%s};\n\n"%(short(n),"".join("    %s;\n"%decl1(ctype(f[1]),f[0]) for f in T[n]["fields"])) for n in structs)
H+="enum xaml_prop_id\n{\n"+"".join("    PROP_%s = %d,\n"%(p.replace(".","_"),i) for p,i in props.items())+"    PROP_LAST\n};\n\n"
H+="\n".join(cdecl)+"\n\n"+"\n".join(sorted(set(protos)))+"\n\n/* types of results and arguments of these */\n"+"\n".join(sorted(set(rets)))+"\n"
open(out+"/generated.h","w").write(H)
order=sorted(types.items(),key=lambda x:x[1][0])
C=h+'#include "xamlobj.h"\n\nWINE_DEFAULT_DEBUG_CHANNEL(xaml);\n\n'
C+="const struct xaml_type xaml_types[] =\n{\n"+"".join("    { %s, sizeof(%s), L\"%s\", %s, %s },\n"%(v[1],v[2],v[3].replace('"',''),guid(v[4]),enum_names(t)) for t,v in order)+"};\n\n"
C+="const WCHAR *const xaml_prop_names[] =\n{\n    NULL,\n"+"".join('    L"%s",\n'%p for p in props)+"};\n\n"
C+="\n".join(VEC)+"\n"+"\n".join(body)+"\n"+"\n".join(cdef)
C+="\nconst struct xaml_class *const xaml_classes[] =\n{\n"+"".join("    &xaml_class_%s,\n"%short(c) for c in classes)+"    NULL\n};\n"
open(out+"/generated.c","w").write(C)
open(out+"/classes.idl","w").write(open(out+"/classes.idl.in").read().replace("@CLASSES@","".join("    runtimeclass %s;\n"%c for c in classes)) ) if False else None
print(len(classes),"classes",len(ifs),"interfaces",len(body),"pieces",len(props),"names; hand:",len(hand),"unused hand:",sorted(hand-{p.split("(")[0].split()[-1] for p in protos}))
open(out+"/stubs.txt","w").write("\n".join(stubs))
