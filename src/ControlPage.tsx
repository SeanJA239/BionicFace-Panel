import { useEffect, useRef } from "react";
import { CHANNEL_LABELS, jawPair, masterRange, REGIONS, type RegionKey } from "./channels";
import type { LibrarySummary, MotorChannel, RuntimeState, Source, UdpControlFrame } from "./tauri";

const OWNER_LABEL: Record<Source, string> = {
  manual: "手动",
  playback: "播放",
  algorithm: "算法",
};

type PoseBarProps = {
  runtime: RuntimeState;
  library: LibrarySummary | null;
  onRelease: (motorId: number | null) => void;
  onCenterAll: () => void;
  onApplyPose: (name: string) => void;
};

/** Pose shortcuts under the face on the control page. */
export function PoseBar({ runtime, library, onRelease, onCenterAll, onApplyPose }: PoseBarProps) {
  const manualCount = runtime.owners.filter((owner) => owner === "manual").length;
  return (
    <div className="pose-bar">
      <span className="muted pose-bar-label">姿态</span>
      <span className="pose-chips">
        {library?.poses.map((name) => (
          <button type="button" key={name} onClick={() => onApplyPose(name)}>
            {name}
          </button>
        ))}
        {library && library.poses.length === 0 ? (
          <small className="muted">还没有保存的姿态</small>
        ) : null}
      </span>
      <button type="button" disabled={!manualCount} onClick={() => onRelease(null)}>
        释放手动
      </button>
      <button type="button" className="primary" onClick={onCenterAll}>
        全部回中
      </button>
    </div>
  );
}

type Props = {
  channels: MotorChannel[];
  runtime: RuntimeState;
  lastFrame: UdpControlFrame | null;
  /** Region picked on the face; its group is highlighted and scrolled to. */
  region: RegionKey | null;
  onHoverChannel: (motorId: number | null) => void;
  onSetTarget: (motorId: number, logicalValue: number) => void;
  onRelease: (motorId: number | null) => void;
};

/** Every channel in use, grouped by facial region, one compact row each. */
export function ControlPanel({
  channels,
  runtime,
  lastFrame,
  region,
  onHoverChannel,
  onSetTarget,
  onRelease,
}: Props) {
  const groupRefs = useRef<Partial<Record<RegionKey, HTMLElement | null>>>({});
  useEffect(() => {
    if (region) groupRefs.current[region]?.scrollIntoView({ block: "nearest" });
  }, [region]);

  const slider = (id: number) => {
    const channel = channels[id];
    if (!channel) return null;
    const owner = runtime.owners[id];
    const logical = runtime.targetLogical[id];
    const pair = jawPair(channels, id);
    const follower = pair?.[1] === id;
    const [min, max] =
      pair && !follower ? masterRange(channels, id) : [channel.minLogical, channel.maxLogical];
    const link = pair
      ? follower
        ? `跟随 #${pair[0]} ${CHANNEL_LABELS[pair[0]]}，不能单独拖动（${channel.coupling?.mode === "mirror_degrees" ? "角度等量反向" : "归一化等量反向"}）`
        : `与 #${pair[1]} ${CHANNEL_LABELS[pair[1]]}机械成对：拖动时两只舵机一起动；为让对方不超限，可拖范围是 ${min.toFixed(1)}–${max.toFixed(1)}`
      : null;
    const details = [
      link ? `${link}。规则来自标定文件 face.toml。` : null,
      `#${id} ${channel.name}`,
      `逻辑 ${logical.toFixed(1)} · 实际 ${runtime.currentApplied[id].toFixed(1)}`,
      `范围 ${channel.minLogical.toFixed(1)}–${channel.maxLogical.toFixed(1)} · 中性 ${channel.neutralLogical.toFixed(1)}`,
      channel.board === null
        ? "无输出"
        : `板 ${channel.board} · 通道 ${channel.channel} · offset ${channel.offset.toFixed(1)}`,
      owner ? `当前由${OWNER_LABEL[owner]}控制` : null,
      channel.enabled ? null : "已禁用",
    ]
      .filter(Boolean)
      .join("\n");
    return (
      // biome-ignore lint/a11y/noStaticElementInteractions: hover only mirrors the row on the face; the slider inside stays the control.
      <div
        className={`slider${channel.enabled ? "" : " disabled"}${follower ? " follower" : ""}`}
        key={id}
        title={details}
        onMouseEnter={() => onHoverChannel(id)}
        onMouseLeave={() => onHoverChannel(null)}
      >
        <label htmlFor={`channel-${id}`}>{CHANNEL_LABELS[id] ?? channel.name}</label>
        <span className="link" aria-hidden="true" title={link ?? undefined}>
          {pair ? (follower ? "↳" : "⇄") : null}
        </span>
        <input
          id={`channel-${id}`}
          type="range"
          min={min}
          max={max}
          step={0.5}
          value={logical}
          disabled={!channel.enabled || follower}
          onChange={(event) => onSetTarget(id, Number(event.target.value))}
        />
        <span className="slider-value">{logical.toFixed(1)}</span>
        {owner === "manual" ? (
          <button
            type="button"
            className="owner manual"
            aria-label={`释放${CHANNEL_LABELS[id]}的手动控制`}
            title="手动控制中，点击释放"
            onClick={() => onRelease(id)}
          >
            ×
          </button>
        ) : (
          <span className={owner ? `owner ${owner}` : "owner"} />
        )}
      </div>
    );
  };

  return (
    <div className="control-panel">
      <p className="legend">
        <span className="owner manual" /> 手动（点 × 释放）
        <span className="owner playback" /> 播放
        <span className="owner algorithm" /> 算法
        <span className="link">⇄</span> 下颌成对联动
        <span className="muted">· 悬停查看原始名和数值</span>
      </p>
      {REGIONS.map((item) => (
        <section
          key={item.key}
          ref={(element) => {
            groupRefs.current[item.key] = element;
          }}
          className={item.key === region ? "slider-group selected" : "slider-group"}
        >
          <h3>{item.name}</h3>
          <div className="slider-grid">
            {item.rows.map((row) =>
              typeof row === "number" ? (
                <div className="slider-wide" key={row}>
                  {slider(row)}
                </div>
              ) : (
                [slider(row[0]), slider(row[1])]
              ),
            )}
          </div>
        </section>
      ))}

      <details className="diagnostics">
        <summary>诊断</summary>
        <dl>
          <dt>心跳</dt>
          <dd>{runtime.heartbeatHz} Hz</dd>
          <dt>禁用通道</dt>
          <dd>{runtime.disabledMotorIds.join(", ") || "无"}</dd>
          <dt>地址</dt>
          <dd>{runtime.endpoint ?? "未设置"}</dd>
          <dt>会话日志</dt>
          <dd title={runtime.session?.dir}>{runtime.session?.id ?? "无"}</dd>
          <dt>停发原因</dt>
          <dd>{runtime.frameError ?? "无"}</dd>
        </dl>
        <pre>{lastFrame ? JSON.stringify(lastFrame, null, 2) : "还没有发送过帧。"}</pre>
      </details>
    </div>
  );
}
