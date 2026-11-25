#!/usr/bin/env python3
"""Одноразовая HTTPS-проверка исходящего IP браузера Android."""

from __future__ import annotations

import argparse
from dataclasses import asdict, dataclass
from datetime import datetime, timezone
from hmac import compare_digest
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from ipaddress import ip_address
import json
from math import isfinite
from pathlib import Path
from queue import Empty, Queue
from secrets import token_hex
from socket import AF_INET6
from ssl import PROTOCOL_TLS_SERVER, SSLContext
import sys
from threading import Event, Lock, Thread
from time import monotonic
from urllib.parse import urlsplit


@dataclass(frozen=True)
class Observation:
    source_ip: str
    observed_at: str
    scope: str = "one_time_https_request"


_DESKTOP_READ_GRACE_SECONDS = 2.0


class RouteProbe:
    """Сопоставляет один HTTPS-запрос с действующей проверкой."""

    def __init__(self, ttl: float, *, require_claim: bool = False) -> None:
        self.nonce = token_hex(24)
        self.path = "/probe/" + self.nonce
        status_key = token_hex(24)
        while compare_digest(status_key, self.nonce):
            status_key = token_hex(24)
        self.status_key = status_key
        self.result_path = "/result/" + self.status_key
        self.require_claim = require_claim
        self.deadline = monotonic() + ttl
        self._observations: Queue[Observation] = Queue(maxsize=1)
        self._observation: Observation | None = None
        self._claimed = False
        self._accepted = False
        self._lock = Lock()

    def claim(self, request_path: str) -> tuple[int, dict[str, str] | None]:
        """Атомарно переводит ожидающую проверку в подтверждённую клиентом."""
        if not self.require_claim or not compare_digest(request_path.encode(), self.result_path.encode()):
            return int(HTTPStatus.NOT_FOUND), None
        with self._lock:
            if self._claimed or self._accepted or monotonic() >= self.deadline:
                return int(HTTPStatus.CONFLICT), None
            self._claimed = True
            return int(HTTPStatus.OK), {"probe": self.nonce, "state": "pending"}

    def status(self, request_path: str) -> tuple[int, dict[str, str] | None]:
        """Возвращает текущее состояние проверки по ключу статуса."""
        if not self.require_claim or not compare_digest(request_path.encode(), self.result_path.encode()):
            return int(HTTPStatus.NOT_FOUND), None
        with self._lock:
            if self._observation is not None:
                return int(HTTPStatus.OK), {"probe": self.nonce, "state": "observed", **asdict(self._observation)}
            if monotonic() >= self.deadline:
                return int(HTTPStatus.OK), {"probe": self.nonce, "state": "expired"}
            return int(HTTPStatus.OK), {"probe": self.nonce, "state": "pending"}

    def observe(self, request_path: str, peer_ip: str) -> bool:
        if not compare_digest(request_path.encode(), self.path.encode()):
            return False
        with self._lock:
            if self.require_claim and not self._claimed:
                return False
            if self._accepted or monotonic() >= self.deadline:
                return False
            ip = str(ip_address(peer_ip))
            observation = Observation(ip, datetime.now(timezone.utc).isoformat())
            self._accepted = True
            self._observation = observation
            self._observations.put_nowait(observation)
            return True

    def wait(self) -> Observation | None:
        try:
            return self._observations.get(timeout=max(0, self.deadline - monotonic()))
        except Empty:
            return None


class _ProbeHTTPServer(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, address: tuple[str, int], tls: SSLContext, probe: RouteProbe) -> None:
        self.tls = tls
        self.probe = probe
        if ":" in address[0]:
            self.address_family = AF_INET6
        super().__init__(address, _ProbeHandler)

    def finish_request(self, request, client_address) -> None:
        request.settimeout(4)
        try:
            with self.tls.wrap_socket(request, server_side=True) as secure_request:
                super().finish_request(secure_request, client_address)
        except OSError:
            pass


