"""Check transitive runtime boundaries, not a frozen list of direct dependencies."""

import subprocess


def dependencies(member):
    tree = subprocess.check_output(
        [
            "cargo",
            "tree",
            "--locked",
            "-p",
            f"meowlights-{member}",
            "-e",
            "normal",
            "--prefix",
            "none",
        ],
        text=True,
    )
    return {line.split()[0] for line in tree.splitlines() if line.strip()}


server = {"meowlights-server", "axum", "axum-server", "mdns-sd"}
client = {"meowlights-client", "meowlights-mcp"}
driver = {"meowlights-twinkly"}
yaml = {"meowlights-config", "oneyaml"}
network = server | client | driver | {"ureq", "tokio"}

for member, forbidden in {
    "protocol": network
    | yaml
    | {"meowlights-studio", "meowlights-player", "meowlights-core"},
    "studio": network | yaml,
    "config": network,
    "client": server | driver | yaml | {"meowlights-mcp"},
    "mcp": server | driver | yaml,
    "server": client,
}.items():
    if unexpected := dependencies(member) & forbidden:
        raise SystemExit(f"meowlights-{member} unexpectedly depends on {sorted(unexpected)}")
