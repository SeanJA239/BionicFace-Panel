# BionicFace Panel 交接与实施计划

> 最后更新：2026-11-17
>
> 当前分支：`feat/algorithm-input`
>
> 第五阶段起点：`1b70c82 docs(handoff): record current state and algorithm integration plan`

本文档是项目的持续交接记录。凡是改变架构、协议、运行方式、配置、日志格式或实施计划的 commit，都必须在同一个 commit 中更新本文档的「当前状态」「实施进度」「决策与风险」等相关章节。

## 1. 项目定位

BionicFace Panel 当前首先是一套仿生人脸硬件标定、结构联调和可重复数据采集工具，而不是 AI 表情求解器。

主控制链路为：

```text
React / face-ctl
       │
       ▼
face-control（限位、补偿、仲裁、插值、日志）
       │ UDP JSON，100 Hz
       ▼
Raspberry Pi（会话校验、看门狗、PCA9685 执行）
       │
       ▼
33 路舵机（28/29 退役）
```

The executor rejects out-of-range frames before writing changed outputs. The host owns offsets, arbitration, playback and algorithm mapping. See [hardware handoff](docs/hardware.md) for commissioning and diagnostics.

## 2. 当前仓库状态

### 2.1 已完成能力

| 阶段               | 状态   | 提交                             | 结果                                                                              |
| ------------------ | ------ | -------------------------------- | --------------------------------------------------------------------------------- |
| 基础安全与控制循环 | 已完成 | `f7cc936`～`92249bd`             | 100 Hz 控制线程、单调帧号、树莓派看门狗、统一 360° `actuation_range`              |
| 1. 统一配置        | 已完成 | `e09c00d`                        | 上位机和树莓派都读取 `config/face.toml`；握手比对 SHA-256；同一时间只接受一个宿主 |
| 2. 数据记录与回放  | 已完成 | `ddc465b`                        | 每次连接独立日志会话、配置快照、姿态库、关键帧序列回放                            |
| 3. 控制核心拆分    | 已完成 | `9e1831b`、`d606105`             | `face-control` 不依赖 Tauri；图形界面和 `face-ctl` 复用同一核心                   |
| 4. 多来源仲裁      | 已完成 | `5c4bc2a`                        | 按电机仲裁手动与回放来源；手动可临时接管单个电机                                  |
| 5. Python 算法接入 | 实施中 | `2b15846`、`800abee`、`dec9f8c`、6.4 本提交 | 核心、共享 WebSocket 服务、两个宿主及 Python 客户端已完成；待 6.5 端到端验收 |

上述提交是从 `fix/alignment` 到 `feat/arbitration` 的连续历史。当前还未合并到 `main`。

### 2.2 当前运行组件

- `src-tauri`：桌面宿主。React 通过 Tauri 命令调用 `face-control`，并由本机直接连接树莓派。
- `crates/face-control`：同步 Rust 库，拥有 100 Hz 心跳线程、配置、仲裁、回放和日志；没有 Tauri 依赖。
- `crates/face-control-server`：共享异步 WebSocket 输入服务，负责临时令牌鉴权、单算法客户端、协议校验和 500 ms 目标超时；持有同一个 `Arc<ControlService>`，不复制控制状态。
- `crates/face-ctl`：无界面宿主，可执行姿态 / 序列，或用 `serve` 常驻运行算法输入服务。
- `raspi`：Python 3.11+ 执行器，负责握手、单宿主会话、UDP 帧校验、PCA9685 输出和 0.5 秒链路看门狗。
- `clients/python`：纯 Python 同步算法客户端 `bionic_face_client`，只做握手、完整快照、ack、release 和关闭。
- `tools`：相机锁参与测量工具，以及自建模采集 `collect_dataset.py`。采集器是一个普通算法客户端（`clientId` 为 `collect-dataset`），按 25 Hz 重发完整快照保持控制权，并跟随宿主的 `frames.jsonl` 判断到位：被采通道的 owner 均为 `algorithm` 且 `applied` 与 `Channel.applied_from_normalized` 相差不超过 0.5°。会话目录按 `configSha256` 匹配并要求日志仍在增长。每个样本另存同一次推理得到的 `blendshapes`（原始分数，未减静息基线）和 `head_transform`（4×4 矩阵；MediaPipe 用自带的默认相机而非本机内参，平移不是真实尺度，旋转只适合同一机位内比较差值），未检出人脸时均为 null。这些工具从 `main` 恢复，相机工具除按本仓库 Ruff 配置重新格式化外未改动；`dataset_browser.py` 改为读取 `target_normalized` 并从中点画 `[-1, 1]` 条形。采样计划在 `sampling.py`：`random` 为拉丁超立方，`sweep` 逐通道扫描，两者都插入中性帧（样本的 `kind`）；中性位贴着限位的通道只采可动的一侧；结束或 Ctrl+C 时先回中性再释放。`--unlocked-camera` 供 macOS 测试流程，不锁参，manifest 和样本均记 `camera_locked: false`；`servo_server.py --dry-run` 不加载 PCA9685 驱动。`analyze_session.py` 以鼻梁和眼角做相似对齐，噪声阈值取自本会话相邻中性帧。

