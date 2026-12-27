import { invoke } from "@tauri-apps/api/core";

export type MotorChannel = {
  id: number;
  name: string;
  // null for a retired motor: no PCA9685 output is wired to it.
  board: number | null;
  channel: number | null;
  boardAddress: number | null;
  minApplied: number;
  maxApplied: number;
  offset: number;
  minLogical: number;
  maxLogical: number;
  neutralApplied: number;
  neutralLogical: number;
  enabled: boolean;
  /** Set when the motor is in an active coupling (both motors enabled). */
  coupling?: ChannelCoupling;
};

/** How a channel takes part in a [[couplings]] pair from face.toml. A follower
 * is derived from its master and cannot be commanded on its own. */
export type ChannelCoupling = {
  role: "master" | "follower";
  partner: number;
  mode: "mirror_normalized" | "mirror_degrees";
  /** Master logical range the follower can match. */
  masterMinLogical: number;
  masterMaxLogical: number;
};

export type TransportStatus = {
  connected: boolean;
  endpoint: string | null;
  heartbeatHz: number;
};

export type Source = "manual" | "playback" | "algorithm";

export type PlaybackStatus = {
  sequence: string;
  elapsedS: number;
  durationS: number;
};

export type SessionInfo = {
  id: string;
  dir: string;
};

export type RuntimeState = {
  endpoint: string | null;
  heartbeatHz: number;
  disabledMotorIds: number[];
  /** Source driving each motor; null holds the last target. */
  owners: (Source | null)[];
  playback: PlaybackStatus | null;
  session: SessionInfo | null;
  targetLogical: number[];
  targetApplied: number[];
  currentApplied: number[];
  /** Why the host stopped sending frames; absent while frames flow. */
  frameError?: string;
};

export type UdpControlFrame = {
  frameId: number;
  timestampNs: number;
  timestampRfc3339: string;
  angles: number[];
};

export type LibrarySummary = {
  poses: string[];
  sequences: { name: string; repeat: number; durationS: number }[];
};

export type AlgorithmInputStatus = {
  running: boolean;
  listen: string | null;
  token: string | null;
  client: {
    clientId: string;
    timedOut: boolean;
    lastValidTargetAgoMs: number | null;
  } | null;
  lastError: string | null;
};

const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

async function safeInvoke<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
  if (!inTauri) {
    throw new Error(`Tauri runtime not detected for command: ${command}`);
  }
  return invoke<T>(command, args);
}

export async function connectPi(endpoint: string): Promise<TransportStatus> {
  return safeInvoke("connect_pi", { endpoint });
}

export async function disconnectPi(): Promise<void> {
  return safeInvoke("disconnect_pi");
}

export async function getTransportStatus(): Promise<TransportStatus> {
  return safeInvoke("get_transport_status");
}

export async function getMotorChannels(): Promise<MotorChannel[]> {
  return safeInvoke("get_motor_channels");
}

export async function setMotorTarget(motorId: number, logicalValue: number): Promise<RuntimeState> {
  return safeInvoke("set_motor_target", { motorId, logicalValue });
}

export async function setAllTargets(logicalValues: number[]): Promise<RuntimeState> {
  return safeInvoke("set_all_targets", { logicalValues });
}

/** Releases the manual override on one motor, or on all motors when `motorId` is null. */
export async function releaseManual(motorId: number | null): Promise<RuntimeState> {
  return safeInvoke("release_manual", { motorId });
}

export async function centerAll(): Promise<RuntimeState> {
  return safeInvoke("center_all");
}

export async function getRuntimeState(): Promise<RuntimeState> {
  return safeInvoke("get_runtime_state");
}

export async function getLastFrame(): Promise<UdpControlFrame | null> {
  return safeInvoke("get_last_frame");
}

export async function getLibrary(): Promise<LibrarySummary> {
  return safeInvoke("get_library");
}

export async function applyPose(name: string): Promise<RuntimeState> {
  return safeInvoke("apply_pose", { name });
}

export async function savePose(name: string): Promise<LibrarySummary> {
  return safeInvoke("save_pose", { name });
}

export async function playSequence(name: string): Promise<RuntimeState> {
  return safeInvoke("play_sequence", { name });
}

export async function stopPlayback(): Promise<RuntimeState> {
  return safeInvoke("stop_playback");
}

export async function startAlgorithmInput(
  lan: boolean,
  port: number,
): Promise<AlgorithmInputStatus> {
  return safeInvoke("start_algorithm_input", { lan, port });
}

export async function stopAlgorithmInput(): Promise<void> {
  return safeInvoke("stop_algorithm_input");
}

export async function getAlgorithmInputStatus(): Promise<AlgorithmInputStatus> {
  return safeInvoke("get_algorithm_input_status");
}

export async function getAlgorithmInputToken(): Promise<string | null> {
  return safeInvoke("get_algorithm_input_token");
}
