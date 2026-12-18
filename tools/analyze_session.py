"""Turns a collected session into drift and channel-response tables.

Landmarks are first rigidly aligned (similarity transform on the nose bridge and
eye corners) to the first neutral frame, which removes head and camera motion,
then reduced to mean displacement per face region in per-mille of face width --
the unit noise_floor.py reports.

* Drift: every neutral frame against the first one.
* Neck sweeps use relative head rotations before facial alignment.
* Facial response (sweep sessions): every excursion against the neutral frame just
  before it. The noise threshold comes from the same session: mean + 3 sigma of
  the change between consecutive neutral frames. A channel that stays below it
  in every region and every blendshape is reported as having no visible effect.
* Similar pairs: channels whose strongest displacement fields have cosine > 0.95,
  i.e. candidates for redundancy.

Blendshapes come from a model trained on human faces; on this face they are a
proxy for action units, not a measurement of them.

Unsettled samples, samples without a face and samples marked bad in
dataset_browser.py are left out.

Usage:
    python tools/analyze_session.py dataset/20261202T140939Z
    -> analysis.md, response_regions.csv, response_blendshapes.csv in that directory
"""

from __future__ import annotations

import argparse
import csv
import json
import sys
from collections import defaultdict
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import cv2
import numpy as np

from facemesh import regions

# Nose bridge and the four eye corners: the points least moved by the servos.
STABLE_POINTS = [168, 6, 197, 195, 33, 133, 362, 263]
MIN_NEUTRALS = 5
SIGMAS = 3.0
SIMILAR = 0.95


@dataclass(frozen=True)
class Frame:
    raw: dict[str, Any]
    points: np.ndarray  # aligned, per-mille of face width
    blendshapes: np.ndarray


def align(points: np.ndarray, reference: np.ndarray) -> np.ndarray:
    """Similarity-aligns `points` to `reference` on the stable landmarks."""
    source, target = points[STABLE_POINTS], reference[STABLE_POINTS]
    source_mean, target_mean = source.mean(axis=0), target.mean(axis=0)
    a, b = source - source_mean, target - target_mean
    u, s, vt = np.linalg.svd(b.T @ a)
    sign = np.diag([1.0, np.sign(np.linalg.det(u @ vt))])
    rotation = u @ sign @ vt
    scale = np.trace(np.diag(s) @ sign) / (a**2).sum()
    return scale * (points - source_mean) @ rotation.T + target_mean


def load(session: Path) -> tuple[list[Frame], list[str], int]:
    """Usable frames in order, blendshape names, and how many were dropped."""
    bad_path = session / "bad_samples.txt"
    bad = set()
    if bad_path.exists():
        bad = {int(line.split()[0]) for line in bad_path.read_text().splitlines() if line.strip()}
    rows = [json.loads(line) for line in (session / "samples.jsonl").open(encoding="utf-8")]
    if any("kind" not in row for row in rows):
        raise SystemExit(f"{session} predates sample kinds; nothing to analyze")
    usable = [r for r in rows if r["settled"] and r["landmarks"] and r["id"] not in bad]
    first = next((r for r in usable if r["kind"] == "neutral"), None)
    if first is None:
        raise SystemExit("no usable neutral frame in this session")
    reference = np.asarray(first["landmarks"], dtype=float)
    oval = sorted(regions()["face_oval"])
    width = float(np.ptp(reference[oval, 0]))
    names = list(first["blendshapes"])
    frames = [
        Frame(
            row,
            align(np.asarray(row["landmarks"], dtype=float), reference) * 1000.0 / width,
            np.array([row["blendshapes"][n] for n in names]),
        )
        for row in usable
    ]
    return frames, names, len(rows) - len(usable)


def region_shift(a: Frame, b: Frame) -> dict[str, float]:
    distance = np.linalg.norm(b.points - a.points, axis=1)
    return {name: float(distance[sorted(index)].mean()) for name, index in regions().items()}


@dataclass(frozen=True)
class Response:
    channel: str
    level: float
    shift: dict[str, float]
    blendshapes: np.ndarray
    field: np.ndarray


def responses(frames: list[Frame]) -> list[Response]:
    """Mean response per (channel, level) against the preceding neutral frame."""
    grouped: dict[tuple[str, float], list[tuple[Frame, Frame]]] = defaultdict(list)
    # The preceding sample itself must be the neutral; if it was dropped the
    # excursion has no baseline and is dropped too.
    by_id = {frame.raw["id"]: frame for frame in frames}
    for frame in frames:
        before = by_id.get(frame.raw["id"] - 1)
        if (
            frame.raw["kind"] == "sweep"
            and not frame.raw["channel"].startswith("neck")
            and before
            and before.raw["kind"] == "neutral"
        ):
            grouped[frame.raw["channel"], frame.raw["level"]].append((before, frame))
    result = []
    for (channel, level), pairs in grouped.items():
        shifts = [region_shift(a, b) for a, b in pairs]
        result.append(
            Response(
                channel,
                level,
                {name: float(np.mean([s[name] for s in shifts])) for name in shifts[0]},
                np.mean([b.blendshapes - a.blendshapes for a, b in pairs], axis=0),
                np.mean([b.points - a.points for a, b in pairs], axis=0).ravel(),
            )
        )
    return result