### 2.3 配置与同步

`config/face.toml` 是唯一标定源，但在上位机和树莓派上各有一份本地副本。两端不是远程读取对方的文件。

连接时：

1. 上位机发送 `hello`。
2. 树莓派回复本机 `face.toml` 的 SHA-256。
3. 哈希不同则上位机拒绝进入控制状态。

修改标定后，必须通过 git 或文件同步将同一份 `face.toml` 放到两台机器上，并重启两端。

每个电机可选 `neutral`（静息物理角度，必须在 `limits` 内，缺省取中点）。归一化值 `0` 映射到它，`-1` / `+1` 分别映射到两侧限位，所以两侧行程可以不对称。同时省略 `board` 和 `channel` 表示退役：编号保留，宿主按 disabled 处理并保持中性，树莓派不写其输出口，该口可分配给其他电机。

### 2.4 时间与日志语义

每次连接树莓派都会建立新的日志会话：

- `timestampNs` / `timestampRfc3339` 是墙钟时间，用于跨会话排序及和外部设备对齐，可能受系统校时影响。
- `monotonicNs` 从本次连接会话开始计时，只保证同一会话内不回跳；下一次连接会从 0 重新开始。
- `frames.jsonl` / `frames.csv` 记录实际角度、逻辑目标和每个电机的控制者。
- `events.jsonl` 记录姿态、回放、连接、滑条接管和交还事件；回放事件包含曾被手动覆盖的电机名。

### 2.5 当前仲裁规则

当前优先级为：

```text
Manual > Playback > Algorithm
```

- 滑条只接管对应电机。
- 手动接管释放后，如果回放仍持有该电机的控制权，则立即回落到回放目标；否则保持最后目标。
- 「应用姿态」和「Center All」是整脸手动命令，会停止回放并接管全部电机。
- 启动序列会收回该序列所使用电机的既有手动接管；这是用户显式启动回放的语义。

### 2.6 已验证状态

截至当前提交，最近一次完整检查结果为：

- Rust：`cargo fmt --all --check`、workspace Clippy、32 个 `face-control` 测试、2 个 `face-control-server` WebSocket 集成测试及 3 个宿主边界 / 生命周期测试通过。
- Python：Ruff、23 个 pytest 测试通过。
- TypeScript：Biome、`tsc`、Vite build 通过。
- 端到端：使用假的 `ServoKit` 验证过配置握手、单宿主互斥、`bye`、看门狗、姿态 / 回放、会话日志及逐电机 owner。

尚未完成：

- 真正的 Raspberry Pi + PCA9685 + 舵机联调。
- 新增姿态 / 回放 / owner UI 的人工视觉检查。
- 360° 量程下的全通道重新标定。

## 3. 已确认的部署模型

Python 算法和图形界面可能位于同一台机器，也可能位于不同机器。统一规则是：**直接连接树莓派的进程是控制宿主，算法只连接控制宿主。**

### 3.1 同机模式

