"""Synchronous client for the BionicFace algorithm input service (protocol v1).

The control host (the panel's Algorithm input, or `face-ctl serve`) owns limits,
offsets, arbitration, interpolation and logging. This client only performs the
handshake, sends complete target snapshots by motor name, waits for each ack and
releases control. See HANDOFF.md section 5 for the protocol.

    with FaceClient("ws://127.0.0.1:7000", token=token) as face:
        face.send_targets({"eye_left_upper": 0.6, "jaw_left": -0.2})
"""

from __future__ import annotations

import json
import os
import threading
from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any
from urllib.parse import urlsplit, urlunsplit

from websockets.exceptions import ConnectionClosed, InvalidHandshake, InvalidURI
from websockets.sync.client import ClientConnection, connect

PROTOCOL_VERSION = 1
CONTROL_PATH = "/v1/control"
TOKEN_ENV = "BIONIC_FACE_TOKEN"
DEFAULT_URL = "ws://127.0.0.1:7000"

__all__ = [
    "Channel",
    "FaceClient",
    "FaceClientError",
    "FaceConnectionError",
    "FaceProtocolError",
    "FaceServerError",
    "FaceTimeoutError",
    "Welcome",
]


class FaceClientError(Exception):
    """Base class for every error this client raises."""


class FaceConnectionError(FaceClientError):
    """The service could not be reached, or the connection dropped."""


class FaceTimeoutError(FaceClientError, TimeoutError):
    """The service did not answer within the client's timeout."""


class FaceProtocolError(FaceClientError):
    """The service sent something protocol v1 does not allow at this point."""


class FaceServerError(FaceClientError):
    """The service rejected a message. A fatal error also closed the connection."""

    def __init__(self, code: str, message: str, fatal: bool) -> None:
        super().__init__(f"{code}: {message}")
        self.code = code
        self.message = message
        self.fatal = fatal


@dataclass(frozen=True)
class Channel:
    """One motor as the control host calibrated it; angles are in degrees."""

    id: int
    name: str
    enabled: bool
    offset: float
    min_applied: float
    max_applied: float
    min_logical: float
    max_logical: float
    neutral_applied: float
    neutral_logical: float

    @classmethod
    def from_wire(cls, raw: Mapping[str, Any]) -> Channel:
        return cls(
            id=int(raw["id"]),
            name=str(raw["name"]),
            enabled=bool(raw["enabled"]),
            offset=float(raw["offset"]),
            min_applied=float(raw["minApplied"]),
            max_applied=float(raw["maxApplied"]),
            min_logical=float(raw["minLogical"]),
            max_logical=float(raw["maxLogical"]),
            neutral_applied=float(raw["neutralApplied"]),
            neutral_logical=float(raw["neutralLogical"]),
        )

    def applied_from_normalized(self, value: float) -> float:
        """The angle the host sends to the servo once this target is reached.

        Mirrors face-control's `logical_from_normalized` followed by
        `logical_to_applied`: -1/0/+1 map to the low limit, the neutral and the
        high limit, each side linear on its own span.
        """
        if not self.enabled:
            return self.neutral_applied
        if value < 0:
            logical = self.neutral_logical + value * (self.neutral_logical - self.min_logical)
        else:
            logical = self.neutral_logical + value * (self.max_logical - self.neutral_logical)
        logical = min(max(logical, self.min_logical), self.max_logical)
        return min(max(logical + self.offset, self.min_applied), self.max_applied)


@dataclass(frozen=True)
class Welcome:
    config_sha256: str
    algorithm_timeout_ms: int
    channels: tuple[Channel, ...]


def _control_url(url: str) -> str:
    parts = urlsplit(url)
    if parts.path in ("", "/"):
        parts = parts._replace(path=CONTROL_PATH)
    return urlunsplit(parts)


