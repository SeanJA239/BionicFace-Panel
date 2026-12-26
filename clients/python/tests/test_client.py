from __future__ import annotations

import json
import threading
from collections.abc import Callable, Iterator
from contextlib import contextmanager

import pytest
from websockets.sync.server import ServerConnection, serve

from bionic_face_client import Channel, FaceClient, FaceServerError

CHANNEL = {
    "id": 0,
    "name": "jaw_left",
    "board": 1,
    "channel": 13,
    "boardAddress": 65,
    "enabled": True,
    "offset": 5.0,
    "minApplied": 15.0,
    "maxApplied": 75.0,
    "minLogical": 10.0,
    "maxLogical": 70.0,
    "neutralApplied": 35.0,
    "neutralLogical": 30.0,
}


@contextmanager
def fake_service(handler: Callable[[ServerConnection], None]) -> Iterator[str]:
    with serve(handler, "127.0.0.1", 0) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        host, port = server.socket.getsockname()[:2]
        yield f"ws://{host}:{port}"
        server.shutdown()


def welcome(socket: ServerConnection) -> dict:
    hello = json.loads(socket.recv())
    socket.send(
        json.dumps(
            {
                "type": "welcome",
                "protocolVersion": 1,
                "configSha256": "abc",
                "algorithmTimeoutMs": 500,
                "channels": [CHANNEL],
            }
        )
    )
    return hello


def test_handshake_targets_and_server_errors(monkeypatch: pytest.MonkeyPatch) -> None:
    seen: list[dict] = []

    def handler(socket: ServerConnection) -> None:
        seen.append(welcome(socket))
        assert socket.request.path == "/v1/control"
        for raw in socket:
            message = json.loads(raw)
            seen.append(message)
            if message["values"].get("jaw_left") == 2.0:
                reply = {"type": "error", "code": "invalid_target", "message": "x", "fatal": False}
            else:
                reply = {"type": "ack", "sequence": message["sequence"]}
            socket.send(json.dumps(reply))

    monkeypatch.setenv("BIONIC_FACE_TOKEN", "from-env")
    with fake_service(handler) as url, FaceClient(url, client_id="t") as face:
        assert face.welcome.channels[0].name == "jaw_left"
        assert face.send_targets({"jaw_left": 0.5}) == 1
        with pytest.raises(FaceServerError) as rejected:
            face.send_targets({"jaw_left": 2.0})
        assert (rejected.value.code, rejected.value.fatal) == ("invalid_target", False)
        # A rejected snapshot still consumed its sequence, so the next is 3.
        assert face.send_targets({}) == 3
        assert face.send_angles({"jaw_left": 35.0}) == 4

    assert seen[0] == {"type": "hello", "protocolVersion": 1, "clientId": "t", "token": "from-env"}
    assert [m["sequence"] for m in seen[1:]] == [1, 2, 3, 4]
    assert seen[-1] == {"type": "angles", "sequence": 4, "values": {"jaw_left": 35.0}}


def test_fatal_handshake_error_raises() -> None:
    def handler(socket: ServerConnection) -> None:
        socket.recv()
        socket.send(
            json.dumps({"type": "error", "code": "unauthorized", "message": "x", "fatal": True})
        )

    with fake_service(handler) as url, pytest.raises(FaceServerError) as rejected:
        FaceClient(url, token="wrong").connect()
    assert (rejected.value.code, rejected.value.fatal) == ("unauthorized", True)


def test_applied_angle_follows_each_side_of_an_asymmetric_neutral() -> None:
    # Neutral logical 30 sits 20 above the low limit and 40 below the high one;
    # offset 5 shifts logical to applied.
    channel = Channel.from_wire(CHANNEL)
    assert channel.applied_from_normalized(-1.0) == 15.0
    assert channel.applied_from_normalized(-0.5) == 25.0
    assert channel.applied_from_normalized(0.0) == 35.0
    assert channel.applied_from_normalized(0.5) == 55.0
    assert channel.applied_from_normalized(1.0) == 75.0