```text
工作站
├─ BionicFace Panel（控制宿主 + 算法输入服务）── UDP ──> 树莓派
└─ Python 算法 ── WebSocket localhost ──────────┘
```

### 3.2 分机模式

```text
界面电脑：BionicFace Panel（控制宿主 + 算法输入服务）── UDP ──> 树莓派
                         ▲
                         └──── WebSocket / 局域网 ──── Python 算法工作站
```

### 3.3 无界面模式

```text
工作站：face-ctl serve（控制宿主 + 算法输入服务）── UDP ──> 树莓派
                         ▲
                         └──── WebSocket localhost ──── Python 算法
```

不支持同时存在两个直连树莓派的控制宿主；树莓派现有会话机制会拒绝第二个宿主。

## 4. 第 5 阶段的方案选择

### 4.1 选择

采用「独立算法输入服务 + 纯 Python 客户端」：

- 服务端作为宿主适配层运行，内部调用同一个 `face-control::ControlService`。
- Algorithms can send calibrated `angles` or normalized `targets` directly over WebSocket JSON without importing the Python client.
- Tauri 宿主和 `face-ctl serve` 复用同一个服务端 crate。
- `face-control` 保持不了解 WebSocket、Tauri 和 Python。

该服务是实验室局域网 / 本机服务，不是云端服务，也不经过公网。

### 4.2 未选择的方案

- **Python / Rust 绑定（PyO3）**：算法进程会成为唯一控制宿主，不便于另一台电脑上的界面参与仲裁；Python 版本和平台变化后还需要重新构建 wheel。
- Direct UDP to the Pi bypasses host arbitration, interpolation and logging. Use the authenticated WebSocket endpoint for algorithm commands.
- **远程 UI 连接常驻服务**：当前没有实际需求，会显著扩大状态同步和权限模型；本阶段不做。
- **云端控制服务**：100 Hz 硬件控制不应依赖公网可用性和时延；本阶段不做。

### 4.3 前置条件

- 不依赖云服务、第三方账号或 API key。
- 控制宿主需要现有 Rust 工具链；Tauri 模式还需要现有 Node.js 环境。
- Python 算法环境需要 Python 3.11+，不需要 Rust 工具链。
- 双机模式要求控制宿主、算法工作站和树莓派位于可互通的可信局域网。

## 5. 算法输入协议设计

### 5.1 传输与监听

- 传输：WebSocket，JSON 文本消息，协议版本 `1`。
- 默认监听：`127.0.0.1:7000`，即本机回环地址。
- 局域网模式：用户显式开启后监听 `0.0.0.0:7000`。
- 同一时间只接受一个算法客户端；第二个客户端收到明确错误后关闭。
- 每次启动算法输入服务都生成 256 位随机令牌。令牌在 WebSocket 建连后的第一条 `hello` 消息中发送，不放入 URL 或命令行参数。
- Tauri 界面显示 / 复制令牌；`face-ctl serve` 输出令牌。Python 客户端从参数或环境变量 `BIONIC_FACE_TOKEN` 获取。
- 当前不做 TLS。局域网令牌用于防止误连和普通未授权写入，不抵御同网段抓包；不可信网络必须使用 VPN 或 SSH 隧道，禁止将端口暴露到公网。

### 5.2 客户端消息

第一条消息必须是：

```json
{
  "type": "hello",
  "protocolVersion": 1,
  "clientId": "expression-model",
  "token": "<ephemeral token>"
}
```

目标消息采用**完整快照语义**：`values` 中省略的电机会释放算法来源的控制权，不沿用上一个算法值。

```json
{
  "type": "targets",
  "sequence": 42,
  "values": {
    "eye_left_upper": 0.6,
    "jaw_left": -0.2
  }
}
```

Alternatively, send `{"type":"angles","sequence":43,"values":{"eyebrow_left_inner":170}}`. Angles use the `welcome` channel's `minApplied..maxApplied` scale, including its offset. The server subtracts that offset before passing the target to the shared logical control path. Both forms replace the algorithm snapshot atomically and share one sequence counter and timeout.

