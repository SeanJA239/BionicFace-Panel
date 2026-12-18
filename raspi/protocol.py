"""UDP message parsing, host session and link watchdog for the servo executor.

PC -> Pi:  {"type": "status"} (read-only, never acquires a session)
           {"type": "hello"}
           {"type": "frame", "frameId": ..., "angles": [33 numbers], ...}
           {"type": "bye"}  (ends the session; the watchdog covers a lost bye)
Pi -> PC:  {"type": "welcome", "accepted": bool, "configHash": "<sha256 of face.toml>"}
"""

from __future__ import annotations

import json
import math
from dataclasses import dataclass

MOTOR_COUNT = 33

Address = tuple[str, int]


@dataclass(frozen=True)
class Status:
    pass


@dataclass(frozen=True)
class Hello:
    pass


@dataclass(frozen=True)
class Bye:
    pass


@dataclass(frozen=True)
class Frame:
    angles: list[float]


def parse_message(packet: bytes) -> Status | Hello | Bye | Frame:
    """Parse one datagram, or raise ValueError."""
    payload = json.loads(packet)
    if not isinstance(payload, dict):
        raise ValueError("message must be a JSON object")
    kind = payload.get("type")
    if kind == "status":
        return Status()
    if kind == "hello":
        return Hello()
    if kind == "bye":
        return Bye()
    if kind != "frame":
        raise ValueError(f"unknown message type {kind!r}")

    angles = payload.get("angles")
    if not isinstance(angles, list) or len(angles) != MOTOR_COUNT:
        raise ValueError(f"angles must be a list of {MOTOR_COUNT} numbers")
    if not all(
        isinstance(a, (int, float)) and not isinstance(a, bool) and math.isfinite(a) for a in angles
    ):
        raise ValueError("angles must be finite numbers")
    return Frame([float(a) for a in angles])


def welcome(accepted: bool, config_hash: str) -> bytes:
    return json.dumps({"type": "welcome", "accepted": accepted, "configHash": config_hash}).encode()


class Session:
    """Tracks the single host allowed to drive the servos.

    A host claims the session with a hello. The claim is refused while another
    host has sent a hello or a frame within `timeout` seconds.
    """

    def __init__(self, timeout: float) -> None:
        self.timeout = timeout
        self.owner: Address | None = None
        self._last_seen = 0.0

    def active(self, now: float) -> bool:
        return self.owner is not None and now - self._last_seen <= self.timeout

    def hello(self, addr: Address, now: float) -> bool:
        if self.active(now) and addr != self.owner:
            return False
        self.owner = addr
        self._last_seen = now
        return True

    def release(self, addr: Address) -> bool:
        """End the session if `addr` holds it."""
        if addr != self.owner:
            return False
        self.owner = None
        return True

    def accepts_frame(self, addr: Address, now: float) -> bool:
        if addr != self.owner:
            return False
        self._last_seen = now
        return True


class Watchdog:
    """Trips once when no frame has been fed for longer than `timeout` seconds.

    It stays disarmed until the first frame, and re-arms on the next feed.
    """

    def __init__(self, timeout: float) -> None:
        self.timeout = timeout
        self._last_feed: float | None = None

    def feed(self, now: float) -> None:
        self._last_feed = now

    def disarm(self) -> None:
        self._last_feed = None

    def check(self, now: float) -> bool:
        if self._last_feed is not None and now - self._last_feed > self.timeout:
            self._last_feed = None
            return True
        return False
