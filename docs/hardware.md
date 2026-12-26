# First hardware session

Use the same checkout and `config/face.toml` on the Pi and host. Stop any old `bionicface_runtime` service. Use a trusted isolated LAN. The Pi accepts UDP on port 6000 without authentication. Keep servo power disconnected for setup and network checks.

## 1. Test the host without hardware

Use Linux or WSL for locked C100 capture. macOS supports the local dry run and unlocked camera tests. From the repository root with Rust stable and uv installed, run the following once. If a Python 3.13 environment already exists, reuse its interpreter instead of creating another one.

```bash
uv venv --python 3.13
uv pip install --python .venv/bin/python --group tools -e clients/python
.venv/bin/python scripts/check_stack.py
```

Look for `PASS`. This builds `face-ctl`, starts a temporary dry-run executor and host on local ports, sends a direct WebSocket angle command, checks the motion log and confirms disconnect. It needs no camera, Pi, Node, GUI or pasted token. The test uses temporary logs and a copy of the calibration with a temporary port. If the build fails, check `cargo --version` and registry access. If only testing the protocol, install the `dev` group instead of `tools` and omit `-e clients/python`.

## 2. Check the Pi without requesting motion

Enable I²C on the Pi and confirm the two boards at `0x40` and `0x41` as described in the [setup guide](setup_guide_zh.md). Use Python 3.11 or newer. From the Pi checkout, run the following with servo power still off.

```bash
python3 -m venv .venv
.venv/bin/python -m pip install adafruit-circuitpython-servokit
.venv/bin/python raspi/servo_server.py
```

From the host, replace the example IP with the Pi's address. This probe never claims a session or sends an angle.

```bash
PI=192.168.1.50
.venv/bin/python scripts/ping_test.py "$PI" --expect hardware
```

Expect `mode=hardware busy=False` and `Calibration matches`. A timeout suggests an old executor, wrong address or blocked UDP. For a hash mismatch copy the same calibration bytes and restart the Pi process. For `busy=True`, stop the current panel or host before starting another. For `mode=dry-run`, check how the executor was launched. A successful probe cannot verify the wiring, PWM or mechanical clearance.

## 3. Commission before collecting