- `sequence` 在一次连接内必须严格递增。
- 电机使用 `face.toml` 中的名字，不使用板号或 PCA9685 通道。
- `targets` values must be finite and within `[-1, 1]`. `angles` values must be finite and within the channel's calibrated output limits.
- 未知或 disabled 电机使整条消息失败，不做部分应用。
- 一条合法 `targets` 消息原子更新算法来源持有的全部电机。
- 客户端可发送 `{"type":"release"}` 主动释放算法来源持有的全部电机并保持连接。

### 5.3 服务端消息

握手成功：

```json
{
  "type": "welcome",
  "protocolVersion": 1,
  "configSha256": "<face.toml sha256>",
  "algorithmTimeoutMs": 500,
  "channels": [{ "id": 0, "name": "eyebrow_right_inner", "enabled": true }]
}
```

每次目标更新返回：

```json
{ "type": "ack", "sequence": 42 }
```

错误返回：

```json
{
  "type": "error",
  "code": "invalid_target",
  "message": "jaw_left must be between -1 and 1",
  "fatal": false
}
```

版本不兼容、令牌错误和已有客户端占用属于致命错误，服务端发送错误后关闭连接。

### 5.4 归一化映射

算法值由控制核心按中位分段映射到逻辑值：

```text
-1 -> minLogical
 0 -> neutralLogical
+1 -> maxLogical
```

中位两侧分别线性插值。这能处理上下行程不对称的电机，并保持算法与具体角度、offset 和舵机更换解耦。映射完成后仍经过现有 `logical_to_applied` 安全约束。

### 5.5 超时与故障语义

- 默认 `algorithm_timeout = 500 ms`，属于宿主运行设置，不写入硬件标定文件 `face.toml`。
- Only valid `targets` or `angles` snapshots refresh the timeout. WebSocket ping and pong do not.
- 超时、客户端断开或主动 `release` 都释放算法来源持有的全部电机，并记录事件。
- 释放后，有下层来源时回落到下层；没有下层来源时保持最后目标，不自动回中位。
- 控制宿主进程崩溃时，树莓派现有 0.5 秒 UDP 看门狗关闭 PWM，这是最终硬件兜底。

## 6. 第 5 阶段实施计划

该阶段预计涉及 8 个以上文件，并新增 1 个共享服务端 crate 和 1 个 Python 客户端包。按以下顺序拆成可独立回滚的 commit；每个 commit 同步更新本文档。

### 6.1 核心加入 Algorithm 来源与归一化接口（已完成）

commit：`feat(control): add normalized algorithm targets`

修改：

- `crates/face-control/src/protocol.rs`
  - 增加 `Source::Algorithm`。
- `crates/face-control/src/arbiter.rs`
  - 优先级变为 `Manual > Playback > Algorithm`。
- `crates/face-control/src/config.rs`
  - 增加经过验证的归一化值到逻辑值映射。
  - 电机名现在必须非空且全局唯一。
- `crates/face-control/src/control.rs`
  - 增加最小公开 API：`set_algorithm_targets(snapshot)` 和 `release_algorithm(reason)`。
  - 一次调用原子替换算法来源持有的全部电机。
  - 控制事件先批量写入日志，再执行不会失败的状态变更；API 返回日志错误时控制状态保持不变。
- `crates/face-control/src/session_log.rs`
  - owner 支持 `algorithm`，并增加算法连接 / 释放 / 超时事件类型。

验收：

- `-1/0/1` 在不对称行程上分别精确映射到下限 / 中位 / 上限。
- 手动接管算法电机后，释放手动会回落到最新算法目标。
- 回放覆盖算法；回放结束后回落到算法。
- 算法快照省略某通道后，该通道的算法控制权被释放。
- 非有限值、越界值、未知和 disabled 电机均在边界处整条拒绝。

### 6.2 新增共享算法输入服务

状态：已完成，commit `feat(server): add authenticated algorithm websocket`。

新增 `crates/face-control-server`：

