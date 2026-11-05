import json

import pytest
from protocol import MOTOR_COUNT, Watchdog, parse_angles


def frame(angles) -> bytes:
    return json.dumps({"frameId": 1, "angles": angles}).encode()


def test_parse_angles_accepts_valid_frame():
    angles = [90] * MOTOR_COUNT
    angles[3] = 45.5
    assert parse_angles(frame(angles))[3] == 45.5


@pytest.mark.parametrize(
    "packet",
    [
        b"not json",
        b"\xff\xfe",
        b"[1, 2, 3]",
        json.dumps({"frameId": 1}).encode(),
        frame([90] * (MOTOR_COUNT - 1)),
        frame([90] * (MOTOR_COUNT - 1) + ["90"]),
        frame([90] * (MOTOR_COUNT - 1) + [True]),
        b'{"angles": [' + b"90," * (MOTOR_COUNT - 1) + b"NaN]}",
    ],
)
def test_parse_angles_rejects_malformed_frames(packet):
    with pytest.raises(ValueError):
        parse_angles(packet)


def test_watchdog_is_disarmed_until_first_frame():
    assert not Watchdog(0.5).check(now=100.0)


def test_watchdog_trips_once_after_timeout_and_rearms_on_feed():
    watchdog = Watchdog(0.5)
    watchdog.feed(now=0.0)
    assert not watchdog.check(now=0.5)
    assert watchdog.check(now=0.6)
    assert not watchdog.check(now=5.0)

    watchdog.feed(now=6.0)
    assert watchdog.check(now=6.7)
