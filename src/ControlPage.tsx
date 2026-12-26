import { useState } from "react";
import { FACE_VIEW_BOX, FacePreview } from "./FacePreview";
import type { LibrarySummary, MotorChannel, RuntimeState, Source, UdpControlFrame } from "./tauri";

/** Facial regions shown in the inspector. Retired motors (28, 29) are left out.
 * `box` is the click target on the face, in FacePreview's coordinate space. */
const REGIONS = [
  { key: "brow", name: "眉毛", ids: [0, 1, 2, 3], box: [290, 168, 320, 66] },
  { key: "eye", name: "眼睛", ids: [8, 13, 9, 10, 11, 12], box: [310, 236, 280, 62] },
  { key: "cheek", name: "鼻与脸颊", ids: [4, 5, 6, 7], box: [280, 300, 340, 100] },
  {
    key: "lip",
    name: "嘴唇",
    ids: [14, 15, 16, 17, 18, 19, 20, 21, 22, 23],
    box: [330, 402, 240, 70],
  },
  { key: "jaw", name: "下颌", ids: [24, 25, 26, 27, 32], box: [290, 474, 320, 110] },
  { key: "neck", name: "颈部", ids: [30, 31], box: [340, 588, 220, 96] },
] as const;

type RegionKey = (typeof REGIONS)[number]["key"];

const OWNER_LABEL: Record<Source, string> = {
  manual: "手动",
  playback: "播放",
  algorithm: "算法",
};

type Props = {
  channels: MotorChannel[];
  runtime: RuntimeState;
  library: LibrarySummary | null;
  lastFrame: UdpControlFrame | null;
  onSetTarget: (motorId: number, logicalValue: number) => void;
  onRelease: (motorId: number | null) => void;
  onCenterAll: () => void;
  onApplyPose: (name: string) => void;
};

export function ControlPage({
  channels,
  runtime,
  library,
  lastFrame,
  onSetTarget,
  onRelease,
  onCenterAll,
  onApplyPose,
}: Props) {
  const [regionKey, setRegionKey] = useState<RegionKey>("brow");
  const [showDebug, setShowDebug] = useState(false);
  const region = REGIONS.find((item) => item.key === regionKey) ?? REGIONS[0];
  const connected = Boolean(runtime.endpoint);
  // The backend pauses interpolation while disconnected, so currentApplied
  // stays put; preview the targets instead so offline slider moves show.
  const faceValues = connected ? runtime.currentApplied : runtime.targetApplied;
  const manualCount = runtime.owners.filter((owner) => owner === "manual").length;
  const { playback } = runtime;

  return (
    <div className="control">
      <section className="stage">
        <div className="stage-bar">
          <strong>
            {region.name} · {region.ids.length} 个通道
          </strong>
          <small className="muted">
            {[
              playback ? `正在播放“${playback.sequence}”` : null,
              manualCount ? `${manualCount} 个通道由手动控制` : null,
              connected ? null : "未连接：脸上显示的是目标值",
            ]
              .filter(Boolean)
              .join(" · ")}
          </small>
        </div>

        <div className="face-area">
          <div className="face-frame">
            <FacePreview channels={channels} applied={faceValues} />
            <svg className="face-hotspots" viewBox={FACE_VIEW_BOX} aria-label="面部区域">
              {REGIONS.map((item) => {
                const [x, y, width, height] = item.box;
                return (
                  // biome-ignore lint/a11y/useSemanticElements: an SVG region cannot be a <button>; the region tabs offer the same action to keyboard users.
                  <rect
                    key={item.key}
                    role="button"
                    tabIndex={0}
                    aria-label={item.name}
                    aria-pressed={item.key === regionKey}
                    className={item.key === regionKey ? "hotspot selected" : "hotspot"}
                    x={x}
                    y={y}
                    width={width}
                    height={height}
                    rx={18}
                    onClick={() => setRegionKey(item.key)}
                    onKeyDown={(event) => {
                      if (event.key === "Enter" || event.key === " ") setRegionKey(item.key);
                    }}
                  >
                    <title>{item.name}</title>
                  </rect>
                );
              })}
            </svg>
          </div>
        </div>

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
      </section>

      <aside className="inspector" aria-label="通道滑块">
        <div className="region-tabs">
          {REGIONS.map((item) => (
            <button
              type="button"
              key={item.key}
              aria-pressed={item.key === regionKey}
              onClick={() => setRegionKey(item.key)}
            >
              {item.name}
            </button>
          ))}
        </div>

        {region.ids.map((id) => {
          const channel = channels[id];
          if (!channel) return null;
          const owner = runtime.owners[id];
          const logical = runtime.targetLogical[id];
          return (
            <div className={channel.enabled ? "channel" : "channel disabled"} key={id}>
              <div className="channel-top">
                <label htmlFor={`channel-${id}`}>
                  #{id} {channel.name}
                </label>
                <span className="channel-tags">
                  {!channel.enabled ? <span className="badge">已禁用</span> : null}
                  {owner === "manual" ? (
                    <button
                      type="button"
                      className="badge manual"
                      title="释放手动控制"
                      onClick={() => onRelease(id)}
                    >
                      手动 ×
                    </button>
                  ) : owner ? (
                    <span className={`badge ${owner}`}>{OWNER_LABEL[owner]}</span>
                  ) : null}
                </span>
              </div>
              <input
                id={`channel-${id}`}
                type="range"
                min={channel.minLogical}
                max={channel.maxLogical}
                step={0.5}
                value={logical}
                disabled={!channel.enabled}
                onChange={(event) => onSetTarget(id, Number(event.target.value))}
              />
              <div className="channel-values">
                <span>逻辑 {logical.toFixed(1)}</span>
                <span>实际 {runtime.currentApplied[id].toFixed(1)}</span>
              </div>
              {showDebug ? (
                <div className="channel-debug">
                  {channel.board === null
                    ? "无输出"
                    : `板 ${channel.board} · 通道 ${channel.channel}`}{" "}
                  · offset {channel.offset.toFixed(1)} · 中性 {channel.neutralLogical.toFixed(1)}
                </div>
              ) : null}
            </div>
          );
        })}

        <label className="debug-toggle">
          <input
            type="checkbox"
            checked={showDebug}
            onChange={(event) => setShowDebug(event.target.checked)}
          />
          显示板号和 offset
        </label>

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
          </dl>
          <pre>{lastFrame ? JSON.stringify(lastFrame, null, 2) : "还没有发送过帧。"}</pre>
        </details>
      </aside>
    </div>
  );
}
