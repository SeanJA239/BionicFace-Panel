import { useState } from "react";
import type { LibrarySummary, RuntimeState } from "./tauri";

type Props = {
  library: LibrarySummary | null;
  runtime: RuntimeState;
  onApplyPose: (name: string) => void;
  onSavePose: (name: string) => void;
  onPlay: (name: string) => void;
  onStop: () => void;
  onReload: () => void;
};

export function LibraryPanel({
  library,
  runtime,
  onApplyPose,
  onSavePose,
  onPlay,
  onStop,
  onReload,
}: Props) {
  const [poseName, setPoseName] = useState("");
  const { playback } = runtime;
  const connected = Boolean(runtime.endpoint);

  return (
    <>
      <div className="page-header">
        <h2>姿态与动作</h2>
        <button type="button" onClick={onReload}>
          重新读取文件
        </button>
      </div>
      <p className="muted">
        姿态是一帧静态表情，动作是按时间播放的关键帧序列。应用姿态或全部回中会停止播放；播放动作会接管它用到的通道，包括手动拖过的通道。
      </p>

      {playback ? (
        <div className="playback-bar">
          <span>
            正在播放“{playback.sequence}” {playback.elapsedS.toFixed(1)} /{" "}
            {playback.durationS.toFixed(1)} 秒
          </span>
          <progress value={playback.elapsedS} max={playback.durationS} />
          <button type="button" onClick={onStop}>
            停止
          </button>
        </div>
      ) : null}

      <table className="library-table">
        <thead>
          <tr>
            <th>名称</th>
            <th>类型</th>
            <th>时长</th>
            <th />
          </tr>
        </thead>
        <tbody>
          {library?.poses.map((name) => (
            <tr key={`pose-${name}`}>
              <td>{name}</td>
              <td className="muted">姿态</td>
              <td className="muted">—</td>
              <td>
                <button type="button" onClick={() => onApplyPose(name)}>
                  应用
                </button>
              </td>
            </tr>
          ))}
          {library?.sequences.map((sequence) => (
            <tr key={`sequence-${sequence.name}`}>
              <td>{sequence.name}</td>
              <td className="muted">动作</td>
              <td className="muted">
                {sequence.durationS.toFixed(1)} 秒 × {sequence.repeat}
              </td>
              <td>
                <button
                  type="button"
                  className={playback?.sequence === sequence.name ? "primary" : undefined}
                  disabled={!connected}
                  title={connected ? undefined : "连接树莓派后才能播放"}
                  onClick={() => onPlay(sequence.name)}
                >
                  播放
                </button>
              </td>
            </tr>
          ))}
          {library && library.poses.length + library.sequences.length === 0 ? (
            <tr>
              <td colSpan={4} className="muted">
                还没有姿态或动作。
              </td>
            </tr>
          ) : null}
        </tbody>
      </table>
      {!connected && library?.sequences.length ? (
        <p className="muted">连接树莓派后才能播放动作。</p>
      ) : null}

      <div className="save-pose">
        <input
          placeholder="新姿态名称"
          aria-label="新姿态名称"
          value={poseName}
          onChange={(event) => setPoseName(event.target.value)}
        />
        <button
          type="button"
          className="primary"
          disabled={!poseName.trim()}
          onClick={() => {
            onSavePose(poseName);
            setPoseName("");
          }}
        >
          把当前脸存为姿态
        </button>
      </div>
      <p className="muted small">
        姿态保存在 <code>config/poses.toml</code>，动作在 <code>config/sequences.toml</code>。
      </p>
    </>
  );
}
