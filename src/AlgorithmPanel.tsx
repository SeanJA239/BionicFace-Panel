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
      ? "算法程序已连接，但超过 0.5 秒没有发来新目标"
      : "算法程序正在控制面部"
    : "等待算法程序连接";
  const clientEndpoint = status.listen?.startsWith("0.0.0.0:")
    ? `<本机局域网 IP>:${status.listen.slice("0.0.0.0:".length)}`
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
    <>
      <div className="page-header">
        <h2>算法接入</h2>
        <span className={status.running ? "service-light online" : "service-light"}>
          {status.running ? "已启动" : "未启动"}
        </span>
      </div>
      <p className="muted">
        让表情算法程序（Python）控制这张脸。启动后，把下面的地址和口令交给算法程序；同一时间只允许一个算法程序连接。你在“控制”页手动拖的滑块和正在播放的动作优先于算法。
      </p>

      <div className="form-grid">
        <label htmlFor="algorithm-port">端口</label>
        <input
          id="algorithm-port"
          type="number"
          min={1}
          max={65535}
          value={port}
          disabled={status.running}
          onChange={(event) => setPort(Number(event.target.value))}
        />
        <label htmlFor="algorithm-lan">允许局域网内其他电脑连接</label>
        <span>
          <input
            id="algorithm-lan"
            type="checkbox"
            checked={lan}
            disabled={status.running}
            onChange={(event) => setLan(event.target.checked)}
          />{" "}
          <small className="muted">
            {lan ? "算法程序可以在另一台电脑上运行" : "只允许本机上的算法程序连接"}
          </small>
        </span>
      </div>

      <div className="button-row">
        {status.running ? (
          <button type="button" onClick={onStop}>
            停止
          </button>
        ) : (
          <button
            type="button"
            className="primary"
            disabled={!connected || port < 1 || port > 65535}
            onClick={() => onStart(lan, port)}
          >
            启动
          </button>
        )}
      </div>

      {status.running ? (
        <div className="card">
          <p>把这两项交给算法程序：</p>
          <div className="kv">
            <span className="muted">地址</span>
            <code>ws://{clientEndpoint}/v1/control</code>
            <span className="muted">口令</span>
            <span className="token">
              <code>{showToken ? status.token : "••••••••••••••••••••"}</code>
              <button type="button" onClick={() => void revealToken()}>
                {showToken ? "隐藏" : "显示"}
              </button>
              <button type="button" onClick={onCopyToken}>
                复制口令
              </button>
            </span>
          </div>
          <p className="client-line">
            <span
              className={status.client ? (status.client.timedOut ? "dot warn" : "dot on") : "dot"}
            />
            {status.client ? `${status.client.clientId}：${clientState}` : clientState}
            {status.client?.lastValidTargetAgoMs != null ? (
              <small className="muted">
                {" "}
                · 最近一次目标在 {status.client.lastValidTargetAgoMs} 毫秒前
              </small>
            ) : null}
          </p>
          <small className="muted">口令每次启动都会重新生成，停止后失效。</small>
        </div>
      ) : (
        <p className="muted">
          {connected ? "可以启动了。" : "先在左下角连接树莓派，才能启动算法接入。"}
        </p>
      )}

      {status.lastError ? <p className="error-line">{status.lastError}</p> : null}
    </>
  );
}
