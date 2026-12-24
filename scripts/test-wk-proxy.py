#!/usr/bin/env python3
# [INPUT]: scripts/wk-proxy-probe.m, ext/sip-native/src/macos_wk_proxy.m, clang, openssl, macOS 14+ WebKit
# [OUTPUT]: Builds the probe, runs it against local synthetic servers, writes JSONL evidence, exits non-zero on a failed check
# [POS]: Re-runnable real WKWebView traffic check for the in-app proxy. No upstream: proxies answer every request themselves.
# [PROTOCOL]: Update this header on change, then check AGENTS.md
"""Real WKWebView traffic through the proxy set in Sip, using loopback servers only.

Every target is a loopback IP, an unused loopback address, or `broadcasthost`, which /etc/hosts resolves
locally. Proxies never open outbound connections, so nothing leaves the machine.

    python3 scripts/test-wk-proxy.py [--out DIR] [--commands FILE]
"""
import argparse
import base64
import json
import os
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PROBE_SRC = ROOT / "scripts" / "wk-proxy-probe.m"
PRODUCT_SRC = ROOT / "ext" / "sip-native" / "src" / "macos_wk_proxy.m"
GIF = base64.b64decode("R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7")
AUTH_USER, AUTH_PASS = "sip-test-user", "sip-test-pass"


class Log:
    def __init__(self):
        self.lock = threading.Lock()
        self.rows = []
        self.conn_seq = 0

    def add(self, **row):
        with self.lock:
            row["t"] = round(time.time(), 3)
            self.rows.append(row)

    def next_conn(self):
        with self.lock:
            self.conn_seq += 1
            return self.conn_seq

    def mark(self):
        with self.lock:
            return len(self.rows)

    def since(self, mark):
        with self.lock:
            return list(self.rows[mark:])


LOG = Log()


def read_head(sock):
    data = b""
    while b"\r\n\r\n" not in data:
        chunk = sock.recv(4096)
        if not chunk:
            return None, b""
        data += chunk
        if len(data) > 65536:
            return None, b""
    head, rest = data.split(b"\r\n\r\n", 1)
    return head.decode("latin-1"), rest


def page_html(via, local_origin):
    # Same-host image and fetch, plus a fetch to the loopback origin that must stay direct.
    return f"""<!doctype html><html><head><title>wait</title></head><body>
<p>VIA={via}</p><img id="i" src="/img.gif?k=img">
<script>
const out = {{img: 'pending', xhr: 'pending', local: 'pending'}};
const finish = () => {{ if (Object.values(out).every(v => v !== 'pending'))
  document.title = 'done img=' + out.img + ' xhr=' + out.xhr + ' local=' + out.local; }};
const img = document.getElementById('i');
img.onload = () => {{ out.img = 'ok'; finish(); }};
img.onerror = () => {{ out.img = 'err'; finish(); }};
fetch('/xhr?k=fetch').then(r => r.text()).then(t => {{ out.xhr = t; finish(); }}, () => {{ out.xhr = 'err'; finish(); }});
fetch('{local_origin}/local-xhr?k=local').then(r => r.text()).then(t => {{ out.local = t; finish(); }}, () => {{ out.local = 'err'; finish(); }});
</script></body></html>"""


def serve_http(sock, via, conn, ctx):
    rest = b""
    while True:
        try:
            if rest and b"\r\n\r\n" in rest:
                head, rest = rest.split(b"\r\n\r\n", 1)
                head = head.decode("latin-1")
            else:
                head, more = read_head_with(sock, rest)
                rest = more
            if head is None:
                return
        except (OSError, ssl.SSLError):
            return
        line, *headers = head.split("\r\n")
        method, target, _ = (line.split(" ", 2) + ["", ""])[:3]
        hdrs = {h.split(":", 1)[0].strip().lower(): h.split(":", 1)[1].strip() for h in headers if ":" in h}
        host = hdrs.get("host", "")
        path = target
        if target.startswith("http://") or target.startswith("https://"):
            path = "/" + target.split("://", 1)[1].split("/", 1)[-1] if "/" in target.split("://", 1)[1] else "/"
        LOG.add(server=via, kind="request", conn=conn, method=method, target=target, host=host, path=path,
                cookie=hdrs.get("cookie", ""))
        extra = ""
        if path.startswith("/set-cookie"):
            extra = "Set-Cookie: sipwk=login-1; Path=/; Max-Age=600\r\n"
        if path.startswith("/page"):
            body, ctype = page_html(via, ctx["local_origin"]).encode(), "text/html"
        elif path.startswith("/img.gif"):
            body, ctype = GIF, "image/gif"
        elif path.startswith("/xhr") or path.startswith("/local-xhr"):
            body, ctype = f"{via}".encode(), "text/plain"
        else:
            body, ctype = f"VIA={via} HOST={host} PATH={path}".encode(), "text/plain"
        resp = (
            f"HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {len(body)}\r\n"
            f"Access-Control-Allow-Origin: *\r\nCache-Control: no-store\r\n{extra}Connection: keep-alive\r\n\r\n"
        ).encode() + body
        try:
            sock.sendall(resp)
        except OSError:
            return


