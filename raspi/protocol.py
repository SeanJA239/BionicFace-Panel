"""UDP frame validation and link watchdog for the servo executor."""

from __future__ import annotations

import json
import math

MOTOR_COUNT = 32


def parse_angles(packet: bytes) -> list[float]:
    """Return the 32 angles of a control frame, or raise ValueError."""
    payload = json.loads(packet)
    if not isinstance(payload, dict):
        raise ValueError("frame must be a JSON object")
    angles = payload.get("angles")
    if not isinstance(angles, list) or len(angles) != MOTOR_COUNT:
        raise ValueError(f"angles must be a list of {MOTOR_COUNT} numbers")
    if not all(
        isinstance(a, (int, float)) and not isinstance(a, bool) and math.isfinite(a) for a in angles
    ):
        raise ValueError("angles must be finite numbers")
    return [float(a) for a in angles]


class Watchdog:
    """Trips once when no frame has been fed for longer than `timeout` seconds.

    It stays disarmed until the first frame, and re-arms on the next feed.
    """

    def __init__(self, timeout: float) -> None:
        self.timeout = timeout
        self._last_feed: float | None = None

    def feed(self, now: float) -> None:
        self._last_feed = now

    def check(self, now: float) -> bool:
        if self._last_feed is not None and now - self._last_feed > self.timeout:
            self._last_feed = None
            return True
        return False
