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

The mascot state lives in the `agent-banana-state` plugin (`/ui/agent-banana-state`, plugin id `agent-banana-state`) with no imports and no bridge/GPUI dependency. It owns a worker thread with a 33 ms tick that advances the tween by real elapsed time and serves `status`/`event`/`fly_to`/`cancel`; its status reports real-time `state`, `position`, `thought`, `last_error`, `session_id`, `preset` and `plugin`.

The `agent-banana` coordinator (`/ui/agent-banana`, plugin id `agent-banana`) publishes three surfaces through `/ui/bridge`:

- `banana.home` (`window: "home"`, `slot: center`, order 10, `chrome: plain`) is the active-session conversation: header/preset/status, scope line, error/pending row with `banana.chat.confirm`/`banana.chat.cancel`, vertical `scroll` `banana.messages` with message panels, fixed `banana.input` (`autofocus`, `change_action: chat.draft`) and `banana.send` button. Its contribution changes only when chat/active-session state changes.
- `banana.agent` (`window: "home"`, `slot: center`, order 99) is a window-root `overlay` anchored bottom-left with the approved watercolor `assets/banana/banana.svg`, subtle renderer-side motion and action `session.banana` (switches/focuses `banana-singleton` direct chat; no click counter). The three home columns (`banana.home.sidebar` left, `banana.home` center, `banana.home.context` right) use the lossless 512px derivative `assets/banana/banana-512.png` of approved `banana.png`.
- `banana.panel` (`window: "settings"`, `slot: center`, order 10) preserves the management/status surface with art, `Position`/`Thought` facts and the same chat controls; its publish key folds coarse state transitions (`state`, `thought`, `last_error`) while home stays state-agnostic.

Events from `/agent/runtime` (`Thinking`/`Flying`/`Acting`/`Idle`/`Failed`) drive `/ui/agent-banana-state`; the coordinator samples its status (~150 ms) and shows state/thought in the context panel. Overlay motion is renderer-side and never republishes surfaces; surfaces publish only when contributions change plus the bounded startup heartbeat (300 ms interval, up to 1200 ms, stopped after the first UI action; identical contributions do not advance the bridge sequence). `/ui/agent-banana status` merges the state plugin status with `published`/`renderer`/`transport`/`plugin`, `active_session_id`, `workspaces`, `sessions`, `surfaces` and the `chat` object.

UI capability dependency: the unmerged Clevis UI capability worktree provides `image`/`svg`/`overlay`/`scroll` nodes, `chrome: plain`, `text_input.autofocus` and change-action commit before button actions. Approved `assets/banana/banana.svg`/`banana-512.png` render inline; the overlay uses renderer-side tween/motion instead of per-frame surface republishing.

Tests cover endpoints, midpoint, clamping, full state cycle, invalid transitions, cancellation mid-flight and bridge-style event replay.
