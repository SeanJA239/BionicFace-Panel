"""Drives one motor with a slow sine wave at 30 Hz, then releases it.

BIONIC_FACE_TOKEN=<token> python clients/python/examples/sine.py --motor eye_left_upper
"""

from __future__ import annotations

import argparse
import math
import time

from bionic_face_client import FaceClient


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--url", default="ws://127.0.0.1:7000")
    parser.add_argument("--motor", required=True, help="motor name from face.toml")
    parser.add_argument("--amplitude", type=float, default=0.3)
    parser.add_argument("--seconds", type=float, default=10.0)
    args = parser.parse_args()

    with FaceClient(args.url, client_id="sine-example") as face:
        start = time.monotonic()
        try:
            while (elapsed := time.monotonic() - start) < args.seconds:
                value = args.amplitude * math.sin(2 * math.pi * 0.5 * elapsed)
                face.send_targets({args.motor: value})
                time.sleep(1 / 30)
        finally:
            face.release()


if __name__ == "__main__":
    main()