def read_head_with(sock, rest):
    data = rest
    while b"\r\n\r\n" not in data:
        chunk = sock.recv(4096)
        if not chunk:
            return None, b""
        data += chunk
    head, more = data.split(b"\r\n\r\n", 1)
    return head.decode("latin-1"), more


def tunnel(sock, via, conn, port, ctx):
    if port == 443:
        try:
            sock = ctx["tls"].wrap_socket(sock, server_side=True)
        except (OSError, ssl.SSLError) as e:
            LOG.add(server=via, kind="tls-error", conn=conn, error=str(e))
            return
    serve_http(sock, via, conn, ctx)


def http_proxy_conn(sock, name, ctx, need_auth):
    conn = LOG.next_conn()
    try:
        head, rest = read_head(sock)
        if head is None:
            return
        line, *headers = head.split("\r\n")
        method, target, _ = (line.split(" ", 2) + ["", ""])[:3]
        hdrs = {h.split(":", 1)[0].strip().lower(): h.split(":", 1)[1].strip() for h in headers if ":" in h}
        if need_auth:
            want = "Basic " + base64.b64encode(f"{AUTH_USER}:{AUTH_PASS}".encode()).decode()
            if hdrs.get("proxy-authorization") != want:
                LOG.add(server=name, kind="auth-required", conn=conn, method=method, target=target,
                        had_header="proxy-authorization" in hdrs)
                sock.sendall(b"HTTP/1.1 407 Proxy Authentication Required\r\n"
                             b"Proxy-Authenticate: Basic realm=\"sip-test\"\r\nContent-Length: 0\r\n\r\n")
                return
        if method == "CONNECT":
            host, _, port = target.rpartition(":")
            LOG.add(server=name, kind="connect", conn=conn, target=target, auth=need_auth)
            sock.sendall(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            tunnel(sock, name, conn, int(port or 0), ctx)
        else:
            LOG.add(server=name, kind="forward", conn=conn, method=method, target=target)
            sock_rest = (head + "\r\n\r\n").encode("latin-1") + rest
            serve_http_prefixed(sock, name, conn, ctx, sock_rest)
    except OSError:
        pass
    finally:
        sock.close()


def serve_http_prefixed(sock, via, conn, ctx, prefix):
    class Prefixed:
        def __init__(self):
            self.buf = prefix

        def recv(self, n):
            if self.buf:
                b, self.buf = self.buf[:n], self.buf[n:]
                return b
            return sock.recv(n)

        def sendall(self, b):
            sock.sendall(b)

    serve_http(Prefixed(), via, conn, ctx)


def recv_exact(sock, n):
    data = b""
    while len(data) < n:
        chunk = sock.recv(n - len(data))
        if not chunk:
            raise OSError("eof")
        data += chunk
    return data


def socks_conn(sock, name, ctx, need_auth):
    conn = LOG.next_conn()
    try:
        ver, nmethods = recv_exact(sock, 2)
        methods = recv_exact(sock, nmethods)
        if need_auth:
            if 2 not in methods:
                LOG.add(server=name, kind="auth-required", conn=conn, offered=list(methods))
                sock.sendall(b"\x05\xff")
                return
            sock.sendall(b"\x05\x02")
            _, ulen = recv_exact(sock, 2)
            user = recv_exact(sock, ulen).decode()
            (plen,) = recv_exact(sock, 1)
            pw = recv_exact(sock, plen).decode()
            ok = user == AUTH_USER and pw == AUTH_PASS
            sock.sendall(b"\x01\x00" if ok else b"\x01\x01")
            if not ok:
                LOG.add(server=name, kind="auth-failed", conn=conn)
                return
        else:
            sock.sendall(b"\x05\x00")
        _, cmd, _, atyp = recv_exact(sock, 4)
        if atyp == 1:
            host = socket.inet_ntop(socket.AF_INET, recv_exact(sock, 4))
        elif atyp == 4:
            host = socket.inet_ntop(socket.AF_INET6, recv_exact(sock, 16))
        else:
            (ln,) = recv_exact(sock, 1)
            host = recv_exact(sock, ln).decode()
        port = int.from_bytes(recv_exact(sock, 2), "big")
        LOG.add(server=name, kind="socks-connect", conn=conn, target=f"{host}:{port}", atyp=atyp, auth=need_auth)
        sock.sendall(b"\x05\x00\x00\x01" + socket.inet_aton("0.0.0.0") + b"\x00\x00")
        tunnel(sock, name, conn, port, ctx)
    except OSError:
        pass
    finally:
        sock.close()


def origin_conn(sock, name, ctx):
    conn = LOG.next_conn()
    try:
        serve_http(sock, name, conn, ctx)
    finally:
        sock.close()


def listen(handler, *args):
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 0))
    srv.listen(64)

    def loop():
        while True:
            try:
                c, _ = srv.accept()
            except OSError:
                return
            threading.Thread(target=handler, args=(c, *args), daemon=True).start()

    threading.Thread(target=loop, daemon=True).start()
    return srv.getsockname()[1]


