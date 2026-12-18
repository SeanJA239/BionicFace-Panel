"""Read executor status without claiming control or sending servo frames."""

import argparse
import hashlib
import json
import socket
import tomllib
from pathlib import Path


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host", nargs="?", default="127.0.0.1")
    parser.add_argument(
        "--config", type=Path, default=Path(__file__).resolve().parents[1] / "config/face.toml"
    )
    parser.add_argument("--expect", choices=["hardware", "dry-run"])
    args = parser.parse_args()
    try:
        raw = args.config.read_bytes()
        port = tomllib.loads(raw.decode())["udp_port"]
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
            sock.settimeout(2.0)
            sock.connect((args.host, port))
            sock.send(b'{"type":"status"}')
            reply = json.loads(sock.recv(1024))
    except (OSError, ValueError, KeyError) as exc:
        parser.error(f"{exc}. Check config, network and executor version (status required).")
    if (
        not isinstance(reply, dict)
        or reply.get("type") != "status"
        or not all(isinstance(reply.get(field), bool) for field in ("dryRun", "busy"))
    ):
        parser.error("invalid executor status; update both machines to the same version")
    mode = "dry-run" if reply["dryRun"] else "hardware"
    print(f"{args.host}:{port} mode={mode} busy={reply['busy']}")
    if reply.get("configHash") != hashlib.sha256(raw).hexdigest():
        parser.error("calibration mismatch: sync face.toml and restart the executor")
    if args.expect and mode != args.expect:
        parser.error(f"expected {args.expect}, got {mode}")
    if reply["busy"]:
        parser.error("another host owns the session; stop it before connecting")
    print("Calibration matches. No control session or motion requested.")


if __name__ == "__main__":
    main()
