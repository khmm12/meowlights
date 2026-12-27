"""Server transport and configuration. Run only inside an isolated network namespace."""

import http.client
import json
import os
import socket
import subprocess as sp
import sys
import tempfile
from contextlib import closing
from pathlib import Path

from follow import CLI, LOOPBACK, wait_for


def run(root):
    os.environ["HOME"] = str(root)
    os.environ["MEOWLIGHTS_DATA_DIR"] = str(root / "data")
    cli = CLI(Path(sys.argv[1]).resolve(), root)
    with socket.socket() as sock:
        sock.bind((LOOPBACK, 0))
        port = sock.getsockname()[1]
    local = f"{LOOPBACK}:{port}"
    bind = f"0.0.0.0:{port}"
    path = root / "meowlights.yaml"

    def config(address, metrics):
        path.write_text(f'''version: 1
server:
  listen: "{address}"
  metrics: {metrics}
devices: {{}}
''')

    # No implicit, stale IP allowlist. Reject maps rather than silently ignoring them.
    config(f"192.0.2.1:{port}", "true")
    cli.run("config", "check", "--config", path)
    for value in ("{enabled: true}", "{peer: 127.0.0.1}", '"true"'):
        config(bind, value)
        cli.run("config", "check", "--config", path, bad=True)
    config(bind, "true")
    cli.admin("init", "--listen", local, "--endpoint", bind, bad=True)
    cli.admin("init", "--listen", local, "--endpoint", local)
    assert not (cli.state / "key.der").exists()
    with cli.server("--config", path):
        assert cli.admin("health")["ok"]
        assert cli.remote("status")["role"] == "operator"
        profile = json.loads(cli.profile.read_bytes())
        assert profile["endpoint"] == {"listen": local, "certificate": None}
        for host in (LOOPBACK, "127.0.0.2"):
            with closing(http.client.HTTPConnection(host, port, timeout=4)) as conn:
                conn.request("GET", "/metrics")
                res = conn.getresponse()
                assert res.status == 200 and b"meowlights_snapshot" in res.read()
                conn.request("POST", "/v1/status", b"{}")
                assert conn.getresponse().status == 401
        del profile["endpoint"]["certificate"]
        bad = root / "bad"
        bad.write_text(json.dumps(profile))
        cli.run("remote", "--profile", bad, "status", bad=True)
        cli.admin("revoke", profile["id"])
        cli.remote("status", bad=True)
    print("PASS HTTP wildcard YAML override, metrics, role, revocation and strict profiles")

    # The wildcard is never used in an invitation. Defaults use the installation root.
    directory = root / "data/state"
    with sp.Popen([cli.exe, "server", "run", "--config", path], stderr=sp.PIPE) as proc:
        try:
            wait_for(
                "automatic initialization", lambda: (directory / "endpoint.json").exists()
            )
            wait_for(
                "default server",
                lambda: sp.run(
                    [cli.exe, "server", "health"], capture_output=True, timeout=4
                ).returncode
                == 0,
            )
        finally:
            proc.terminate()
            proc.wait(timeout=5)
        assert proc.returncode == 0, proc.stderr.read()
    assert {p.name for p in (root / "data").iterdir()} == {"state"}
    e = json.loads((directory / "endpoint.json").read_bytes())
    assert e["listen"] == local and e["certificate"] is None
    alt = root / "tls"
    cli.run("server", "init", "--state", alt, "--listen", bind, "--endpoint", local, "--tls")
    cli.state = alt
    cli.profile = root / "tls.profile"
    (root / "operator.invite").unlink()
    with cli.server():
        assert cli.admin("health")["ok"]
        assert cli.remote("status")["role"] == "operator"
        assert json.loads(cli.profile.read_bytes())["endpoint"]["certificate"]
        with socket.create_connection(("127.0.0.2", port), timeout=3):
            pass
    # Missing private key must not downgrade an existing TLS installation to HTTP.
    (alt / "key.der").unlink()
    result = sp.run(
        [cli.exe, "server", "run", "--state", alt], capture_output=True, timeout=5
    )
    assert result.returncode != 0 and b"listening" not in result.stderr
    print("PASS single root, concrete invitation and pinned TLS on wildcard, no fallback")


if __name__ == "__main__":
    if {name for _, name in socket.if_nameindex()} != {"lo"}:
        sys.exit("Run transport.py in a loopback-only network namespace")
    with tempfile.TemporaryDirectory() as tmp:
        run(Path(tmp))