def dead_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def make_tls(tmp):
    cert, key = tmp / "cert.pem", tmp / "key.pem"
    subprocess.run(
        ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-subj", "/CN=sip-wk-proxy-test",
         "-addext", "subjectAltName=DNS:broadcasthost,IP:127.0.0.2", "-keyout", str(key), "-out", str(cert)],
        check=True, capture_output=True,
    )
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(cert, key)
    return ctx


def start_servers(tmp):
    ctx = {"tls": make_tls(tmp)}
    ports = {}
    ports["O"] = listen(origin_conn, "origin", ctx)
    ctx["local_origin"] = f"http://127.0.0.1:{ports['O']}"
    ports["PA"] = listen(http_proxy_conn, "proxyA", ctx, False)
    ports["PB"] = listen(http_proxy_conn, "proxyB", ctx, False)
    ports["PAUTH"] = listen(http_proxy_conn, "proxyAuth", ctx, True)
    ports["PS"] = listen(socks_conn, "socks", ctx, False)
    ports["PSAUTH"] = listen(socks_conn, "socksAuth", ctx, True)
    ports["PX"] = dead_port()
    return ports


def build_probe(tmp, product, product_src=PRODUCT_SRC):
    out = tmp / ("probe-product" if product else "probe-raw")
    cmd = ["/usr/bin/clang", "-fobjc-arc", "-O0", str(PROBE_SRC), "-o", str(out),
           "-framework", "AppKit", "-framework", "WebKit", "-framework", "Network", "-framework", "Foundation"]
    if product:
        cmd[3:3] = ["-DSIP_PRODUCT", str(product_src)]
    subprocess.run(cmd, check=True)
    return out


def run_probe(probe, tmp, text, label):
    script = tmp / f"{label}.cmds"
    script.write_text(text)
    home = tmp / f"home-{label}"
    home.mkdir(exist_ok=True)
    env = {"PATH": "/usr/bin:/bin", "HOME": str(home), "CFFIXED_USER_HOME": str(home), "TMPDIR": str(tmp) + "/"}
    mark = LOG.mark()
    proc = subprocess.run([str(probe), str(script)], capture_output=True, text=True, env=env, timeout=600)
    lines = [json.loads(l) for l in proc.stdout.splitlines() if l.startswith("{")]
    return lines, LOG.since(mark), proc


