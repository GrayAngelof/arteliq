"""Real loopback dashboard tests in a disposable, scripted Arteliq home."""

import http.client
import json
import os
import selectors
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from urllib.parse import urlsplit

BINARY = Path(sys.argv.pop(1)).resolve()


class Dashboard(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.home = Path(self.tmp.name)
        self.cfg = self.home / "artel.yaml"
        self.cfg.write_text(
            "runtime: native\nprovider: scripted\nupdate: {check_interval_min: 0}\n"
            "evolve: {auto_resume: false}\nplugin_packages: false\n"
        )
        self.env = dict(os.environ, ARTEL_HOME=str(self.home), ARTELIQ_PYTHON=sys.executable)
        self.env.pop("ARTELIQ_PYTHON_ONLY", None)

    def start(self):
        p = subprocess.Popen([BINARY, "web", "--port", "0"], env=self.env, stdout=subprocess.PIPE, text=True)  # noqa: S603 - local test binary
        self.addCleanup(p.stdout.close)

        def stop():
            p.terminate()
            p.wait(timeout=10)

        self.addCleanup(stop)
        with selectors.DefaultSelector() as poll:
            poll.register(p.stdout, selectors.EVENT_READ)
            self.assertTrue(poll.select(15))
        self.port = urlsplit(p.stdout.readline().split()[-1]).port
        self.assertIsNotNone(self.port)

    def request(self, url, status=200, data=None, **headers):
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=10)
        try:
            if data is None:
                conn.request("GET", url, headers=headers)
            else:
                headers.setdefault("Content-Type", "application/json")
                conn.request("POST", url, json.dumps(data), headers)
            res = conn.getresponse()
            self.assertEqual(res.status, status, url)
            body = res.readline() if res.headers.get("Content-Type") == "text/event-stream" else res.read()
            return body, res.headers
        finally:
            conn.close()

    def test_local(self):
        self.start()
        body, headers = self.request("/")
        self.assertIn(b"Arteliq", body)
        self.assertEqual(headers["X-Frame-Options"], "DENY")
        self.assertEqual(self.request("/sw.js")[1]["Service-Worker-Allowed"], "/")
        self.assertEqual(json.loads(self.request("/manifest.webmanifest")[0])["name"], "Arteliq")
        self.request("/static/desk.js")
        self.request("/", 421, Host="invalid.example")
        self.request("/api/projects", 421, Host="invalid.example")
        self.request("/api/projects", 403, {}, Origin="https://invalid.example")
        self.request("/api/projects", 403, {}, **{"Content-Type": "text/plain"})
        self.request("/api/projects", 413, {"goal": "x" * 1_000_000})
        self.request("/api/projects", 400, {})
        self.assertEqual(json.loads(self.request("/api/portfolio")[0]), [])
        result, _ = self.request("/api/projects", data={"goal": "Write a short guide", "name": "sample"})
        slug = json.loads(result)["slug"]
        path = self.home / "projects" / slug
        for _ in range(150):
            status = json.loads((path / "project.json").read_text())["status"]
            if status == "done":
                break
            time.sleep(0.1)
        self.assertEqual(status, "done")
        url = "/api/projects/" + slug
        self.assertTrue(self.request(url + "/events?after=0")[0].startswith(b"id: "))
        self.assertEqual(
            self.request(url + "/raw?path=report.md", 206, Range="bytes=0-2")[0],
            (path / "shared/report.md").read_bytes()[:3],
        )
        self.assertEqual(json.loads(self.request("/api/projects")[0])[0]["slug"], slug)

    def test_remote_delegated_before_token_creation(self):
        self.cfg.write_text("web: {remote: true}\n")
        result = subprocess.run(  # noqa: S603 - local test binary
            [BINARY, "__desktop-web", "--port", "0"],
            env=self.env,
            capture_output=True,
            timeout=10,
        )
        self.assertEqual(result.returncode, 72)
        self.assertEqual(list(self.home.iterdir()), [self.cfg])


if __name__ == "__main__":
    unittest.main()
