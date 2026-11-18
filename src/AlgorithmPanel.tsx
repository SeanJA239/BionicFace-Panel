import { useState } from "react";
import type { AlgorithmInputStatus } from "./tauri";

type Props = {
  connected: boolean;
  status: AlgorithmInputStatus;
  onStart: (lan: boolean, port: number) => void;
  onStop: () => void;
  onRevealToken: () => Promise<string | null>;
  onCopyToken: () => void;
};

export function AlgorithmPanel({
  connected,
  status,
  onStart,
  onStop,
  onRevealToken,
  onCopyToken,
}: Props) {
  const [lan, setLan] = useState(false);
  const [port, setPort] = useState(7000);
  const [revealedToken, setRevealedToken] = useState<string | null>(null);
  const clientState = status.client
    ? status.client.timedOut
      ? "Target timed out"
      : "Streaming targets"
    : "Waiting for client";
  const clientEndpoint = status.listen?.startsWith("0.0.0.0:")
    ? `<panel-ip>:${status.listen.slice("0.0.0.0:".length)}`
    : status.listen;
  const showToken = Boolean(status.token && revealedToken === status.token);
  const revealToken = async () => {
    if (showToken) {
      setRevealedToken(null);
      return;
    }
    setRevealedToken(status.token ?? (await onRevealToken()));
  };

  return (
    <article className="panel algorithm-panel">
      <div className="panel-header">
        <div>
          <p className="panel-kicker">Algorithm input</p>
          <h2>Python control bridge</h2>
        </div>
        <span className={`service-light ${status.running ? "online" : ""}`}>
          {status.running ? "Listening" : "Stopped"}
        </span>
      </div>

      <p className="panel-note">
        Accepts normalized full-face snapshots through the authenticated WebSocket bridge. Manual
        sliders and playback keep their higher priority.
      </p>

      <div className="algorithm-config">
        <label className="compact-field">
          <span>Port</span>
          <input
            type="number"
            min={1}
            max={65535}
            value={port}
            disabled={status.running}
            onChange={(event) => setPort(Number(event.target.value))}
          />
        </label>
        <label className="lan-toggle">
          <input
            type="checkbox"
            checked={lan}
            disabled={status.running}
            onChange={(event) => setLan(event.target.checked)}
          />
          <span>
            Allow trusted LAN
            <small>{lan ? "listen on all interfaces" : "localhost only"}</small>
          </span>
        </label>
        <div className="button-row algorithm-actions">
          <button
            type="button"
            disabled={!connected || status.running || port < 1 || port > 65535}
            onClick={() => onStart(lan, port)}
          >
            Start input
          </button>
          <button type="button" className="secondary" disabled={!status.running} onClick={onStop}>
            Stop
          </button>
        </div>
      </div>

      {status.running ? (
        <div className="algorithm-runtime">
          <div className="algorithm-address">
            <span>Client endpoint</span>
            <code>ws://{clientEndpoint}/v1/control</code>
          </div>
          <div className="token-row">
            <div>
              <span>Ephemeral token</span>
              <code>{showToken ? status.token : "••••••••••••••••••••"}</code>
            </div>
            <div className="token-actions">
              <button type="button" className="secondary" onClick={() => void revealToken()}>
                {showToken ? "Hide" : "Reveal"}
              </button>
              <button type="button" className="secondary" onClick={onCopyToken}>
                Copy token
              </button>
            </div>
          </div>
          <div className="client-strip">
            <span className={status.client?.timedOut ? "warning-dot" : "live-dot"} />
            <div>
              <strong>{status.client?.clientId ?? clientState}</strong>
              <small>
                {status.client
                  ? `${clientState}${
                      status.client.lastValidTargetAgoMs === null
                        ? ""
                        : ` · ${status.client.lastValidTargetAgoMs} ms ago`
                    }`
                  : "Share the endpoint and token with one Python process."}
              </small>
            </div>
          </div>
        </div>
      ) : (
        <p className="algorithm-empty">
          {connected ? "Ready to start a local input bridge." : "Connect the Raspberry Pi first."}
        </p>
      )}

      {status.lastError ? <p className="algorithm-error">{status.lastError}</p> : null}
    </article>
  );
}
