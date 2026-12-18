import hashlib

import face_config
import pytest
from protocol import MOTOR_COUNT


def write_config(tmp_path, motors_override=None, actuation_range=360):
    motors = [
        {"id": i, "board": i // 16, "channel": i % 16, "limits": (60, 120)}
        for i in range(MOTOR_COUNT)
    ]
    for index, fields in (motors_override or {}).items():
        motors[index].update(fields)
    lines = [
        "udp_port = 6000",
        "board_addresses = [0x40, 0x41, 0x42]",
        f"actuation_range = {actuation_range}",
        "watchdog_timeout_s = 0.5",
    ]
    for motor in motors:
        lines += ["[[motors]]", f"id = {motor['id']}", f'name = "m{motor["id"]}"']
        lines += [f"{key} = {motor[key]}" for key in ("board", "channel") if motor[key] is not None]
        lines.append(f"limits = [{motor['limits'][0]}, {motor['limits'][1]}]")
    path = tmp_path / "face.toml"
    path.write_text("\n".join(lines))
    return path


def test_load_builds_motor_map_and_hashes_file_bytes(tmp_path):
    path = write_config(tmp_path)
    config = face_config.load(path)
    assert config.motor_map[17] == (1, 1)
    assert config.board_addresses == [0x40, 0x41, 0x42]
    assert config.sha256 == hashlib.sha256(path.read_bytes()).hexdigest()


@pytest.mark.parametrize(
    "override",
    [
        {5: {"id": 4}},
        {5: {"limits": (100, 400)}},
        {5: {"limits": (120, 60)}},
        {5: {"board": 3}},
        {5: {"board": 0, "channel": 4}},
        {5: {"channel": None}},
        {5: {"channel": 16}},
        {5: {"channel": -1}},
    ],
)
def test_load_rejects_inconsistent_configs(tmp_path, override):
    with pytest.raises(ValueError):
        face_config.load(write_config(tmp_path, override))


def test_retired_motor_has_no_output_and_frees_its_slot(tmp_path):
    # Motor 5 is retired; motor 21 is rewired onto its old output (board 0, ch 5).
    path = write_config(
        tmp_path, {5: {"board": None, "channel": None}, 21: {"board": 0, "channel": 5}}
    )
    config = face_config.load(path)
    assert config.motor_map[5] is None
    assert config.motor_map[21] == (0, 5)


def test_repo_config_is_valid():
    face_config.load(face_config.DEFAULT_PATH)
