from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
import json
import re
import socket
import ssl
import subprocess
import sys
from threading import Thread
from urllib.error import HTTPError
from urllib.request import HTTPSHandler, ProxyHandler, Request, build_opener

import pytest

from scripts.desktop_route_probe import RouteProbe, _ProbeHTTPServer


_HEX48_RE = re.compile(r"^[0-9a-f]{48}$")


def _make_cert(tmp_path):
    pem = tmp_path / "probe.pem"
    key = tmp_path / "probe.key"
    config = tmp_path / "openssl.cnf"
    config.write_text(
        "[req]\ndistinguished_name=subject\nx509_extensions=names\n"
        "[subject]\n[names]\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n"
    )
    try:
        subprocess.run(
            [
                "openssl", "req", "-new", "-x509", "-nodes", "-newkey", "rsa:2048",
                "-keyout", str(key), "-out", str(pem), "-days", "1", "-subj", "/CN=localhost",
                "-config", str(config),
            ],
            check=True, capture_output=True, timeout=10,
        )
    except FileNotFoundError:
        pytest.skip("openssl нужен для временного сертификата теста")
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(pem, key)
    client = ssl.create_default_context(cafile=str(pem))
    opener = build_opener(ProxyHandler({}), HTTPSHandler(context=client))
    return pem, key, tls, opener


def test_probe_requires_exact_nonce_then_consumes_it_once():
    probe = RouteProbe(4)
    assert not probe.observe("/probe/unrelated", "192.0.2.19")
    with ThreadPoolExecutor(max_workers=2) as pool:
        accepted = list(pool.map(lambda _: probe.observe(probe.path, "2001:db8::2"), range(2)))
    assert sum(accepted) == 1
    evidence = probe.wait()
    assert evidence.source_ip == "2001:db8::2"
    assert evidence.scope == "one_time_https_request"


def test_expired_probe_produces_no_route_confirmation():
    probe = RouteProbe(0)
    assert not probe.observe(probe.path, "192.0.2.19")
    assert probe.wait() is None


def test_tls_endpoint_observes_peer_and_ignores_claimed_origin(tmp_path):
    _pem, _key, tls, opener = _make_cert(tmp_path)
    probe = RouteProbe(4)
    with _ProbeHTTPServer(("127.0.0.1", 0), tls, probe) as server:
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:
            url = f"https://localhost:{server.server_port}{probe.path}"
            with opener.open(
                Request(url, headers={"X-Forwarded-For": "192.0.2.99"}),
                timeout=2,
            ) as response:
                assert response.status == 200
            assert probe.wait().source_ip == "127.0.0.1"
            with pytest.raises(HTTPError) as rejected:
                opener.open(url, timeout=2)
            assert rejected.value.code == 404
        finally:
            server.shutdown()
            thread.join()


