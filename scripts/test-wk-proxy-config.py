#!/usr/bin/env python3
# [INPUT]: scripts/wk-proxy-config-check.m, ext/sip-native/src/macos_wk_proxy.m, /usr/bin/clang, /usr/bin/sandbox-exec
# [OUTPUT]: Builds and runs the offline WebKit proxy configuration check; writes JSONL to --out; exit 1 on a failed check
# [POS]: macOS only. Network is denied to the check process; it never creates a web view or loads a page.
# [PROTOCOL]: Update this header on change, then check AGENTS.md
"""Offline check of the WebKit proxy configuration Sip applies.

    python3 scripts/test-wk-proxy-config.py [--out DIR] [--product-src FILE]
"""
import argparse
import json
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CHECK_SRC = ROOT / "scripts" / "wk-proxy-config-check.m"
PRODUCT_SRC = ROOT / "ext" / "sip-native" / "src" / "macos_wk_proxy.m"
NO_NETWORK = "(version 1)(allow default)(deny network*)"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=str(ROOT / "target" / "wk-proxy-config"))
    ap.add_argument("--product-src", default=str(PRODUCT_SRC), help="check another macos_wk_proxy.m, e.g. a broken copy")
    args = ap.parse_args()
    if sys.platform != "darwin":
        print("macOS only")
        return 0
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    tmp = Path(tempfile.mkdtemp(prefix="sip-wk-proxy-config-"))
    binary = tmp / "wk-proxy-config-check"
    subprocess.run(
        ["/usr/bin/clang", "-fobjc-arc", "-Wall", str(CHECK_SRC), args.product_src, "-o", str(binary),
         "-framework", "AppKit", "-framework", "WebKit", "-framework", "Network", "-framework", "Foundation"],
        check=True,
    )
    home = tmp / "home"
    home.mkdir()
    env = {"PATH": "/usr/bin:/bin", "HOME": str(home), "CFFIXED_USER_HOME": str(home), "TMPDIR": f"{tmp}/"}
    proc = subprocess.run(["/usr/bin/sandbox-exec", "-p", NO_NETWORK, str(binary)],
                          capture_output=True, text=True, env=env, timeout=120)
    rows = [json.loads(line) for line in proc.stdout.splitlines() if line.startswith("{")]
    (out / "checks.jsonl").write_text("".join(json.dumps(r, ensure_ascii=False) + "\n" for r in rows))
    for r in rows:
        print(f"{'PASS' if r['ok'] else 'FAIL'} {r['check']}  {r['detail']}")
    if proc.returncode != 0 and proc.stderr.strip():
        print(proc.stderr.strip()[-1000:])
    print(f"exit={proc.returncode} checks={len(rows)} evidence={out / 'checks.jsonl'}")
    return 0 if proc.returncode == 0 and rows and all(r["ok"] for r in rows) else 1


if __name__ == "__main__":
    sys.exit(main())
