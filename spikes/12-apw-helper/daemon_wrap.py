"""Spike 12: run apwlib's daemon with its data dir moved to <fakehome>/.apwlib.

apwlib reads ~ once, at import. So HOME points at the spike's throwaway folder
while apwlib imports, then goes back to the real HOME (Chrome gets the real one,
as Iron would give it). Also logs every extension download (URL, size, time) to
<fakehome>/dl.log and keeps the CRX as <fakehome>/last.crx. Not for shipping.
Run it as: python -I daemon_wrap.py <fakehome>
"""
import hashlib, json, os, sys, time, types, urllib.parse, urllib.request

fake = os.path.realpath(sys.argv[1])
real = os.environ["HOME"]
os.environ["HOME"] = fake
import apwlib._paths as P  # noqa: E402
import chauffeur.extension as ce  # noqa: E402
from apwlib.daemon.__main__ import main  # noqa: E402

os.environ["HOME"] = real
assert str(P.DATA_DIR).startswith(fake), P.DATA_DIR  # never touch the real ~/.apwlib


def _log(rec):
    with open(os.path.join(fake, "dl.log"), "a") as f:
        f.write(json.dumps(rec) + "\n")


def _urlopen(req, *a, **k):
    t = time.time()
    url = getattr(req, "full_url", str(req))
    try:
        resp = urllib.request.urlopen(req, *a, **k)
        data = resp.read()
    except Exception as e:  # offline: the daemon falls back to its cache
        _log({"url": url, "ok": False, "error": type(e).__name__, "secs": round(time.time() - t, 2)})
        raise
    _log({"url": url, "final_url": resp.geturl(), "ok": True, "status": resp.status, "bytes": len(data),
          "sha256": hashlib.sha256(data).hexdigest(), "secs": round(time.time() - t, 2)})
    with open(os.path.join(fake, "last.crx"), "wb") as f:
        f.write(data)

    class R:  # what download_extension uses: a context manager with read()
        def __enter__(s): return s
        def __exit__(s, *x): return False
        def read(s): return data
    return R()


ce.urllib = types.SimpleNamespace(
    parse=urllib.parse,
    request=types.SimpleNamespace(Request=urllib.request.Request, urlopen=_urlopen),
)
sys.exit(main(["chrome"]))
