"""Exercise a private local dry-run executor and face-ctl without a camera or robot."""

import json
import os
import re
import signal
import socket
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path

from websockets.sync.client import connect

ROOT = Path(__file__).resolve().parents[1]


@contextmanager
def running(command, output, ready, **kwargs):
    with output.open("w") as log, subprocess.Popen(command, cwd=ROOT, stdout=log, **kwargs) as proc:
        try:
            deadline = time.monotonic() + 10
            while proc.poll() is None and time.monotonic() < deadline:
                if match := re.search(ready, output.read_text()):
                    yield match
                    return
                time.sleep(0.05)
            details = re.sub(r"token: \S+", "token: [hidden]", output.read_text())
            raise SystemExit(f"{command[0]} failed to start. Check port availability.\n{details}")
        finally:
            if proc.poll() is None:
                proc.send_signal(signal.SIGINT)
                try:
                    proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    raise SystemExit(f"{command[0]} did not stop cleanly") from None


def check(tmp: Path) -> None:
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    config = tmp / "face.toml"
    original = (ROOT / "config/face.toml").read_text()
    text, count = re.subn(r"(?m)^udp_port\s*=\s*\d+", f"udp_port = {port}", original)
    if count != 1:
        raise SystemExit("expected one udp_port in config/face.toml")
    config.write_text(text)
    address = ("127.0.0.1", port)
    with running(
        [sys.executable, "raspi/servo_server.py", "--dry-run"],
        tmp / "executor.log",
        r"UDP executor listening",
        stderr=subprocess.STDOUT,
        env={**os.environ, "BIONIC_FACE_CONFIG": str(config)},
    ):
        ping = [
            sys.executable,
            "scripts/ping_test.py",
            "--config",
            str(config),
            "--expect",
            "dry-run",
        ]
        subprocess.run(ping, cwd=ROOT, check=True)
        with running(
            [
                "target/debug/face-ctl",
                "--config",
                str(config),
                "--logs",
                str(tmp / "logs"),
                "--pi",
                f"127.0.0.1:{port}",
                "serve",
                "--listen",
                "127.0.0.1:0",
            ],
            tmp / "host.log",
            r"algorithm input: (\S+)\s+token: (\w+)",
        ) as match:
            url, token = match.groups()
            with connect(url, open_timeout=3, proxy=None) as ws:
                ws.send(
                    json.dumps(
                        {
                            "type": "hello",
                            "protocolVersion": 1,
                            "clientId": "stack-check",
                            "token": token,
                        }
                    )
                )
                welcome = json.loads(ws.recv(timeout=2))
                motor = next(
                    c
                    for c in welcome["channels"]
                    if c["enabled"] and c["minApplied"] < c["maxApplied"]
                )
                neutral = motor["neutralApplied"]
                limit = max(
                    (motor["minApplied"], motor["maxApplied"]), key=lambda a: abs(a - neutral)
                )
                target = neutral + max(-2.0, min(2.0, limit - neutral))
                ws.send(
                    json.dumps({"type": "angles", "sequence": 1, "values": {motor["name"]: target}})
                )
                if json.loads(ws.recv(timeout=2)) != {"type": "ack", "sequence": 1}:
                    raise SystemExit("angle command rejected")
                time.sleep(0.2)
                ws.send(json.dumps({"type": "release"}))
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
                sock.settimeout(2)
                sock.connect(address)
                sock.send(b'{"type":"status"}')
                status = json.loads(sock.recv(1024))
                if not status["busy"] or status["appliedFrames"] < 2:
                    raise SystemExit("dry-run executor did not apply a stream of frames")
        subprocess.run(ping, cwd=ROOT, check=True)
    frames = next((tmp / "logs").glob("*/frames.jsonl"))
    index = motor["id"]
    with frames.open() as log:
        if not any(
            row["owners"][index] == "algorithm" and abs(row["applied"][index] - target) < 0.001
            for row in map(json.loads, log)
        ):
            raise SystemExit("algorithm motion missing from host log")
    print("PASS: dry-run executor, calibration, angle command, motion log and disconnect")


if __name__ == "__main__":
    subprocess.run(["cargo", "build", "-p", "face-ctl", "--locked"], cwd=ROOT, check=True)
    with tempfile.TemporaryDirectory() as directory:
        check(Path(directory))