- 使用异步 WebSocket 服务承载第 5 节协议。
- 依赖 `Arc<ControlService>`，不复制控制状态。
- 提供 `ServerConfig`、`ServerHandle` 和显式 shutdown。
- 默认使用本机回环地址；LAN 监听地址必须由宿主显式传入。
- 管理单客户端、临时令牌、严格递增的 `sequence` 和 500 ms 目标超时。
- 协议消息使用带 tag 的 Serde enum，在反序列化边界一次性校验后再进入核心。
- WebSocket 路径为 `/v1/control`，单条消息和单帧上限均为 64 KiB；客户端须在 2 秒内发送 `hello`。
- 同时升级和握手中的连接最多 16 个；未鉴权连接不会占用唯一算法客户端名额，鉴权后才进行单客户端仲裁。
- `ServerHandle::shutdown` 会通知活动连接以 `serverStopped` 原因释放算法控制权，等待连接任务退出后再释放监听端口。
- 所有 WebSocket 写入均有 1 秒期限；日志写入失败不会阻止释放算法控制权，但会通过 `ServerStatus::last_error` 和 shutdown 错误上报。
- `ServerHandle::status` 提供当前 `clientId`、超时状态、最近合法目标距今时间和最近清理错误，供两个宿主直接展示。

依赖在实施时用 Cargo 添加，不手改版本号。服务端使用 Tokio、Axum 的 WebSocket 支持、`futures-util` 和 `rand`；实现前通过包管理器选择当时的当前稳定版本。

验收：

- 正确令牌和版本能连接并收到 `welcome`。
- 错误令牌、错误版本和第二客户端会收到致命错误并断开。
- 格式错误的 JSON 和无效目标不会改变任何控制权，也不会刷新超时。
- 500 ms 内没有合法目标时释放算法控制权；连接仍可保留，下一条合法快照可重新接管。
- 服务关闭后端口立即释放，算法控制权也被清理。

### 6.3 接入两个宿主

状态：已完成，commit `feat(host): expose algorithm input from panel and face-ctl`。

Tauri：

- 将宿主持有的 `ControlService` 改为共享 `Arc`，核心 API 不引入 Tauri 类型。
- 新增启动 / 停止算法输入、查询状态的 Tauri command。
- 只有连接树莓派后才能启用算法输入；断开树莓派时关闭算法客户端并停止服务。
- UI 增加监听地址、端口、启停、局域网开关、令牌复制、客户端状态和超时状态。

`face-ctl`：

- 增加常驻子命令：

```bash
cargo run -p face-ctl -- \
  --pi 192.168.1.50:6000 \
  serve --listen 127.0.0.1:7000
```

- 只有提供 `--lan` 才允许监听非本机回环地址。
- 启动顺序为：加载配置和库 → 连接树莓派 → 启动算法服务。
- Ctrl+C 依次关闭算法服务、释放算法控制权、向树莓派发送 `bye`、结束日志会话。

验收：

- 同机模式通过 `127.0.0.1` 控制。
- 分机模式在显式开启 LAN 后通过界面电脑的局域网 IP 控制。
- 未开启 LAN 时，其他机器不能建立连接。
- Tauri 和 `face-ctl serve` 均生成相同的日志与 owner 语义。

实现补充：

- 桌面端重新连接或断开树莓派前会先停止算法输入；未连接树莓派时后端拒绝启动服务。
- 连接、断开、服务启停和应用退出共用一个宿主操作锁；窗口退出会等待服务 shutdown，再向树莓派发送 `bye`。
- 桌面端使用 `127.0.0.1` / `0.0.0.0` 明确区分本机和 LAN 模式，端口由用户设置。
- `face-ctl serve` 默认 `127.0.0.1:7000`；非回环地址缺少 `--lan` 时在连接树莓派前拒绝启动。
- `ServerHandle` 被意外丢弃时也会发出停止信号；正常 Tauri 停止、断开和 CLI `Ctrl+C` 仍显式等待 shutdown 完成，CLI 的 `serve` 从配置加载和 Pi 握手前就开始监听中断。
- 普通状态轮询不返回令牌；令牌只在启动结果或用户显式 Reveal / Copy 时交给主 WebView，界面默认遮蔽。Tauri 生产 / 开发 WebView 均启用 CSP。
- React 状态轮询使用串行 `setTimeout`，并以 generation 丢弃与启停操作交错的旧响应。

