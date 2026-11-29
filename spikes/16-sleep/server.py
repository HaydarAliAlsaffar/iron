# Tiny test server for spike 16. Counts every request per path. GET /__hits returns the counts.
import json, sys
from http.server import BaseHTTPRequestHandler, HTTPServer
hits = {}
PAGE = "<!doctype html><title>%s</title><body>%s</body>"
class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_GET(self):
        p = self.path.split("#")[0]
        if p == "/__hits":
            body = json.dumps(hits).encode()
            self.send_response(200); self.send_header("Content-Length", str(len(body))); self.end_headers(); self.wfile.write(body); return
        hits[p] = hits.get(p, 0) + 1
        if p == "/r1": self.send_response(302); self.send_header("Location", "/r2"); self.send_header("Content-Length", "0"); self.end_headers(); return
        if p == "/r2": self.send_response(302); self.send_header("Location", "/c"); self.send_header("Content-Length", "0"); self.end_headers(); return
        t = {"/a": "Page A", "/b": "Page B", "/c": "Page C", "/h": "Page H", "/h2": "Page H"}.get(p, "Other")
        body = (PAGE % (t, t)).encode()
        self.send_response(200); self.send_header("Content-Type", "text/html"); self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(body))); self.end_headers(); self.wfile.write(body)
HTTPServer(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
