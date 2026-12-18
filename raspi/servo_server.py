from __future__ import annotations

import argparse
import json
import logging
import os
import signal
import socket
import time
from pathlib import Path
from types import SimpleNamespace
from typing import TYPE_CHECKING, Any

import face_config
from face_config import PiConfig
from protocol import Bye, Frame, Hello, Session, Status, Watchdog, parse_message, welcome

if TYPE_CHECKING:
    from adafruit_servokit import ServoKit

logging.basicConfig(level=logging.INFO, format="%(asctime)s [%(levelname)s] %(message)s")
LOGGER = logging.getLogger("udp-servo-executor")


def dry_run_kits(config: PiConfig) -> dict[int, Any]:
    """Stand-ins that accept angles and drive nothing."""
    return {
        index: SimpleNamespace(servo=[SimpleNamespace(angle=None) for _ in range(16)])
        for index in range(len(config.board_addresses))
    }


def build_kits(config: PiConfig) -> dict[int, ServoKit]:
    # Imported here so --dry-run works without the PCA9685 driver.
    from adafruit_servokit import ServoKit

    kits = {
        index: ServoKit(channels=16, address=address, frequency=50)
        for index, address in enumerate(config.board_addresses)
    }
    for board, channel in wired(config):
        kits[board].servo[channel].actuation_range = config.actuation_range
    return kits


def wired(config: PiConfig) -> list[tuple[int, int]]:
    return [output for output in config.motor_map if output is not None]


def apply_angles(
    kits: dict[int, ServoKit], config: PiConfig, angles: list[float], previous: list[float] | None
) -> None:
    # Validate the entire frame before the first I2C write.
    for index, (angle, (low, high)) in enumerate(zip(angles, config.limits, strict=True)):
        if config.motor_map[index] is not None and not low <= angle <= high:
            raise ValueError(f"motor {index} angle {angle} outside {low}..{high}")
    for index, output in enumerate(config.motor_map):
        if output is not None and (previous is None or angles[index] != previous[index]):
            board, channel = output
            kits[board].servo[channel].angle = angles[index]


def release_all(kits: dict[int, ServoKit], config: PiConfig) -> None:
    """Stop PWM output so servos go limp instead of holding a stale pose."""
    for board, channel in wired(config):
        kits[board].servo[channel].angle = None


def main() -> None:
    parser = argparse.ArgumentParser(description="UDP servo executor")
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="run the full protocol without hardware or the PCA9685 driver",
    )
    args = parser.parse_args()
    config_path = Path(os.environ.get("BIONIC_FACE_CONFIG", face_config.DEFAULT_PATH)).resolve()
    config = face_config.load(config_path)
    if args.dry_run:
        LOGGER.warning("DRY RUN: no servo is driven")
    kits = dry_run_kits(config) if args.dry_run else build_kits(config)
    session = Session(config.watchdog_timeout_s)
    watchdog = Watchdog(config.watchdog_timeout_s)

    server = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    server.bind(("0.0.0.0", config.udp_port))
    server.settimeout(0.05)
    LOGGER.info(
        "UDP executor listening on 0.0.0.0:%s (config %s sha256 %s, watchdog %.2fs)",
        config.udp_port,
        config_path,
        config.sha256[:12],
        config.watchdog_timeout_s,
    )

    stop = False

    def request_stop(signum: int, _frame: Any) -> None:
        nonlocal stop
        LOGGER.info("Received signal %s, shutting down", signum)
        stop = True

    signal.signal(signal.SIGINT, request_stop)
    signal.signal(signal.SIGTERM, request_stop)

    rejected_hosts: set[tuple[str, int]] = set()
    applied_frames = 0
    previous = None
    try:
        while not stop:
            try:
                packet, addr = server.recvfrom(65535)
            except TimeoutError:
                packet = None

            now = time.monotonic()
            if packet is not None:
                try:
                    message = parse_message(packet)
                except ValueError as exc:
                    LOGGER.warning("Skipping invalid packet from %s: %s", addr, exc)
                    message = None

                if isinstance(message, Status):
                    status = {
                        "type": "status",
                        "configHash": config.sha256,
                        "dryRun": args.dry_run,
                        "busy": session.active(now),
                        "appliedFrames": applied_frames,
                    }
                    server.sendto(json.dumps(status).encode(), addr)
                elif isinstance(message, Hello):
                    accepted = session.hello(addr, now)
                    server.sendto(welcome(accepted, config.sha256), addr)
                    if accepted:
                        rejected_hosts.discard(addr)
                        LOGGER.info("Host %s claimed the session", addr)
                    else:
                        LOGGER.warning("Refused %s: session held by %s", addr, session.owner)
                elif isinstance(message, Bye):
                    if session.release(addr):
                        LOGGER.info("Host %s ended the session, releasing all servos", addr)
                        watchdog.disarm()
                        release_all(kits, config)
                        previous = None
                elif isinstance(message, Frame):
                    if session.accepts_frame(addr, now):
                        try:
                            apply_angles(kits, config, message.angles, previous)
                        except ValueError as exc:
                            previous = None
                            LOGGER.warning("Skipping frame: %s", exc)
                        else:
                            previous = message.angles
                            applied_frames += 1
                            watchdog.feed(now)
                    elif addr not in rejected_hosts:
                        rejected_hosts.add(addr)
                        LOGGER.warning("Ignoring frames from %s: send hello first", addr)

            if watchdog.check(now):
                LOGGER.warning(
                    "No valid frame for %.2fs, releasing all servos", config.watchdog_timeout_s
                )
                release_all(kits, config)
                previous = None
    finally:
        release_all(kits, config)
        server.close()


if __name__ == "__main__":
    main()
