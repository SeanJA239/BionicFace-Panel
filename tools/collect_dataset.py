"""Self-modelling dataset collection: motor targets in, landmarks out.

Sends normalized targets to the control host's algorithm input (the
panel's Algorithm input, or `face-ctl serve`), waits for the pose to actually
settle, then photographs the result and stores the landmarks,
blendshape scores and head transform alongside the command that produced them.

Two things this deliberately does not do. It never talks to the Pi or to any
servo directly -- targets go through the algorithm input, so face-control's
limits, offsets, arbitration and rate limiting stay the single authority. And it
does not sleep a fixed time per sample: it tails the host's session log
(frames.jsonl, written and flushed every 100 Hz tick) until the applied angles
reach the commanded pose, so a big move gets the time it needs and a small one
wastes none.

The algorithm source has the lowest priority. If someone drags a slider, applies
a pose or plays a sequence mid-run, the motors they take stop following the
collector; such samples cannot settle on the commanded pose and are recorded
with `settled: false` together with the per-motor owners from the log.

**During the no-hardware phase the two halves are decoupled**: commands go to
the control host while the images are of whatever the camera sees, typically a
stand-in that does not respond to them. Such samples are pipeline validation,
not trainable data, so every sample records `subject`; filter on it (or on
`session`) before training on anything.

Usage:
    BIONIC_FACE_TOKEN=<token> python tools/collect_dataset.py \\
        --samples 50 --subject human-standin --log-root logs
    BIONIC_FACE_TOKEN=<token> python tools/collect_dataset.py \\
        --plan sweep --amplitude 0.3 --subject robot

Every run interleaves neutral frames (`kind: neutral`), the reference for drift.
`--plan sweep` moves one channel at a time; analyze_session.py turns either kind
of session into tables. See sampling.py for what is sampled and why.
"""

from __future__ import annotations

import argparse
import contextlib
import json
import random
import sys
import threading
import time
from collections.abc import Callable
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

import cv2

from bionic_face_client import Channel, FaceClient, FaceClientError
from camera_capture import Camera, CameraError, CaptureConfig, Frame
from facemesh import DEFAULT_MODEL, FaceReading, LandmarkExtractor
from sampling import Sampler
from unlocked_camera import UnlockedCamera

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_OUT = REPO_ROOT / "dataset"
HOLD_HZ = 25.0
OWNER = "algorithm"
# OpenCV's V4L2 backend streams through 4 buffers; one more covers a frame in flight.
STALE_FRAMES = 5


class Preview:
    """Main-thread camera preview; overlays never touch the saved image."""

    title = "BionicFace collection"

    def __init__(self, camera: Camera | UnlockedCamera, extractor: LandmarkExtractor) -> None:
        self.camera = camera
        self.extractor = extractor
        self.status = "Ready - SPACE to start"
        cv2.namedWindow(self.title, cv2.WINDOW_NORMAL)
        cv2.resizeWindow(self.title, 800, 700)

    def show(self, frame: Frame, reading: FaceReading | None) -> int:
        image = frame.image.copy()
        if reading is not None:
            for x, y in reading.landmarks:
                cv2.circle(image, (round(float(x)), round(float(y))), 1, (80, 230, 110), -1)
        image = cv2.copyMakeBorder(image, 80, 0, 0, 0, cv2.BORDER_CONSTANT)
        face_status = "No face detected" if reading is None else "Face detected"
        for y, text in ((24, self.status), (52, f"{face_status} | Q / Esc: stop")):
            cv2.putText(
                image,
                text,
                (12, y),
                cv2.FONT_HERSHEY_SIMPLEX,
                0.55,
                (255, 255, 255),
                1,
                cv2.LINE_AA,
            )
        cv2.imshow(self.title, image)
        key = cv2.waitKey(1) & 0xFF
        if key in (27, ord("q")) or cv2.getWindowProperty(self.title, cv2.WND_PROP_VISIBLE) < 1:
            raise KeyboardInterrupt
        return key

    def update(self) -> int:
        frame = self.camera.grab()
        return self.show(frame, self.extractor.read(frame.image))

    def close(self) -> None:
        cv2.destroyWindow(self.title)


class TargetHold:
    """Re-sends the current snapshot so the algorithm source keeps its claims.

    One snapshot per sample would set the pose, but the host releases algorithm
    control after its timeout (500 ms by default), mid-capture. Holding at a
    steady rate keeps the claims for as long as the sample needs.
    """

    def __init__(self, client: FaceClient) -> None:
        self._client = client
        self._target: dict[str, float] | None = None
        self._error: Exception | None = None
        self._lock = threading.Lock()
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._run, daemon=True)

    def start(self) -> None:
        self._thread.start()

    def set(self, target: dict[str, float]) -> None:
        with self._lock:
            self._target = dict(target)
        self._client.send_targets(target)

    @property
    def running(self) -> bool:
        return self._thread.is_alive()

    def check(self) -> None:
        """Re-raises a failure from the background sender in the caller."""
        if self._error is not None:
            raise self._error

    def close(self) -> None:
        self._stop.set()
        if self.running:
            self._thread.join(timeout=2.0)

    def _run(self) -> None:
        while not self._stop.wait(1.0 / HOLD_HZ):
            with self._lock:
                target = self._target
            if target is None:
                continue
            try:
                self._client.send_targets(target)
            except FaceClientError as exc:
                self._error = exc
                return


