import { useCallback, useEffect, useState } from "react";
import { LibraryPanel } from "./LibraryPanel";
import {
  applyPose,
  centerAll,
  connectPi,
  disconnectPi,
  getLastFrame,
  getLibrary,
  getMotorChannels,
  getRuntimeState,
  type LibrarySummary,
  type MotorChannel,
  playSequence,
  type RuntimeState,
  releaseManual,
  savePose,
  setMotorTarget,
  stopPlayback,
  type UdpControlFrame,
} from "./tauri";

const DEFAULT_ENDPOINT = "192.168.1.50:6000";
const POLL_INTERVAL_MS = 100;

function App() {
  const [endpoint, setEndpoint] = useState(DEFAULT_ENDPOINT);
  const [channels, setChannels] = useState<MotorChannel[]>([]);
  const [runtime, setRuntime] = useState<RuntimeState | null>(null);
  const [library, setLibrary] = useState<LibrarySummary | null>(null);
  const [lastFrame, setLastFrame] = useState<UdpControlFrame | null>(null);
  const [status, setStatus] = useState("Loading config...");

  /** Runs a backend call, reporting failures in the status line. */
  const run = useCallback(async (action: () => Promise<void>, done?: string) => {
    try {
      await action();
      if (done) setStatus(done);
    } catch (error) {
      setStatus(String(error));
    }
  }, []);

  const reloadLibrary = useCallback(
    () => run(async () => setLibrary(await getLibrary()), "Library loaded"),
    [run],
  );

  useEffect(() => {
    run(async () => {
      const [motorChannels, runtimeState] = await Promise.all([
        getMotorChannels(),
        getRuntimeState(),
      ]);
      setChannels(motorChannels);
      setRuntime(runtimeState);
      if (runtimeState.endpoint) setEndpoint(runtimeState.endpoint);
      setLibrary(await getLibrary());
    }, "Config loaded");
  }, [run]);

  const connected = Boolean(runtime?.endpoint);
  useEffect(() => {
    if (!connected) return;
    const timer = setInterval(() => {
      run(async () => {
        const [state, frame] = await Promise.all([getRuntimeState(), getLastFrame()]);
        setRuntime(state);
        setLastFrame(frame);
      });
    }, POLL_INTERVAL_MS);
    return () => clearInterval(timer);
  }, [connected, run]);

  const handleConnect = () =>
    run(async () => {
      await connectPi(endpoint);
      setRuntime(await getRuntimeState());
    }, `Connected to ${endpoint}`);

  const handleDisconnect = () =>
    run(async () => {
      await disconnectPi();
      setRuntime(await getRuntimeState());
    }, "Disconnected");

  const handleSliderChange = (motorId: number, value: number) =>
    run(async () => setRuntime(await setMotorTarget(motorId, value)));

  if (!runtime) {
    return (
      <main className="app-shell">
        <p className="status-line muted">{status}</p>
      </main>
    );
  }

  return (
    <main className="app-shell">
      <section className="hero-card">
        <div>
          <p className="eyebrow">BionicFace Calibration Console</p>
          <h1>32-channel direct motor control panel</h1>
          <p className="lede">
            Rust applies offset compensation, logical clamp and 100Hz interpolation, then sends UDP
            JSON to the Raspberry Pi executor. Every connection is logged as its own session.
          </p>
        </div>
        <div className="hero-actions">
          <label className="endpoint-field">
            <span>UDP Endpoint</span>
            <input value={endpoint} onChange={(event) => setEndpoint(event.target.value)} />
          </label>
          <div className="button-row">
            <button type="button" onClick={handleConnect}>
              Connect
            </button>
            <button type="button" className="secondary" onClick={handleDisconnect}>
              Disconnect
            </button>
            <button
              type="button"
              className="secondary"
              onClick={() =>
                run(async () => setRuntime(await centerAll()), "All motor targets reset to neutral")
              }
            >
              Center All
            </button>
          </div>
          <p className="status-line">{connected ? "Transport: connected" : "Transport: idle"}</p>
          <p className="status-line muted">{status}</p>
        </div>
      </section>

      <section className="workspace-grid single">
        <article className="panel">
          <div className="panel-header">
            <div>
              <p className="panel-kicker">Sliders</p>
              <h2>Logical target input</h2>
            </div>
            <button
              type="button"
              className="secondary"
              disabled={!runtime.owners.includes("manual")}
              onClick={() =>
                run(
                  async () => setRuntime(await releaseManual(null)),
                  "Released all manual overrides",
                )
              }
            >
              Release all manual
            </button>
          </div>
          <p className="panel-note">
            Moving a slider overrides that motor until released; a playing sequence keeps driving
            the others. Disabled channels hold their neutral values.
          </p>

          <div className="slider-stack calibration-grid">
            {channels.map((channel) => {
              const logicalValue = runtime.targetLogical[channel.id];
              const appliedValue = runtime.currentApplied[channel.id];
              const owner = runtime.owners[channel.id];

              return (
                <label
                  className={channel.enabled ? "slider-row dense" : "slider-row dense disabled"}
                  key={channel.id}
                >
                  <div className="slider-meta">
                    <strong>
                      #{channel.id} {channel.name}
                    </strong>
                    <span>
                      board {channel.board} / ch {channel.channel} / offset{" "}
                      {channel.offset.toFixed(1)}
                    </span>
                    {!channel.enabled ? <span className="channel-badge">disabled</span> : null}
                    {owner ? (
                      <span className={`owner-badge ${owner}`}>
                        {owner}
                        {owner === "manual" ? (
                          <button
                            type="button"
                            className="release"
                            title="Release manual override"
                            onClick={(event) => {
                              event.preventDefault();
                              run(async () => setRuntime(await releaseManual(channel.id)));
                            }}
                          >
                            ×
                          </button>
                        ) : null}
                      </span>
                    ) : null}
                  </div>
                  <input
                    type="range"
                    min={channel.minLogical}
                    max={channel.maxLogical}
                    step={0.5}
                    value={logicalValue}
                    disabled={!channel.enabled}
                    onChange={(event) => handleSliderChange(channel.id, Number(event.target.value))}
                  />
                  <div className="value-pair">
                    <span>L {logicalValue.toFixed(1)}</span>
                    <span>A {appliedValue.toFixed(1)}</span>
                  </div>
                </label>
              );
            })}
          </div>
        </article>

        <LibraryPanel
          library={library}
          runtime={runtime}
          onReload={reloadLibrary}
          onApplyPose={(name) =>
            run(async () => setRuntime(await applyPose(name)), `Applied pose ${name}`)
          }
          onSavePose={(name) =>
            run(async () => setLibrary(await savePose(name)), `Saved pose ${name.trim()}`)
          }
          onPlay={(name) =>
            run(async () => setRuntime(await playSequence(name)), `Playing ${name}`)
          }
          onStop={() => run(async () => setRuntime(await stopPlayback()), "Playback stopped")}
        />

        <article className="panel">
          <div className="panel-header">
            <div>
              <p className="panel-kicker">Runtime</p>
              <h2>Transport and frame monitor</h2>
            </div>
          </div>

          <div className="runtime-grid">
            <div className="readout-chip">
              <span>Heartbeat</span>
              <strong>{runtime.heartbeatHz} Hz</strong>
            </div>
            <div className="readout-chip">
              <span>Disabled</span>
              <strong>{runtime.disabledMotorIds.join(", ") || "None"}</strong>
            </div>
            <div className="readout-chip">
              <span>Endpoint</span>
              <strong>{runtime.endpoint ?? "Not set"}</strong>
            </div>
            <div className="readout-chip" title={runtime.session?.dir}>
              <span>Log session</span>
              <strong>{runtime.session?.id ?? "None"}</strong>
            </div>
          </div>

          <pre className="frame-dump">
            {lastFrame ? JSON.stringify(lastFrame, null, 2) : "No frame captured yet."}
          </pre>
        </article>
      </section>
    </main>
  );
}

export default App;