def fmt(text, ports):
    for k, v in sorted(ports.items(), key=lambda kv: -len(kv[0])):
        text = text.replace("{" + k + "}", str(v))
    return text


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=str(ROOT / "target" / "wk-proxy-evidence"))
    ap.add_argument("--commands", help="Run one raw-API command file instead of the product scenarios")
    ap.add_argument("--product-src", default=str(PRODUCT_SRC), help="Check another macos_wk_proxy.m (e.g. a broken copy)")
    args = ap.parse_args()
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    tmp = Path(tempfile.mkdtemp(prefix="sip-wk-proxy-"))
    ports = start_servers(tmp)
    if args.commands:
        probe = build_probe(tmp, product=False)
        lines, rows, proc = run_probe(probe, tmp, fmt(Path(args.commands).read_text(), ports), "custom")
        for l in lines:
            print("PROBE", json.dumps(l, ensure_ascii=False))
        for r in rows:
            print("SERVER", json.dumps(r, ensure_ascii=False))
        if proc.stderr.strip():
            print("STDERR", proc.stderr.strip()[-2000:])
        return 0
    probe = build_probe(tmp, product=True, product_src=Path(args.product_src))
    failed = 0
    summary = []
    for name, commands, checks in SCENARIOS:
        lines, rows, proc = run_probe(probe, tmp, fmt(commands, ports), name)
        with (out / f"{name}.jsonl").open("w") as fh:
            for l in lines:
                fh.write(json.dumps({"probe": l}, ensure_ascii=False) + "\n")
            for r in rows:
                fh.write(json.dumps({"server": r}, ensure_ascii=False) + "\n")
        for desc, fn in checks:
            try:
                ok = bool(fn(lines, rows))
            except Exception as e:  # noqa: BLE001
                ok, desc = False, f"{desc} ({e})"
            failed += not ok
            summary.append(f"{'PASS' if ok else 'FAIL'} {name}: {desc}")
            print(summary[-1], flush=True)
        if proc.returncode != 0:
            failed += 1
            summary.append(f"FAIL {name}: probe exited {proc.returncode} {proc.stderr[-500:]}")
            print(summary[-1])
    (out / "summary.txt").write_text("\n".join(summary) + "\n")
    print(f"evidence: {out}")
    return 1 if failed else 0


def loads(lines, path):
    return [l for l in lines if "load" in l and l["load"].endswith(path)]


def load_text(lines, part):
    hit = loads(lines, part)
    return (hit[-1].get("text", "") + " | " + hit[-1].get("title", "")) if hit else ""


def load_failed(lines, part):
    hit = loads(lines, part)
    return bool(hit) and not hit[-1]["ok"]


def reqs(rows, server=None, part=""):
    return [r for r in rows if r.get("kind") == "request" and (server is None or r["server"] == server)
            and part in r.get("path", "")]


def tunnels(rows, server, target):
    return [r for r in rows if r.get("server") == server and r.get("kind") in ("connect", "socks-connect")
            and r.get("target") == target]


def applies(lines):
    return [l["rc"] for l in lines if l.get("cmd") == "apply"]


def readbacks(lines):
    return [l["readback"] for l in lines if "readback" in l]


PROXIES = ("proxyA", "proxyB", "proxyAuth", "socks", "socksAuth")