def test_desktop_probe_requires_atomic_claim_and_reports_observed(tmp_path):
    _pem, _key, tls, opener = _make_cert(tmp_path)
    probe = RouteProbe(4, require_claim=True)
    assert _HEX48_RE.match(probe.nonce)
    assert _HEX48_RE.match(probe.status_key)
    assert probe.nonce != probe.status_key

    with _ProbeHTTPServer(("127.0.0.1", 0), tls, probe) as server:
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:
            base = f"https://localhost:{server.server_port}"
            probe_url = f"{base}{probe.path}"
            result_url = f"{base}{probe.result_path}"

            # Unclaimed browser GET fails with indistinguishable 404 and does not consume probe.
            with pytest.raises(HTTPError) as unclaimed_get:
                opener.open(probe_url, timeout=2)
            with pytest.raises(HTTPError) as wrong_probe:
                opener.open(f"{base}/probe/{'0' * 48}", timeout=2)
            with pytest.raises(HTTPError) as wrong_result_get:
                opener.open(f"{base}/result/{'0' * 48}", timeout=2)
            with pytest.raises(HTTPError) as wrong_result_post:
                opener.open(Request(f"{base}/result/{'0' * 48}", method="POST"), timeout=2)
            with pytest.raises(HTTPError) as key_as_nonce:
                opener.open(f"{base}/probe/{probe.status_key}", timeout=2)

            miss_bodies = set()
            for exc in (unclaimed_get, wrong_probe, wrong_result_get, wrong_result_post, key_as_nonce):
                assert exc.value.code == 404
                assert exc.value.headers["Cache-Control"] == "no-store"
                miss_bodies.add(exc.value.read())
            assert len(miss_bodies) == 1

            # Concurrent POST /result/<status_key> atomically claims once; others get 409.
            def try_claim(_):
                try:
                    with opener.open(Request(result_url, method="POST"), timeout=2) as resp:
                        return resp.status, resp.headers["Content-Type"], resp.headers["Cache-Control"], json.loads(resp.read())
                except HTTPError as err:
                    return err.code, err.headers["Content-Type"], err.headers["Cache-Control"], None

            with ThreadPoolExecutor(max_workers=2) as pool:
                claim_results = list(pool.map(try_claim, range(2)))

            ok_claims = [r for r in claim_results if r[0] == 200]
            conflict_claims = [r for r in claim_results if r[0] == 409]
            assert len(ok_claims) == 1
            assert len(conflict_claims) == 1
            assert ok_claims[0][1] == "application/json"
            assert ok_claims[0][2] == "no-store"
            assert ok_claims[0][3] == {"probe": probe.nonce, "state": "pending"}

            # GET /result/<status_key> reports pending before browser hit.
            with opener.open(result_url, timeout=2) as resp:
                assert resp.status == 200
                assert resp.headers["Cache-Control"] == "no-store"
                assert json.loads(resp.read()) == {"probe": probe.nonce, "state": "pending"}

            # Claimed browser GET succeeds once and ignores forwarding headers.
            with opener.open(
                Request(probe_url, headers={"X-Forwarded-For": "192.0.2.99"}),
                timeout=2,
            ) as resp:
                assert resp.status == 200
                assert resp.headers["Cache-Control"] == "no-store"

            # Second browser GET fails with 404.
            with pytest.raises(HTTPError) as second_hit:
                opener.open(probe_url, timeout=2)
            assert second_hit.value.code == 404

            # GET /result/<status_key> reports observed with expected schema.
            with opener.open(result_url, timeout=2) as resp:
                assert resp.status == 200
                assert resp.headers["Cache-Control"] == "no-store"
                observed = json.loads(resp.read())
            assert observed["probe"] == probe.nonce
            assert observed["state"] == "observed"
            assert observed["source_ip"] == "127.0.0.1"
            assert observed["scope"] == "one_time_https_request"
            parsed_ts = datetime.fromisoformat(observed["observed_at"])
            assert parsed_ts.utcoffset().total_seconds() == 0
        finally:
            server.shutdown()
            thread.join()


def test_desktop_probe_expired_state(tmp_path):
    _pem, _key, tls, opener = _make_cert(tmp_path)
    probe = RouteProbe(0, require_claim=True)
    with _ProbeHTTPServer(("127.0.0.1", 0), tls, probe) as server:
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:
            result_url = f"https://localhost:{server.server_port}{probe.result_path}"
            with pytest.raises(HTTPError) as expired_claim:
                opener.open(Request(result_url, method="POST"), timeout=2)
            assert expired_claim.value.code == 409

            with opener.open(result_url, timeout=2) as resp:
                assert resp.status == 200
                assert resp.headers["Cache-Control"] == "no-store"
                assert json.loads(resp.read()) == {"probe": probe.nonce, "state": "expired"}
        finally:
            server.shutdown()
            thread.join()


def test_desktop_cli_prints_capability_ticket_and_exits_after_ttl(tmp_path):
    pem, key, _tls, opener = _make_cert(tmp_path)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]

    proc = subprocess.Popen(
        [
            sys.executable,
            "scripts/desktop_route_probe.py",
            "--desktop",
            "--origin", f"https://127.0.0.1:{port}",
            "--listen", "127.0.0.1",
            "--port", str(port),
            "--certificate", str(pem),
            "--key", str(key),
            "--ttl", "4",
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        ticket = proc.stdout.readline().strip()
        match = re.fullmatch(rf"https://127\.0\.0\.1:{port}/probe/([0-9a-f]{{48}})#([0-9a-f]{{48}})", ticket)
        assert match is not None
        nonce, status_key = match.groups()
        assert nonce != status_key

        with opener.open(Request(f"https://127.0.0.1:{port}/result/{status_key}", method="POST"), timeout=2) as resp:
            assert resp.status == 200
            assert json.loads(resp.read()) == {"probe": nonce, "state": "pending"}

        with opener.open(f"https://127.0.0.1:{port}/probe/{nonce}", timeout=2) as resp:
            assert resp.status == 200

        with opener.open(f"https://127.0.0.1:{port}/result/{status_key}", timeout=2) as resp:
            assert resp.status == 200
            data = json.loads(resp.read())
            assert data["probe"] == nonce
            assert data["state"] == "observed"

        stdout_rest, stderr_out = proc.communicate(timeout=12)
        assert proc.returncode == 0
        assert stdout_rest == ""
        assert stderr_out == ""
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
