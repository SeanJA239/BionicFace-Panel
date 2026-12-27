import { useEffect, useRef, useState } from "react";
import {
  ACTIVE_CHANNELS,
  CHANNEL_LABELS,
  jawPair,
  masterRange,
  REGIONS,
  regionChannels,
} from "./channels";
import {
  type MotorChannel,
  type RuntimeState,
  releaseManual,
  setMotorTarget,
  type UdpControlFrame,
} from "./tauri";

export type Verdict = { status: "pass" | "fail" | null; note: string };

/** Wizard progress, kept by App so it survives switching pages. */
export type VerifyState = {
  step: number;
  /** Jog amplitude as a fraction of each side's travel from neutral. */
  amplitude: number;
  verdicts: Record<string, Verdict>;
};

export const INITIAL_VERIFY_STATE: VerifyState = { step: 0, amplitude: 0.1, verdicts: {} };

const STEPS = ["连接检查", "逐通道点动", "相机", "验证报告"];
const WATCHDOG_KEY = "watchdog";
const WATCHDOG_LABEL = "断线约 0.5 秒后舵机自动断电";
const AMPLITUDES = [0.05, 0.1, 0.15, 0.2, 0.3];
/** face-control moves each target at most 2 degrees per 10 ms tick. */
const DEGREES_PER_MS = 0.2;
const SETTLE_MS = 350;

const channelKey = (id: number) => `ch${id}`;
const EMPTY: Verdict = { status: null, note: "" };

/** Logical targets for one jog: neutral, a small step each way, neutral. A
 * coupled jaw master steps within the range its follower can match. */
function jogTargets(channels: MotorChannel[], id: number, amplitude: number): number[] {
  const channel = channels[id];
  const [min, max] = jawPair(channels, id)
    ? masterRange(channels, id)
    : [channel.minLogical, channel.maxLogical];
  const neutral = channel.neutralLogical;
  const up = neutral + amplitude * (max - neutral);
  const down = neutral - amplitude * (neutral - min);
  return [neutral, up, down, neutral].map((value) => Math.min(max, Math.max(min, value)));
}

/** Motors in a verification item: a coupled jaw pair counts as one item. */
const itemMotors = (channels: MotorChannel[], id: number): number[] =>
  jawPair(channels, id) ?? [id];

const itemLabel = (channels: MotorChannel[], id: number) =>
  itemMotors(channels, id)
    .map((motor) => CHANNEL_LABELS[motor])
    .join(" + ");

type Props = {
  channels: MotorChannel[];
  runtime: RuntimeState;
  lastFrame: UdpControlFrame | null;
  state: VerifyState;
  onChange: (update: (state: VerifyState) => VerifyState) => void;
  onRuntime: (runtime: RuntimeState) => void;
  onStatus: (message: string) => void;
  onHoverChannel: (motorId: number | null) => void;
};

