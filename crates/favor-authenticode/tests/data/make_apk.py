#!/usr/bin/env python3
"""Samples of signed Android packages for the tests of src/android.rs (needs openssl)."""
import base64, hashlib, os, struct, subprocess, tempfile, zlib

OUT = os.path.dirname(os.path.abspath(__file__))
T = tempfile.mkdtemp()
p = lambda n: os.path.join(T, n)
run = lambda *a, **k: subprocess.run(a, check=True, capture_output=True, **k).stdout

for name, cn, alg in (("a", "Good Maker", ["rsa:2048"]), ("b", "Other Maker", ["ec", "-pkeyopt", "ec_paramgen_curve:P-256"])):
    run("openssl", "req", "-x509", "-newkey", *alg, "-nodes", "-keyout", p(name + ".key"), "-out", p(name + ".pem"), "-days", "9000", "-subj", "/CN=" + cn)
der = lambda n: run("openssl", "x509", "-in", p(n + ".pem"), "-outform", "DER")
spki = lambda n: run("openssl", "pkey", "-pubin", "-outform", "DER", input=run("openssl", "x509", "-in", p(n + ".pem"), "-pubkey", "-noout"))
sign = lambda n, d: run("openssl", "dgst", "-sha256", "-sign", p(n + ".key"), input=d)


def zipped(files, block=b""):
    body, cd = b"", b""
    for n, d in files:
        n, crc = n.encode(), zlib.crc32(d)
        cd += b"PK\1\2" + struct.pack("<HHHHHHIIIHHHHHII", 20, 20, 0, 0, 0, 0x21, crc, len(d), len(d), len(n), 0, 0, 0, 0, 0, len(body)) + n
        body += b"PK\3\4" + struct.pack("<HHHHHIIIHH", 20, 0, 0, 0, 0x21, crc, len(d), len(d), len(n), 0) + n + d
    end = lambda at: b"PK\5\6" + struct.pack("<HHHHIIH", 0, 0, len(files), len(files), len(cd), at, 0)
    return body, cd, end, body + block + cd + end(len(body) + len(block))


def content(files):
    body, cd, end, _ = zipped(files)
    parts = [s[i:i + (1 << 20)] for s in (body, cd, end(len(body))) for i in range(0, len(s), 1 << 20)]
    return hashlib.sha256(b"\x5a" + struct.pack("<I", len(parts)) + b"".join(hashlib.sha256(b"\xa5" + struct.pack("<I", len(x)) + x).digest() for x in parts)).digest()


u = lambda n: struct.pack("<I", n)
lp = lambda d: u(len(d)) + d


def scheme(files, key, v3=False, before=None, wrong_key=None, newer=False):
    alg = u(0x0103 if key == "a" else 0x0201)
    attrs = lp(u(0xBEEFF00D) + u(3)) if newer else b""
    if before:
        node = lambda k: lp(lp(lp(der(k)) + u(0x0103)) + u(0) + u(0) + lp(b""))
        attrs = lp(u(0x3BA06F8C) + u(1) + node(before) + node(key))
    versions = u(24) + u(0x7FFFFFFF) if v3 else b""
    signed = lp(lp(alg + lp(content(files)))) + lp(lp(der(key))) + versions + lp(attrs)
    signer = lp(signed) + versions + lp(lp(alg + lp(sign(wrong_key or key, signed)))) + lp(spki(wrong_key or key))
    value = u(0xF05368C0 if v3 else 0x7109871A) + lp(lp(signer))
    pairs = struct.pack("<Q", len(value)) + value
    size = struct.pack("<Q", len(pairs) + 24)
    return zipped(files, size + pairs + size + b"APK Sig Block 42")[3]


def jar(files, attrs=False, head=""):
    b64 = lambda d: base64.b64encode(hashlib.sha256(d).digest()).decode()
    man = "Manifest-Version: 1.0\r\n\r\n"
    for n, d in files:
        line = "Name: " + n
        man += line[:70] + "".join("\r\n " + line[i:i + 69] for i in range(70, len(line), 69)) + f"\r\nSHA-256-Digest: {b64(d)}\r\n\r\n"
    man = man.encode()
    sf = f"Signature-Version: 1.0\r\n{head}SHA-256-Digest-Manifest: {b64(man)}\r\n\r\n".encode()
    open(p("sf"), "wb").write(sf)
    p7 = run("openssl", "smime", "-sign", "-binary", *([] if attrs else ["-noattr"]), "-md", "sha256", "-in", p("sf"), "-signer", p("a.pem"), "-inkey", p("a.key"), "-outform", "DER")
    return files + [("META-INF/MANIFEST.MF", man), ("META-INF/CERT.SF", sf), ("META-INF/CERT.RSA", p7)]


files = [("AndroidManifest.xml", b"\3\0\x08\0 not a real one"), ("assets/" + "long" * 20 + ".txt", b"hello, world"), ("classes.dex", b"dex\n035\0")]
save = lambda n, d: open(os.path.join(OUT, n), "wb").write(d)
save("plain.apk", zipped(files)[3])
save("v1.apk", zipped(jar(files))[3])
save("v1-attrs.apk", zipped(jar(files, True))[3])
save("v1-stripped.apk", zipped(jar(files, head="X-Android-APK-Signed: 2, 3\r\n"))[3])
save("v1-added.apk", zipped(jar(files) + [("lib/evil.so", b"\x7fELF")])[3])
save("v2.apk", scheme(files, "a"))
save("v2-ec.apk", scheme(files, "b"))
save("v2-otherkey.apk", scheme(files, "a", wrong_key="b"))
save("v3.apk", scheme(files, "a", v3=True))
save("v3-moved.apk", scheme(files, "b", v3=True, before="a"))
save("v2-stripped.apk", scheme(files, "a", newer=True))
