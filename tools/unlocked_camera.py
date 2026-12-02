"""A webcam without parameter locking, for trying the collector off Linux.

camera_capture.Camera needs V4L2 both to stream and to prove its imaging
parameters, which only Linux has. This opens any camera OpenCV can, such as a
Mac's built-in one, with whatever automatic exposure and white balance it
applies. Samples taken this way exercise the pipeline; they are not training data.
"""

from __future__ import annotations

import sys
import time
from typing import Any

import cv2

from camera_capture import CameraError, CaptureConfig, Frame


class UnlockedCamera:
    """The part of Camera's interface the collector uses, minus the locking."""

    def __init__(self, index: int, config: CaptureConfig) -> None:
        self._index = index
        self._config = config
        self._cap: cv2.VideoCapture | None = None
        self._frames = 0

    def __enter__(self) -> UnlockedCamera:
        backend = cv2.CAP_AVFOUNDATION if sys.platform == "darwin" else cv2.CAP_ANY
        cap = cv2.VideoCapture(self._index, backend)
        if not cap.isOpened():
            cap.release()
            raise CameraError(
                f"cannot open camera {self._index}. On macOS, allow the terminal app under "
                f"System Settings > Privacy & Security > Camera, then restart it."
            )
        # A request only: the camera may pick another size, and the manifest
        # records what it picked.
        cap.set(cv2.CAP_PROP_FRAME_WIDTH, self._config.width)
        cap.set(cv2.CAP_PROP_FRAME_HEIGHT, self._config.height)
        self._cap = cap
        return self

    def __exit__(self, *exc: object) -> None:
        if self._cap is not None:
            self._cap.release()
            self._cap = None

    def negotiated_format(self) -> dict[str, Any]:
        cap = self._require_cap()
        return {
            "width": int(cap.get(cv2.CAP_PROP_FRAME_WIDTH)),
            "height": int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT)),
            "fps": cap.get(cv2.CAP_PROP_FPS),
        }

    def lock_params(self) -> dict[str, int]:
        """Nothing is locked, so there is no fingerprint."""
        return {}

    def grab(self) -> Frame:
        ok, image = self._require_cap().read()
        timestamp = time.monotonic()
        if not ok or image is None:
            raise CameraError(f"frame {self._frames} read failed on camera {self._index}")
        frame = Frame(index=self._frames, timestamp=timestamp, image=image)
        self._frames += 1
        return frame

    def _require_cap(self) -> cv2.VideoCapture:
        if self._cap is None:
            raise CameraError("camera is not open")
        return self._cap