export function VerifyPage({
  channels,
  runtime,
  lastFrame,
  state,
  onChange,
  onRuntime,
  onStatus,
  onHoverChannel,
}: Props) {
  const connected = Boolean(runtime.endpoint);
  const [jogging, setJogging] = useState<number | null>(null);
  const [copied, setCopied] = useState(false);
  const cancel = useRef(false);
  const verdict = (key: string) => state.verdicts[key] ?? EMPTY;
  const setVerdict = (key: string, change: Partial<Verdict>) =>
    onChange((current) => ({
      ...current,
      verdicts: { ...current.verdicts, [key]: { ...EMPTY, ...current.verdicts[key], ...change } },
    }));
  const setStep = (step: number) => onChange((current) => ({ ...current, step }));

  const jog = async (id: number) => {
    const motors = itemMotors(channels, id);
    const label = itemLabel(channels, id);
    cancel.current = false;
    setJogging(id);
    const previous = new Map(motors.map((motor) => [motor, runtime.targetLogical[motor]]));
    try {
      for (const target of jogTargets(channels, id, state.amplitude)) {
        if (cancel.current) break;
        // Only the master is commanded; the backend derives the follower.
        const next = await setMotorTarget(id, target);
        onRuntime(next);
        let largest = 0;
        for (const motor of motors) {
          const logical = next.targetLogical[motor];
          largest = Math.max(largest, Math.abs(logical - (previous.get(motor) ?? logical)));
          previous.set(motor, logical);
        }
        const wait = largest / DEGREES_PER_MS + SETTLE_MS;
        const until = Date.now() + wait;
        while (!cancel.current && Date.now() < until) {
          await new Promise((resolve) => setTimeout(resolve, 50));
        }
      }
    } catch (error) {
      onStatus(String(error));
    } finally {
      try {
        // Neutral on the master puts the follower at its neutral too, and
        // releasing the master releases the pair.
        onRuntime(await setMotorTarget(id, channels[id].neutralLogical));
        onRuntime(await releaseManual(id));
        onStatus(cancel.current ? `已停止点动，${label}已回中并释放` : `${label}点动完成`);
      } catch (error) {
        onStatus(String(error));
      }
      setJogging(null);
    }
  };

  // Leaving the page mid-jog stops it; the jog's own cleanup recentres.
  useEffect(
    () => () => {
      cancel.current = true;
    },
    [],
  );

  // Followers are verified together with their master.
  const items = ACTIVE_CHANNELS.filter((id) => jawPair(channels, id)?.[1] !== id);
  const keys = [...items.map(channelKey), WATCHDOG_KEY];
  const passed = keys.filter((key) => verdict(key).status === "pass").length;
  const failed = keys.filter((key) => verdict(key).status === "fail");
  const untested = keys.length - passed - failed.length;
  const describe = (key: string) => {
    if (key === WATCHDOG_KEY) return WATCHDOG_LABEL;
    const motors = itemMotors(channels, Number(key.slice(2)));
    const names = motors.map((motor) => channels[motor]?.name).join(" + ");
    const paired = motors.length > 1 ? "，成对验证" : "";
    return `#${motors.join("+#")} ${itemLabel(channels, motors[0])}（${names}${paired}）`;
  };
  const statusText = (value: Verdict) =>
    value.status === "pass" ? "正常" : value.status === "fail" ? "有问题" : "未测";

  const marks = (key: string) => {
    const value = verdict(key);
    return (
      <span className="verdict">
        <button
          type="button"
          aria-pressed={value.status === "pass"}
          className={value.status === "pass" ? "pass on" : "pass"}
          onClick={() => setVerdict(key, { status: value.status === "pass" ? null : "pass" })}
        >
          正常
        </button>
        <button
          type="button"
          aria-pressed={value.status === "fail"}
          className={value.status === "fail" ? "fail on" : "fail"}
          onClick={() => setVerdict(key, { status: value.status === "fail" ? null : "fail" })}
        >
          有问题
        </button>
      </span>
    );
  };

  const report = [
    "BionicFace 硬件验证报告",
    `时间：${new Date().toLocaleString("zh-CN", { hour12: false })}`,
    `树莓派：${runtime.endpoint ?? "未连接"}`,
    `会话日志：${runtime.session?.id ?? "无"}`,
    `点动幅度：中性位两侧行程的 ${Math.round(state.amplitude * 100)}%`,
    `结果：正常 ${passed} 项，有问题 ${failed.length} 项，未测 ${untested} 项`,
    "",
    "有问题：",
    ...(failed.length
      ? failed.map(
          (key) => `- ${describe(key)}${verdict(key).note ? `：${verdict(key).note}` : ""}`,
        )
      : ["- 无"]),
    "",
    "逐项结果：",
    ...keys.map(
      (key) =>
        `${describe(key)}：${statusText(verdict(key))}${verdict(key).note ? `（${verdict(key).note}）` : ""}`,
    ),
  ].join("\n");

  return (
    <>
      <h2>硬件验证</h2>
      <div className="steps">
        {STEPS.map((name, index) => (
          <button
            type="button"
            key={name}
            aria-pressed={index === state.step}
            onClick={() => setStep(index)}
          >
            {index + 1}. {name}
          </button>
        ))}
      </div>

      {jogging !== null ? (
        <div className="jog-banner" role="status">
          <span>
            正在点动 <strong>{itemLabel(channels, jogging)}</strong>，看真机动作是否正确
          </span>
          <button
            type="button"
            className="stop"
            onClick={() => {
              cancel.current = true;
            }}
          >
            停止并回中
          </button>
        </div>
      ) : null}

      {state.step === 0 ? (
        <>
          <p className="muted">这一步只读取状态，不会让任何舵机运动。</p>
          <table className="check-table">
            <tbody>
              <tr>
                <td>树莓派有响应</td>
                <td>{connected ? <span className="ok">通过</span> : "待连接"}</td>
              </tr>
              <tr>
                <td>两边的标定文件一致</td>
                <td>
                  {connected ? <span className="ok">通过</span> : "待连接"}
                  <small className="muted"> 连接时会核对，不一致会拒绝连接</small>
                </td>
              </tr>
              <tr>
                <td>正在发送控制帧</td>
                <td>
                  {connected && lastFrame ? (
                    <span className="ok">第 {lastFrame.frameId} 帧</span>
                  ) : (
                    "未发送"
                  )}
                  <small className="muted"> 每秒 {runtime.heartbeatHz} 帧</small>
                </td>
              </tr>
              <tr>
                <td>会话日志</td>
                <td title={runtime.session?.dir}>{runtime.session?.id ?? "连接后自动创建"}</td>
              </tr>
              <tr>
                <td>在用通道</td>
                <td>
                  {ACTIVE_CHANNELS.filter((id) => channels[id]?.enabled).length} 个启用
                  {runtime.disabledMotorIds.length ? (
                    <small className="muted">
                      {" "}
                      · 未启用 #{runtime.disabledMotorIds.join("、#")}
                    </small>
                  ) : null}
                </td>
              </tr>
              <tr>
                <td>
                  {WATCHDOG_LABEL}
                  <br />
                  <small className="muted">
                    需要人工观察：断开连接或关闭本程序后，看舵机是否很快放松
                  </small>
                </td>
                <td>{marks(WATCHDOG_KEY)}</td>
              </tr>
            </tbody>
          </table>
          <p>
            {connected ? (
              <button type="button" className="primary" onClick={() => setStep(1)}>
                下一步
              </button>
            ) : (
              <span className="muted">先在左下角连接树莓派。</span>
            )}
          </p>
        </>
      ) : state.step === 1 ? (
        <>
          <p className="muted">
            点“点动”后，该通道从中性位向两侧各动一小步再回中，然后交还控制。看真机动作是否正确，再标记结果；有问题时写一句备注。
          </p>
          <div className="jog-settings">
            <label htmlFor="jog-amplitude">点动幅度</label>
            <select
              id="jog-amplitude"
              value={state.amplitude}
              disabled={jogging !== null}
              onChange={(event) =>
                onChange((current) => ({ ...current, amplitude: Number(event.target.value) }))
              }
            >
              {AMPLITUDES.map((value) => (
                <option key={value} value={value}>
                  行程的 {Math.round(value * 100)}%
                </option>
              ))}
            </select>
            <small className="muted">
              已测 {items.filter((id) => verdict(channelKey(id)).status).length} / {items.length}
            </small>
          </div>
          {!connected ? (
            <p className="notice">未连接树莓派：点动需要真机，按钮已禁用。仍可标记和写备注。</p>
          ) : null}
          <table className="jog-table">
            <tbody>
              {REGIONS.flatMap((region) => [
                <tr key={region.key} className="group-row">
                  <th colSpan={4}>{region.name}</th>
                </tr>,
                ...regionChannels(region.rows)
                  .filter((id) => items.includes(id))
                  .map((id) => {
                    const channel = channels[id];
                    const key = channelKey(id);
                    if (!channel) return null;
                    const motors = itemMotors(channels, id);
                    const [, up, down] = jogTargets(channels, id, state.amplitude);
                    const reason = !connected
                      ? "连接树莓派后才能点动"
                      : !channel.enabled
                        ? "该通道未启用"
                        : jogging !== null
                          ? "等当前点动结束"
                          : `${down.toFixed(1)} ↔ ${up.toFixed(1)}`;
                    return (
                      <tr
                        key={id}
                        className={jogging === id ? "jogging" : undefined}
                        onMouseEnter={() => onHoverChannel(id)}
                        onMouseLeave={() => onHoverChannel(null)}
                      >
                        <td
                          title={
                            motors.length > 1
                              ? `机械成对，一起点动、一起记录：${motors.map((motor) => `#${motor} ${channels[motor].name}`).join("、")}`
                              : `#${id} ${channel.name}`
                          }
                        >
                          {itemLabel(channels, id)}
                          <small className="muted"> #{motors.join("+")}</small>
                        </td>
                        <td>
                          <button
                            type="button"
                            disabled={!connected || !channel.enabled || jogging !== null}
                            title={reason}
                            onClick={() => void jog(id)}
                          >
                            {jogging === id ? "点动中…" : "点动"}
                          </button>
                        </td>
                        <td>{marks(key)}</td>
                        <td>
                          <input
                            className="note"
                            placeholder="备注"
                            aria-label={`${itemLabel(channels, id)}备注`}
                            value={verdict(key).note}
                            onChange={(event) => setVerdict(key, { note: event.target.value })}
                          />
                        </td>
                      </tr>
                    );
                  }),
              ])}
            </tbody>
          </table>
        </>
      ) : state.step === 2 ? (
        <>
          <p className="muted">
            相机检查（画面、曝光与对焦锁定、人脸关键点）由数据采集功能提供，后续版本加入。
          </p>
          <p>
            <button type="button" className="primary" onClick={() => setStep(3)}>
              下一步
            </button>
          </p>
        </>
      ) : (
        <>
          <p className="summary">
            <strong>{passed}</strong> 项正常，
            <strong className={failed.length ? "bad" : undefined}>{failed.length}</strong>{" "}
            项有问题，<strong>{untested}</strong> 项未测。
          </p>
          {failed.length ? (
            <ul className="problems">
              {failed.map((key) => (
                <li key={key}>
                  {describe(key)}
                  {verdict(key).note ? <span className="muted">：{verdict(key).note}</span> : null}
                </li>
              ))}
            </ul>
          ) : null}
          <textarea className="report" readOnly value={report} aria-label="验证报告" />
          <p>
            <button
              type="button"
              className="primary"
              onClick={async () => {
                try {
                  await navigator.clipboard.writeText(report);
                  setCopied(true);
                  setTimeout(() => setCopied(false), 1500);
                } catch (error) {
                  onStatus(String(error));
                }
              }}
            >
              {copied ? "已复制" : "复制报告"}
            </button>{" "}
            <small className="muted">保存为文件需要后续版本支持，现在请复制后粘贴发送。</small>
          </p>
        </>
      )}
    </>
  );
}
