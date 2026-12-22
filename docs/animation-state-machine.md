# Banana animation and state machine

## States

| State | Meaning |
| --- | --- |
| `Idle` | No active plan or action. |
| `Thinking` | Runtime is planning or an accepted plan is queued. |
| `Flying { target }` | A time-based tween is moving Banana toward an element center. |
| `Acting { action }` | Banana arrived and the tool action is being performed. |

Allowed transitions:

```text
Idle -> Thinking
Thinking/Idle/Acting -> Flying
Flying --tween complete--> Acting
Acting -> Idle
any -> Idle (cancel)
```

## Interpolation and bridge updates

`FlightAnimation` stores start, target, duration and elapsed time. Position uses cubic ease-in-out clamped to `[0, 1]`. Time is advanced by frame delta, so speed does not depend on frame rate.

The Banana plugin owns a worker thread with a 33 ms tick. While flying it advances the tween and publishes a new declarative surface through `/ui/bridge`. The surface carries the mascot text, state badge and numeric position. r-gpui v1 has no animation or pixel-position node, so Banana does not bypass the bridge or create a renderer.

Tests cover endpoints, midpoint, clamping, full state cycle, invalid transitions, cancellation mid-flight and bridge-style event replay.
