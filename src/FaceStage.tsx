import type { CSSProperties, ReactNode } from "react";
import { REGIONS, type RegionKey, regionChannels } from "./channels";
import { FACE_ASPECT, FACE_VIEW_BOX, FacePreview } from "./FacePreview";
import type { MotorChannel, RuntimeState } from "./tauri";

type Props = {
  channels: MotorChannel[];
  runtime: RuntimeState;
  /** Region outlined on the face. */
  region: RegionKey | null;
  /** Channel under the pointer in a task panel, ringed on the face. */
  hoverChannel: number | null;
  onSelectRegion: (region: RegionKey) => void;
  /** Shown under the face, such as the control page's pose bar. */
  children?: ReactNode;
};

/** The digital face shown beside every task panel, with its status line. */
export function FaceStage({
  channels,
  runtime,
  region,
  hoverChannel,
  onSelectRegion,
  children,
}: Props) {
  const connected = Boolean(runtime.endpoint);
  // The backend pauses interpolation while disconnected, so currentApplied
  // stays put; preview the targets instead so offline changes show.
  const faceValues = connected ? runtime.currentApplied : runtime.targetApplied;
  const count = (source: string) => runtime.owners.filter((owner) => owner === source).length;
  const manualCount = count("manual");
  const algorithmCount = count("algorithm");
  const hoverRegion =
    hoverChannel === null
      ? null
      : REGIONS.find((item) => regionChannels(item.rows).includes(hoverChannel))?.key;
  const outlined = hoverRegion ?? region;
  const notes = [
    connected ? null : "未连接：脸上显示的是目标值",
    runtime.playback ? `正在播放“${runtime.playback.sequence}”` : null,
    algorithmCount ? `${algorithmCount} 个通道由算法控制` : null,
    manualCount ? `${manualCount} 个通道由手动控制` : null,
  ].filter(Boolean);

  return (
    <section className="stage" aria-label="数字脸">
      {runtime.frameError ? (
        <div className="frame-alert" role="alert">
          <strong>控制已暂停：程序没有把最新动作发给树莓派</strong>
          <p>
            程序发现下一步动作不安全，所以停止发送。大约半秒后，树莓派会自动让舵机断电放松，这是保护措施，不是硬件坏了。
          </p>
          <p>
            请点左下角“断开”，再重新“连接”。如果又出现这条提示，请把“控制”页底部“诊断”里的内容和下面这行原因一起发给维护者。
          </p>
          <code>{runtime.frameError}</code>
        </div>
      ) : null}
      <div className="stage-bar">
        <small className={connected ? "muted" : "stage-offline"}>
          {notes.join(" · ") || "已连接：脸上显示的是正在发给舵机的角度"}
        </small>
      </div>
      <div className="face-area">
        <div className="face-frame" style={{ "--face-aspect": FACE_ASPECT } as CSSProperties}>
          <FacePreview channels={channels} applied={faceValues} highlight={hoverChannel} />
          <svg className="face-hotspots" viewBox={FACE_VIEW_BOX} aria-label="面部区域">
            {REGIONS.map((item) => {
              const [x, y, width, height] = item.box;
              return (
                // biome-ignore lint/a11y/useSemanticElements: an SVG shape cannot be a <button> element.
                <rect
                  key={item.key}
                  role="button"
                  tabIndex={0}
                  aria-label={item.name}
                  aria-pressed={item.key === region}
                  className={item.key === outlined ? "hotspot selected" : "hotspot"}
                  x={x}
                  y={y}
                  width={width}
                  height={height}
                  rx={18}
                  onClick={() => onSelectRegion(item.key)}
                  onKeyDown={(event) => {
                    if (event.key === "Enter" || event.key === " ") onSelectRegion(item.key);
                  }}
                >
                  <title>{item.name}</title>
                </rect>
              );
            })}
          </svg>
        </div>
      </div>
      {children}
    </section>
  );
}
