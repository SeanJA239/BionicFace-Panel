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

  return (
    <article className="panel">
      <div className="panel-header">
        <div>
          <p className="panel-kicker">Library</p>
          <h2>Poses and sequences</h2>
        </div>
        <button type="button" className="secondary" onClick={onReload}>
          Reload files
        </button>
      </div>

      <p className="panel-note">
        Poses live in <code>config/poses.toml</code>, sequences in{" "}
        <code>config/sequences.toml</code>. Applying a pose or Center All stops playback; playing a
        sequence takes its motors back from slider overrides.
      </p>

      <div className="library-row">
        <input
          placeholder="pose name"
          value={poseName}
          onChange={(event) => setPoseName(event.target.value)}
        />
        <button
          type="button"
          disabled={!poseName.trim()}
          onClick={() => {
            onSavePose(poseName);
            setPoseName("");
          }}
        >
          Save current pose
        </button>
      </div>

      <div className="library-list">
        {library?.poses.map((name) => (
          <button type="button" className="secondary" key={name} onClick={() => onApplyPose(name)}>
            {name}
          </button>
        ))}
      </div>

      <div className="library-list">
        {library?.sequences.map((sequence) => (
          <button
            type="button"
            className={playback?.sequence === sequence.name ? "" : "secondary"}
            key={sequence.name}
            disabled={!runtime.endpoint}
            onClick={() => onPlay(sequence.name)}
          >
            ▶ {sequence.name} ({sequence.durationS.toFixed(1)}s × {sequence.repeat})
          </button>
        ))}
        {library?.sequences.length === 0 ? (
          <span className="panel-note">No sequences defined.</span>
        ) : null}
      </div>

      {playback ? (
        <div className="library-row">
          <progress value={playback.elapsedS} max={playback.durationS} />
          <span>
            {playback.sequence} {playback.elapsedS.toFixed(1)} / {playback.durationS.toFixed(1)}s
          </span>
          <button type="button" className="secondary" onClick={onStop}>
            Stop
          </button>
        </div>
      ) : null}
    </article>
  );
}
