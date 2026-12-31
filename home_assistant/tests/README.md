# Offline Home Assistant acceptance tests

Run from the repository root on Linux with unprivileged user/network namespaces, iproute2, OpenSSL and Cargo. Cache the locked Rust dependencies, Python 3.14 and `homeassistant==2026.12.3` (uv) first. Both tests boot real Home Assistant Core with temporary storage, without the frontend or HA HTTP server. The isolated namespace has only loopback, including the multicast route for Core's shared resolver. Never use live state or credentials.

```sh
cargo build --offline --locked
export BIN=$(realpath "${CARGO_TARGET_DIR:-target}/debug/meowlights")
unshare -Urn sh -ec '
  /usr/sbin/ip link set lo up multicast on
  /usr/sbin/ip route add 224.0.0.0/4 dev lo
  uv run --offline --no-project --python 3.14 --with homeassistant==2026.12.3 \
    python -Bu home_assistant/tests/ha_core.py
  uv run --offline --no-project --python 3.14 --with homeassistant==2026.12.3 \
    python -Bu home_assistant/tests/ha_server.py "$BIN"
'
```

- `ha_core.py` stages `custom_components/meowlights` and uses an ephemeral HTTPS fixture. It checks certificate pinning before sending credentials, duplicate pairing, entity and device identity, reload and restart, restored preferences, light controls, cue service, partial and whole outages, rename, replacement and reauthentication. The injected outage and revoked grant deliberately generate Core errors. A failed write must not be replayed.
- `ha_server.py` starts the Rust binary with fresh TLS state and two emulated controllers. It tests control through real HA services and checks the resulting controller state and UDP traffic. The harness disables only Core's process-global Zeroconf singleton guard during resolver startup so that a second Core boot gets a fresh resolver.

For `ha_core.py`, `--self-check` exercises Core and the HTTPS fixture without a component. `--component PATH` selects another checkout of `custom_components/meowlights`. For an already running disposable TLS server in the **same namespace**, use `--invitation PATH --expect-lights N` instead. This mode consumes a fresh single-use `lights` invitation advertising `127.0.0.1:<port>` and tests registration, reload and restart without invoking control services.
