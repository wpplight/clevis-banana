# UI automation safety boundary

## Closed capability set

`/agent/ui` exposes only:

- `snapshot`
- `click`
- `type_text`
- `scroll`
- `drag`
- `screenshot`

There is no shell, filesystem write, network, JavaScript evaluation or generic command method. `ActionKind` mirrors this set and rejects unknown JSON fields.

## Policy

The default `/agent/tools` policy:

1. Allows observation actions.
2. Requires a target for mutating/navigation actions.
3. Requires the target to exist in the latest snapshot and not be disabled.
4. Allows only prefixes `banana.` and `demo.`.
5. Requires confirmation for typing and click IDs containing `submit`, `send`, `publish`, `delete`, `remove`, `pay`, or `confirm`.

RPC callers are default-deny. A future UI confirmation flow must bind approval to the exact tool call and active turn.

## Trust caveat

Clevis NativeBackend loads trusted native code in-process. These checks protect against malformed or over-broad model plans; they do not sandbox a malicious plugin. Untrusted plugins must use a future Process/Wasm backend. The UI bridge validates declarative documents and ownership, but does not execute contributor scripts.
