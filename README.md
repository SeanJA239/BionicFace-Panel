# BionicFace Panel

Start with the [hardware handoff](docs/hardware.md) for a local dry run, a read-only Pi check, direct servo commands over WebSocket and the first camera session. On a Linux, WSL or Mac host with Rust and the tools environment, run `.venv/bin/python scripts/check_stack.py` without connecting hardware.

For [experimental KDTalker playback](docs/hardware.md#6-retarget-a-kdtalker-clip), first run `.venv/bin/python tools/kdtalker.py portrait.mp4 --out features.jsonl` with the FaceLandmarker model installed. Motion requires a measured robot sweep and explicit `--send`.

用于仿生人脸前期硬件标定与数据采集的桌面控制台。

当前架构不是“AI 直接控制表情”，而是一个面向实验阶段的 33 通道可视化控制系统：

- React 前端提供 33 个滑条
- Tauri/Rust 后端负责约束、补偿、插值与日志
- Raspberry Pi 只做 UDP 接收和 PCA9685 执行

## 项目目标

这套系统的目标是帮助团队先把这些事情做稳定：

- 电机映射与硬件通道校准
- 限位与零位补偿验证
- 面部结构联动调试
- 数据采集时的重复控制与时间记录

目前不把复杂的 Blendshape 映射或 AI 驱动放在主链路里。

## 当前架构

### 1. 前端

位置：

- [src/App.tsx](src/App.tsx)

作用：

- 显示 33 个滑条
- 展示每个通道的逻辑值与当前应用值
- 显示当前 UDP 目标地址、禁用通道和最后一帧数据
- 通过 Tauri `invoke` 把滑条变化发送给 Rust

### 2. 上位机 Rust 后端

位置：

- [src-tauri/src/main.rs](src-tauri/src/main.rs)
- [crates/face-control/src/control.rs](crates/face-control/src/control.rs)

作用：

- 读取并校验统一硬件配置 `config/face.toml`
- 对每个通道做 `clamp + offset`
- 对目标角度做 100 Hz 插值
- 以 UDP JSON 持续发送 33 通道最终角度
- 记录发送日志

### 3. 算法输入服务

[face-control-server](crates/face-control-server) accepts authenticated WebSocket snapshots from any language. Send `angles` for calibrated output setpoints or `targets` for normalized values. Both use the same `Manual > Playback > Algorithm` priority in the panel and `face-ctl serve`. The project Python client is optional for algorithm authors.

### 4. 树莓派执行器

位置：

- [raspi/servo_server.py](raspi/servo_server.py)

作用：

- 监听 UDP 端口
- 握手：回复配置哈希；同一时间只接受一台上位机（会话），其他来源的帧被丢弃
- Validate every wired setpoint against the calibration before writing changed outputs to the PCA9685. `scripts/ping_test.py` queries status without moving servos.
- 看门狗：超过 `watchdog_timeout_s`（默认 0.5 秒）未收到合法帧时关闭所有 PWM 输出，退出时同样释放

树莓派不负责：

- 限位计算
- offset 补偿
- 插值
- 表情映射

这部分逻辑全部放在上位机。

## 通信机制

### 上位机内部

前端 React 不直接访问树莓派。

链路如下：

```text
React Slider -> Tauri invoke -> Rust ControlService
```

也就是说：

- 前端只是发“目标逻辑值”
- Rust 才是实际控制大脑

### 上位机到树莓派

当前使用 UDP JSON。

链路如下：

```text
Rust -> UDP JSON -> Raspberry Pi
```

连接时先握手，之后只有完成握手的地址发送的帧会被执行：

```text
PC -> Pi: {"type": "hello"}
Pi -> PC: {"type": "welcome", "accepted": true, "configHash": "<face.toml 的 SHA-256>"}
PC -> Pi: {"type": "bye"}   # 断开时发送：树莓派立即结束会话并释放舵机；丢失时由看门狗兜底
```

典型数据帧结构：

```json
{
  "type": "frame",
  "frameId": 123,
  "timestampNs": 1742600000000000000,
  "timestampRfc3339": "2026-03-21T12:00:00.000000Z",
  "angles": [33 个最终角度]
}
```

其中：

- `frameId`：帧编号
- `timestampNs`：高精度时间戳
- `angles`：最终发往 PCA9685 的 33 通道物理角度（退役通道由树莓派跳过）

## 配置机制

唯一标定源是 [config/face.toml](config/face.toml)，上位机（Rust）和树莓派（Python）直接读取同一个文件：

- 全局：`udp_port`、`board_addresses`、`actuation_range`、`watchdog_timeout_s`
- 每个电机一个 `[[motors]]`：`id`、`name`、`board`、`channel`、`limits`，可选 `offset`（默认 0）、`neutral`（静息时的物理角度，默认取限位中点，算法的 `0` 就落在这里）和 `enabled`（默认 true）
- 退役电机同时省略 `board` 和 `channel`：编号保留在所有数组里，执行器不写它的输出口，该口可以接给别的电机；退役电机不能设 `enabled = true`

两边启动时都会校验：33 个电机 id 不重复、限位在 `0..actuation_range` 内、板号存在、输出通道不冲突。

连接时上位机发送 `hello`，树莓派回复自己读到的 `face.toml` 的 SHA-256。两边哈希不一致时连接失败，避免两边按不同标定运行。修改配置后需要把文件同步到树莓派（例如 `git pull`），再重启两端。

## 数据采集

每次 Connect 开启一个日志会话，目录在应用本地数据目录下的 `logs/<会话 ID>/`（界面上 Log session 悬停可见完整路径）：

- `session.json`：会话元数据（端点、配置哈希、开始时间）
- `face.toml`：本次会话使用的标定快照
- `frames.jsonl` / `frames.csv`：每帧的实际下发角度、目标逻辑值、每个电机当前由谁控制（`manual` / `playback` / `algorithm` / 空）、墙钟时间戳和单调时钟（`monotonicNs`，从会话开始计时，不会回跳）
- `events.jsonl`：应用姿态、回放开始 / 结束 / 中断、手动接管 / 交还、算法来源释放、断开连接

姿态与序列：

- `config/poses.toml`：界面上「Save current pose」写入，只记录偏离中位的电机（按名字）
- `config/sequences.toml`：手工编辑的关键帧序列，格式见文件内注释

### 控制来源仲裁

每个电机由优先级最高的控制来源驱动：手动（滑条、姿态）高于回放，回放高于算法。没有任何来源控制的电机保持最后的目标值，不会跳回中位。

- 拖动滑条：只接管这一个电机，回放继续驱动其他电机；点滑条上的 × 或「Release all manual」交还
- 应用姿态 / Center All：整脸命令，停止回放并接管全部电机
- 开始播放序列：从手动接管中收回该序列用到的电机（与中位不同的电机），其他手动接管保留

### 无界面运行（face-ctl）

控制核心在 `crates/face-control`，不依赖 Tauri。`face-ctl` 用同一套核心在命令行里执行姿态或序列，日志格式与界面一致：

```bash
cargo run -p face-ctl -- --pi 192.168.1.50:6000 play smile-cycle
cargo run -p face-ctl -- --pi 192.168.1.50:6000 pose smile --hold 2
cargo run -p face-ctl -- --pi 192.168.1.50:6000 serve
```

默认读取 `config/face.toml`（及同目录的 `poses.toml`、`sequences.toml`），日志写到 `./logs/`。

`serve` 默认监听 `127.0.0.1:7000` 并输出本次启动的临时令牌。只有可信局域网确实需要从另一台机器连接时，才显式允许非回环监听：

```bash
cargo run -p face-ctl -- \
  --pi 192.168.1.50:6000 \
  serve --listen 0.0.0.0:7000 --lan
```

### Python 算法客户端

[clients/python](clients/python) 提供同步客户端 `bionic_face_client`，按电机名发送 `[-1, 1]` 完整快照。宿主超过 500 ms 没收到新快照会释放算法控制权，需要保持姿态时要持续发送：

```bash
.venv/bin/pip install -e clients/python
BIONIC_FACE_TOKEN=<token> .venv/bin/python clients/python/examples/sine.py --motor eye_left_upper
```

```python
from bionic_face_client import FaceClient

with FaceClient("ws://127.0.0.1:7000", token=token) as face:
    face.send_targets({"eye_left_upper": 0.6, "jaw_left": -0.2})
```

### 相机与自建模数据采集

`tools/` 下是相机锁参、测量与自建模采集工具（WHEELTEC C100，Linux / WSL2 的 V4L2），操作顺序见 [docs/camera/RUNBOOK.md](docs/camera/RUNBOOK.md)：

- `camera_capture.py`：按 V4L2 CID 锁参并逐项回读（`list` / `dump` / `lock` / `verify` / `selftest`）
- `preview.py`、`latency_check.py`、`noise_floor.py`、`calibrate_intrinsics.py`：取景、时延、关键点噪声底、内参标定
- `collect_dataset.py`：作为算法客户端发送目标（`--plan random` 拉丁超立方随机，或 `--plan sweep` 逐通道扫描），定期插入中性参考帧；读宿主会话日志 `frames.jsonl` 判断到位后拍照，并记录关键点、blendshape 分数（`blendshapes`）和 4×4 头姿矩阵（`head_transform`）
- `dataset_browser.py`：逐张人工抽检采集结果
- `analyze_session.py` writes `analysis.md`, facial sweep response CSVs and a separate `neck_response.csv` for neck sweeps. A host log confirms commanded output only.

```bash
.venv/bin/pip install --group tools -e clients/python
cargo run -p face-ctl -- --pi 192.168.1.50:6000 serve        # 输出 token，日志在 ./logs
BIONIC_FACE_TOKEN=<token> .venv/bin/python tools/collect_dataset.py --samples 50 --subject robot
```

`--amplitude` 默认 0.3，即只用标定行程的 30%。下颌 27 跟随 26、32 跟随 25，不会独立采样；颈部默认不动。真机首测步骤见 RUNBOOK §7。

采集只通过算法输入控制电机，因此手动滑条、姿态和回放会抢占它；被抢占或超时未到位的样本记为 `settled: false`。用桌面端作为宿主时，`--log-root` 指向界面上 Log session 路径的上一级。输出在 `dataset/<会话>/`（`manifest.json`、`samples.jsonl`、`images/`），不进版本库。

### 在 Mac 上测试采集（无真机、无锁参）

相机锁参依赖 Linux 的 V4L2。Mac 上用 `--unlocked-camera` 打开任意摄像头走通流程，样本会标记 `camera_locked: false`，**不能用于训练**。配合执行器的 `--dry-run`，不需要树莓派和舵机。需要 Rust 和 Python 3.12+：

```bash
python3.12 -m venv .venv && .venv/bin/pip install --group tools -e clients/python
curl -L -o tools/face_landmarker.task https://storage.googleapis.com/mediapipe-models/face_landmarker/face_landmarker/float16/latest/face_landmarker.task

# 终端 1
.venv/bin/python raspi/servo_server.py --dry-run
# 终端 2，输出 token
cargo run -p face-ctl -- --pi 127.0.0.1:6000 serve
# 终端 3
BIONIC_FACE_TOKEN=<token> .venv/bin/python tools/collect_dataset.py --unlocked-camera 0 --subject human-standin --samples 10
.venv/bin/python tools/analyze_session.py dataset/<会话>
```

首次运行时 macOS 会询问摄像头权限，拒绝过就到「系统设置 → 隐私与安全性 → 摄像头」里给终端打开，再重启终端。摄像头不止一个时（例如 iPhone 连续互通相机）换 `0` 为其他编号。

Unlocked-camera mode opens a live preview with face landmarks by default. Focus the preview window and press **Space** to start collecting; **Q**, **Esc**, or closing the window stops the run. The overlay shows pose progress and whether a face is detected. Command completion describes the control host's output, not measured physical motion. Images saved in the dataset have no overlay. Preview inference adds processing time; use `--no-preview` for unattended collection, or `--preview` to enable it with a locked camera. Stopping after collection starts attempts to return the motors to neutral and releases algorithm control; verify the robot's position separately on hardware.

## 逻辑角度与物理角度

在当前系统里有两层概念：

- 逻辑值：前端滑条输入的目标值
- 应用值：Rust 做过 `clamp + offset` 后真正下发的物理角度

计算关系：

```text
applied = clamp(logical + offset, minApplied, maxApplied)
```

所以：

- 前端只负责调目标
- Rust 负责把目标变成安全可执行值
- 树莓派只负责执行

## 通道编号

协议固定为 33 通道（id 0～32），所有数组按 id 下标寻址，所以编号只增不删：

- 28、29（舌头）已退役：保留编号，没有输出口，原来的板 1 通道 14 接给了 32 `jaw_left_upper`
- 30、31（颈部）已启用，但自建模采集默认不采样颈部，避免采集中途改变相机几何关系

## 关键文件总览

- [config/face.toml](config/face.toml)
  - 硬件标定源
- [raspi/servo_server.py](raspi/servo_server.py)
  - 树莓派 UDP 执行器（[protocol.py](raspi/protocol.py) 负责消息与会话）
- [crates/face-control](crates/face-control)
  - 控制核心（不依赖 Tauri），界面与 face-ctl 共用
- [crates/face-ctl](crates/face-ctl)
  - 无界面命令行宿主
- [crates/face-control/src/config.rs](crates/face-control/src/config.rs)
  - Rust 读取与校验标定
- [crates/face-control/src/control.rs](crates/face-control/src/control.rs)
  - Rust 控制核心（插值、回放、心跳）
- [crates/face-control/src/session_log.rs](crates/face-control/src/session_log.rs)
  - 会话日志
- [crates/face-control/src/library.rs](crates/face-control/src/library.rs)
  - 姿态与序列
- [src/App.tsx](src/App.tsx)
  - 前端控制台 UI
- [docs/setup_guide_zh.md](docs/setup_guide_zh.md)
  - 环境配置与部署文档
- [HANDOFF.md](HANDOFF.md)
  - 当前进度、架构决策与后续实施计划

## 开发检查

提交前需全部通过：

```bash
npm run lint                                   # Biome（TS）
cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
python3.11 -m venv .venv && .venv/bin/pip install --group dev -e clients/python   # 首次
.venv/bin/ruff check raspi scripts clients tools && .venv/bin/ruff format --check raspi scripts clients tools && .venv/bin/pytest
```

## 当前建议工作流

1. 修改 [config/face.toml](config/face.toml)，同步到树莓派
2. 启动树莓派执行器（Python 3.11+）
3. 启动 `npm run tauri dev`
4. 在 UI 中连接 `<pi-ip>:6000`
5. 开始单通道或多通道校准

## 当前边界

目前这套系统适合：

- 标定
- 结构联调
- 数据采集控制
- 后续接入更复杂控制算法前的底座搭建

目前不负责：

- 自动表情求解
- 视觉驱动表情映射
- ROS2 联动控制链路

这些可以在当前控制台稳定之后，作为下一层叠加上去。
