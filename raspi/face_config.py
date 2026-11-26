"""Loads the shared `config/face.toml` calibration for the Pi executor."""

from __future__ import annotations

import hashlib
import tomllib
from dataclasses import dataclass
from pathlib import Path

from protocol import MOTOR_COUNT

DEFAULT_PATH = Path(__file__).resolve().parents[1] / "config" / "face.toml"


@dataclass(frozen=True)
class PiConfig:
    udp_port: int
    board_addresses: list[int]
    actuation_range: float
    watchdog_timeout_s: float
    # motor_map[motor_id] == (board index, PCA9685 channel), or None for a
    # retired motor (no board/channel in face.toml) that is never written.
    motor_map: list[tuple[int, int] | None]
    sha256: str


def load(path: Path) -> PiConfig:
    raw = path.read_bytes()
    data = tomllib.loads(raw.decode("utf-8"))
    actuation_range = float(data["actuation_range"])
    boards = list(data["board_addresses"])

    motors = sorted(data["motors"], key=lambda motor: motor["id"])
    if [motor["id"] for motor in motors] != list(range(MOTOR_COUNT)):
        raise ValueError(f"{path}: motors must have ids 0..{MOTOR_COUNT - 1} exactly once")

    motor_map = []
    for motor in motors:
        lower, upper = motor["limits"]
        if not 0 <= lower <= upper <= actuation_range:
            raise ValueError(
                f"{path}: motor {motor['id']} limits {motor['limits']} outside 0..{actuation_range}"
            )
        if "board" not in motor and "channel" not in motor:
            motor_map.append(None)
            continue
        if "board" not in motor or "channel" not in motor:
            raise ValueError(
                f"{path}: motor {motor['id']} needs both board and channel, or neither"
            )
        if not 0 <= motor["board"] < len(boards):
            raise ValueError(f"{path}: motor {motor['id']} board {motor['board']} not configured")
        motor_map.append((motor["board"], motor["channel"]))
    wired = [output for output in motor_map if output is not None]
    if len(set(wired)) != len(wired):
        raise ValueError(f"{path}: two motors share the same board channel")

    return PiConfig(
        udp_port=int(data["udp_port"]),
        board_addresses=boards,
        actuation_range=actuation_range,
        watchdog_timeout_s=float(data["watchdog_timeout_s"]),
        motor_map=motor_map,
        sha256=hashlib.sha256(raw).hexdigest(),
    )
