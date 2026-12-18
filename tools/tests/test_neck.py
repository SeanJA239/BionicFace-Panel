import csv
import json
import math

import pytest

pytest.importorskip("cv2")
pytest.importorskip("mediapipe")


def test_neck_sweep_uses_adjacent_reference_and_excludes_bad_samples(tmp_path):
    from analyze_session import analyze

    manifest = {
        "session": "example",
        "subject": "human-standin",
        "camera_locked": False,
        "sampled_channels": {"30": "neck_left"},
        "plan": {"kind": "sweep"},
    }
    (tmp_path / "manifest.json").write_text(json.dumps(manifest))
    with (tmp_path / "samples.jsonl").open("w") as output:
        for i, angle in enumerate([20, 10, 22, 10, 24, 40, 25]):
            c, s = math.cos(math.radians(angle)), math.sin(math.radians(angle))
            row = {
                "id": i,
                "settled": True,
                "timestamp_ns": i,
                "kind": "sweep" if i % 2 else "neutral",
                "channel": "neck_left" if i % 2 else None,
                "level": -0.1,
                "landmarks": [[p, p % 13] for p in range(478)],
                "blendshapes": {"jawOpen": 0},
                "head_transform": [[c, -s, 0, i], [s, c, 0, 0], [0, 0, 1, 0], [0, 0, 0, 1]],
            }
            output.write(json.dumps(row) + "\n")
    (tmp_path / "bad_samples.txt").write_text("4\n")
    report = analyze(tmp_path)
    assert "Pipeline test only" in report and "No visible effect" not in report
    assert "| 2 | 11.00 | 1.41 | 2.00 |" in report
    with (tmp_path / "neck_response.csv").open() as handle:
        rows = list(csv.DictReader(handle))
    assert [r["sample"] for r in rows] == ["1", "3"]
    assert float(rows[0]["rz_deg"]) == pytest.approx(-10)
    assert float(rows[1]["turn_deg"]) == pytest.approx(12)
    assert rows[1]["return_error_deg"] == ""
