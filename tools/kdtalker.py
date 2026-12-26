"""Extract a KDTalker portrait clip and optionally retarget a measured facial sweep."""

import argparse
import json
import time
from pathlib import Path

import cv2
import numpy as np
from analyze_session import MIN_NEUTRALS, SIGMAS, load, responses

from bionic_face_client import FaceClient, FaceClientError
from facemesh import DEFAULT_MODEL, LandmarkExtractor
from sampling import FOLLOWERS, Sampler


def extract(video: Path, model: Path) -> list[dict]:
    if not video.is_file():
        raise ValueError(f"video not found: {video}")
    cap = cv2.VideoCapture(str(video))
    try:
        fps = cap.get(cv2.CAP_PROP_FPS)
        if not cap.isOpened() or not np.isfinite(fps) or fps <= 0:
            raise ValueError("cannot read video or frame rate")
        count = int(cap.get(cv2.CAP_PROP_FRAME_COUNT))
        frames = []
        with LandmarkExtractor(model, full=True) as extractor:
            while True:
                ok, image = cap.read()
                if not ok:
                    break
                reading = extractor.read(image)
                frames.append(
                    {
                        "time_s": len(frames) / fps,
                        "blendshapes": reading.blendshapes if reading else None,
                        "head_transform": reading.head_transform.tolist() if reading else None,
                    }
                )
        if not frames or (count > 0 and len(frames) != count):
            raise ValueError(f"incomplete video: decoded {len(frames)} of {count} frames")
        return frames
    finally:
        cap.release()


def retarget(frames: list[dict], session: Path, reference: int, gain: float) -> str:
    manifest = json.loads((session / "manifest.json").read_text())
    if (
        manifest["subject"] != "robot"
        or manifest["camera_locked"] is not True
        or manifest["plan"]["kind"] != "sweep"
    ):
        raise ValueError("mapping requires a locked-camera robot sweep")
    if not 0 <= reference < len(frames) or any(f["blendshapes"] is None for f in frames):
        raise ValueError("check reference index and face detection on every video frame")
    samples, names, _ = load(session)
    neutral = np.array([f.blendshapes for f in samples if f.raw["kind"] == "neutral"])
    if any(
        f.raw["subject"] != "robot"
        or f.raw["camera_locked"] is not True
        or f.raw["session"] != manifest["session"]
        for f in samples
    ):
        raise ValueError("samples do not match the locked robot session")
    if len(neutral) < MIN_NEUTRALS:
        raise ValueError("need at least five usable robot neutral frames")
    noise = np.abs(np.diff(neutral, axis=0))
    threshold = noise.mean(axis=0) + SIGMAS * noise.std(axis=0)
    measured = responses(samples)
    if not measured:
        raise ValueError("no usable facial sweep pairs")
    matrix = np.array([r.blendshapes for r in measured])
    matrix[np.abs(matrix) <= threshold] = 0
    if not np.isfinite(matrix).all() or not matrix.any():
        raise ValueError("no finite facial responses above neutral noise")
    channels = sorted({r.channel for r, row in zip(measured, matrix, strict=True) if row.any()})
    scores = np.array(
        [[frame["blendshapes"][key] for key in names] for frame in frames], dtype=float
    )
    if not np.isfinite(scores).all() or any(
        r.channel in FOLLOWERS
        or r.channel not in manifest["sampled_channels"].values()
        or not 0 < abs(r.level) <= 1
        for r in measured
    ):
        raise ValueError("invalid scores or sweep levels")
    # Fit inside the convex hull of measured responses and neutral. Each update
    # moves toward one measured pose by the least-squares line-search fraction.
    for frame, delta in zip(frames, scores - scores[reference], strict=True):
        prediction = np.zeros_like(delta)
        targets = dict.fromkeys(channels, 0.0)
        for _ in range(24):
            residual = delta - prediction
            index = int(np.argmax(matrix @ residual))
            use_neutral = matrix[index] @ residual <= 0
            direction = -prediction if use_neutral else matrix[index] - prediction
            improvement = direction @ residual
            if improvement <= 1e-10:
                break
            step = min(1.0, float(improvement / (direction @ direction)))
            prediction += step * direction
            for name in targets:
                targets[name] *= 1 - step
            if not use_neutral:
                pose = measured[index]
                targets[pose.channel] += step * pose.level * gain
        frame["independent_normalized"] = targets
    return manifest["config_sha256"]


def play(frames: list[dict], calibration: str, url: str) -> None:
    with FaceClient(url, client_id="kdtalker") as face:
        welcome = face.welcome
        if not welcome or welcome.config_sha256 != calibration:
            raise ValueError("robot sweep and host calibrations differ")
        sampler = Sampler(welcome.channels, list(frames[0]["independent_normalized"]))
        commands = []
        for frame in frames:
            values = frame["independent_normalized"]
            for name, value in values.items():
                low, high = sampler.reach(name)
                if not low - 0.00005 <= value <= high + 0.00005:
                    raise ValueError(f"{name}: target outside coupled reach")
            pose = sampler.pose(values)
            commands.append(
                {c.name: c.applied_from_normalized(pose[c.name]) for c in sampler.driven}
            )
        rest = {c.name: c.neutral_applied for c in sampler.driven}
        interval = frames[1]["time_s"] if len(frames) > 1 else 0.04
        if not 0 < interval < welcome.algorithm_timeout_ms / 1000:
            raise ValueError("frame interval exceeds host timeout")
        start = time.monotonic()
        for frame, command in zip(frames, commands, strict=True):
            deadline = start + frame["time_s"]
            time.sleep(max(0, deadline - time.monotonic()))
            if time.monotonic() - deadline > 0.1:
                raise ValueError("playback timing outside tolerance; stopping")
            face.send_angles(command)
        time.sleep(max(0, start + frames[-1]["time_s"] + interval - time.monotonic()))
        face.send_angles(rest)
        time.sleep(min(0.1, welcome.algorithm_timeout_ms / 2000))
        face.release()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("video", type=Path)
    parser.add_argument("--out", type=Path, required=True, help="new JSONL file")
    parser.add_argument("--model", type=Path, default=DEFAULT_MODEL)
    parser.add_argument("--sweep", type=Path, help="locked robot facial sweep directory")
    parser.add_argument("--reference", type=int, default=0, help="neutral video frame, zero-based")
    parser.add_argument("--gain", type=float, default=0.25, help="fraction of fitted travel, (0,1]")
    parser.add_argument(
        "--send", action="store_true", help="play on the connected host after export"
    )
    parser.add_argument("--url", default="ws://127.0.0.1:7000")
    args = parser.parse_args()
    if args.send and not args.sweep:
        parser.error("--send requires --sweep")
    if not 0 < args.gain <= 1:
        parser.error("gain must be in (0, 1]")
    try:
        frames = extract(args.video, args.model)
        missing = sum(frame["blendshapes"] is None for frame in frames)
        print(f"Decoded {len(frames)} frames, {missing} without a face")
        calibration = None
        if args.sweep:
            calibration = retarget(frames, args.sweep, args.reference, args.gain)
        with args.out.open("x", encoding="utf-8") as output:
            for frame in frames:
                if calibration:
                    frame["config_sha256"] = calibration
                output.write(json.dumps(frame, allow_nan=False) + "\n")
        print(f"Exported {args.out}")
        if args.send:
            play(frames, calibration, args.url)
    except (OSError, ValueError, KeyError, FaceClientError, cv2.error) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