def find_session(log_root: Path, config_sha256: str) -> Path:
    """The newest log session the host opened with the same calibration.

    Session ids are UTC timestamps, so name order is start order. Whether it is
    really the live session is checked separately: a connected host appends a
    frame every tick, so a stale directory shows up as a log that never grows.
    """
    candidates = []
    for meta in log_root.glob("*/session.json"):
        try:
            info = json.loads(meta.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            continue
        if info.get("configSha256") == config_sha256:
            candidates.append(meta.parent)
    if not candidates:
        raise CameraError(
            f"no log session under {log_root} uses config {config_sha256[:12]}. Point "
            f"--log-root at the host's log directory (face-ctl: its --logs, default "
            f"./logs; panel: the Log session path shown in the UI)."
        )
    return max(candidates, key=lambda path: path.name)


class FrameLogTail:
    """Follows the host's frames.jsonl to see what the pose actually did."""

    def __init__(self, path: Path) -> None:
        self._handle = path.open("r", encoding="utf-8")
        self._handle.seek(0, 2)
        self._partial = ""
        self.last: dict[str, Any] | None = None

    def close(self) -> None:
        self._handle.close()

    def drain(self) -> int:
        """Reads whatever is new; returns how many complete frames that was."""
        count = 0
        for chunk in self._handle:
            line = self._partial + chunk
            if not line.endswith("\n"):
                self._partial = line
                continue
            self._partial = ""
            if line.strip():
                self.last = json.loads(line)
                count += 1
        return count

    def wait_for_frames(self, timeout: float) -> bool:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self.drain():
                return True
            time.sleep(0.01)
        return False

    def reached(self, expected: dict[int, float], tolerance: float) -> bool:
        return self.last is not None and all(
            self.last["owners"][motor_id] == OWNER
            and abs(self.last["applied"][motor_id] - angle) <= tolerance
            for motor_id, angle in expected.items()
        )

    def wait_until_reached(
        self,
        expected: dict[int, float],
        tolerance: float,
        timeout: float,
        on_wait: Callable[[], object] | None = None,
    ) -> bool:
        """Waits until every commanded motor is owned by us and at its angle.

        Returns False on timeout, in which case the caller records the sample as
        unsettled rather than trusting the pose.
        """
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self.drain() and self.reached(expected, tolerance):
                return True
            if on_wait is not None:
                on_wait()
            time.sleep(0.005)
        return False


def fresh_frame(camera: Camera | UnlockedCamera) -> Frame:
    """A frame captured after this call, not one queued during the last pose.

    Between samples nobody reads the stream: the driver fills its buffers right
    after the previous grab and then drops new frames, so the next read returns
    the oldest one, from before the face moved.
    """
    for _ in range(STALE_FRAMES):
        camera.grab()
    return camera.grab()


@dataclass
class Session:
    """One collection run's identity and provenance."""

    session_id: str
    subject: str
    channels: list[Channel]
    config_sha256: str
    log_session: str
    motor_count: int
    plan: dict[str, Any]
    camera_locked: bool
    camera_fingerprint: dict[str, int] = field(default_factory=dict)
    negotiated: dict[str, Any] = field(default_factory=dict)

    def manifest(self) -> dict[str, Any]:
        return {
            "session": self.session_id,
            "subject": self.subject,
            "sampled_channels": {c.id: c.name for c in self.channels},
            "config_sha256": self.config_sha256,
            "log_session": self.log_session,
            "camera_locked": self.camera_locked,
            "camera_fingerprint": self.camera_fingerprint,
            "camera_format": self.negotiated,
            "motor_count": self.motor_count,
            "plan": self.plan,
        }


def collect(args: argparse.Namespace) -> int:
    config = CaptureConfig.load(args.config)
    # Always seed explicitly so the manifest can reproduce the plan.
    seed = args.seed if args.seed is not None else random.SystemRandom().randrange(2**32)
    session_id = datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ")
    out_dir = args.out / session_id

    with FaceClient(args.url, token=args.token, client_id="collect-dataset") as face:
        welcome = face.welcome
        assert welcome is not None
        by_name = {c.name: c for c in welcome.channels}
        sampler = Sampler(welcome.channels, args.channels.split(",") if args.channels else None)
        if args.plan == "sweep":
            plan = sampler.sweep_plan(args.amplitude, args.repeats)
        else:
            plan = sampler.random_plan(
                args.samples, args.amplitude, args.neutral_every, random.Random(seed)
            )

        log_dir = find_session(args.log_root, welcome.config_sha256)
        tail = FrameLogTail(log_dir / "frames.jsonl")
        if not tail.wait_for_frames(1.0):
            raise CameraError(
                f"{log_dir / 'frames.jsonl'} is not growing. Is the host still connected "
                f"to the Pi, and is --log-root its log directory?"
            )

        (out_dir / "images").mkdir(parents=True, exist_ok=False)
        hold = TargetHold(face)
        written = 0
        undetected = 0
        try:
            locked = args.unlocked_camera is None
            source = Camera(config) if locked else UnlockedCamera(args.unlocked_camera, config)
            with source as camera:
                session = Session(
                    session_id=session_id,
                    subject=args.subject,
                    channels=sampler.driven,
                    config_sha256=welcome.config_sha256,
                    log_session=log_dir.name,
                    motor_count=len(welcome.channels),
                    plan={
                        "kind": args.plan,
                        "amplitude": args.amplitude,
                        "seed": seed,
                        "independent": sampler.independent,
                        "followers": sampler.followers,
                    },
                    camera_locked=locked,
                    camera_fingerprint=camera.lock_params(),
                    negotiated=camera.negotiated_format(),
                )
                (out_dir / "manifest.json").write_text(
                    json.dumps(session.manifest(), indent=2) + "\n", encoding="utf-8"
                )
                print(f"session {session_id} -> {out_dir}")
                print(f"log session {log_dir}")
                print(f"driving {len(sampler.driven)} channels: {[c.name for c in sampler.driven]}")
                print(f"{args.plan} plan, {len(plan)} poses, amplitude {args.amplitude}")
                print(f"subject: {args.subject}\n")
                if not locked:
                    print("UNLOCKED CAMERA: pipeline test only, not training data\n")

                with (
                    LandmarkExtractor(args.model, full=True) as extractor,
                    (out_dir / "samples.jsonl").open("w", encoding="utf-8") as meta,
                    contextlib.ExitStack() as stack,
                ):
                    preview = None
                    if args.preview:
                        preview = Preview(camera, extractor)
                        stack.callback(preview.close)
                        while preview.update() != ord(" "):
                            pass
                    hold.start()
                    for index, step in enumerate(plan):
                        if preview is not None:
                            preview.status = f"Pose {index + 1}/{len(plan)} ({step.kind}) - moving"
                        target = step.target
                        hold.set(target)
                        expected = {
                            by_name[name].id: by_name[name].applied_from_normalized(value)
                            for name, value in target.items()
                        }
                        settled = tail.wait_until_reached(
                            expected,
                            args.settle_tolerance_deg,
                            args.settle_timeout_ms / 1000.0,
                            on_wait=None if preview is None else preview.update,
                        )
                        hold.check()
                        if preview is None:
                            time.sleep(args.extra_ms / 1000.0)
                        else:
                            deadline = time.monotonic() + args.extra_ms / 1000.0
                            while time.monotonic() < deadline:
                                preview.update()

                        frame = fresh_frame(camera)
                        hold.check()
                        if not tail.wait_for_frames(0.1):
                            raise CameraError(
                                "host log stalled during capture; check the connection"
                            )
                        settled = settled and tail.reached(expected, args.settle_tolerance_deg)
                        logged = tail.last or {}
                        reading = extractor.read(frame.image)
                        if reading is None:
                            undetected += 1

                        name = f"{index:05d}.jpg"
                        if not cv2.imwrite(
                            str(out_dir / "images" / name),
                            frame.image,
                            [cv2.IMWRITE_JPEG_QUALITY, args.jpeg_quality],
                        ):
                            raise CameraError(
                                f"failed to save {name}; check disk space and permissions"
                            )
                        normalized: list[float | None] = [None] * len(welcome.channels)
                        for channel_name, value in target.items():
                            normalized[by_name[channel_name].id] = value
                        record = {
                            "id": index,
                            "session": session_id,
                            "subject": args.subject,
                            "camera_locked": locked,
                            "kind": step.kind,
                            "channel": step.channel,
                            "level": step.level,
                            "timestamp_ns": time.time_ns(),
                            "grab_monotonic": frame.timestamp,
                            "target_normalized": normalized,
                            "log_frame_id": logged.get("frameId"),
                            "applied_angles": logged.get("applied"),
                            "owners": logged.get("owners"),
                            "settled": settled,
                            "landmark_count": 0 if reading is None else len(reading.landmarks),
                            "landmarks": None
                            if reading is None
                            else [
                                [round(float(x), 3), round(float(y), 3)]
                                for x, y in reading.landmarks
                            ],
                            "blendshapes": None
                            if reading is None
                            else {k: round(v, 6) for k, v in reading.blendshapes.items()},
                            "head_transform": None
                            if reading is None
                            else reading.head_transform.round(6).tolist(),
                            "image": f"images/{name}",
                        }
                        meta.write(json.dumps(record) + "\n")
                        meta.flush()
                        written += 1
                        if preview is not None:
                            state = "command reached" if settled else "command timeout"
                            preview.status = f"Saved {written}/{len(plan)} - {state}"
                            preview.show(frame, reading)
                        if not settled:
                            print(
                                f"  sample {index}: target unconfirmed at capture, recorded anyway"
                            )
                        if (index + 1) % 10 == 0:
                            print(f"  {index + 1}/{len(plan)} ({undetected} without a face)")
        finally:
            # Leave the face at rest, also after Ctrl+C: released motors keep their
            # last target, so releasing mid-pose would hold that pose.
            if hold.running:
                rest = sampler.neutral().target
                with contextlib.suppress(FaceClientError):
                    hold.set(rest)
                    tail.wait_until_reached(
                        {by_name[n].id: by_name[n].neutral_applied for n in rest},
                        args.settle_tolerance_deg,
                        args.settle_timeout_ms / 1000.0,
                    )
            hold.close()
            tail.close()
            # Best effort: the connection may be what failed. Closing it releases too.
            with contextlib.suppress(FaceClientError):
                face.release()

    print(f"\nwrote {written} samples to {out_dir}")
    if undetected:
        print(f"{undetected} had no detectable face -- all face readings are null on those")
    return 0


def positive(text: str) -> int:
    value = int(text)
    if value < 1:
        raise argparse.ArgumentTypeError("must be at least 1")
    return value


def amplitude(text: str) -> float:
    value = float(text)
    if not 0.0 < value <= 1.0:
        raise argparse.ArgumentTypeError("must be in (0, 1]")
    return value


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--plan", choices=["random", "sweep"], default="random")
    parser.add_argument("--samples", type=positive, default=50, help="random poses (random plan)")
    parser.add_argument("--repeats", type=positive, default=2, help="passes (sweep plan)")
    parser.add_argument(
        "--neutral-every",
        type=positive,
        default=20,
        help="random plan: photograph neutral after this many poses",
    )
    parser.add_argument(
        "--amplitude",
        type=amplitude,
        default=0.3,
        help="fraction of each channel's calibrated range to use, 0..1 (default 0.3; the "
        "migrated limits are unverified on hardware)",
    )
    parser.add_argument(
        "--subject",
        required=True,
        help=(
            "What the camera is actually looking at, e.g. 'robot' or "
            "'human-standin'. Recorded per sample: stand-in images do not respond "
            "to the commands, so those sessions are not trainable data."
        ),
    )
    parser.add_argument("--url", default="ws://127.0.0.1:7000", help="algorithm input URL")
    parser.add_argument(
        "--token", default=None, help="algorithm input token (default: $BIONIC_FACE_TOKEN)"
    )
    parser.add_argument(
        "--log-root",
        type=Path,
        default=REPO_ROOT / "logs",
        help=(
            "the host's session log root: face-ctl's --logs (default ./logs), or for "
            "the panel the parent of the Log session path shown in the UI"
        ),
    )
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument("--config", type=Path, default=REPO_ROOT / "tools" / "camera_params.json")
    parser.add_argument(
        "--unlocked-camera",
        type=int,
        default=None,
        metavar="INDEX",
        help="use OpenCV camera INDEX without locking parameters (macOS test mode); "
        "samples are marked camera_locked: false",
    )
    parser.add_argument("--model", type=Path, default=DEFAULT_MODEL)
    parser.add_argument(
        "--preview",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="show live landmarks; SPACE starts, Q/Esc stops (default on for unlocked cameras)",
    )
    parser.add_argument(
        "--channels",
        default=None,
        help="comma-separated independent motor names (default: all but neck)",
    )
    parser.add_argument("--seed", type=int, default=None)
    parser.add_argument(
        "--settle-tolerance-deg",
        type=float,
        default=0.5,
        help="how close the applied angles must get to the command to count as settled",
    )
    parser.add_argument("--settle-timeout-ms", type=float, default=4000.0)
    parser.add_argument("--extra-ms", type=float, default=300.0)
    parser.add_argument("--jpeg-quality", type=int, default=92)
    args = parser.parse_args(argv)
    if args.preview is None:
        args.preview = args.unlocked_camera is not None

    try:
        return collect(args)
    except KeyboardInterrupt:
        print(
            "interrupted; neutral return and release attempted if collection started",
            file=sys.stderr,
        )
        return 130
    except (CameraError, FaceClientError, OSError, ValueError, cv2.error) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
