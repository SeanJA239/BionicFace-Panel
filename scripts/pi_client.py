"""Minimal client for manually poking the Pi executor without the desktop app."""

from __future__ import annotations

import json
import socket
import time


def open_session(host: str, port: int = 6000) -> socket.socket:
    """Claim the Pi session; frames must then be sent from the returned socket."""
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.settimeout(1.0)
    sock.sendto(b'{"type": "hello"}', (host, port))
    reply = json.loads(sock.recv(1024))
    if not reply["accepted"]:
        raise RuntimeError(f"{host}:{port} is being driven by another host")
    print(f"session claimed, Pi config sha256 {reply['configHash'][:12]}")
    return sock


def send_frame(sock: socket.socket, host: str, angles: list[float], port: int = 6000) -> None:
    payload = {
        "type": "frame",
        "frameId": 0,
        "timestampNs": time.time_ns(),
        "timestampRfc3339": "",
        "source": "manual-script",
        "angles": angles,
    }
    sock.sendto(json.dumps(payload).encode(), (host, port))
