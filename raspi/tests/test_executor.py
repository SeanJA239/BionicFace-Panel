import face_config
import pytest
from servo_server import apply_angles, dry_run_kits, release_all


def test_invalid_last_angle_cannot_move_first_servo():
    config = face_config.load(face_config.DEFAULT_PATH)
    kits = dry_run_kits(config)
    angles = [low for low, _ in config.limits]
    angles[-1] = config.limits[-1][1] + 1
    with pytest.raises(ValueError, match="motor 32"):
        apply_angles(kits, config, angles, None)
    assert all(servo.angle is None for kit in kits.values() for servo in kit.servo)


def test_only_changes_are_written_and_full_output_resumes_after_release():
    config = face_config.load(face_config.DEFAULT_PATH)
    kits = dry_run_kits(config)
    angles = [low for low, _ in config.limits]
    apply_angles(kits, config, angles, None)
    first, second = kits[0].servo[:2]
    assert first.angle == angles[0]
    first.angle = "untouched"
    changed = angles.copy()
    changed[1] = config.limits[1][1]
    apply_angles(kits, config, changed, angles)
    assert first.angle == "untouched" and second.angle == changed[1]
    release_all(kits, config)
    assert first.angle is None
    apply_angles(kits, config, changed, None)
    assert first.angle == changed[0]
