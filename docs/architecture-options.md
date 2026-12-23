# /agent/** 插件拆分方案与调研结论

状态：用户已确认方案 C（六插件完整能力面），并确认 Banana 直接接入 `/ui/bridge` 与 `/ui/render/r-gpui`。本文保留调研与方案比较过程。

> 后续实现说明：`/ui/bridge` 将动作回调固定路由到 `/ui/<owner>`，因此 Banana 最终挂载为 `/ui/agent-banana`（plugin id 仍为 `agent-banana`），其余五个插件保持 `/agent/**`；下文的 `/agent/banana` 是早期方案记录。
>
> 更后续（2026-12）补充：插件已扩展为 8 个 native 插件（context、model、ui、tools、runtime、workspace、banana-state、banana），根目录 `bundle.clevis` 统一列出并用 `clevis rpc check .` 校验。`/agent/runtime` 的事件改发无 imports 的 `/ui/agent-banana-state`（插件 id `agent-banana-state`，负责 tween/事件/状态），`/ui/agent-banana` 保留原 plugin id 与回调路径，作为协调/聊天入口并导入 runtime、context、workspace、banana-state；`/agent/workspace` 持久化工作区与会话注册并固定注册 `banana-singleton`；`/agent/ui` 已接线 r-gpui `type_text`。下文“六插件”等描述均为历史调研记录，未改动正文。

## 1. 调研基线

### dsh

确认 `dsh` 对应 DeepSeek Harness：<https://github.com/deepseek-ai/deepseek-harness>，调研基线 `master@9e7a095`。

- Session 是 append-only 事件日志，模型可见历史由 surface 派生；压缩通过替换/摘要投影实现，原始日志保留。
- `LlmAdapter.stream()` 是唯一必需 provider 方法，统一 `StreamChunk`；runtime 负责注册、prepareCall、重试与路由。
- 工具使用 JSON Schema、执行前硬校验和 `pre-execute → approval → guard → execute → post-execute` 流水线；无审批渠道时默认拒绝。
- browser-use 按 Agent 隔离资源，CUA 复用工具注册与审批，但系统输入/应用授权单独确认。
- everything-is-a-plugin，但核心包仍明确分为 session、agent-loop、tools、llm、context/compaction。