SCENARIOS = [
    ("01-startup", """
step proxy applied before the first load, as at app start
apply http://127.0.0.1:{PA}
readback
load http://broadcasthost/page-start
load https://broadcasthost/page-start-tls
load http://127.0.0.1:{O}/text-loopback
load http://localhost:{O}/text-localhost
""", [
        ("apply returns 0 and the store holds one proxy", lambda L, R: applies(L) == [0] and readbacks(L) == [1]),
        ("http page, image and fetch all reach proxy A", lambda L, R: "VIA=proxyA" in load_text(L, "page-start")
            and "img=ok xhr=proxyA" in load_text(L, "page-start")
            and {r["path"].split("?")[0] for r in reqs(R, "proxyA")} >= {"/page-start", "/img.gif", "/xhr"}),
        ("http goes as CONNECT broadcasthost:80, hostname resolved by the proxy",
            lambda L, R: tunnels(R, "proxyA", "broadcasthost:80")),
        ("https goes as CONNECT broadcasthost:443 and loads", lambda L, R: tunnels(R, "proxyA", "broadcasthost:443")
            and "VIA=proxyA" in load_text(L, "page-start-tls")),
        ("fetch to 127.0.0.1 from a proxied page stays direct", lambda L, R: reqs(R, "origin", "/local-xhr")
            and "local=origin" in load_text(L, "page-start")),
        ("127.0.0.1 and localhost pages go direct, no proxy sees them",
            lambda L, R: reqs(R, "origin", "text-loopback") and reqs(R, "origin", "text-localhost")
            and not [r for r in R if r["server"] in PROXIES and "text-lo" in r.get("path", "")]),
    ]),
    ("02-switch-same-view", """
step one WKWebView: A, then B written without a scheme
apply http://127.0.0.1:{PA}
load http://broadcasthost/set-cookie-a
apply 127.0.0.1:{PB}
readback
load https://broadcasthost/text-b-tls
load http://broadcasthost:8081/text-b-newport
load http://broadcasthost/text-b-pooled
step idle past the pool timeout
sleep 36000
load http://broadcasthost/text-b-after-idle
""", [
        ("both applies return 0", lambda L, R: applies(L) == [0, 0] and readbacks(L) == [1]),
        ("first page via A", lambda L, R: reqs(R, "proxyA", "set-cookie-a")),
        ("new connections after the switch use B (https and another port)",
            lambda L, R: reqs(R, "proxyB", "text-b-tls") and reqs(R, "proxyB", "text-b-newport")
            and not reqs(R, "proxyA", "text-b-tls") and not reqs(R, "proxyA", "text-b-newport")),
        ("boundary: an idle keep-alive tunnel to A is still reused right after the switch",
            lambda L, R: reqs(R, "proxyA", "text-b-pooled")),
        ("after 36 s idle the same origin uses B", lambda L, R: reqs(R, "proxyB", "text-b-after-idle")
            and not reqs(R, "proxyA", "text-b-after-idle")),
        ("cookie set through A is sent through B", lambda L, R: len(reqs(R, "proxyB", "text-b-")) >= 3
            and all("sipwk=login-1" in r["cookie"] for r in reqs(R, "proxyB", "text-b-"))),
    ]),
    ("03-clear", """
apply http://127.0.0.1:{PA}
load http://broadcasthost/set-cookie-clear
apply -
readback
step new origin after clearing: system settings decide (here DIRECT, broadcasthost is 255.255.255.255 and fails locally)
load http://broadcasthost:8082/text-cleared 5
load http://127.0.0.1:{O}/text-cleared-local
""", [
        ("clear returns 1 and empties the store", lambda L, R: applies(L) == [0, 1] and readbacks(L) == [0]),
        ("after clearing no proxy sees the new origin", lambda L, R: load_failed(L, "text-cleared")
            and not [r for r in R if r.get("server") in PROXIES and "8082" in str(r.get("target", ""))]),
        ("local service still answers", lambda L, R: reqs(R, "origin", "text-cleared-local")),
    ]),
    ("04-unavailable", """
step nothing listens on PX; WebKit must not go around it
apply http://127.0.0.1:{PX}
load http://broadcasthost/text-dead 6
load https://broadcasthost/text-dead-tls 6
load http://127.0.0.1:{O}/text-dead-local
""", [
        ("pages fail instead of loading another way", lambda L, R: load_failed(L, "text-dead")
            and load_failed(L, "text-dead-tls")),
        ("no server received the proxied requests", lambda L, R: not reqs(R, None, "text-dead-t")
            and not [r for r in reqs(R, None, "text-dead") if r["server"] != "origin"]),
        ("local service is unaffected", lambda L, R: reqs(R, "origin", "text-dead-local")),
    ]),
    ("05-socks5", """
apply socks5h://127.0.0.1:{PS}
load http://broadcasthost/page-socks
load https://broadcasthost/text-socks-tls
""", [
        ("http page, image and fetch through SOCKS5", lambda L, R: "img=ok xhr=socks" in load_text(L, "page-socks")),
        ("hostname is sent to the SOCKS server (ATYP domain)", lambda L, R: [r for r in tunnels(R, "socks", "broadcasthost:80")
            if r["atyp"] == 3]),
        ("https through SOCKS5", lambda L, R: tunnels(R, "socks", "broadcasthost:443")
            and "VIA=socks" in load_text(L, "text-socks-tls")),
    ]),
    ("06-auth", """
apply http://sip-test-user:sip-test-pass@127.0.0.1:{PAUTH}
load http://broadcasthost/text-auth-http
apply socks5://sip-test-user:sip-test-pass@127.0.0.1:{PSAUTH}
load http://broadcasthost:8083/text-auth-socks
""", [
        ("HTTP proxy credentials are sent", lambda L, R: reqs(R, "proxyAuth", "text-auth-http")),
        ("SOCKS5 credentials are sent", lambda L, R: reqs(R, "socksAuth", "text-auth-socks")),
    ]),
    ("07-sip-ephemeral-store", """
step a non-persistent store made after the proxy is set, as PDF export and video render do
apply http://127.0.0.1:{PB}
newview-ephemeral
load http://broadcasthost/text-ephemeral
""", [
        ("non-persistent store also goes through the proxy", lambda L, R: reqs(R, "proxyB", "text-ephemeral")),
    ]),
    ("08-next-launch", """
step a new process that never applied a proxy
readback
apply ftp://127.0.0.1:{PA}
readback
""", [
        ("WebKit does not keep the proxy across launches", lambda L, R: readbacks(L)[0] == 0),
        ("an address WebKit cannot use is rejected and changes nothing", lambda L, R: applies(L) == [-2]
            and readbacks(L)[1] == 0),
    ]),
]


if __name__ == "__main__":
    sys.exit(main())