class _ProbeHandler(BaseHTTPRequestHandler):
    server: _ProbeHTTPServer

    def log_message(self, _format: str, *args: object) -> None:
        # Одноразовый URL и адрес клиента не пишутся в журнал HTTP.
        pass

    def _send_bytes(self, status: int, content_type: str, data: bytes) -> None:
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Referrer-Policy", "no-referrer")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def _send_text(self, status: int, body: str) -> None:
        self._send_bytes(status, "text/plain; charset=utf-8", body.encode())

    def _send_json(self, status: int, payload: dict[str, str]) -> None:
        self._send_bytes(status, "application/json", json.dumps(payload, ensure_ascii=False).encode())

    def do_GET(self) -> None:
        probe = self.server.probe
        if probe.require_claim and self.path.startswith("/result/"):
            status, payload = probe.status(self.path)
            if status == HTTPStatus.OK and payload is not None:
                self._send_json(status, payload)
                return
            self._send_text(HTTPStatus.NOT_FOUND, "Проверка недоступна.")
            return
        accepted = probe.observe(self.path, self.client_address[0])
        body = "Запрос получен. Вернитесь в DroidHub." if accepted else "Проверка недоступна."
        self._send_text(HTTPStatus.OK if accepted else HTTPStatus.NOT_FOUND, body)

    def do_POST(self) -> None:
        probe = self.server.probe
        if probe.require_claim and self.path.startswith("/result/"):
            status, payload = probe.claim(self.path)
            if status == HTTPStatus.OK and payload is not None:
                self._send_json(status, payload)
                return
            if status == HTTPStatus.CONFLICT:
                self._send_json(status, {"error": "conflict"})
                return
        self._send_text(HTTPStatus.NOT_FOUND, "Проверка недоступна.")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--origin", required=True, help="HTTPS-адрес, доступный браузеру Android.")
    parser.add_argument("--listen", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8443)
    parser.add_argument("--certificate", type=Path, required=True)
    parser.add_argument("--key", type=Path, required=True)
    parser.add_argument("--ttl", type=float, default=90)
    parser.add_argument("--desktop", action="store_true")
    args = parser.parse_args(argv)

    try:
        origin = urlsplit(args.origin)
        if (
            origin.scheme != "https" or not origin.hostname or origin.username is not None
            or origin.password is not None or origin.path not in ("", "/")
            or "?" in args.origin or "#" in args.origin or any(c.isspace() for c in args.origin)
            or not 1 <= (origin.port or 443) <= 65535
        ):
            raise ValueError
    except ValueError:
        parser.error("Нужен HTTPS-адрес без пути, учётных данных и параметров.")
    if not isfinite(args.ttl) or not 1 <= args.ttl <= 600:
        parser.error("Время ожидания должно быть от 1 до 600 секунд.")
    if not 1 <= args.port <= 65535:
        parser.error("Проверьте номер порта.")

    tls = SSLContext(PROTOCOL_TLS_SERVER)
    probe = RouteProbe(args.ttl, require_claim=args.desktop)
    try:
        tls.load_cert_chain(args.certificate, args.key)
        with _ProbeHTTPServer((args.listen, args.port), tls, probe) as server:
            worker = Thread(target=server.serve_forever, daemon=True)
            worker.start()
            try:
                if args.desktop:
                    print(f"https://{origin.netloc}{probe.path}#{probe.status_key}", flush=True)
                    Event().wait(timeout=max(0.0, probe.deadline + _DESKTOP_READ_GRACE_SECONDS - monotonic()))
                    return 0
                print(f"https://{origin.netloc}{probe.path}", flush=True)
                observation = probe.wait()
            finally:
                server.shutdown()
                worker.join()
    except OSError:
        print("Не удалось запустить проверку. Укажите доступный порт и корректные файлы TLS.", file=sys.stderr)
        return 2
    if observation is None:
        print("Исходящий IP не подтверждён. Запрос не получен до окончания проверки.", file=sys.stderr)
        return 1
    print(json.dumps(asdict(observation), ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
