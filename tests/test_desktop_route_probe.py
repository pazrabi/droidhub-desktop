from concurrent.futures import ThreadPoolExecutor
import ssl
import subprocess
from threading import Thread
from urllib.error import HTTPError
from urllib.request import Request, urlopen

import pytest

from scripts.desktop_route_probe import RouteProbe, _ProbeHTTPServer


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
    pem = tmp_path / "probe.pem"
    key = tmp_path / "probe.key"
    try:
        subprocess.run(
            [
                "openssl", "req", "-new", "-x509", "-nodes", "-newkey", "rsa:2048",
                "-keyout", str(key), "-out", str(pem), "-days", "1", "-subj", "/CN=localhost",
            ],
            check=True, capture_output=True, timeout=10,
        )
    except FileNotFoundError:
        pytest.skip("openssl нужен для временного сертификата теста")
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(pem, key)
    client = ssl.create_default_context(cafile=str(pem))
    probe = RouteProbe(4)
    with _ProbeHTTPServer(("127.0.0.1", 0), tls, probe) as server:
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:
            url = f"https://localhost:{server.server_port}{probe.path}"
            with urlopen(
                Request(url, headers={"X-Forwarded-For": "192.0.2.99"}),
                context=client, timeout=2,
            ) as response:
                assert response.status == 200
            assert probe.wait().source_ip == "127.0.0.1"
            with pytest.raises(HTTPError) as rejected:
                urlopen(url, context=client, timeout=2)
            assert rejected.value.code == 404
        finally:
            server.shutdown()
            thread.join()
