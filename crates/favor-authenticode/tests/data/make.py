#!/usr/bin/env python3
"""Makes the signed files of the tests here: python3 make.py (needs openssl). Keys are thrown away."""
import hashlib, os, struct, subprocess, tempfile

OUT = os.path.dirname(os.path.abspath(__file__))
T = tempfile.mkdtemp()
def sh(*a, data=None): return subprocess.run(a, input=data, capture_output=True, check=True, cwd=T).stdout

def tlv(tag, *b):
    b = b"".join(b); n = len(b)
    l = bytes([n]) if n < 128 else (lambda x: bytes([0x80 | len(x)]) + x)(n.to_bytes((n.bit_length() + 7) // 8, "big"))
    return bytes([tag]) + l + b
seq = lambda *b: tlv(0x30, *b)
st = lambda *b: tlv(0x31, *sorted(b))
def oid(s):
    p = [int(x) for x in s.split(".")]; o = bytes([p[0] * 40 + p[1]])
    for n in p[2:]:
        c = [n & 127]
        while n > 127: n >>= 7; c.append(n & 127 | 128)
        o += bytes(reversed(c))
    return tlv(6, o)
NULL = b"\5\0"
HASH = {"sha1": "1.3.14.3.2.26", "sha256": "2.16.840.1.101.3.4.2.1", "sha384": "2.16.840.1.101.3.4.2.2"}
MS = "1.3.6.1.4.1.311."
P9 = "1.2.840.113549.1.9."
h = lambda a, d: hashlib.new(a, d).digest()

open(f"{T}/c.cnf", "w").write("""
[ca]
default_ca=d
[d]
database=db
serial=ser
new_certs_dir=.
default_md=sha256
policy=p
crlnumber=crln
unique_subject=no
[p]
commonName=supplied
[req]
distinguished_name=dn
[dn]
[root]
basicConstraints=critical,CA:TRUE
keyUsage=critical,keyCertSign,cRLSign
subjectKeyIdentifier=hash
[code]
basicConstraints=critical,CA:FALSE
extendedKeyUsage=codeSigning
crlDistributionPoints=URI:http://crl.test/ca.crl
[mid]
basicConstraints=critical,CA:TRUE
keyUsage=critical,keyCertSign,cRLSign
crlDistributionPoints=URI:http://crl.test/root.crl
[time]
basicConstraints=critical,CA:FALSE
extendedKeyUsage=critical,timeStamping
[web]
basicConstraints=critical,CA:FALSE
extendedKeyUsage=serverAuth
""")
def key(n, *a): sh("openssl", "genpkey", *(a or ("-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048")), "-out", n + ".key")
def cert(n, cn, ext, by, start, end):
    key(n) if not os.path.exists(f"{T}/{n}.key") else None
    d = f"{T}/{by or n}.d"
    os.makedirs(d, exist_ok=True)
    for f, t in (("db", ""), ("ser", "1000"), ("crln", "01")):
        if not os.path.exists(f"{d}/{f}"): open(f"{d}/{f}", "w").write(t)
    sh("openssl", "req", "-new", "-utf8", "-key", n + ".key", "-subj", "/CN=" + cn, "-config", "c.cnf", "-out", n + ".csr")
    conf = open(f"{T}/c.cnf").read().replace("=db\n", f"={d}/db\n").replace("=ser\n", f"={d}/ser\n").replace("=crln\n", f"={d}/crln\n")
    open(f"{T}/{by or n}.cnf", "w").write(conf)
    who = ("-selfsign", "-keyfile", n + ".key") if not by else ("-cert", by + ".pem", "-keyfile", by + ".key")
    sh("openssl", "ca", "-batch", "-notext", "-utf8", "-config", (by or n) + ".cnf", *who, "-extensions", ext, "-startdate", start, "-enddate", end, "-in", n + ".csr", "-out", n + ".pem")
    return sh("openssl", "x509", "-in", n + ".pem", "-outform", "der")
def crl(by, name, end="20991231000000Z"):
    sh("openssl", "ca", "-gencrl", "-config", by + ".cnf", "-cert", by + ".pem", "-keyfile", by + ".key", "-crl_lastupdate", "20200101000000Z", "-crl_nextupdate", end, "-out", "x.crl")
    open(f"{OUT}/{name}", "wb").write(sh("openssl", "crl", "-in", "x.crl", "-outform", "der"))

L = ("20200101000000Z", "20991231000000Z")
C = {}
C["root"] = cert("root", "Test Root", "root", None, *L)
C["mid"] = cert("mid", "Test Code CA", "mid", "root", *L)
C["good"] = cert("good", "Добрый Издатель", "code", "mid", *L)
key("ec", "-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256")
C["ec"] = cert("ec", "Curve Publisher", "code", "mid", *L)
C["old"] = cert("old", "Old Publisher", "code", "mid", "20200101000000Z", "20210101000000Z")
C["bad"] = cert("bad", "Revoked Publisher", "code", "mid", *L)
C["web"] = cert("web", "Not For Code", "web", "mid", *L)
C["time"] = cert("time", "Test Time", "time", "root", *L)
C["other"] = cert("other", "Other Root", "root", None, *L)
C["alien"] = cert("alien", "Microsoft Corporation", "code", "other", *L)

def parts(der):
    """Issuer and serial of a certificate."""
    def item(d, i):
        n = d[i + 1]; j = i + 2
        if n > 127: k = n & 127; n = int.from_bytes(d[j:j + k], "big"); j += k
        return j, j + n
    a, _ = item(der, 0); i, _ = item(der, a)
    _, i = item(der, i); _, e = item(der, i); ser = der[i:e]
    _, i = item(der, e); _, e = item(der, i)
    return der[i:e] + ser

def signer(who, alg, attrs, more=b""):
    a = st(*attrs)
    sig = sh("openssl", "dgst", "-" + alg, "-sign", who + ".key", data=a)
    kind = "1.2.840.10045.4.3.2" if who == "ec" else "1.2.840.113549.1.1.1"
    return sig, lambda more=b"": seq(b"\2\1\1", seq(parts(C[who])), seq(oid(HASH[alg]), NULL), b"\xa0" + a[1:], seq(oid(kind), NULL), tlv(4, sig), more)
attr = lambda o, *v: seq(oid(o), st(*v))
def signed(kind, content, alg, certs, si):
    return seq(oid("1.2.840.113549.1.7.2"), tlv(0xa0, seq(b"\2\1\1", st(seq(oid(HASH[alg]), NULL)), seq(oid(kind), tlv(0xa0, content)), tlv(0xa0, *[C[c] for c in certs]), st(si))))

def stamp(sig, when):
    info = seq(b"\2\1\1", oid("1.2.3.4"), seq(seq(oid(HASH["sha256"]), NULL), tlv(4, h("sha256", sig))), b"\2\1\7", tlv(0x18, when))
    k = P9 + "16.1.4"
    _, si = signer("time", "sha256", [attr(P9 + "3", oid(k)), attr(P9 + "4", tlv(4, h("sha256", info)))])
    return attr(MS + "3.3.1", signed(k, tlv(4, info), "sha256", ["time"], si()))

def signature(digest, who="good", alg="sha256", when=None, nested=None, certs=None):
    k = MS + "2.1.4"
    body = seq(oid(MS + "2.1.15"), seq(tlv(3, b"\0"))) + seq(seq(oid(HASH[alg]), NULL), tlv(4, digest(alg)))
    sig, si = signer(who, alg, [attr(P9 + "3", oid(k)), attr(P9 + "4", tlv(4, h(alg, body)))])
    more = ([stamp(sig, when)] if when else []) + ([attr(MS + "2.4.1", nested)] if nested else [])
    return signed(k, seq(body), alg, certs or [who, "mid"], si(tlv(0xa1, *more) if more else b""))

def pe():
    d = bytearray(1024)
    d[:2] = b"MZ"; struct.pack_into("<I", d, 60, 128)
    d[128:132] = b"PE\0\0"; struct.pack_into("<HHIIIHH", d, 132, 0x8664, 1, 0, 0, 0, 240, 0x22)
    struct.pack_into("<H", d, 152, 0x20b); struct.pack_into("<I", d, 152 + 108, 16)
    d[512:] = bytes(i * 7 & 255 for i in range(512))
    return d
SUM, ENTRY = 152 + 64, 152 + 112 + 32
def pe_digest(d): return lambda alg: h(alg, bytes(d[:SUM] + d[SUM + 4:ENTRY] + d[ENTRY + 8:]))
def pe_signed(name, **k):
    d = pe(); s = signature(pe_digest(d), **k)
    s += bytes(-(len(s) + 8) % 8)
    struct.pack_into("<II", d, ENTRY, len(d), len(s) + 8)
    struct.pack_into("<I", d, SUM, 0x1234)
    open(f"{OUT}/{name}", "wb").write(bytes(d) + struct.pack("<IHH", len(s) + 8, 0x200, 2) + s)

open(f"{OUT}/root.der", "wb").write(C["root"])
open(f"{OUT}/plain.exe", "wb").write(pe())
pe_signed("good.exe")
pe_signed("stamped.exe", who="old", when=b"20200601000000Z")
pe_signed("expired.exe", who="old")
pe_signed("revoked.exe", who="bad")
pe_signed("revoked-later.exe", who="bad", when=b"20200601000000Z")
pe_signed("alien.exe", who="alien", certs=["alien", "other"])
pe_signed("web.exe", who="web")
pe_signed("ec.exe", who="ec")
pe_signed("sha1.exe", alg="sha1")
pe_signed("two.exe", alg="sha1", nested=signature(pe_digest(pe())))
pe_signed("two-wrong.exe", nested=signature(lambda a: h(a, b"else")))

# An installer database: a storage, a big stream, small ones.
FREE, END, FATS = 0xffffffff, 0xfffffffe, 0xfffffffd
def msi(streams, big="Data"):
    """streams: name -> bytes, "dir/name" inside the storage dir."""
    names = [("Root Entry", 5)] + [("dir", 1)] + [(n, 2) for n in streams]
    sectors, fat, mini, minifat = [], [], b"", []
    def add(data):
        if not data: return END
        s = len(sectors); n = (len(data) + 511) // 512
        for i in range(n): sectors.append(data[i * 512:(i + 1) * 512].ljust(512, b"\0")); fat.append(s + i + 1 if i + 1 < n else END)
        return s
    starts = {}
    for n, d in streams.items():
        if len(d) >= 4096: starts[n] = add(d)
        elif d:
            s = len(minifat); k = (len(d) + 63) // 64
            minifat.extend([s + i + 1 for i in range(k - 1)] + [END]); mini += d.ljust(k * 64, b"\0"); starts[n] = s
        else: starts[n] = END
    mini_at = add(mini)
    ents = []
    top = [i for i, (n, _) in enumerate(names) if i and "/" not in n]
    sub = [i for i, (n, _) in enumerate(names) if "/" in n]
    nxt = {a: b for l in (top, sub) for a, b in zip(l, l[1:])}
    for i, (n, t) in enumerate(names):
        u = n.split("/")[-1].encode("utf-16le")
        child = (top[0] if t == 5 else sub[0] if sub else FREE) if t != 2 else FREE
        size = len(mini) if t == 5 else len(streams[n]) if t == 2 else 0
        ents.append(u.ljust(64, b"\0") + struct.pack("<HBBIII", len(u) + 2, t, 1, FREE, nxt.get(i, FREE), child) + bytes([i + 1] * 16 if t != 2 else 16) + struct.pack("<IQQIII", 0, 5 * (t == 1), 6 * (t == 1), mini_at if t == 5 else starts.get(n, 0) if t == 2 else 0, size, 0))
    d = b"".join(ents); d += (b"\0" * 68 + struct.pack("<III", FREE, FREE, FREE)).ljust(128, b"\0") * (-len(ents) % 4)
    dir_at = add(d)
    m = struct.pack(f"<{len(minifat)}I", *minifat); m += b"\xff" * (-len(m) % 512)
    mf_at = add(m)
    k = 1
    while (len(fat) + k) * 4 > k * 512: k += 1
    at = len(fat); fat += [FATS] * k
    f = struct.pack(f"<{len(fat)}I", *fat).ljust(k * 512, b"\xff")
    head = bytes([0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1]) + bytes(16) + struct.pack("<HHHHH", 0x3e, 3, 0xfffe, 9, 6) + bytes(6)
    head += struct.pack("<IIIIIIIII", 0, k, dir_at, 0, 4096, mf_at, len(m) // 512, END, 0)
    head += struct.pack("<109I", *([at + i for i in range(k)] + [FREE] * (109 - k)))
    return head + b"".join(sectors) + f, names
def msi_digest(streams, pre=False):
    key = lambda n: n.split("/")[-1].encode("utf-16le") + b"\0\0"
    top = sorted([n for n in streams if "/" not in n] + ["dir"], key=key); sub = sorted([n for n in streams if "/" in n], key=key)
    u = lambda n: key(n)[:-2]
    def data():
        b = b""
        for n in top: b += b"".join(streams[s] for s in sub) + bytes([2] * 16) if n == "dir" else streams[n]
        return b + bytes([1] * 16)
    def props():
        one = lambda n: u(n) + struct.pack("<I", len(streams[n])) + bytes(4 + 16)
        b = bytes([1] * 16) + bytes(4)
        for n in top: b += u("dir") + bytes([2] * 16) + bytes(4) + struct.pack("<QQ", 5, 6) + b"".join(map(one, sub)) if n == "dir" else one(n)
        return b
    p = lambda alg: h(alg, props())
    return (lambda alg: h(alg, p(alg) + data())) if pre else (lambda alg: h(alg, data())), p
S = {"Data": bytes(i * 11 & 255 for i in range(9000)), "Table": b"small" * 30, "Empty": b"", "dir/One": b"1" * 100, "dir/Another": b"2" * 70}
SIG, EX = "\5DigitalSignature", "\5MsiDigitalSignatureEx"
open(f"{OUT}/plain.msi", "wb").write(msi(S)[0])
open(f"{OUT}/good.msi", "wb").write(msi({**S, SIG: signature(msi_digest(S)[0])})[0])
d, p = msi_digest(S, True)
open(f"{OUT}/extended.msi", "wb").write(msi({**S, SIG: signature(d), EX: p("sha256")})[0])
open(f"{OUT}/extended-wrong.msi", "wb").write(msi({**S, "Table": b"small" * 30, SIG: signature(d), EX: h("sha256", b"x")})[0])

crl("root", "root.crl"); crl("mid", "clean.crl"); crl("mid", "stale.crl", "20200201000000Z")
sh("openssl", "ca", "-config", "mid.cnf", "-cert", "mid.pem", "-keyfile", "mid.key", "-revoke", "bad.pem")
crl("mid", "ca.crl")
# The same list, signed by someone else.
sh("openssl", "ca", "-config", "other.cnf", "-cert", "other.pem", "-keyfile", "other.key", "-gencrl", "-crl_lastupdate", "20200101000000Z", "-crl_nextupdate", "20991231000000Z", "-out", "x.crl")
open(f"{OUT}/other.crl", "wb").write(sh("openssl", "crl", "-in", "x.crl", "-outform", "der"))
