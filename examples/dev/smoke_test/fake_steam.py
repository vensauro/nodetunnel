"""Stand-in for the Steam Web API, for steam_test.gd.

python3 fake_steam.py <port> <lobby host:port>
Accepts app 480 with the key FAKEKEY, and tickets made for that lobby.
"""
import hashlib
import json
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qs, urlparse

PORT, LOBBY = int(sys.argv[1]), sys.argv[2]
IDENTITY = hashlib.sha256(f"nodetunnel-steam-v1\n{LOBBY}".encode()).hexdigest()[:24]
STEAM_ID = "76561190000000001"


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        url = urlparse(self.path)
        query = {k: v[0] for k, v in parse_qs(url.query).items()}
        if self.headers.get("x-webapi-key") != "FAKEKEY" or query.get("appid") != "480":
            return self.reply(403, {})
        if "AuthenticateUserTicket" in url.path:
            expected = f"ticket:{IDENTITY}".encode().hex()
            if query.get("ticket") != expected or query.get("identity") != IDENTITY:
                return self.reply(200, {"response": {"error": {"errorcode": 101, "errordesc": "Invalid ticket"}}})
            return self.reply(200, {"response": {"params": {
                "result": "OK", "steamid": STEAM_ID, "ownersteamid": STEAM_ID,
                "vacbanned": False, "publisherbanned": False}}})
        if "CheckAppOwnership" in url.path:
            return self.reply(200, {"appownership": {"ownsapp": query.get("steamid") == STEAM_ID, "result": "OK"}})
        self.reply(404, {})

    def reply(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


HTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
