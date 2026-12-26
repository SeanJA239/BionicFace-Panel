import type { MotorChannel } from "./tauri";

/** Short Chinese labels for the motors in use. "右/左" is the face's own right
 * and left, matching the raw names; retired motors 28 and 29 have none. */
export const CHANNEL_LABELS: Record<number, string> = {
  0: "右眉内侧",
  1: "右眉外侧",
  2: "左眉内侧",
  3: "左眉外侧",
  4: "左脸颊",
  5: "左鼻翼",
  6: "右鼻翼",
  7: "右脸颊",
  8: "眼球左右",
  9: "左上眼睑",
  10: "左下眼睑",
  11: "右上眼睑",
  12: "右下眼睑",
  13: "眼球上下",
  14: "上唇左",
  15: "上唇中",
  16: "上唇右",
  17: "右嘴角上",
  18: "右嘴角下",
  19: "左嘴角上",
  20: "左嘴角下",
  21: "下唇左",
  22: "下唇右",
  23: "下唇中",
  24: "下颌左右",
  25: "下颌右上",
  26: "下颌右下",
  27: "下颌左",
  30: "颈部左",
  31: "颈部右",
  32: "下颌左上",
};

/** One slider row: a midline motor spanning the row, or a mirrored pair laid
 * out as the observer sees the face (the face's right side in the left column). */
export type ChannelRow = number | readonly [number, number];

/** Facial regions, top to bottom. `box` is the click target on the face, in
 * FacePreview's coordinate space. The jaw pairs follow tools/sampling.py's
 * followers (32 follows 25, 27 follows 26); the Rust host does not couple them. */
export const REGIONS = [
  {
    key: "brow",
    name: "眉毛",
    rows: [
      [0, 2],
      [1, 3],
    ],
    box: [290, 168, 320, 66],
  },
  {
    key: "eye",
    name: "眼睛",
    rows: [8, 13, [11, 9], [12, 10]],
    box: [310, 236, 280, 62],
  },
  {
    key: "cheek",
    name: "鼻与脸颊",
    rows: [
      [7, 4],
      [6, 5],
    ],
    box: [280, 300, 340, 100],
  },
  {
    key: "lip",
    name: "嘴唇",
    rows: [[16, 14], 15, [17, 19], [18, 20], [22, 21], 23],
    box: [330, 402, 240, 70],
  },
  {
    key: "jaw",
    name: "下颌",
    rows: [24, [25, 32], [26, 27]],
    box: [290, 474, 320, 110],
  },
  { key: "neck", name: "颈部", rows: [[31, 30]], box: [340, 588, 220, 96] },
] as const satisfies readonly {
  key: string;
  name: string;
  rows: readonly ChannelRow[];
  box: readonly [number, number, number, number];
}[];

export type RegionKey = (typeof REGIONS)[number]["key"];

export const regionChannels = (rows: readonly ChannelRow[]): number[] =>
  rows.flatMap((row) => (typeof row === "number" ? [row] : [...row]));

/** Every motor in use, in region order. */
export const ACTIVE_CHANNELS = REGIONS.flatMap((region) => regionChannels(region.rows));

/** A mechanically paired jaw servo that is never commanded on its own. */
type Follower = {
  master: number;
  /** true: equal and opposite degrees from neutral; false: opposite normalized value. */
  inDegrees: boolean;
};

/** Followers, copied from tools/sampling.py FOLLOWERS: 27 follows 26 (main's
 * jawCoupling), 32 follows 25. Workaround until the backend enforces
 * coupling: only the panel's own sliders and jogs honour it, while poses,
 * sequences and the algorithm bridge still command each servo directly. */
export const FOLLOWERS: Record<number, Follower> = {
  27: { master: 26, inDegrees: false },
  32: { master: 25, inDegrees: true },
};

type Span = Pick<MotorChannel, "minLogical" | "maxLogical" | "neutralLogical" | "enabled">;

/** sampling.py normalized_from_applied, in logical degrees (same spans). */
function normalized(channel: Span, logical: number): number {
  const delta = logical - channel.neutralLogical;
  const span =
    delta > 0
      ? channel.maxLogical - channel.neutralLogical
      : channel.neutralLogical - channel.minLogical;
  return span === 0 ? 0 : delta / span;
}

/** face-control logical_from_normalized, clamped to the limits. */
function fromNormalized(channel: Span, value: number): number {
  const logical =
    value < 0
      ? channel.neutralLogical + value * (channel.neutralLogical - channel.minLogical)
      : channel.neutralLogical + value * (channel.maxLogical - channel.neutralLogical);
  return Math.min(channel.maxLogical, Math.max(channel.minLogical, logical));
}

function ownReach(channel: Span): [number, number] {
  return [
    channel.neutralLogical > channel.minLogical ? -1 : 0,
    channel.maxLogical > channel.neutralLogical ? 1 : 0,
  ];
}

/** Coupled pair of `id`, as [master, follower], when both motors are enabled. */
export function jawPair(channels: MotorChannel[], id: number): [number, number] | null {
  const entry = Object.entries(FOLLOWERS).find(
    ([follower, rule]) => Number(follower) === id || rule.master === id,
  );
  if (!entry) return null;
  const pair: [number, number] = [entry[1].master, Number(entry[0])];
  return pair.every((motor) => channels[motor]?.enabled) ? pair : null;
}

/** Logical range a master may use so its follower stays within its own
 * limits (sampling.py Sampler.reach). */
export function masterRange(channels: MotorChannel[], master: number): [number, number] {
  const channel = channels[master];
  const pair = jawPair(channels, master);
  let [low, high] = ownReach(channel);
  if (pair && pair[0] === master) {
    const slave = channels[pair[1]];
    let slaveLow: number;
    let slaveHigh: number;
    if (FOLLOWERS[pair[1]].inDegrees) {
      const up = slave.neutralLogical - slave.minLogical;
      const down = slave.maxLogical - slave.neutralLogical;
      slaveLow = normalized(channel, channel.neutralLogical - down);
      slaveHigh = normalized(channel, channel.neutralLogical + up);
    } else {
      const [followerLow, followerHigh] = ownReach(slave);
      slaveLow = -followerHigh;
      slaveHigh = -followerLow;
    }
    low = Math.max(low, slaveLow);
    high = Math.min(high, slaveHigh);
  }
  return [fromNormalized(channel, low), fromNormalized(channel, high)];
}

/** Targets to send for a manual move of `id`: the motor itself, or for a
 * coupled pair the clamped master and its follower (sampling.py
 * Sampler.pose). Followers are not moved on their own. */
export function coupledTargets(
  channels: MotorChannel[],
  id: number,
  logical: number,
): [number, number][] {
  const pair = jawPair(channels, id);
  if (!pair) return [[id, logical]];
  const [masterId, followerId] = pair;
  if (id === followerId) return [];
  const master = channels[masterId];
  const follower = channels[followerId];
  const [low, high] = masterRange(channels, masterId);
  const target = Math.min(high, Math.max(low, logical));
  let value: number;
  if (FOLLOWERS[followerId].inDegrees) {
    const delta = target - master.neutralLogical;
    value = normalized(follower, follower.neutralLogical - delta);
  } else {
    value = -normalized(master, target);
  }
  return [
    [masterId, target],
    [followerId, fromNormalized(follower, Math.min(1, Math.max(-1, value)))],
  ];
}
