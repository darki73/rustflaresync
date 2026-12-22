"""A minimal stand-in for the Cloudflare API v4, for end-to-end tests (Python standard library only).

Implements: GET /zones?name=, GET /zones/{id}/dns_records?name=, PATCH|DELETE /zones/{id}/dns_records/{rid},
POST /zones/{id}/dns_records, GET /user/tokens/verify. State lives in memory; GET /_state returns it.

  python3 mock_cloudflare.py [port] [token]
"""
import json
import sys
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

TOKEN = sys.argv[2] if len(sys.argv) > 2 else "test-token"
ZONES = {"zone-example": "example.com"}
RECORDS = {
    "rec-apex-a": {"id": "rec-apex-a", "zone_id": "zone-example", "name": "example.com", "type": "A",
                   "content": "192.0.2.1", "proxied": True, "ttl": 1, "comment": None},
}


class Handler(BaseHTTPRequestHandler):
    def _send(self, code, result, success=True, errors=None):
        body = json.dumps({"success": success, "errors": errors or [], "messages": [], "result": result}).encode()
        self.send_response(code)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _authorized(self):
        if self.headers.get("authorization") != f"Bearer {TOKEN}":
            self._send(403, None, False, [{"code": 10000, "message": "Authentication error"}])
            return False
        return True

    def _body(self):
        n = int(self.headers.get("content-length") or 0)
        return json.loads(self.rfile.read(n) or b"{}")

    def log_message(self, fmt, *args):
        sys.stderr.write("mock-cloudflare: " + fmt % args + "\n")

    def do_GET(self):
        u = urlparse(self.path)
        q = {k: v[0] for k, v in parse_qs(u.query).items()}
        parts = u.path.strip("/").split("/")
        if u.path == "/_state":
            return self._send(200, list(RECORDS.values()))
        if not self._authorized():
            return
        if parts == ["client", "v4", "user", "tokens", "verify"]:
            return self._send(200, {"id": "tok", "status": "active", "expires_on": "2030-01-01T00:00:00Z"})
        if parts == ["client", "v4", "zones"]:
            return self._send(200, [{"id": zid, "name": n} for zid, n in ZONES.items() if n == q.get("name")])
        if len(parts) == 5 and parts[2] == "zones" and parts[4] == "dns_records":
            return self._send(200, [r for r in RECORDS.values() if r["zone_id"] == parts[3] and r["name"] == q.get("name")])
        self._send(404, None, False, [{"code": 7003, "message": "not found"}])

    def do_PATCH(self):
        parts = urlparse(self.path).path.strip("/").split("/")
        if not self._authorized():
            return
        rec = RECORDS.get(parts[-1])
        if rec is None:
            return self._send(404, None, False, [{"code": 81044, "message": "record not found"}])
        rec.update({k: v for k, v in self._body().items() if k in ("content", "comment", "proxied", "ttl")})
        self._send(200, rec)

    def do_POST(self):
        parts = urlparse(self.path).path.strip("/").split("/")
        if not self._authorized():
            return
        b = self._body()
        rid = f"rec-{uuid.uuid4().hex[:8]}"
        RECORDS[rid] = {"id": rid, "zone_id": parts[3], "name": b["name"], "type": b["type"], "content": b["content"],
                        "proxied": b.get("proxied", False), "ttl": b.get("ttl", 1), "comment": b.get("comment")}
        self._send(200, RECORDS[rid])

    def do_DELETE(self):
        parts = urlparse(self.path).path.strip("/").split("/")
        if not self._authorized():
            return
        if RECORDS.pop(parts[-1], None) is None:
            return self._send(404, None, False, [{"code": 81044, "message": "record not found"}])
        self._send(200, {"id": parts[-1]})


if __name__ == "__main__":
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 8080
    ThreadingHTTPServer(("0.0.0.0", port), Handler).serve_forever()