def head_rotation(frame: Frame) -> np.ndarray | None:
    matrix = np.asarray(frame.raw.get("head_transform"), dtype=float)
    if matrix.shape != (4, 4) or not np.isfinite(matrix).all():
        return None
    rotation = matrix[:3, :3]
    if np.linalg.det(rotation) <= 0:
        return None
    u, _, vt = np.linalg.svd(rotation)
    return u @ vt


def neck_report(session: Path, frames: list[Frame]) -> list[str]:
    rotations = {f.raw["id"]: head_rotation(f) for f in frames}
    neutral = {f.raw["id"]: rotations[f.raw["id"]] for f in frames if f.raw["kind"] == "neutral"}
    groups = defaultdict(list)
    skipped = 0
    with (session / "neck_response.csv").open("w", newline="", encoding="utf-8") as handle:
        writer = csv.writer(handle)
        writer.writerow(
            [
                "sample",
                "channel",
                "level",
                "rx_deg",
                "ry_deg",
                "rz_deg",
                "turn_deg",
                "return_error_deg",
            ]
        )
        for frame in frames:
            row = frame.raw
            if row["kind"] != "sweep" or not row["channel"].startswith("neck"):
                continue
            index = row["id"]
            before, current, after = (
                neutral.get(index - 1),
                rotations[index],
                neutral.get(index + 1),
            )
            if before is None or current is None:
                skipped += 1
                continue
            vector = np.degrees(cv2.Rodrigues(current @ before.T)[0].ravel())
            turn = float(np.linalg.norm(vector))
            error = (
                None
                if after is None
                else float(np.degrees(np.linalg.norm(cv2.Rodrigues(after @ before.T)[0])))
            )
            key = row["channel"], row["level"]
            writer.writerow([index, *key, *vector, turn, error])
            groups[key].append((turn, error))
    lines = [
        "",
        "## Neck sweep (camera-relative rotation)",
        "",
        "Each move uses the preceding neutral. Return error compares the two adjacent neutrals. "
        "See neck_response.csv for signed rotation-vector components in camera axes. "
        "These estimates describe head motion, not servo angles.",
        "",
        f"Usable sweeps missing a baseline or valid head transform: {skipped}.",
        "",
        "| Channel | Level | Pairs | Mean turn (deg) | SD (deg) | Max return error (deg) |",
        "| --- | --- | --- | --- | --- | --- |",
    ]
    for (channel, level), pairs in groups.items():
        turns = [turn for turn, _ in pairs]
        errors = [error for _, error in pairs if error is not None]
        spread = f"{np.std(turns, ddof=1):.2f}" if len(turns) > 1 else "n/a"
        worst = f"{max(errors):.2f}" if errors else "n/a"
        lines.append(
            f"| {channel} | {level:+.4f} | {len(turns)} | {np.mean(turns):.2f} "
            f"| {spread} | {worst} |"
        )
    if not groups:
        lines.append("\nNo valid paired neck measurements.")
    return lines


def analyze(session: Path) -> str:
    frames, names, dropped = load(session)
    manifest = json.loads((session / "manifest.json").read_text(encoding="utf-8"))
    neutrals = [f for f in frames if f.raw["kind"] == "neutral"]
    lines = [
        f"# Session {manifest['session']}",
        "",
        f"- subject: {manifest['subject']}",
        f"- usable samples: {len(frames)}, dropped: {dropped}, neutral frames: {len(neutrals)}",
        "",
        "Displacements are per-mille of face width.",
        "",
        "## Neutral drift against the first neutral frame",
        "",
        "| sample | minutes | " + " | ".join(regions()) + " |",
        "| --- | --- |" + " --- |" * len(regions()),
    ]
    if manifest.get("subject") != "robot" or manifest.get("camera_locked") is not True:
        lines.insert(
            2, "> Pipeline test only. Do not infer robot response or train on these data.\n"
        )
    start = neutrals[0].raw["timestamp_ns"]
    # A sweep has hundreds of neutral frames; ten evenly spaced ones show the trend.
    picks = np.unique(np.linspace(0, len(neutrals) - 1, min(10, len(neutrals))).astype(int))
    for frame in (neutrals[i] for i in picks):
        shift = region_shift(neutrals[0], frame)
        minutes = (frame.raw["timestamp_ns"] - start) / 6e10
        cells = " | ".join(f"{v:.2f}" for v in shift.values())
        lines.append(f"| {frame.raw['id']} | {minutes:.1f} | {cells} |")

    if any(name.startswith("neck") for name in manifest.get("sampled_channels", {}).values()):
        if manifest["plan"]["kind"] == "sweep":
            lines += neck_report(session, frames)
        else:
            lines.append("\nUse a separate neck sweep to measure response to neck motion.")
    found = responses(frames)
    if found:
        if len(neutrals) < MIN_NEUTRALS:
            raise SystemExit(f"need {MIN_NEUTRALS} neutral frames, have {len(neutrals)}")
        lines += response_report(session, found, neutrals, names)
    return "\n".join(lines) + "\n"


