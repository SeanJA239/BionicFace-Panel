import random

import pytest

from bionic_face_client import Channel
from sampling import Sampler


def channel(id, name, low, neutral, high, enabled=True):
    return Channel(id, name, enabled, 0.0, low, high, low, high, neutral, neutral)


# The jaw geometry from config/face.toml; brow is an ordinary two-sided channel.
CHANNELS = (
    channel(0, "brow", 80, 100, 200),
    channel(1, "gaze", 150, 220, 220),
    channel(2, "jaw_right_upper", 150, 205, 220),
    channel(3, "jaw_right_lower", 120, 270, 270),
    channel(4, "jaw_left", 90, 150, 240),
    channel(5, "neck_left", 150, 187, 210),
    channel(6, "jaw_left_upper", 160, 193, 200),
    channel(7, "tongue", 150, 159, 210, enabled=False),
)
BY_NAME = {c.name: c for c in CHANNELS}


def applied(target, name):
    return BY_NAME[name].applied_from_normalized(target[name])


def test_random_plan_is_stratified_and_keeps_jaw_pairs_together():
    sampler = Sampler(CHANNELS)
    plan = sampler.random_plan(40, 1.0, 10, random.Random(3))
    poses = [step.target for step in plan if step.kind == "random"]
    assert set(poses[0]) == {
        "brow",
        "gaze",
        "jaw_right_upper",
        "jaw_right_lower",
        "jaw_left",
        "jaw_left_upper",
    }
    # One draw per stratum, on the reachable side only for a one-sided channel.
    assert sorted(int((p["brow"] + 1) / 2 * 40) for p in poses) == list(range(40))
    assert all(-1 <= p["gaze"] <= 0 for p in poses)
    assert sorted(int(-p["gaze"] * 40 - 1e-9) for p in poses) == list(range(40))
    for p in poses:
        assert p["jaw_left"] == -p["jaw_right_lower"]
        assert applied(p, "jaw_left_upper") - 193 == pytest.approx(
            205 - applied(p, "jaw_right_upper"), abs=1e-6
        )
        # jaw_left_upper has only 7 above neutral, so its master may drop only 7.
        assert 198 - 0.01 <= applied(p, "jaw_right_upper") <= 220
    kinds = [step.kind for step in plan]
    assert kinds[0] == kinds[-1] == "neutral" and kinds.count("neutral") == 5


def test_sweep_moves_one_channel_and_scales_by_amplitude():
    plan = Sampler(CHANNELS, ["gaze", "brow"]).sweep_plan(0.5, 1)
    sweeps = [(s.channel, s.level, s.target) for s in plan if s.kind == "sweep"]
    assert [(c, v) for c, v, _ in sweeps] == [
        ("gaze", -0.5),
        ("gaze", -0.25),
        ("brow", -0.5),
        ("brow", -0.25),
        ("brow", 0.25),
        ("brow", 0.5),
    ]
    assert sweeps[0][2] == {"gaze": -0.5, "brow": 0.0}
    assert [s.kind for s in plan[:2]] == ["neutral", "sweep"]


@pytest.mark.parametrize("name", ["jaw_left", "tongue", "nope"])
def test_rejects_followers_disabled_and_unknown(name):
    with pytest.raises(ValueError):
        Sampler(CHANNELS, [name])
