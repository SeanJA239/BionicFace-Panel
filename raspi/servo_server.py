from __future__ import annotations

import importlib.util
import logging
import os
import signal
import socket
import time
from pathlib import Path
from typing import Any

from adafruit_servokit import ServoKit
from protocol import Watchdog, parse_angles

logging.basicConfig(level=logging.INFO, format="%(asctime)s [%(levelname)s] %(message)s")
LOGGER = logging.getLogger("udp-servo-executor")

DEFAULT_CONFIG_PATH = Path(__file__).resolve().with_name("config.py")
DEFAULT_BOARD_ADDRESSES = [0x40, 0x41]
DEFAULT_UDP_PORT = 6000
DEFAULT_WATCHDOG_TIMEOUT_S = 0.5


def load_module(path: Path):
    spec = importlib.util.spec_from_file_location("raspi_config", path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"Unable to load config from {path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def build_kits(module) -> dict[int, ServoKit]:
    board_addresses = list(getattr(module, "BOARD_ADDRESSES", DEFAULT_BOARD_ADDRESSES))
    actuation_range = module.ACTUATION_RANGE
    motor_map = module.MOTOR_MAP

    for motor_id, (lower, upper) in module.MOTOR_LIMITS.items():
        if not 0 <= lower <= upper <= actuation_range:
            raise ValueError(
                f"motor {motor_id} limits ({lower}, {upper}) outside 0..{actuation_range}"
            )

    kits = {
        index: ServoKit(channels=16, address=address, frequency=50)
        for index, address in enumerate(board_addresses)
    }

    for board, channel in motor_map.values():
        kits[board].servo[channel].actuation_range = actuation_range

    return kits


def apply_angles(
    kits: dict[int, ServoKit], motor_map: dict[int, tuple[int, int]], angles: list[float]
) -> None:
    for motor_id, angle in enumerate(angles):
        board, channel = motor_map[motor_id]
        kits[board].servo[channel].angle = angle


def release_all(kits: dict[int, ServoKit], motor_map: dict[int, tuple[int, int]]) -> None:
    """Stop PWM output so servos go limp instead of holding a stale pose."""
    for board, channel in motor_map.values():
        kits[board].servo[channel].angle = None


def main() -> None:
    config_path = Path(os.environ.get("BIONIC_FACE_CONFIG", DEFAULT_CONFIG_PATH)).resolve()
    module = load_module(config_path)
    kits = build_kits(module)
    motor_map = module.MOTOR_MAP
    udp_port = int(getattr(module, "UDP_PORT", DEFAULT_UDP_PORT))
    watchdog = Watchdog(float(getattr(module, "WATCHDOG_TIMEOUT_S", DEFAULT_WATCHDOG_TIMEOUT_S)))

    server = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    server.bind(("0.0.0.0", udp_port))
    server.settimeout(0.05)
    LOGGER.info("UDP executor listening on 0.0.0.0:%s (watchdog %.2fs)", udp_port, watchdog.timeout)

    stop = False

    def request_stop(signum: int, _frame: Any) -> None:
        nonlocal stop
        LOGGER.info("Received signal %s, shutting down", signum)
        stop = True

    signal.signal(signal.SIGINT, request_stop)
    signal.signal(signal.SIGTERM, request_stop)

    try:
        while not stop:
            try:
                packet, _addr = server.recvfrom(65535)
            except socket.timeout:
                packet = None

            now = time.monotonic()
            if packet is not None:
                try:
                    apply_angles(kits, motor_map, parse_angles(packet))
                except ValueError as exc:
                    LOGGER.warning("Skipping invalid packet: %s", exc)
                else:
                    watchdog.feed(now)

            if watchdog.check(now):
                LOGGER.warning("No valid frame for %.2fs, releasing all servos", watchdog.timeout)
                release_all(kits, motor_map)
    finally:
        release_all(kits, motor_map)
        server.close()


if __name__ == "__main__":
    main()