class FaceClient:
    """One authenticated connection to the algorithm input service.

    Targets are full snapshots: a motor left out of a snapshot is released by
    the algorithm source. The host also releases everything once no valid
    snapshot has arrived for `welcome.algorithm_timeout_ms`, so a caller that
    wants to hold a pose must keep sending it. Methods are safe to call from
    several threads; each request waits for its own reply.
    """

    def __init__(
        self,
        url: str = DEFAULT_URL,
        *,
        token: str | None = None,
        client_id: str = "python-client",
        timeout: float = 2.0,
    ) -> None:
        resolved = token if token is not None else os.environ.get(TOKEN_ENV)
        if not resolved:
            raise FaceClientError(f"no token: pass token= or set {TOKEN_ENV}")
        self._url = _control_url(url)
        self._token = resolved
        self._client_id = client_id
        self._timeout = timeout
        self._lock = threading.Lock()
        self._socket: ClientConnection | None = None
        self._sequence = 0
        self.welcome: Welcome | None = None

    def __enter__(self) -> FaceClient:
        self.connect()
        return self

    def __exit__(self, *_: object) -> None:
        self.close()

    def connect(self) -> Welcome:
        with self._lock:
            try:
                # websockets wants connect() entered as a context manager; the
                # connection outlives this call, so enter it by hand and exit in close().
                self._socket = connect(self._url, open_timeout=self._timeout).__enter__()
            except (OSError, InvalidHandshake, InvalidURI) as exc:
                raise FaceConnectionError(f"cannot connect to {self._url}: {exc}") from exc
            self._send(
                {
                    "type": "hello",
                    "protocolVersion": PROTOCOL_VERSION,
                    "clientId": self._client_id,
                    "token": self._token,
                }
            )
            reply = self._receive()
            if reply.get("type") != "welcome":
                raise FaceProtocolError(f"expected welcome, got {reply.get('type')!r}")
            self.welcome = Welcome(
                config_sha256=str(reply["configSha256"]),
                algorithm_timeout_ms=int(reply["algorithmTimeoutMs"]),
                channels=tuple(Channel.from_wire(c) for c in reply["channels"]),
            )
            return self.welcome

    def send_targets(self, values: Mapping[str, float]) -> int:
        """Sends one complete snapshot and returns its acknowledged sequence."""
        return self._snapshot("targets", values)

    def send_angles(self, values: Mapping[str, float]) -> int:
        """Send calibrated output setpoints, including each motor's offset."""
        return self._snapshot("angles", values)

    def _snapshot(self, kind: str, values: Mapping[str, float]) -> int:
        with self._lock:
            self._sequence += 1
            sequence = self._sequence
            self._send(
                {
                    "type": kind,
                    "sequence": sequence,
                    "values": {name: float(value) for name, value in values.items()},
                }
            )
            reply = self._receive()
            if reply.get("type") != "ack" or reply.get("sequence") != sequence:
                raise FaceProtocolError(f"expected ack for {sequence}, got {reply!r}")
            return sequence

    def release(self) -> None:
        """Releases every motor the algorithm source holds; the connection stays open."""
        with self._lock:
            self._send({"type": "release"})

    def close(self) -> None:
        """Closes the connection; the host releases algorithm control on disconnect."""
        with self._lock:
            if self._socket is not None:
                self._socket.close()
                self._socket = None

    def _send(self, message: dict[str, Any]) -> None:
        if self._socket is None:
            raise FaceConnectionError("not connected")
        try:
            self._socket.send(json.dumps(message))
        except ConnectionClosed as exc:
            raise FaceConnectionError(f"connection closed: {exc}") from exc

    def _receive(self) -> dict[str, Any]:
        assert self._socket is not None
        try:
            text = self._socket.recv(timeout=self._timeout)
        except TimeoutError as exc:
            raise FaceTimeoutError(f"no reply within {self._timeout}s") from exc
        except ConnectionClosed as exc:
            raise FaceConnectionError(f"connection closed: {exc}") from exc
        try:
            message = json.loads(text)
        except (TypeError, json.JSONDecodeError) as exc:
            raise FaceProtocolError(f"reply is not JSON: {text!r}") from exc
        if not isinstance(message, dict):
            raise FaceProtocolError(f"reply is not a JSON object: {text!r}")
        if message.get("type") == "error":
            fatal = bool(message.get("fatal"))
            if fatal:
                self._socket.close()
                self._socket = None
            raise FaceServerError(str(message.get("code")), str(message.get("message")), fatal)
        return message
