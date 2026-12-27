"""Local API adapter. Rust owns HTTP. This worker only accepts private Unix socket messages."""
import json
import os
import signal
import socketserver
import sys
import threading
from email.message import Message
from pathlib import Path

from artel.project import artel_home, load_config


def adapter(handler):
    class Endpoint(handler):
        def handle(self):
            # One metadata line, then exactly the indicated number of raw bytes.
            line = self.rfile.readline(1_048_576)
            if not line.endswith(b"\n"):
                return
            method, self.path, fields, size = json.loads(line)
            self.client_address = ("127.0.0.1", 0)
            self.headers = Message()
            for key, value in fields:
                self.headers[key] = value
            self.headers["Content-Length"] = str(size)
            self.command = method
            if method == "GET":
                self.do_GET()
            elif method == "POST":
                self.do_POST()

        def send_response(self, code, message=None):
            self.status = int(code)
            self.fields = []

        def send_header(self, keyword, value):
            self.fields.append((keyword, str(value)))

        def end_headers(self):
            meta = json.dumps([self.status, self.fields], separators=(",", ":"))
            self.wfile.write(meta.encode() + b"\n")

    return Endpoint


class LocalChannel(socketserver.ThreadingUnixStreamServer):
    daemon_threads = True
    request_queue_size = 128

    def handle_error(self, request, client_address):
        if not isinstance(sys.exc_info()[1], (BrokenPipeError, ConnectionResetError)):
            super().handle_error(request, client_address)


def main():
    cfg = load_config()
    if (cfg.get("web") or {}).get("remote"):
        sys.exit(72)
    path, mode = sys.argv[1:]
    if mode == "background":
        from artel.desktop import _open_log

        with _open_log(artel_home() / "logs" / "web.log") as log:
            os.dup2(log.fileno(), 2)

    # Reserve stdout for the handshake even when a plugin prints on import.
    control = os.dup(1)
    os.dup2(2, 1)
    from artel import updater
    from artel.web import server

    with LocalChannel(path, None) as channel:
        # Only the parent owns the network listener and can restart the whole pair.
        updater.restart_process = lambda: os._exit(73)
        runner = server.Runner(cfg)
        channel.RequestHandlerClass = adapter(server.make_handler(runner))
        stop = threading.Event()
        signal.signal(signal.SIGINT, lambda *_: stop.set())
        signal.signal(signal.SIGTERM, lambda *_: stop.set())

        def monitor():
            os.read(0, 1)
            stop.set()

        threading.Thread(target=monitor, daemon=True).start()
        try:
            server._start_background(runner, cfg)
            channel.timeout = 0.2
            os.write(control, json.dumps(str(Path(server.STATIC).parent)).encode() + b"\n")
            os.close(control)
            while not stop.is_set():
                channel.handle_request()
        finally:
            runner.results.stop_all()
            runner.kernel.shutdown(reason="server_stop")


if __name__ == "__main__":
    main()
