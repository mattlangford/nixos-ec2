#!/usr/bin/env python3
"""Tiny RSVP API backed by Postgres, served behind nginx at /api/."""
import http.server
import json
import time

import psycopg2
from psycopg2 import OperationalError

DB = {"host": "127.0.0.1", "dbname": "rsvp", "user": "rsvp"}


def query(sql, params=(), fetch=False):
    conn = psycopg2.connect(**DB)
    try:
        with conn, conn.cursor() as cur:  # commits on success
            cur.execute(sql, params)
            return cur.fetchall() if fetch else None
    finally:
        conn.close()


def init():
    """Create the table, waiting for Postgres to come up."""
    for _ in range(30):
        try:
            query(
                "create table if not exists rsvps ("
                "  name text primary key,"
                "  attending boolean not null"
                ")"
            )
            return
        except OperationalError:
            time.sleep(1)
    raise SystemExit("could not reach postgres")


class Handler(http.server.BaseHTTPRequestHandler):
    def _send(self, code, payload):
        body = json.dumps(payload).encode()
        self.send_response(code)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path != "/api/rsvps":
            return self._send(404, {"error": "not found"})
        rows = query("select name, attending from rsvps order by name", fetch=True)
        self._send(200, [{"name": name, "attending": attending} for name, attending in rows])

    def do_POST(self):
        if self.path != "/api/rsvp":
            return self._send(404, {"error": "not found"})
        length = int(self.headers.get("content-length", 0))
        data = json.loads(self.rfile.read(length) or b"{}")
        name = (data.get("name") or "").strip()
        if not name:
            return self._send(400, {"error": "name is required"})
        query(
            "insert into rsvps (name, attending) values (%s, %s) "
            "on conflict (name) do update set attending = excluded.attending",
            (name, bool(data.get("attending"))),
        )
        self._send(200, {"ok": True})

    def log_message(self, *args):
        pass


if __name__ == "__main__":
    init()
    http.server.ThreadingHTTPServer(("127.0.0.1", 8000), Handler).serve_forever()