### 6.4 提供纯 Python 客户端

状态：已完成，commit `feat(python): add algorithm client`。

新增 `clients/python` 包：

- `FaceClient` 负责握手、发送完整目标快照、等待 ack、主动 release 和关闭。
- 支持同步算法主循环；网络 I/O 在客户端内部管理，不要求算法改写成 async。
- 令牌优先从显式参数读取，其次读取 `BIONIC_FACE_TOKEN`；不写入日志。
- 提供最小示例：30 Hz 正弦驱动一个电机，并在退出时 release。
- 提供连接失败、协议错误、超时和服务端拒绝的明确 Python 异常。

依赖在实施时用 Python 包管理器添加。客户端使用 `websockets` 的同步 API，实现前通过包管理器选择当时的当前稳定版本。

验收示例目标形态：

```python
from bionic_face_client import FaceClient

with FaceClient("ws://127.0.0.1:7000", token=token) as face:
    face.send_targets({"eye_left_upper": 0.6, "jaw_left": -0.2})
```

实现补充：

- 包位于 `clients/python/src/bionic_face_client`，依赖 `websockets`（17.x 同步 API），用 `pip install -e clients/python` 安装；示例为 `clients/python/examples/sine.py`。
- URL 未带路径时自动补 `/v1/control`，因此 `ws://127.0.0.1:7000` 与完整地址等价。
- 异常层级：`FaceClientError` 下分 `FaceConnectionError`、`FaceTimeoutError`、`FaceProtocolError`、`FaceServerError`（带 `code` / `fatal`）；致命错误时客户端同时关闭连接。
- 每个请求在锁内发送并等待自己的 ack，客户端可被多个线程共用（例如主循环设置目标、后台线程按 25 Hz 重发保持控制权）。
- `welcome` 解析为 `Welcome` / `Channel`；`Channel.applied_from_normalized` 与核心 `logical_from_normalized` + `logical_to_applied` 逐步对应，供调用方预测到位角度。与 `face-ctl serve` + 假 `ServoKit` 联调时，到位后与帧日志的 `applied` 误差为 0。
- 客户端测试在 `clients/python/tests`，已纳入根目录 `pytest`。

### 6.5 端到端与部署验收

建议 commit：`test(e2e): verify Python algorithm control path`

自动检查：

```text
Python client
  -> WebSocket server
  -> face-control arbitration / normalization / interpolation / log
  -> UDP
  -> fake ServoKit executor
```

必须覆盖：

- 正常驱动与 ack。
- Manual > Playback > Algorithm 的接管和回落。
- 算法断连、超时、错误消息和第二客户端。
- 配置哈希不一致导致宿主无法连接树莓派。
- 宿主退出触发 `bye`，树莓派立即释放；宿主崩溃由看门狗释放。
- 日志中 `owner_XX=algorithm`，并存在算法连接、释放和超时事件。

人工双机验收：

1. 界面电脑连接真实树莓派并显式开启 LAN 算法输入。
2. 工作站 Python 客户端使用界面显示的令牌连接。
3. 算法驱动一个安全通道，界面实时显示 owner 为 `algorithm`。
4. 拖动该通道滑条，owner 变为 `manual`；释放后回到算法当前目标。
5. 停止 Python 进程，500 ms 后算法控制权释放，舵机保持最后目标。
6. 检查会话日志和事件日志可完整还原上述过程。

## 7. 配套改进计划

### 7.1 手动干预事件（已完成）

逐帧日志继续记录每帧的 owner 和目标值，`events.jsonl` 已增加以下事件：

- 第一次建立手动控制权时记录 `manualOverrideStarted { motorId, motorName }`。
- 释放手动控制权时记录 `manualOverrideReleased { motorId, motorName }`。
- 滑条连续拖动不重复写事件；具体数值仍由逐帧日志记录。
- 回放结束 / 中断事件增加本次曾被手动覆盖的电机集合，便于筛选标准采集样本。

### 7.2 状态展示

算法输入启用后，界面至少展示：