证据：[architecture.md](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/architecture.md)、[session.ts](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/core/session/src/session.ts#L205-L223)、[llm/index.ts](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/llm/llm/src/index.ts#L184-L284)、[tools/pipeline.ts](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/core/tools/src/pipeline.ts#L305-L330)。

### MiniMax Code

确认仓库：<https://github.com/MiniMax-AI/minimax-code>，调研基线 `main@83d6ef8`。

- Session 跨多个 Turn；canonical committed history 与 live execution events 分离，历史提交有 operation id、revision 和回读确认。
- 每轮在第一个 await 前快照能力视图，模型看到的工具 schema 与实际执行能力保持一致。
- context-manager 负责 token 预算、工具输出归档、checkpoint 和请求前复测。
- provider 通过统一 Model/Api/StreamFn 注册表分发；工具采用 TypeBox schema + implementation + hooks。
- Browser Core 是 provider-neutral transport，使用语义快照和 opaque ref；桌面浏览器只是普通 RuntimeTool adapter。

证据：[README](https://github.com/MiniMax-AI/minimax-code/blob/main/README.md)、[Harness 架构说明](https://code.minimax.cn/docs/techblog/minimax-code-harness)、[context-manager](https://github.com/MiniMax-AI/minimax-code/blob/main/packages/agent-modules/context-manager/src/manager.ts)、[permission-core](https://github.com/MiniMax-AI/minimax-code/blob/main/packages/agent-modules/permission/src/permission-core.ts#L168-L318)、[browser-transport](https://github.com/MiniMax-AI/minimax-code/blob/main/packages/browser-core/src/browser-transport.ts#L62-L65)。

### Clevis

基线 `bfe8f5d3e67781023437909b46c7f195d9a904d2`：ABI v6、HostApi v9、RPC v1、control protocol v1。

- 插件根必须有 `plugin.clevis`；插件与 import/provide 的 `description` 必填。
- 跨插件只通过 manifest import/provide 与序列化 RPC 协作，不直接链接具体插件实现。
- 普通插件挂载与授权受路径段边界约束，不能使用 `/system/**`；Native 插件是可信进程内代码。
- generation 热重载依赖 drain/retire；控制 socket 使用启动 token、0600 权限和 peer UID 校验。
- 宿主不直接链接 NexusDB；持久化经 StateStore/宿主状态 API 或 /common/storage。
- UI bridge 是声明式文档 + 中继 + 渲染端，不执行贡献者脚本。

## 2. 方案 A：五插件薄能力面（推荐）

| 插件 | 路径 | 职责 | 主要接口 |
| --- | --- | --- | --- |
| context | `/agent/context` | canonical session log、history query、compaction plan、memory reference | append/history/compact/clear |
| model | `/agent/model` | provider registry、complete/stream、retry/timeout/cache | complete/stream |
| tools | `/agent/tools` | tool schema registry、执行流水线、权限/确认/审计；首版内置 GPUI UI tool pack | register/list/execute |
| runtime | `/agent/runtime` | 薄编排层：per-turn 能力快照、调用顺序、取消、事件分发、历史提交协调 | run/status/cancel |
| banana | `/agent/banana` | 香蕉形象、状态机、飞行动画、GPUI surface、接收 runtime 事件 | status/event/fly_to/cancel/ui_action |

依赖图：

```text
/agent/context ─┐
/agent/model  ───┼──> /agent/runtime ──> /agent/banana
/agent/tools  ───┘
```

箭头表示 runtime 通过 Clevis import 调用左侧服务，并向 banana 发送事件；不存在反向 Rust 依赖。

数据流：UI 目标 → runtime → context.history + tools.list → model.complete → runtime 发送 Thinking/Flying/Acting → tools.execute → context.append → banana.Idle。

生命周期：context 持久化；model 无状态；tools registry 随 generation 重建；runtime 只持有 per-turn 状态；banana 持有可丢弃的视觉状态。

权限：runtime 显式 grant 到四个服务；tools 对目标 allowlist、危险动作确认、未知工具默认拒绝；全部为普通插件，不使用 /system。

扩展点：新增 provider、tool pack、context projection、Banana renderer；首版不需要改 runtime。

优点：边界与 dsh/MiniMax Code 的核心包划分一致，RPC 方向清晰，能独立热重载与测试。缺点：五个 cdylib 的初始成本最高，runtime 必须保持薄。首版成本：中。

## 3. 方案 B：四插件合并工具与编排

| 插件 | 路径 | 职责 |
| --- | --- | --- |
| context | `/agent/context` | session/history/compaction |
| model | `/agent/model` | provider/stream |
| runtime | `/agent/runtime` | Agent loop + tool registry + 权限 + UI automation adapter |
| banana | `/agent/banana` | 形象/动画/UI/事件 |

依赖图：`context + model -> runtime -> banana`。

优点：插件数量少，首版最快。缺点：runtime 容易变成 god plugin；工具系统无法独立替换/授权/热重载；UI 自动化与策略耦合。首版成本：低到中。仅适合“先跑起来”的演示，不建议作为公开仓库长期基线。

## 4. 方案 C：六插件完整能力面

在方案 A 基础上增加：

| 插件 | 路径 | 职责 |
| --- | --- | --- |
| ui | `/agent/ui` | GPUI/browser/desktop automation provider、语义快照、opaque element ref、screenshot、资源生命周期 |

依赖图：`context + model -> runtime -> banana`，`ui -> tools -> runtime`。

优点：自动化传输与工具策略彻底分离，未来增加 Web/桌面 adapter 不需要改 tools。缺点：六插件、RPC 跳数更多，首版成本高。首版成本：高。建议等第二个 UI adapter 出现时再拆。

## 5. 调研初期的推荐

推荐方案 A，并遵守以下取舍：

- context、model、tools、runtime、banana 五个独立插件。
- UI automation 首版作为 tools 内的 GPUI tool pack，不单独拆 /agent/ui。
- 不拆 /agent/memory：首版 context 只做 session history + compaction + reference，向量记忆后续再说。
- 不按厂商拆 model 插件：/agent/model 内做 provider registry。
- banana 只负责形象、动画、UI 与事件消费，不承载插件加载、provider 或工具策略。
- runtime 是薄编排层，不复制 context/model/tools 的领域逻辑。
- 不增加 /system 插件，不改 Clevis host，不直接链接 NexusDB。

理由：既符合 dsh 的 capability seam 与 MiniMax Code 的 per-turn capability snapshot，又能落在 Clevis 的 import/provide RPC 边界上；同时避免首版过度拆分。

## 6. 用户最终决定

- 采用方案 C：`/agent/context`、`/agent/model`、`/agent/ui`、`/agent/tools`、`/agent/runtime`、`/agent/banana`。
- Banana 只作为 UI contributor，通过 `/ui/bridge` 发布声明式 surface；渲染由现有 `/ui/render/r-gpui` 承担。
- 不创建独立 GPUI 应用或新渲染器。Banana 在插件侧完成补间，并通过 bridge 推送位置/状态。
- Agent、model、tools、runtime 不直接依赖 GPUI。