def response_report(
    session: Path, found: list[Response], neutrals: list[Frame], names: list[str]
) -> list[str]:
    pairs = list(zip(neutrals, neutrals[1:], strict=False))
    noise = [region_shift(a, b) for a, b in pairs]
    limit = {
        name: float(np.mean([n[name] for n in noise]) + SIGMAS * np.std([n[name] for n in noise]))
        for name in regions()
    }
    blend_noise = np.abs([b.blendshapes - a.blendshapes for a, b in pairs])
    blend_limit = blend_noise.mean(axis=0) + SIGMAS * blend_noise.std(axis=0)

    with (session / "response_regions.csv").open("w", newline="", encoding="utf-8") as handle:
        writer = csv.writer(handle)
        writer.writerow(["channel", "level", *regions()])
        writer.writerow(["threshold", "", *(f"{limit[n]:.4f}" for n in regions())])
        for r in found:
            writer.writerow([r.channel, r.level, *(f"{r.shift[n]:.4f}" for n in regions())])
    with (session / "response_blendshapes.csv").open("w", newline="", encoding="utf-8") as handle:
        writer = csv.writer(handle)
        writer.writerow(["channel", "level", *names])
        writer.writerow(["threshold", "", *(f"{v:.4f}" for v in blend_limit)])
        for r in found:
            writer.writerow([r.channel, r.level, *(f"{v:.4f}" for v in r.blendshapes)])

    lines = [
        "",
        "## Channel response",
        "",
        "Regions and blendshapes above the session's own noise threshold, at the largest "
        "excursion each way.",
        "",
        "| channel | level | regions | blendshapes |",
        "| --- | --- | --- | --- |",
    ]
    strongest: dict[str, Response] = {}
    silent = []
    for channel in dict.fromkeys(r.channel for r in found):
        own = [r for r in found if r.channel == channel]
        visible = False
        ends = [
            min((r for r in own if r.level < 0), key=lambda r: r.level, default=None),
            max((r for r in own if r.level > 0), key=lambda r: r.level, default=None),
        ]
        for r in filter(None, ends):
            hit = [n for n in regions() if r.shift[n] > limit[n]]
            over = np.flatnonzero(np.abs(r.blendshapes) > blend_limit)
            top = sorted(over, key=lambda i: -abs(r.blendshapes[i]))[:4]
            lines.append(
                f"| {channel} | {r.level:+.2f} "
                f"| {', '.join(f'{n} {r.shift[n]:.1f}' for n in hit) or '-'} "
                f"| {', '.join(f'{names[i]} {r.blendshapes[i]:+.2f}' for i in top) or '-'} |"
            )
            visible = visible or bool(hit) or bool(len(over))
            best = strongest.get(channel)
            if best is None or np.linalg.norm(r.field) > np.linalg.norm(best.field):
                strongest[channel] = r
        if not visible:
            silent.append(channel)

    similar = []
    active = [c for c in strongest if c not in silent]
    for i, first in enumerate(active):
        for second in active[i + 1 :]:
            a, b = strongest[first].field, strongest[second].field
            cosine = float(a @ b / (np.linalg.norm(a) * np.linalg.norm(b)))
            if abs(cosine) > SIMILAR:
                similar.append(f"{first} / {second} ({cosine:+.3f})")
    lines += ["", f"No visible effect: {', '.join(silent) or 'none'}"]
    lines += ["", f"Similar pairs: {', '.join(similar) or 'none'}"]
    return lines


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("session", type=Path, help="a dataset session directory")
    args = parser.parse_args(argv)
    report = analyze(args.session)
    (args.session / "analysis.md").write_text(report, encoding="utf-8")
    print(report)
    return 0


if __name__ == "__main__":
    sys.exit(main())