- 服务是否监听、监听地址和协议版本。
- 是否有算法客户端、`clientId`、最近合法目标距今时间。
- 临时令牌复制按钮；令牌不写入普通日志。
- 每个电机的 owner：`manual` / `playback` / `algorithm` / 空。
- 超时或断开时的明确状态，不静默继续显示「已连接」。

### 7.3 文档

实现完成时同步更新：

- `README.md`：只保留项目用途、三种部署方式和最小运行示例。
- `docs/setup_guide_zh.md`：增加端口、防火墙、令牌、同机 / 双机配置和排障。
- 本文档：将对应阶段改为「已完成」，记录实际 commit、最终依赖和与计划不同之处。

## 8. 明确不在第 5 阶段内的内容

- 视觉模型、表情求解或 Blendshape 到电机的映射算法。
- 第 6 阶段的通道联动规则、每通道速度 / 加速度配置和时间戳轨迹插值。
- 树莓派回执、丢包率和端到端延迟统计。
- ROS2。
- 云端部署、公网穿透和公网控制。
- 远程界面连接 `face-ctl serve`；无界面宿主运行时，另一台电脑上的现有 Tauri 界面不能同时监看或接管。
- 多算法客户端融合；第 5 阶段只允许一个算法客户端。

## 9. 风险与回滚

### 9.1 主要风险

- **错误的归一化映射**：可能把算法中位映射到错误物理位置。必须用不对称行程单元测试，并在真机上从低幅值单通道开始。
- **局域网误暴露**：默认只监听本机回环地址；LAN 必须显式开启并要求临时令牌。端口不得映射到公网。
- **算法卡住但连接未断**：只有合法目标消息刷新 500 ms 超时，WebSocket 保活不能让陈旧目标永久占用。
- **宿主竞争**：仍由树莓派单宿主会话拒绝第二个直连宿主；算法客户端不能直接连接树莓派。
- **360° 标定未完成**：接入算法前必须重新确认所有通道的安全逻辑范围，否则归一化输出虽合法，物理动作仍可能不安全。
- **迁移来的标定尚未上真机复核**：`face.toml` 由 `main` 在 `23d6f39` 的 `raspi/config.py` 生成（限位、offset、中性按 360 量程 ×2，每个电机的注释保留原 180 量程数值）。换算依据是代码：`main` 的每个通道实际按 180 量程驱动，本分支统一 360，两边都用 ServoKit 默认脉宽。上真机前先用 `face-ctl pose neutral` 看静息脸，再逐通道低幅点动确认限位。`feat/eyebrow-wave` 上 2026-09-24 未提交的限位放宽（嘴角 17–20、ch25、ch32）没有迁入；`main` 的下颌联动 26→27 不在控制核心里，只由采集器的 `sampling.py` 约束（27 归一化跟随 26；32 与 25 等度数反向，后者依据 laugh 动作，没有独立实测），其他算法客户端和手动滑条仍可独立驱动这几个电机。另外角度单位变成了「半度」：`MAX_STEP_PER_TICK_DEG = 2` 现在等于物理 1°/tick（100°/s），比 `main` 慢一半。

### 9.2 回滚

第 5 阶段不迁移已有日志、姿态或标定文件。算法输入服务默认关闭，因此每个阶段都可通过关闭服务恢复到当前硬件调试行为。若整个方向撤销，可删除服务端 crate 和 Python 客户端，并移除 `Source::Algorithm`；现有 Manual / Playback 数据和协议不受影响。

## 10. 开发规则与检查

### 10.1 每个相关 commit

1. 更新本文档中的提交号、完成状态、最终行为和偏离计划之处。
2. 行为或公开 API 改变时同步更新 README / setup guide。
3. 不修改与任务无关的未跟踪文件；当前 `mail.md` 属于用户文件。
4. commit 前执行对应检查。

### 10.2 全量检查

```bash
npm run lint
npm run build
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
.venv/bin/ruff check raspi scripts clients tools
.venv/bin/ruff format --check raspi scripts clients tools
.venv/bin/pytest
```

## 11. 下一步

下一步是第 6.5 节端到端与部署验收。服务端协议、Tauri、`face-ctl serve` 与 Python 客户端均已可用。
