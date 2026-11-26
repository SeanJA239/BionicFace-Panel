import json

import pytest
from protocol import MOTOR_COUNT, Bye, Frame, Hello, Session, Watchdog, parse_message


def frame(angles) -> bytes:
    return json.dumps({"type": "frame", "frameId": 1, "angles": angles}).encode()


def test_parse_message_accepts_hello_and_frame():
    assert parse_message(b'{"type": "hello"}') == Hello()
    assert parse_message(b'{"type": "bye"}') == Bye()
    angles = [90] * MOTOR_COUNT
    angles[3] = 45.5
    assert parse_message(frame(angles)) == Frame([90.0] * 3 + [45.5] + [90.0] * (MOTOR_COUNT - 4))


@pytest.mark.parametrize(
    "packet",
    [
        b"not json",
        b"\xff\xfe",
        b"[1, 2, 3]",
        json.dumps({"angles": [90] * MOTOR_COUNT}).encode(),
        json.dumps({"type": "frame"}).encode(),
        frame([90] * (MOTOR_COUNT - 1)),
        frame([90] * (MOTOR_COUNT - 1) + ["90"]),
        frame([90] * (MOTOR_COUNT - 1) + [True]),
        b'{"type": "frame", "angles": [' + b"90," * (MOTOR_COUNT - 1) + b"NaN]}",
    ],
)
def test_parse_message_rejects_malformed_packets(packet):
    with pytest.raises(ValueError):
        parse_message(packet)


A = ("10.0.0.2", 5000)
B = ("10.0.0.3", 5000)


def test_session_requires_hello_before_frames():
    session = Session(0.5)
    assert not session.accepts_frame(A, now=0.0)
    assert session.hello(A, now=0.0)
    assert session.accepts_frame(A, now=0.1)


def test_session_refuses_second_host_while_owner_is_active():
    session = Session(0.5)
    session.hello(A, now=0.0)
    session.accepts_frame(A, now=0.4)
    assert not session.hello(B, now=0.8)
    assert not session.accepts_frame(B, now=0.8)
    assert session.hello(A, now=0.8)


def test_session_can_be_taken_over_after_owner_goes_quiet():
    session = Session(0.5)
    session.hello(A, now=0.0)
    assert session.hello(B, now=0.6)
    assert not session.accepts_frame(A, now=0.7)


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


def test_session_bye_from_owner_frees_it_immediately():
    session = Session(0.5)
    session.hello(A, now=0.0)
    assert not session.release(B)
    assert not session.hello(B, now=0.1)
    assert session.release(A)
    assert session.hello(B, now=0.1)
    assert not session.accepts_frame(A, now=0.2)
