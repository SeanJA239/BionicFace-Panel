import { useCallback, useEffect, useRef, useState } from "react";
import { AlgorithmPanel } from "./AlgorithmPanel";
import { ControlPanel, PoseBar } from "./ControlPage";
import { coupledTargets, jawPair, type RegionKey } from "./channels";
import { FaceStage } from "./FaceStage";
import { LibraryPanel } from "./LibraryPanel";
import {
  type AlgorithmInputStatus,
  applyPose,
  centerAll,
  connectPi,
  disconnectPi,
  getAlgorithmInputStatus,
  getAlgorithmInputToken,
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
  startAlgorithmInput,
  stopAlgorithmInput,
  stopPlayback,
  type UdpControlFrame,
} from "./tauri";
import { INITIAL_VERIFY_STATE, VerifyPage, type VerifyState } from "./VerifyPage";

const DEFAULT_ENDPOINT = "192.168.1.50:6000";
const POLL_INTERVAL_MS = 100;
const STOPPED_ALGORITHM: AlgorithmInputStatus = {
  running: false,
  listen: null,
  token: null,
  client: null,
  lastError: null,
};

const PAGES = [
  { key: "control", label: "控制" },
  { key: "poses", label: "姿态与动作" },
  { key: "algorithm", label: "算法接入" },
  { key: "collect", label: "数据采集" },
  { key: "verify", label: "硬件验证" },
] as const;

type PageKey = (typeof PAGES)[number]["key"];

