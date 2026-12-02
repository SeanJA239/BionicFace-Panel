"""What to command, in which order: the target plans collect_dataset.py runs.

Two constraints hold for every plan:

* Mechanically paired jaw servos are never commanded independently. A follower
  is computed from its master, and the master's range shrinks to what the
  follower can reach, so the pair never fights itself at a limit.
* A channel whose neutral sits on a limit is sampled only on the side it can
  move to. Over the full [-1, 1] half of its draws would collapse onto neutral.
"""

from __future__ import annotations

import random
from dataclasses import dataclass

from bionic_face_client import Channel

SWEEP_LEVELS = (-1.0, -0.5, 0.5, 1.0)


@dataclass(frozen=True)
class Follower:
    master: str
    # follower normalized = -(master normalized) when False; equal and opposite
    # applied degrees from neutral when True.
    in_degrees: bool


# Mirror-mounted pairs. jaw_left is main's jawCoupling (27 = -26, normalized).
# The upper pair has no coupling entry on main; its laugh action moved the two
# servos by equal and opposite degrees, which is what this repeats.
FOLLOWERS = {
    "jaw_left": Follower("jaw_right_lower", in_degrees=False),
    "jaw_left_upper": Follower("jaw_right_upper", in_degrees=True),
}


@dataclass(frozen=True)
class Step:
    """One pose to command and photograph."""

    kind: str  # "random", "neutral" or "sweep"
    target: dict[str, float]
    # Set on sweep steps only: the swept channel and its normalized value.
    channel: str | None = None
    level: float | None = None


def normalized_from_applied(channel: Channel, applied: float) -> float:
    delta = applied - channel.neutral_applied
    span = (
        channel.max_applied - channel.neutral_applied
        if delta > 0
        else channel.neutral_applied - channel.min_applied
    )
    return 0.0 if span == 0 else delta / span


def own_reach(channel: Channel) -> tuple[float, float]:
    low = -1.0 if channel.neutral_applied > channel.min_applied else 0.0
    high = 1.0 if channel.max_applied > channel.neutral_applied else 0.0
    return low, high


class Sampler:
    """The independent channels of a run and the rules that bind the others."""

    def __init__(self, channels: tuple[Channel, ...], names: list[str] | None = None) -> None:
        self._by_name = {c.name: c for c in channels}
        if names is None:
            # The neck is frozen: head pose is not what is being modelled, and
            # moving it would change the camera geometry mid-dataset.
            names = [
                c.name
                for c in channels
                if c.enabled and not c.name.startswith("neck") and c.name not in FOLLOWERS
            ]
        for name in names:
            if name not in self._by_name:
                raise ValueError(f"unknown channel: {name}")
            if not self._by_name[name].enabled:
                raise ValueError(f"channel is disabled: {name}")
            if name in FOLLOWERS:
                raise ValueError(f"{name} follows {FOLLOWERS[name].master}; sample that instead")
        self.independent = list(dict.fromkeys(names))
        self.followers = [
            name
            for name, rule in FOLLOWERS.items()
            if rule.master in self.independent
            and name in self._by_name
            and self._by_name[name].enabled
        ]

    @property
    def driven(self) -> list[Channel]:
        return [self._by_name[name] for name in self.independent + self.followers]

    def reach(self, name: str) -> tuple[float, float]:
        """Normalized range of an independent channel, followers included."""
        low, high = own_reach(self._by_name[name])
        for follower in self.followers:
            rule = FOLLOWERS[follower]
            if rule.master != name:
                continue
            slave, master = self._by_name[follower], self._by_name[name]
            if rule.in_degrees:
                up = slave.neutral_applied - slave.min_applied
                down = slave.max_applied - slave.neutral_applied
                slave_low = normalized_from_applied(master, master.neutral_applied - down)
                slave_high = normalized_from_applied(master, master.neutral_applied + up)
            else:
                follower_low, follower_high = own_reach(slave)
                slave_low, slave_high = -follower_high, -follower_low
            low, high = max(low, slave_low), min(high, slave_high)
        return low, high

    def pose(self, values: dict[str, float]) -> dict[str, float]:
        """A full snapshot: unlisted independent channels hold neutral."""
        target = {name: round(values.get(name, 0.0), 4) for name in self.independent}
        for follower in self.followers:
            rule = FOLLOWERS[follower]
            slave, master = self._by_name[follower], self._by_name[rule.master]
            if rule.in_degrees:
                delta = master.applied_from_normalized(target[rule.master]) - master.neutral_applied
                value = normalized_from_applied(slave, slave.neutral_applied - delta)
            else:
                value = -target[rule.master]
            target[follower] = min(max(value, -1.0), 1.0)
        return target

    def neutral(self) -> Step:
        return Step("neutral", self.pose({}))

    def random_plan(
        self, samples: int, amplitude: float, neutral_every: int, rng: random.Random
    ) -> list[Step]:
        """Latin hypercube over the independent channels, with neutral anchors.

        Each channel's range is cut into `samples` equal strata and every
        stratum is used once, so small runs still cover each channel evenly.
        """
        columns: dict[str, list[float]] = {}
        for name in self.independent:
            low, high = self.reach(name)
            column = [low + (high - low) * (i + rng.random()) / samples for i in range(samples)]
            rng.shuffle(column)
            columns[name] = [amplitude * value for value in column]

        plan = [self.neutral()]
        for index in range(samples):
            values = {name: column[index] for name, column in columns.items()}
            plan.append(Step("random", self.pose(values)))
            if (index + 1) % neutral_every == 0 and index + 1 < samples:
                plan.append(self.neutral())
        plan.append(self.neutral())
        return plan

    def sweep_plan(self, amplitude: float, repeats: int) -> list[Step]:
        """One channel at a time, each excursion preceded by a neutral frame."""
        plan = []
        for _ in range(repeats):
            for name in self.independent:
                low, high = self.reach(name)
                for level in SWEEP_LEVELS:
                    value = round(abs(level) * amplitude * (high if level > 0 else low), 4)
                    if value == 0.0:
                        continue
                    plan.append(self.neutral())
                    plan.append(Step("sweep", self.pose({name: value}), name, value))
        plan.append(self.neutral())
        return plan
