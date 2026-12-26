import json
from contextlib import nullcontext
from unittest.mock import Mock

import pytest

from bionic_face_client import Channel, Welcome

pytest.importorskip("cv2")
pytest.importorskip("mediapipe")


@pytest.fixture
def sweep(tmp_path):
    manifest = {
        "session": "test",
        "subject": "robot",
        "camera_locked": True,
        "config_sha256": "abc",
        "sampled_channels": {"26": "jaw_right_lower"},
        "plan": {"kind": "sweep"},
    }
    (tmp_path / "manifest.json").write_text(json.dumps(manifest))
    points = [[i % 22, i // 22] for i in range(478)]
    with (tmp_path / "samples.jsonl").open("w") as output:
        for i in range(9):
            row = dict(
                session="test",
                subject="robot",
                camera_locked=True,
                id=i,
                settled=True,
                landmarks=points,
                kind="neutral",
                blendshapes={"jawOpen": 0.1},
            )
            if i % 2:
                row.update(
                    kind="sweep",
                    channel="jaw_right_lower",
                    level=-0.4,
                    blendshapes={"jawOpen": 0.5},
                )
            output.write(json.dumps(row) + "\n")
    return tmp_path


def test_reference_gain_saturation_and_paired_angle_playback(sweep, monkeypatch):
    import kdtalker

    frames = [
        {"time_s": i / 25, "blendshapes": {"jawOpen": x}}
        for i, x in enumerate([0.0, 0.2, 0.4, 1.0])
    ]
    calibration = kdtalker.retarget(frames, sweep, reference=1, gain=0.25)
    face = Mock(
        welcome=Welcome(
            "abc",
            500,
            (
                Channel(26, "jaw_right_lower", True, 10, 120, 270, 110, 260, 270, 260),
                Channel(27, "jaw_left", True, 0, 90, 240, 90, 240, 150, 150),
            ),
        )
    )
    monkeypatch.setattr(kdtalker, "FaceClient", lambda *a, **kw: nullcontext(face))
    with pytest.raises(ValueError, match="calibrations"):
        kdtalker.play(frames, "other", "local")
    face.send_angles.assert_not_called()
    kdtalker.play(frames, calibration, "local")
    rest = {"jaw_right_lower": 270, "jaw_left": 150}
    assert [call.args[0] for call in face.send_angles.call_args_list] == [
        rest,
        rest,
        {"jaw_right_lower": 262.5, "jaw_left": 154.5},
        {"jaw_right_lower": 255, "jaw_left": 159},
        rest,
    ]


def test_requires_robot_face_and_visible_response(sweep):
    from kdtalker import retarget

    with pytest.raises(ValueError, match="face detection"):
        retarget([{"blendshapes": None}], sweep, 0, 1)
    frames = [{"blendshapes": {"jawOpen": 0.2}}]
    path = sweep / "samples.jsonl"
    path.write_text(path.read_text().replace('"jawOpen": 0.5', '"jawOpen": 0.1'))
    with pytest.raises(ValueError, match="noise"):
        retarget(frames, sweep, 0, 1)
    path = sweep / "manifest.json"
    path.write_text(json.dumps({**json.loads(path.read_text()), "subject": "human-standin"}))
    with pytest.raises(ValueError, match="locked-camera robot"):
        retarget(frames, sweep, 0, 1)