function App() {
  const [page, setPage] = useState<PageKey>("control");
  const [region, setRegion] = useState<RegionKey | null>(null);
  const [hoverChannel, setHoverChannel] = useState<number | null>(null);
  const [verify, setVerify] = useState<VerifyState>(INITIAL_VERIFY_STATE);
  const [endpoint, setEndpoint] = useState(DEFAULT_ENDPOINT);
  const [channels, setChannels] = useState<MotorChannel[]>([]);
  const [runtime, setRuntime] = useState<RuntimeState | null>(null);
  const [library, setLibrary] = useState<LibrarySummary | null>(null);
  const [lastFrame, setLastFrame] = useState<UdpControlFrame | null>(null);
  const [algorithm, setAlgorithm] = useState<AlgorithmInputStatus>(STOPPED_ALGORITHM);
  const [status, setStatus] = useState("正在读取配置…");
  const [busy, setBusy] = useState(false);
  const algorithmGeneration = useRef(0);

  /** Runs a backend call, reporting failures in the status line. */
  const run = useCallback(async (action: () => Promise<void>, done?: string) => {
    try {
      await action();
      if (done !== undefined) setStatus(done);
    } catch (error) {
      setStatus(String(error));
    }
  }, []);

  const reloadLibrary = useCallback(
    () => run(async () => setLibrary(await getLibrary()), "已重新读取姿态与动作文件"),
    [run],
  );

  useEffect(() => {
    run(async () => {
      const [motorChannels, runtimeState, algorithmStatus] = await Promise.all([
        getMotorChannels(),
        getRuntimeState(),
        getAlgorithmInputStatus(),
      ]);
      setChannels(motorChannels);
      setRuntime(runtimeState);
      setAlgorithm(algorithmStatus);
      if (runtimeState.endpoint) setEndpoint(runtimeState.endpoint);
      setLibrary(await getLibrary());
    }, "");
  }, [run]);

  const connected = Boolean(runtime?.endpoint);
  useEffect(() => {
    if (!connected) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = async () => {
      const generation = algorithmGeneration.current;
      try {
        const [state, frame, algorithmStatus] = await Promise.all([
          getRuntimeState(),
          getLastFrame(),
          getAlgorithmInputStatus(),
        ]);
        if (!cancelled && generation === algorithmGeneration.current) {
          setRuntime(state);
          setLastFrame(frame);
          setAlgorithm((current) =>
            algorithmStatus.running && !algorithmStatus.token
              ? { ...algorithmStatus, token: current.token }
              : algorithmStatus,
          );
        }
      } catch (error) {
        if (!cancelled && generation === algorithmGeneration.current) setStatus(String(error));
      }
      if (!cancelled) timer = setTimeout(poll, POLL_INTERVAL_MS);
    };
    void poll();
    return () => {
      cancelled = true;
      if (timer) clearTimeout(timer);
    };
  }, [connected]);

  const handleConnect = async () => {
    setBusy(true);
    setStatus("正在连接…");
    await run(async () => {
      algorithmGeneration.current += 1;
      await connectPi(endpoint);
      setRuntime(await getRuntimeState());
      setAlgorithm(await getAlgorithmInputStatus());
    }, "");
    setBusy(false);
  };

  const handleDisconnect = async () => {
    setBusy(true);
    await run(async () => {
      algorithmGeneration.current += 1;
      await disconnectPi();
      setRuntime(await getRuntimeState());
      setAlgorithm(await getAlgorithmInputStatus());
    }, "已断开");
    setBusy(false);
  };

  // Coupled jaw pairs move and release together (channels.ts FOLLOWERS).
  const releaseChannel = (motorId: number | null) =>
    run(
      async () => {
        const pair = motorId === null ? null : jawPair(channels, motorId);
        for (const id of pair ?? [motorId]) setRuntime(await releaseManual(id));
      },
      motorId === null ? "已释放全部手动通道" : undefined,
    );

  const setTarget = (motorId: number, value: number) =>
    run(async () => {
      for (const [id, logical] of coupledTargets(channels, motorId, value)) {
        setRuntime(await setMotorTarget(id, logical));
      }
    });

  return (
    <div className="shell">
      <nav className="sidebar" aria-label="主导航">
        <div className="brand">BionicFace</div>
        {PAGES.map((item) => (
          <button
            type="button"
            key={item.key}
            className="nav-item"
            aria-current={page === item.key ? "page" : undefined}
            onClick={() => {
              setPage(item.key);
              setHoverChannel(null);
            }}
          >
            {item.label}
          </button>
        ))}
        <div className="grow" />
        <div className="connection">
          <div className="connection-state">
            <span className={connected ? "dot on" : "dot"} />
            {connected ? "已连接" : "未连接，仅预览"}
          </div>
          <input
            value={endpoint}
            aria-label="树莓派地址"
            disabled={connected || busy}
            onChange={(event) => setEndpoint(event.target.value)}
          />
          {connected ? (
            <button type="button" disabled={busy} onClick={handleDisconnect}>
              断开
            </button>
          ) : (
            <button
              type="button"
              className="primary"
              disabled={busy || !runtime}
              onClick={handleConnect}
            >
              连接
            </button>
          )}
          {status ? <p className="connection-status">{status}</p> : null}
        </div>
      </nav>

      {!runtime ? (
        <main className="loading">
          <p className="muted">{status}</p>
        </main>
      ) : (
        <FaceStage
          channels={channels}
          runtime={runtime}
          region={page === "control" ? region : null}
          hoverChannel={hoverChannel}
          onSelectRegion={(key) => {
            setRegion(key);
            setPage("control");
          }}
        >
          {page === "control" ? (
            <PoseBar
              runtime={runtime}
              library={library}
              onRelease={releaseChannel}
              onCenterAll={() =>
                run(async () => setRuntime(await centerAll()), "全部通道已回到中性位")
              }
              onApplyPose={(name) =>
                run(async () => setRuntime(await applyPose(name)), `已应用姿态“${name}”`)
              }
            />
          ) : null}
        </FaceStage>
      )}

      {!runtime ? null : (
        <main
          className={`task-panel ${page}`}
          aria-label={PAGES.find((p) => p.key === page)?.label}
        >
          {page === "control" ? (
            <ControlPanel
              channels={channels}
              runtime={runtime}
              lastFrame={lastFrame}
              region={region}
              onHoverChannel={setHoverChannel}
              onSetTarget={setTarget}
              onRelease={releaseChannel}
            />
          ) : page === "poses" ? (
            <LibraryPanel
              library={library}
              runtime={runtime}
              onReload={reloadLibrary}
              onApplyPose={(name) =>
                run(async () => setRuntime(await applyPose(name)), `已应用姿态“${name}”`)
              }
              onSavePose={(name) =>
                run(async () => setLibrary(await savePose(name)), `已保存姿态“${name.trim()}”`)
              }
              onPlay={(name) =>
                run(async () => setRuntime(await playSequence(name)), `正在播放“${name}”`)
              }
              onStop={() => run(async () => setRuntime(await stopPlayback()), "已停止播放")}
            />
          ) : page === "algorithm" ? (
            <AlgorithmPanel
              connected={connected}
              status={algorithm}
              onStart={(lan, port) =>
                run(async () => {
                  algorithmGeneration.current += 1;
                  setAlgorithm(await startAlgorithmInput(lan, port));
                }, "算法接入已启动")
              }
              onStop={() =>
                run(async () => {
                  algorithmGeneration.current += 1;
                  await stopAlgorithmInput();
                  setAlgorithm(await getAlgorithmInputStatus());
                }, "算法接入已停止")
              }
              onRevealToken={async () => {
                const token = await getAlgorithmInputToken();
                setAlgorithm((current) => ({ ...current, token }));
                return token;
              }}
              onCopyToken={() =>
                run(async () => {
                  const token = algorithm.token ?? (await getAlgorithmInputToken());
                  if (!token) throw new Error("算法接入未启动");
                  await navigator.clipboard.writeText(token);
                  setAlgorithm((current) => ({ ...current, token }));
                }, "口令已复制")
              }
            />
          ) : page === "verify" ? (
            <VerifyPage
              channels={channels}
              runtime={runtime}
              lastFrame={lastFrame}
              state={verify}
              onChange={setVerify}
              onRuntime={setRuntime}
              onStatus={setStatus}
              onHoverChannel={setHoverChannel}
            />
          ) : (
            <>
              <h2>{PAGES.find((item) => item.key === page)?.label}</h2>
              <p className="muted">后续版本提供。</p>
            </>
          )}
        </main>
      )}
    </div>
  );
}

export default App;
