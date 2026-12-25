"""Temporary private CA, intermediate and IP/DNS leaf for loopback tests."""

import ssl
import subprocess


def certificates(root, names="IP:127.0.0.1,DNS:localhost"):
    def openssl(*args):
        return subprocess.run(["openssl", *args], cwd=root, check=True,
                              capture_output=True, text=True).stdout.strip()

    key = ["-nodes", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256"]
    openssl("req", "-x509", *key, "-subj", "/CN=Temporary Root", "-days", "1",
            "-keyout", "root.key", "-out", "root.pem", "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign")
    for name, issuer, extensions in [
        ("intermediate", "root", "basicConstraints=critical,CA:TRUE,pathlen:0\nkeyUsage=critical,keyCertSign,cRLSign"),
        ("leaf", "intermediate", f"basicConstraints=critical,CA:FALSE\nsubjectAltName={names}\nextendedKeyUsage=serverAuth"),
    ]:
        (root / "ext").write_text(extensions + "\n")
        openssl("req", "-new", *key, "-subj", f"/CN={name}", "-keyout", f"{name}.key", "-out", "tmp.req")
        openssl("x509", "-req", "-days", "1", "-in", "tmp.req", "-CA", f"{issuer}.pem",
                "-CAkey", f"{issuer}.key", "-CAcreateserial", "-extfile", "ext", "-out", f"{name}.pem")

    trust = root / "trust"
    trust.mkdir()
    subject = openssl("x509", "-in", "root.pem", "-hash", "-noout")
    (trust / f"{subject}.0").symlink_to(root / "root.pem")
    (root / "chain.pem").write_bytes((root / "leaf.pem").read_bytes() + (root / "intermediate.pem").read_bytes())
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(root / "chain.pem", root / "leaf.key")
    return context