**Connecting a host immediately sends setpoints to every wired output.** Selecting one channel in the collector does not isolate power. Keep an operator at the physical power switch. Start with one unloaded motor, its linkage disconnected and other servos unpowered. Verify the board, channel, neutral, direction and available travel against the installed hardware before reconnecting linkages. The 360 scale doubles older command numbers to preserve pulse fractions. It does not measure shaft travel. See [first power-on checks](camera/RUNBOOK.md#7-真机首测迁移后的标定第一次上电).

On the host, start one controller only when ready for motion. Use the same shell that set `PI`.

```bash
target/debug/face-ctl --pi "$PI:6000" serve
```

Leave it running. Use its temporary token locally. In a second Bash terminal at the repo root, run `read -rs -p 'Token: ' BIONIC_FACE_TOKEN` and then `export BIONIC_FACE_TOKEN`. Never include tokens in handoff notes. After a restart use the new token.

## 4. Send servo commands from an algorithm

Any WebSocket client can send UTF-8 JSON to `ws://127.0.0.1:7000/v1/control`. No BionicFace library is required. Only one algorithm client can connect at a time. Close it before running collection. The [dry run](../scripts/check_stack.py) is a working wire example.

1. Send `{"type":"hello","protocolVersion":1,"clientId":"model","token":"<current token>"}`. Wait for `welcome`. Check `configSha256` against the calibration used by the model. Use the returned channel `name`, `enabled`, `minApplied`, `neutralApplied` and `maxApplied`. Map array indices using `id`, including the retired slots 28 and 29, and omit disabled channels from commands.
2. Send `{"type":"angles","sequence":1,"values":{"eyebrow_left_inner":170}}` as one text message. Here 170 is this checkout's calibrated neutral for channel 2. Replace it with the model's **final output setpoint**, including offset exactly once. `targets` still accepts normalized values in `[-1, 1]`. Do not guess units from numeric magnitude. Raw PWM, old 180-scale values and logical slider values need explicit conversion.
3. Expect `{"type":"ack","sequence":1}`. Increment the sequence across both message types. Each message replaces all algorithm claims. An invalid target rejects the whole snapshot. Stop and inspect the returned error before sending more. An ack confirms host acceptance only. Manual controls and playback take priority. The host rate-limits motion and logs outgoing angles. Neither command mode enforces mechanical coupling, so the algorithm must supply coordinated jaw or neck setpoints where required.
4. Refresh valid snapshots within `algorithmTimeoutMs` (default 500 ms). To finish normally, command the calibrated neutrals and allow the motion to complete before sending `{"type":"release"}`. Release, client disconnect and algorithm timeout leave unclaimed motors at the last target. Stop `face-ctl` with Ctrl+C to disconnect the host and request PWM release. A lost UDP stream triggers the Pi watchdog. Cut power immediately if motion is unsafe.

## 5. Record a small session first

On the capture host, download the model once and verify camera settings under the final lighting. See the [C100 runbook](camera/RUNBOOK.md) for the device and control values. Stop if locking fails.

```bash
curl -fL -o tools/face_landmarker.task https://storage.googleapis.com/mediapipe-models/face_landmarker/face_landmarker/float16/latest/face_landmarker.task
.venv/bin/python tools/camera_capture.py selftest
```

After verifying travel, try a single approved brow channel. The example amplitude is a fraction of the available travel on each side of neutral. Adjust it to the verified range. Use `--preview` only with a graphical display. The preview waits for Space.

```bash
.venv/bin/python tools/collect_dataset.py --subject robot --plan sweep --channels eyebrow_left_inner --amplitude 0.1 --repeats 2
```

For the neck, first check whether independent left and right movement is mechanically allowed. **Skip the independent sweep if the mechanism requires coupled motion.** With a fixed external camera, verified travel and independent drives, replace the brow channel with `--channels neck_left,neck_right`. Keep other controls idle. The default face plan excludes the neck and includes jaw pairs whose coupling still needs physical verification.

Use the directory printed by the collector. Replace `SESSION` below with its actual name.

```bash
.venv/bin/python tools/analyze_session.py dataset/SESSION
```

Read `analysis.md` and inspect the photos. Check missing faces, dropped samples and neutral drift before growing the dataset. `settled` compares the host's logged output and owner with the requested pose. It cannot detect an unplugged servo. Facial sweeps produce regional and blendshape CSVs. Neck sweeps produce `neck_response.csv` with signed camera-axis rotation-vector components, total head rotation and return error. Blank return error means the next valid adjacent neutral was unavailable. The report gives the spread of repeated rotation magnitudes. A moving camera invalidates this comparison. Never use human stand-ins or unlocked-camera runs as robot training data.

Keep `dataset/SESSION` together with the matching `logs/<log_session>` from `manifest.json`, the Git revision and observations about wiring, skin and lighting. If a run stops early, preserve it separately and start a fresh session after fixing the cause.

## 6. Retarget a KDTalker clip

[KDTalker](https://github.com/chaolongy/KDTalker/tree/f78bf4c9c48d5ee639f45249be86977f7ef5a8dd) renders 25 fps portraits. Its 21 learned keypoints have no defined servo correspondence. This experimental bridge measures the rendered face with the same FaceLandmarker used during collection. It operates offline, records head transforms for inspection and sends facial angles only. It does not play audio, synchronize speech or control the neck. If your model already emits calibrated angles, use section 4 directly.

**Already have an MP4?** Skip the GPU setup. Otherwise follow the upstream research license (CC BY-NC 4.0), CUDA, checkpoint and FFmpeg instructions in a separate Python 3.9 environment. Use your own portrait and speech. In a fresh KDTalker checkout beside `BionicFace-Panel`, run the following. The included patch changes CLI parsing, padding for short clips and video export. It keeps input audio separate from temporary files. Choose a fresh output path.

```bash
git switch --detach f78bf4c9c48d5ee639f45249be86977f7ef5a8dd
git apply --check ../BionicFace-Panel/docs/kdtalker-inference.patch
git apply ../BionicFace-Panel/docs/kdtalker-inference.patch
python inference.py -source_image portrait.png -driven_audio speech.wav -output results/portrait.mp4
```

Copy `portrait.mp4` to the Panel root. Use the Panel tools environment and model from sections 1 and 5. Start with a short, constant-frame-rate clip showing a single face. Inspect it to pick a neutral reference frame (zero-based, default 0). Each run needs a new output filename.

```bash
.venv/bin/python tools/kdtalker.py portrait.mp4 --out features.jsonl
.venv/bin/python tools/kdtalker.py portrait.mp4 --sweep dataset/SESSION --reference 0 --gain 0.1 --out trial.jsonl
```

The first command only extracts timestamps, blendshapes and head transforms. The second fits each change from the reference to a weighted mix of measured poses and neutral, suppressing responses within neutral noise. It needs a locked robot facial sweep with at least five usable neutral frames and adjacent neutral/excursion pairs. A brow-only sweep can only drive a brow. For speech, collect verified lip channels and add the jaw only after checking coupling. Missing faces block fitting. Check `independent_normalized` in `trial.jsonl` for direction, jitter and saturation. Gain scales the fitted travel (default 0.25). Human blendshape scores may be unreliable on silicone. Verify the result visually before expanding the range.

Only after commissioning, start the host and set its token as in section 3. Repeat the second command with `--out playback.jsonl` in place of `--out trial.jsonl` and append `--send`. The bridge checks the calibration hash, expands jaw followers and uses `FaceClient.send_angles` to send final setpoints at clip speed. Normal completion requests neutral and releases control. A rejected command, timing failure or interruption stops the stream and can leave the last target active. Keep the operator at the power switch. Compare `logs/*/frames.jsonl` with the video and observe the mechanism before trusting the mapping.
