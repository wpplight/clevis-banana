# 模型 Provider 层（`/agent/model`）

本文记录 `/agent/model` 的 provider 抽象、四种 LLM 接口适配、参数映射、流式/超时/取消/重试语义、模型发现与能力识别、出站 egress 脱敏网关、配置与测试方式。

## 1. 范围与插件边界

`/agent/model` 只负责：

- provider 配置与注册表（provider kind、base URL、API key 来源、model、headers、timeout、retry、手动能力覆盖）；
- 四种接口的请求/响应与参数映射（OpenAI-compatible Chat Completions、OpenAI Responses、Anthropic Messages、Google Gemini）；
- 阻塞式 run（非流式）与真实 SSE 流式解析；
- usage、finish reason 与结构化错误映射；
- 结构化 JSON 输出与 tool definitions / tool calls 适配；
- 有边界的模型发现（`discover`）、分页、能力元数据合并与手动覆盖；
- 统一的发送前出站 egress 脱敏网关（规则式、确定性、持久化占位符注册表、缓存前缀稳定）；
- 通用多轮 chat 接口（`ChatRequest`/`ChatResponse`，含原生 tool definitions / tool calls），`/agent/runtime` 的 Agent loop 通过 `/agent/model run` 使用它完成多轮工具调用；
- 把通用 chat 层适配为现有 `LlmProvider` 的 typed `ModelResponse` / `Plan` 契约（`/agent/model complete` 保留，用于兼容与其他调用方）。

不负责：UI 渲染、工具权限/确认策略、Agent 编排、持久化历史与压缩。核心 crate `agent-model` 不依赖 Clevis runtime、GPUI 或具体 UI 实现；只有 `plugins/agent/model` 包装 Clevis RPC 与配置字节。

## 2. 参考实现与确认的四种接口

### dsh

本地基线：本地检出的 dsh 仓库（路径因人而异）。

- `packages/llm/llm-pi-ai/src/provider.ts` 的 `PROTOCOLS` 表明确列出四种协议：`openai-completions`、`openai-responses`、`anthropic-messages`、`google-generative-ai`。
- `packages/llm/llm-pi-ai/README.md` 与 `docs/subsystems/llm-streaming.md` 定义了 provider-neutral message/content block、`StreamChunk`、disjoint token usage、错误码、重试策略与 replay 语义。
- `packages/llm/llm-pi-ai` 依赖的 `@earendil-works/pi-ai@1.9.0` 包含 `dist/api/openai-responses.js`、`openai-responses-shared.js` 以及离线模型能力目录 `dist/providers/data/*.json`。
- `packages/llm/llm-deepseek/README.md` 与 `src/serialize.ts` / `src/translate.ts` 使用 DeepSeek Messages（Anthropic Messages 兼容的 `/v1/messages`），包含 `x-api-key`、`anthropic-version`、`thinking`、`output_config.effort`、`stop_sequences`、cache usage 与 SSE 事件转换。

### mcode（MiniMax Code 0.7.0 bundle）

本地 bundle：MiniMax Code 0.7.0 安装目录下的 `chunks/` 目录。

- `openai-completions-FMG2POHB.js` + `chunk-FAL4W222.js`：OpenAI-compatible Chat Completions 请求映射。
- `openai-responses-JZX3667C.js` + `chunk-ZB5OYWRJ.js`：OpenAI Responses 请求映射（`input` items、`function_call`/`function_call_output`、`tools` 扁平结构、`max_output_tokens`、`reasoning`、`store:false`、SSE `response.*` 事件）。
- `anthropic-WPL3IV6N.js` + `chunk-C7TPTRGB.js`：Anthropic Messages。
- `google-JIAE7APT.js` + `chunk-TBWJS4AE.js`：Google Gemini。
- 另外也存在 `google-vertex-*`、`azure-openai-responses-*`、`openai-codex-responses-*` 等协议实现。

### 已实现的四种主流接口

1. **OpenAI-compatible Chat Completions**：`POST {base_url}/chat/completions`，`Authorization: Bearer <key>`。
2. **OpenAI Responses**：`POST {base_url}/responses`，`Authorization: Bearer <key>`。
3. **Anthropic Messages**：`POST {base_url}/v1/messages`，`x-api-key: <key>` + `anthropic-version`。
4. **Google Gemini（Google Generative AI）**：`POST {base_url}/{version}/models/{model}:generateContent` 或 `:streamGenerateContent?alt=sse`，`x-goog-api-key: <key>`。

未实现：Google Vertex、Azure OpenAI Responses、OpenAI Codex Responses、Bedrock 等；`WireAdapter` 可继续扩展。

## 3. 代码结构

核心 crate `crates/agent-model/src/`：

| 文件 | 职责 |
| --- | --- |
| `types.rs` | provider-neutral `ChatRequest` / `ChatMessage` / `ToolDefinition` / `ToolChoice` / `ResponseFormat` / `ChatResponse` / `ContentBlock` / `StreamEvent` / `TokenUsage` / `FinishReason` / `CancelToken` / `GenerationOptions` / `ReasoningOptions` |
| `config.rs` | `ProviderKind`（含 `openai_responses`）、`ProviderConfig`（含 `model_capabilities`）、`SecretString`、`RetryPolicy`、`CompatConfig`、API key 解析与校验 |
| `error.rs` | `ProviderError` / `ProviderErrorCode`（含 `discovery_failed`、`egress_failed`）、HTTP 状态与错误体分类、retry-after / request-id 提取、密钥与敏感 header 值脱敏 |
| `sse.rs` | 增量 SSE 解析器与带取消检查的阻塞读取循环 |
| `http.rs` | 基于 `ureq`（blocking + native-tls）的 POST/GET 传输、阶段超时与状态码处理 |
| `wire.rs` | 公共 wire 工具：headers 合并、extra_body 深合并、tool arguments 解析、JSON 指令拼接、percent encoding |
| `openai.rs` | OpenAI-compatible Chat Completions `WireAdapter` |
| `openai_responses.rs` | OpenAI Responses `WireAdapter`（run/stream、input items、扁平 function tools、`text.format`、reasoning、SSE `response.*`） |
| `anthropic.rs` | Anthropic Messages `WireAdapter` |
| `gemini.rs` | Google Gemini `WireAdapter` |
| `provider.rs` | `ChatProvider` trait、`HttpProvider`（统一重试/取消/错误包装/错误脱敏）、`build_provider` |
| `registry.rs` | `ProviderRegistry`、多路由选择、`ProviderListResponse`（不泄露密钥） |
| `mock.rs` | 确定性 `MockProvider`（同时实现 `LlmProvider` 与 `ChatProvider`；后者在有 tools 时按 goal 确定性返回单条 tool call，并在 tool 结果后返回 `mock: completed`） |
| `plan.rs` | `ProviderLlmAdapter`：`ModelRequest` ↔ `ChatRequest`、`banana_plan` JSON Schema、JSON/工具调用到 `ModelResponse` 的解析 |
| `capabilities.rs` | `CapabilitySource` / `CapabilityValue` / `ModelCapabilities` / `ModelCapabilityOverride` / `ReasoningCapabilities` / `ThinkingBudgetRange` |
| `catalog.rs` | 仓库内置离线能力目录（基于本地 pi-ai 数据整理，未知模型返回 `None`） |
| `discovery.rs` | `DiscoverRequest` / `DiscoverResponse` / `DiscoveredModel`、`discover_models`、协议探测、分页、列表能力解析与合并 |
| `egress.rs` | `EgressConfig` / `EgressGateway` / `EgressStore` / `MemoryEgressStore`、内置与自定义规则、确定性 HMAC 占位符、持久化 hash 注册表、碰撞检测与缓存一致性诊断 |

插件包装 `plugins/agent/model/src/`：

- `service.rs`：`ModelService` 从配置字节构建 `ProviderRegistry` 与 plan backend；处理 `complete` / `tokens` / `run` / `stream_chat` / `providers` / `discover`。
- `lib.rs`：Clevis `Plugin` 实现与 RPC 分发；`storage.rs` 把核心 `EgressStore` 映射到 Clevis `/common/storage`（固定 path `/agent/model`）。
- `plugin.clevis`：提供 `/agent/model` 方法，并声明可选 `import /common/storage 1 optional`（仅在 egress 开启时实际访问）：
  - `rpc complete(bytes) -> bytes`：兼容 runtime 的 typed `ModelRequest -> ModelResponse`；
  - `stream tokens(bytes) -> stream bytes`：兼容 runtime 的 plan 流式文本块；
  - `rpc run(bytes) -> bytes`：通用 `ChatRequest -> ChatResponse` 非流式调用；
  - `stream stream_chat(bytes) -> stream bytes`：通用流式调用，逐块输出 `StreamEvent` JSON；
  - `rpc providers(bytes) -> bytes`：返回路由摘要（kind、base URL、model、是否有 key、key 来源），不返回密钥值；
  - `rpc discover(bytes) -> bytes`：模型发现与统一能力元数据。

## 4. 配置与 API key

插件配置是 JSON 字节（Clevis `Plugin::new(host, config)` 传入；空配置或 `{}` 默认使用确定性 MockProvider）。

### 单 provider

```json
{
  "kind": "openai_responses",
  "base_url": "https://api.openai.com/v1",
  "api_key_env": "OPENAI_API_KEY",
  "model": "gpt-5",
  "headers": { "X-App": "clevis-banana" },
  "timeout_ms": 60000,
  "connect_timeout_ms": 10000,
  "stream_idle_timeout_ms": 120000,
  "retry": { "max_retries": 2, "initial_backoff_ms": 500, "max_backoff_ms": 8000 },
  "defaults": { "temperature": 0.2, "max_tokens": 1024, "stop": [] },
  "compat": { "openai_responses_send_stop": false },
  "egress": {
    "enabled": true,
    "policy_version": "v1",
    "session_scope": "session-1",
    "salt": "replace-with-your-stable-salt",
    "literal_terms": ["MY_LITERAL_SECRET"],
    "custom_rules": [
      { "id": "employee_id", "pattern": "EMP-[0-9]{6}", "kind": "employee_id", "enabled": true }
    ],
    "allowlist": ["PUBLIC_VALUE"],
    "replacement_format": "[REDACTED:{kind}:{digest}]",
    "matching": { "case_sensitive": true, "normalization": "none" }
  },
  "model_capabilities": {
    "gpt-5": { "context_window": 400000, "reasoning_efforts": ["low", "medium", "high"] }
  },
  "extra_body": {}
}
```

### 多 provider 注册表

```json
{
  "default": "openai",
  "providers": {
    "openai": {
      "kind": "openai_responses",
      "api_key_env": "OPENAI_API_KEY",
      "model": "gpt-5"
    },
    "anthropic": {
      "kind": "anthropic_messages",
      "api_key_env": "ANTHROPIC_API_KEY",
      "model": "claude-sonnet-4-6"
    },
    "gemini": {
      "kind": "google_gemini",
      "api_key_env": "GEMINI_API_KEY",
      "model": "gemini-2.5-flash"
    }
  }
}
```

`kind` 支持规范名与别名：

- `mock`
- `openai_chat_completions`（别名 `openai`、`openai-completions`、`openai_completions`、`openai_chat`）
- `openai_responses`（别名 `responses`、`openai-responses`、`openai_responses_api`）
- `anthropic_messages`（别名 `anthropic`、`anthropic-messages`）
- `google_gemini`（别名 `gemini`、`google`、`google-generative-ai`、`google_generative_ai`）

字段说明：

| 字段 | 默认 | 说明 |
| --- | --- | --- |
| `kind` | `mock` | 协议类型 |
| `base_url` | 协议默认根 | OpenAI Chat/Responses 默认 `https://api.openai.com/v1`；Anthropic 默认 `https://api.anthropic.com`；Gemini 默认 `https://generativelanguage.googleapis.com` |
| `api_key_env` | 无 | 环境变量名；请求时解析，未设置/为空返回 `missing_credential`，错误只包含变量名 |
| `api_key` | 无 | 直接配置值（仅用于受控配置；Debug/状态输出均脱敏） |
| `model` | 无 | 默认模型；真实 provider 在配置加载时允许留空（便于先 `discover` 选型），但执行 `complete`/`run`/`stream_chat` 前必须由配置或 `ChatRequest.model` 提供 |
| `headers` | `{}` | 额外请求头；优先级低于 request.headers，高于协议默认头 |
| `timeout_ms` | `60000` | 非流式整体请求超时；流式响应头等待超时 |
| `connect_timeout_ms` | `10000` | 连接/TLS 握手超时 |
| `stream_idle_timeout_ms` | `120000` | 流式单次读超时（空闲超时） |
| `retry` | `max_retries=2, initial=500ms, max=8000ms` | 指数退避；有 `Retry-After`/`Retry-After-Ms` 时优先使用（上限 60s） |
| `defaults` | 空 | 默认 `temperature` / `top_p` / `top_k` / `max_tokens` / `stop` / `reasoning`；请求字段覆盖默认 |
| `compat` | 空 | provider 特有兼容开关，见下表 |
| `extra_body` | 无 | 深合并进最终 JSON body；request.extra_body 覆盖 config.extra_body |
| `model_capabilities` | `{}` | 按模型 id 手动覆盖能力元数据（字段同 `ModelCapabilityOverride`）；`discover` 时以 `source: override` 生效 |
| `egress` | `enabled=false` | 出站脱敏策略（见第 9 节）；默认关闭，开启后首次出站请求会校验/初始化 `/common/storage` 注册表 |

`compat` 字段：

| 字段 | 适用协议 | 说明 |
| --- | --- | --- |
| `openai_max_tokens_field` | OpenAI Chat | `max_tokens`（默认）或 `max_completion_tokens` |
| `openai_developer_role` | OpenAI Chat / Responses | `true` 时 system 消息使用 `developer` 角色，默认 `false`（`system`） |
| `openai_stream_include_usage` | OpenAI Chat | 默认 `true`，流式请求带 `stream_options.include_usage` |
| `openai_reasoning_field` | OpenAI Chat | 历史 assistant reasoning 回传字段名（如 `reasoning_content`）；默认不回传 |
| `openai_tool_result_name` | OpenAI Chat | `true` 时 tool 消息附带 `name`，默认不附带 |
| `openai_responses_send_stop` | OpenAI Responses | 默认 `false`：Responses API 无原生 `stop` 参数，默认不发送；兼容网关可设为 `true` 或通过 `extra_body` 透传 |
| `anthropic_version` | Anthropic | 默认 `2023-06-01` |
| `anthropic_beta` | Anthropic | 数组，合并为 `anthropic-beta: a,b` |
| `anthropic_thinking_mode` | Anthropic | `enabled`（默认，带 `budget_tokens`，缺省 1024）、`adaptive`（`type: adaptive`）或 `minimal`（`type: enabled`，不强制 budget，适配 DeepSeek Messages） |
| `gemini_api_version` | Gemini | 默认 `v1beta` |

安全约束：

- 代码中不存在硬编码 API key；只能来自 `api_key_env` 指向的环境变量或配置的 `api_key`。
- `SecretString` 的 `Debug`/`Serialize` 输出 `<redacted>`；`ProviderConfig` / `DiscoverRequest` 的 Debug 脱敏敏感 header（authorization/api-key/token/secret/cookie/password）。
- 所有 provider 错误与 discovery 错误在返回前会把已解析 API key 与敏感 header 值替换为 `<redacted>`，避免上游错误体回显密钥。
- `providers` RPC 只返回 `has_api_key` 与 `api_key_source`（`config` / `env:NAME` / `headers` / `missing` / `not_required`），不返回值。
- `discover` 响应不包含请求 headers 或密钥；warnings 也会脱敏。
- 缺失凭据在发起 HTTP 前失败为 `missing_credential`，不重试。

URL 构造：

- OpenAI Chat：base 默认包含 `/v1`；若 base 已以 `/chat/completions` 结尾则直接使用，否则追加 `/chat/completions`。
- OpenAI Responses：若 base 已以 `/responses` 结尾则直接使用，否则追加 `/responses`。
- Anthropic：若 base 以 `/messages` 结尾直接使用；以 `/v1` 结尾追加 `/messages`；否则追加 `/v1/messages`。
- Gemini：若 base 以 `/v1beta`、`/v1`、`/v1alpha` 结尾则不再追加版本；否则追加 `/{version}`；模型名可带 `models/` 前缀；流式追加 `:streamGenerateContent?alt=sse`。

## 5. 参数映射表

| 统一字段 | OpenAI-compatible Chat Completions | OpenAI Responses | Anthropic Messages | Google Gemini |
| --- | --- | --- | --- | --- |
| 端点与认证 | `POST /chat/completions`；`Authorization: Bearer <key>` | `POST /responses`；`Authorization: Bearer <key>` | `POST /v1/messages`；`x-api-key` + `anthropic-version`（默认 `2023-06-01`），可选 `anthropic-beta` | `POST /{version}/models/{model}:generateContent`；`x-goog-api-key`；流式 `:streamGenerateContent?alt=sse` |
| system 消息 | `system`（或 `developer`）消息 | `input` 中的 `{role:"system"}`（或 `developer`，content 字符串） | 合并到顶层 `system` | 合并到 `systemInstruction.parts[0].text` |
| user 消息 | `{role:"user", content: text}` | `{role:"user", content:[{type:"input_text", text}]}` | `{role:"user", content:[{type:"text", text}]}` | `{role:"user", parts:[{text}]}` |
| assistant 文本 | `content` 字符串 | `{type:"message", role:"assistant", content:[{type:"output_text", text, annotations:[]}], status:"completed"}` | `text` content block | `{role:"model", parts:[{text}]}` |
| assistant tool calls | `tool_calls[{id,type:"function",function:{name,arguments}}]` | 独立 `{type:"function_call", call_id, name, arguments, status:"completed"}` | `tool_use{id,name,input}` | `functionCall{name,args}` |
| assistant reasoning 历史 | 由 `openai_reasoning_field` 指定字段回传 | `reasoning_signature` 为 JSON 对象时作为 input item 原样回放；否则省略 | `thinking{thinking,signature}`（需要 signature） | 不回传历史 thinking |
| tool 结果消息 | `{role:"tool", tool_call_id, content}`；`name` 仅 compat 开启时附带 | 独立 `{type:"function_call_output", call_id, output}` | user 消息中的 `tool_result{tool_use_id, content, is_error?}` | user 消息中的 `functionResponse{name, response}` |
| tool definitions | `tools:[{type:"function",function:{name,description,parameters,strict?}}]` | 扁平 `tools:[{type:"function", name, description, parameters, strict}]`（`strict` 缺省 `false`） | `tools:[{name,description,input_schema,strict?}]` | `tools:[{functionDeclarations:[{name,description,parameters}]}]` |
| tool_choice | `auto` / `none` / `required` / `{type:"function",function:{name}}` | `auto` / `none` / `required` / `{type:"function", name}` | `{type:"auto"}` / `{type:"none"}` / `{type:"any"}` / `{type:"tool",name}` | `functionCallingConfig.mode`: `AUTO` / `NONE` / `ANY`；指定工具时 `ANY` + `allowedFunctionNames` |
| temperature | `temperature` | `temperature` | `temperature`（启用 thinking 时省略） | `generationConfig.temperature` |
| top_p | `top_p` | `top_p` | `top_p` | `generationConfig.topP` |
| top_k | 不发送（可用 `extra_body`） | 不发送（Responses 无标准 top_k；可用 `extra_body`） | `top_k` | `generationConfig.topK` |
| max_tokens | `max_tokens`（默认）或 `max_completion_tokens`（compat） | `max_output_tokens` | `max_tokens`（必填，缺省 4096） | `generationConfig.maxOutputTokens` |
| stop | `stop: [...]` | Responses 无原生字段：默认不发送；`openai_responses_send_stop=true` 或 `extra_body` 可透传 `stop` | `stop_sequences: [...]` | `generationConfig.stopSequences: [...]` |
| reasoning / thinking | `reasoning_effort`（来自 `effort`；`enabled=false` 时 `"none"`）；厂商特有字段用 `extra_body` | `reasoning:{effort, summary:"auto"}`（`enabled=false` → `{effort:"none"}`；`enabled=true` 且无 effort 默认 `"medium"`；同时发 `include:["reasoning.encrypted_content"]`）；`budget_tokens` 不支持（报 `unsupported_option`，除非同时提供 effort） | `thinking:{type:"enabled",budget_tokens}` / `disabled` / `adaptive`；`effort` → `output_config.effort` | `thinkingConfig`: `thinkingLevel`（effort 优先）或 `thinkingBudget`（budget_tokens）；`includeThoughts`；`enabled=false` → budget 0 |
| 结构化输出 | `response_format`: `json_object` 或 `json_schema` | `text.format`: `{type:"json_object"}` 或 `{type:"json_schema", name, schema, strict?, description?}` | 无原生字段：将 JSON Schema 约束追加到 `system` | `responseMimeType:"application/json"` + `responseSchema`（清理 Gemini 不兼容关键字） |
| 额外 headers/body | headers 合并；`extra_body` 深合并 | 同左 | 同左 | 同左 |
| usage | `prompt_tokens`/`completion_tokens`/`total_tokens` + cache/reasoning details | `input_tokens`/`output_tokens`/`total_tokens` + `input_tokens_details.cached_tokens`/`cache_write_tokens`、`output_tokens_details.reasoning_tokens`；`input = input_tokens - cached - cache_write` | `input_tokens`、`output_tokens`、`cache_read_input_tokens`、`cache_creation_input_tokens`；total 为四项之和 | `promptTokenCount`、`candidatesTokenCount`、`thoughtsTokenCount`、`cachedContentTokenCount`、`totalTokenCount` |
| finish reason | `stop/length/tool_calls/content_filter` 映射 | `status`: `completed`→stop（有 tool_calls 时 tool_calls）；`incomplete`+`max_output_tokens`→max_tokens、`content_filter`→content_filter；`failed`/`cancelled`→错误 | `end_turn/stop_sequence/pause_turn/max_tokens/tool_use/refusal` 映射 | `STOP/MAX_TOKENS/SAFETY/RECITATION/...` 映射 |
| 流式 | `stream:true` + `stream_options.include_usage`；SSE delta/tool_calls/usage/`[DONE]` | `stream:true`；SSE `response.created`、`response.output_item.added/done`、`response.output_text.delta/done`、`response.reasoning_summary_text.delta`、`response.reasoning_text.delta`、`response.function_call_arguments.delta/done`、`response.completed`/`incomplete`、`response.failed`、`error` | `message_start`、`content_block_*`、`message_delta`、`message_stop`、`error` | SSE `candidates[0].content.parts`、`finishReason`、`usageMetadata` |

## 6. 流式、超时、取消与重试语义

- 网络层：核心 crate 使用阻塞 `ureq`（`native-tls`），插件边界不变；错误均映射为 `ProviderError`，包含 `code`、`message`、可选 `status` / `request_id` / `retry_after_ms` / `provider`。
- SSE：`SseParser` 增量处理任意字节分块、CRLF、注释行、多行 `data:`、`event:` 名称；`read_sse_events` 在每次读与每个事件回调前后检查 `CancelToken`。
- 流式结果：解析器持续累积文本、reasoning、tool call arguments，流结束时产生最终 `ChatResponse`，并先发 `StreamEvent::Usage` 再发 `StreamEvent::Finish`；如果流在终止事件前断开（OpenAI `[DONE]`/finishReason、Anthropic `message_stop`、Responses `response.completed`、Gemini 流结束），返回 `stream_closed` 或明确的错误事件。
- 超时：非流式使用 `timeout_ms`（含连接/响应/body）与 `connect_timeout_ms`；流式使用 `timeout_ms` 等响应头、`connect_timeout_ms` 连接、`stream_idle_timeout_ms` 每次读空闲超时；超时映射为 `timeout`。
- 重试：默认最多 2 次（指数退避，`initial_backoff_ms`→`max_backoff_ms`），优先遵守服务端 `retry-after-ms` / `retry-after` 秒数（上限 60s）。可重试错误码：`timeout`、`transport`、`rate_limit`、`server`、`stream_closed`、`empty_response`。不重试：`auth`、`quota`、`invalid_request`、`context_window_exceeded`、`content_refused`、`invalid_tool_arguments`、`unsupported_*`、`cancelled`、`missing_credential`、`invalid_config`、`discovery_failed`、`egress_failed`。
- 流式重试只在尚未向调用方发出任何事件前进行；一旦已经发出 delta/usage 事件，后续失败直接返回错误，避免重复输出。
- 取消：`CancelToken` 可在请求前、重试等待中、SSE 读取/事件间取消；阻塞 socket 读的取消感知受 `stream_idle_timeout_ms` 上界约束，超时后若 token 已取消返回 `cancelled`。
- 错误映射：401/403→`auth`；429→`rate_limit`（body 明确 quota/balance 时 `quota`）；400/404/413/422→`invalid_request`（上下文超限措辞优先映射 `context_window_exceeded`，内容策略/拒答措辞映射 `content_refused`）；408→`timeout`；5xx→`server`；其他状态→`http_status`。支持 OpenAI/Responses `{error:{message,type,code}}`、Anthropic `{type:"error",error:{type,message}}`、Gemini `{error:{code,message,status}}` 错误体；`request-id`/`x-request-id`/`x-amzn-requestid`/`x-goog-request-id` 会写入错误诊断；错误信息中的 API key 与敏感 header 值统一替换为 `<redacted>`。

## 7. 结构化输出、runtime run 与 typed Plan 适配

### runtime 的 ChatRequest 多轮路径

- `/agent/runtime` 每轮调用 `/agent/model run`（`ChatRequest -> ChatResponse`）：`messages` 由 `/agent/context` 历史转换（system/user/assistant 文本、assistant `tool_calls`、带 `is_error` 的 tool 结果），`tools` 为 `/agent/tools list` 返回的当前 scope 工具定义（`normal` 6 个 UI 工具，`banana` 另加 3 个 `clevis.*`）；system prompt 包含 `Session`、`Preset`、可用工具与 UI elements JSON 快照。
- 模型返回原生 `tool_calls` 时由 runtime 逐条执行并写入 context，再把 tool 结果带入下一轮；模型若只返回 JSON `Plan` 文本（可带 ```json 围栏），runtime 会回退合成 `plan_call_N` tool calls。
- `ChatRequest` 增加可选元数据字段 `session_id`、`preset`（`Option<AgentPreset>`），仅用于本地调用方元数据，不会写入四种协议的 HTTP 请求体，也不影响 wire 映射。`ModelRequest`（typed plan 路径）增加可选 `session_id` 与带默认值 `normal` 的 `preset`；`ProviderLlmAdapter` 在存在 `session_id` 时会把 `Session: ...` / `Preset: ...` 追加到 plan prompt 的 user 消息中。两者均带 `#[serde(default)]`，旧调用方无需填写。

### typed Plan 适配（`/agent/model complete`）

- `ProviderLlmAdapter` 把 `ModelRequest`（goal/history/elements/tools，可选 session_id/preset）转为 `ChatRequest`：
  - system prompt 说明 Banana 只输出 typed plan JSON；
  - history 按 `ContextRole` 转为 system/user/assistant；Tool 历史转为 user 文本；
  - 当前 goal、UI elements JSON、tools JSON（以及可选 Session/Preset）放入 user 消息；
  - 附带 `tools` 定义与 `response_format = JsonSchema{name:"banana_plan", schema: plan_response_schema()}`；
  - 同时传递 tools 是为了在模型选择 tool_calls 时也能映射回 `Plan`。
- 响应解析：优先使用 `response.tool_calls`（工具名映射 `list/click/type/scroll/drag/screenshot`，参数映射 target/text/delta/to），否则从文本提取 JSON（支持 ```json 代码围栏），先按 `ModelResponse` 解析，再回退到 `Plan`；非法 JSON/未知工具/非法参数返回结构化错误。

### MockProvider 行为

- `LlmProvider::complete`（`/agent/model complete`）保持原有确定性：按 goal 关键字映射固定 `Plan`（`type` / `click`|`fly` / `scroll` / 其他 -> `list`），`tokens` 返回确定性分块。
- `ChatProvider::complete`（`/agent/model run`）确定性：
  - 无 tools（或最后一条消息不是 `User`/`Tool`）时返回文本 `mock: {last_user}`；
  - tools 非空且最后一条消息为 `User` 时，按该消息文本（小写匹配）返回单条 tool call（`id = mock_call_1`）：含 `type` -> `type {"target":"banana.input","text":"hello from Banana"}`，含 `click` 或 `fly` -> `click {"target":"banana.button"}`，含 `scroll` -> `scroll {"target":"banana.viewport","delta":{...}}`，否则 `list {}`；如果选中的工具不在 `tools` 中，回退为 `tools[0]` + `{}`；
  - tools 非空且最后一条消息为 `Tool` 时返回文本 `mock: completed`（结束循环）；
  - `stream` 对 `complete` 结果按 8 字符分块输出 delta/usage/finish，并支持 `CancelToken`。

## 8. 模型发现与能力识别（`discover` RPC）

### 输入

`discover(bytes) -> bytes` 接受 JSON `DiscoverRequest`：

```json
{
  "provider": "openai",
  "base_url": "https://api.openai.com/v1",
  "api_key_env": "OPENAI_API_KEY",
  "api_key": null,
  "headers": { "X-App": "clevis-banana" },
  "protocol": "openai_responses",
  "timeout_ms": 10000,
  "max_pages": 5,
  "max_models": 1000,
  "capability_overrides": {
    "gpt-5": {
      "context_window": 400000,
      "reasoning_efforts": ["low", "medium", "high"],
      "thinking_budget": { "min_tokens": 1024, "max_tokens": 32768 }
    }
  }
}
```

- `provider`：可选，引用已配置的 provider route；继承其 `base_url`、`api_key`/`api_key_env`、`headers`、`compat`、`model_capabilities` 和协议（route 为 `mock` 时仍可自动探测）。
- `base_url`：未提供 `provider` 时必填；与请求配置使用相同的 base URL 约定。
- key 解析优先级：`api_key` > `api_key_env`（缺失报 `missing_credential`）> route 的 key 配置/环境变量；都未提供时允许 keyless 请求（由端点决定是否 401）。
- `headers`：与 route headers 合并，request 优先；敏感值只在请求中使用，不返回、不记录，并在错误/warnings 中脱敏。
- `protocol`：显式指定时只探测该协议（`mock` 拒绝）；未指定时做有边界自动探测：
  - base URL 路径含 `/responses` 时优先 `openai_responses`，否则依次尝试 `openai_chat_completions`、`anthropic_messages`、`google_gemini`；
  - 每协议只发模型列表 GET（`timeout_ms` 默认 10s，`connect_timeout_ms` 取 `min(timeout_ms, 5s)`），不发起任何推理调用；
  - 自动探测遇到共享 `/v1/models` 响应时会按响应形状识别 Anthropic 列表；OpenAI-compatible `/models` 同时服务 Chat Completions 与 Responses，未显式指定时默认 `openai_chat_completions` 并在 warnings 提示可用 `protocol=openai_responses` 强制；
  - 所有协议都失败时返回 `discovery_failed`，错误信息列出每个尝试的协议与脱敏后的失败原因。
- 分页：默认最多 `max_pages=5`（clamp 1..20）、`max_models=1000`（clamp 1..5000）；支持 `next_page_token`/`nextPageToken`、`next_cursor`、`next`/`links.next`、`has_more`+`last_id`（OpenAI 用 `after`，Anthropic 用 `after_id`）、Gemini `nextPageToken`（`pageToken`）；后续页失败或达到上限时返回已收集模型并写 warning，第一页失败则返回明确错误。

### 模型列表接口

| 协议 | 模型列表请求 | 解析要点 |
| --- | --- | --- |
| `openai_chat_completions` | `GET {base}/models`，`Authorization: Bearer` | `data`/`models` 数组或顶层数组；常见能力字段（`context_length`、`max_output_tokens`、`capabilities`、`supported_parameters`、`architecture.input_modalities` 等） |
| `openai_responses` | 同 OpenAI `/models`（base 若以 `/responses` 结尾先剥离）；报告协议为 `openai_responses` | 同 OpenAI 列表解析 |
| `anthropic_messages` | `GET {base}/v1/models`，`x-api-key` + `anthropic-version`（+ beta） | `data` 数组；`display_name`；`capabilities` 中 `thinking`/`image_input`/`tool_use`/`structured_outputs` 等；`has_more`+`last_id` 用 `after_id` 分页 |
| `google_gemini` | `GET {base}/{version}/models`，`x-goog-api-key` | `models` 数组；`inputTokenLimit`/`outputTokenLimit`；`supportedGenerationMethods` 过滤仅 embedding 的模型；`nextPageToken` 用 `pageToken` 分页 |

### 统一能力元数据与合并优先级

每个模型返回：

```json
{
  "id": "gpt-5",
  "display_name": null,
  "capabilities": {
    "context_window": { "value": 400000, "source": "catalog" },
    "max_output_tokens": { "value": 128000, "source": "catalog" },
    "tool_calling": { "value": true, "source": "list" },
    "structured_output": { "value": true, "source": "list" },
    "vision": { "value": true, "source": "list" },
    "input_modalities": { "value": ["text", "image"], "source": "catalog" },
    "reasoning": {
      "supported": { "value": true, "source": "catalog" },
      "efforts": { "value": ["low", "high"], "source": "list" },
      "thinking_budget": { "value": null, "source": "unknown" }
    }
  }
}
```

- 每个字段是 `{value, source}`；未知字段显式输出 `value: null, source: "unknown"`，不编造。
- 合并优先级：**手动覆盖（`source: "override"`）> 列表响应字段（`source: "list"`）> 仓库离线目录（`source: "catalog"`）> unknown**。
- 离线目录：`crates/agent-model/src/catalog.rs` 基于本地 pi-ai 数据整理了常见 OpenAI/Anthropic/Gemini/DeepSeek 模型（上下文、最大输出、工具/视觉/结构化、reasoning 等级）；未知模型不填值。
- 手动覆盖：`ProviderConfig.model_capabilities`（按模型 id）与 `DiscoverRequest.capability_overrides`（请求级，优先于 route 配置）；支持字段：`context_window`、`max_output_tokens`、`tool_calling`、`structured_output`、`vision`、`input_modalities`、`reasoning_supported`、`reasoning_efforts`、`thinking_budget{min_tokens,max_tokens}`。
- 先发现后选型：provider 配置允许不填 `model` 加载并执行 `discover`；选定模型后设置配置 `model`（或对通用 `run`/`stream_chat` 在 `ChatRequest.model` 中传入）即可走现有请求路径；缺少 model 的 `complete`/`run` 会返回 `invalid_config`。
- 发现不会产生真实推理费用：只访问模型列表接口，不调用 `responses`/`chat/completions`/`messages`/`generateContent`。

## 9. AI gateway / 出站脱敏（egress）

### 9.1 唯一执行入口与边界

- 核心入口是 `EgressGateway`（`crates/agent-model/src/egress.rs`）。`HttpProvider` 在协议适配器完成请求体构造后、进入 HTTP 发送/重试循环前调用一次 `apply_to_prepared_request`；四种协议、非流式 `complete`、SSE 流式 `stream` 和所有重试共用这一条路径。
- 请求体在重试循环之前只构造并脱敏一次，重试复用同一份 `PreparedRequest`，因此重试不会重新随机化或改变占位符。
- 只处理出站 JSON 请求体的字符串值（递归遍历嵌套对象/数组/字符串），不修改本地 `ChatRequest`、会话历史、`/agent/context` 或响应内容；不重写对象键，也不处理 HTTP headers（认证 header 仍由 provider 原有密钥脱敏逻辑保护）。
- **第一版不做占位符回填（rehydration）**：模型看到的是稳定占位符，模型输出中的占位符不会被替换回原文，本地历史也不会被回写。调用方不得把占位符当作真实密钥写回本地配置或历史。
- 默认关闭：`egress.enabled` 缺省为 `false`，禁用时直接返回原始 body 字节，不访问 storage，不改变现有行为。

### 9.2 配置字段

`egress` 可配置在单 provider 对象或 registry 的每个 route 内：

```json
{
  "enabled": true,
  "policy_version": "v1",
  "session_scope": "session-1",
  "salt": "replace-with-your-stable-salt",
  "literal_terms": ["MY_LITERAL_SECRET", "ACME_SECRET_WORD"],
  "custom_rules": [
    {
      "id": "employee_id",
      "pattern": "EMP-[0-9]{6}",
      "kind": "employee_id",
      "capture_group": 0,
      "case_sensitive": true,
      "enabled": true
    }
  ],
  "allowlist": ["PUBLIC_VALUE"],
  "replacement_format": "[REDACTED:{kind}:{digest}]",
  "matching": { "case_sensitive": true, "normalization": "none" }
}
```

| 字段 | 说明 |
| --- | --- |
| `enabled` | 默认 `false`。开启后必须能访问持久化 registry；未启用时允许没有 storage。 |
| `policy_version` | 操作者可见版本标签（默认 `v1`，只允许 ASCII 字母/数字/`_`/`-`/`.`，1..=64 字节），参与 policy fingerprint。 |
| `session_scope` | 会话作用域（默认 `default`，1..=512 字节）；只以 SHA-256 摘要存储和暴露，用于占位符/注册表分区。 |
| `salt` | 可选自定义盐；未配置时使用稳定默认盐并持久化在 policy metadata。更换盐会使 policy fingerprint 变化并生成新映射；旧映射保留。 |
| `literal_terms` | 外部脱敏词列表（精确字符串，按 `matching.case_sensitive` 匹配；空项忽略）。 |
| `custom_rules` | 外部正则规则（Rust `regex` 语法）。`id` 必须唯一；`kind` 缺省为 `id`；`capture_group` 缺省为 0；`case_sensitive` 可覆盖全局设置；`enabled=false` 不参与匹配但仍参与 fingerprint。 |
| `allowlist` | 允许保留的精确值列表；匹配时跳过对应匹配并阻止其子串被更短规则脱敏；比较遵循 `matching.case_sensitive`。 |
| `replacement_format` | 占位符模板，支持 `{kind}`、`{digest}`、`{policy_version}`，必须包含 `{digest}`；默认 `[REDACTED:{kind}:{digest}]`。 |
| `matching.case_sensitive` | 默认 `true`。控制 literal/custom 规则与 allowlist；内置规则保留各自固定的大小写行为。 |
| `matching.normalization` | 目前只支持 `none`（显式版本 `none-v1`），不做 locale 相关或 Unicode 归一化；大小写不敏感匹配使用 Rust `regex` 的确定性 Unicode simple case folding（`regex-unicode-simple-fold-v1`）。 |

匹配优先级固定且确定：同一位置先选最长匹配，其次内置规则（固定顺序）> 自定义规则（按 `id` 字典序）> literal 规则（按长度降序、字典序），再按规则 id 决定平局。占位符只由匹配到的类型和值决定，不依赖本次扫描顺序、请求级 nonce、时间戳或递增序号。

内置高置信度规则（`builtin-rules-v1`）覆盖：

- `private_key`：PEM `BEGIN ... PRIVATE KEY ... END ... PRIVATE KEY` 块；
- `bearer_token`：`Bearer <token>`（保留 `Bearer ` 前缀，替换 token）；
- `jwt`：`eyJ...` 三段 JWT；
- `api_key`：常见 `sk-...`、`AIza...`、`AKIA...`、GitHub/Slack/Google OAuth token，以及 `api_key/api-key/apikey/x-api-key/x-goog-api-key` 赋值；
- `password`：`password/passwd/pwd` 赋值；
- `secret`：`secret/client_secret/api_secret/private_key/aws_secret_access_key` 等赋值；
- `token`：`token/access_token/refresh_token/id_token/auth_token/session_token` 等赋值。

规则式、确定性脱敏，不做概率模型/NER；未标注的高熵字符串可能不会被识别，可通过 `literal_terms` 或 `custom_rules` 显式补充。

### 9.3 占位符、policy fingerprint 与缓存一致性

- 占位符使用 HMAC-SHA256 派生（`hmac-sha256-v1`）：`fingerprint = HMAC(salt, domain || policy_fingerprint || scope_fingerprint || kind || value)`，展示摘要取前 16 个十六进制字符；占位符模板只插入 `kind`、摘要和 `policy_version`，不包含原文。
- `policy_fingerprint` 是以下内容的 SHA-256：算法版本、内置规则版本、`policy_version`、normalization/matching 版本、`case_sensitive`、`replacement_format`、盐（hex）、排序后的 literal terms、排序后的 allowlist、按 id 排序的自定义规则（id/kind/pattern/capture_group/case_sensitive/enabled）。规则、版本、盐、格式或匹配选项任一变化都会显式改变 fingerprint，从而改变占位符和缓存前缀，不会在请求中途静默变更。
- `scope_fingerprint = SHA-256("clevis-egress-scope-v1\0" + session_scope)`，只暴露摘要，不存储原始 session scope。
- 相同输入 + 相同 policy fingerprint + 相同 session scope 在跨调用、跨重试、跨进程、插件 reload、host 重启和四种协议下生成逐字节一致的脱敏请求。
- 前缀稳定：脱敏按字符串值独立进行，不回写或重排历史；JSON 序列化使用 `serde_json::Value` 的稳定字段顺序，追加新消息时旧消息的序列化前缀字节保持不变。
- 幂等：当前 `replacement_format` 生成的占位符以及默认 `[REDACTED:...]` 形式在扫描前被标记为保护区间，已有占位符不会被再次脱敏；同一 body 重复应用得到相同字节且 `redacted_count=0`。
- 诊断：`EgressDiagnostics` 暴露 `policy_version`、`policy_fingerprint`、`session_scope_hash`、`algorithm`、`redacted_count` 和脱敏后 body 的 `body_hash`；`providers` RPC 的每个 provider summary 增加可选 `egress` 字段，暴露同样的非敏感 policy 元数据，不含盐、literal terms、allowlist、规则 pattern 或原文。

### 9.4 持久化 hash 注册表（/common/storage）

- 插件 manifest 声明 `import /common/storage 1 optional`；部署时加载 `/system/nexusdb` 与 `plugins/common/storage`，并授权：
  ```bash
  clevis grant agent-model /common/storage --socket <authenticated-control.sock>
  ```
- 所有 key 固定写入调用方挂载路径 `/agent/model`（`EGRESS_STORAGE_PATH`），前缀 `egress/v1/`：
  - `egress/v1/policy/<policy_fingerprint>/meta`：schema、algorithm、policy_version、policy_fingerprint、盐（hex）、normalization/matching 版本；
  - `egress/v1/map/<policy_fingerprint>/<scope_fingerprint>/<lookup_fingerprint>`：`primary_fingerprint`、`collision_check`、`kind`、`placeholder`、`policy_version`、`policy_fingerprint`、`scope_fingerprint`、`slot`；
  - `egress/v1/claim/<sha256(placeholder)>`：占位符全局占用记录（policy/scope/fingerprint/collision_check/kind/placeholder），防止旧占位符被复用于不同值。
- 持久化内容只有加盐摘要、占位符和类型/版本等元数据以及盐本身；不落盘原文、可逆明文、原始 secret 或 HTTP headers。
- 盐持久化在 policy metadata 中；未配置 `salt` 时使用稳定默认盐 `clevis-banana-egress-default-salt-v1` 并持久化（跨进程一致）。默认盐不是秘密，生产建议配置独立稳定盐；更换盐会生成新 policy namespace，旧映射保留。
- 映射一旦分配不可变：命中已有 mapping 直接返回存储的占位符；不会覆盖旧映射或静默重排。不同值哈希碰撞通过第二摘要 `collision_check` 检测并派生 collision lookup key；占位符摘要碰撞通过 claim 记录检测并确定性尝试下一个 slot（上限 64）；碰撞记录不会被覆盖。
- 并发：核心 gateway 使用 registry mutex 串行化本实例写入，并通过写后读回校验处理共享 store 的多实例并发；相同值的并发首次写入是逐字节相同的记录，只产生一个 mapping。插件 manifest 为 `concurrency 1`。
- 失败策略：`enabled=true` 时，`EgressStore` 缺失会在构造时报 `egress_failed`；storage 不可用/未授权会在首次出站请求（或 `ensure_ready`）时明确返回 `egress_failed`，插件 RPC 映射为 `EGRESS_FAILED`，不会退回随机/临时映射。storage 初始化是惰性的，以允许插件在 host 启动、caller mount/grant 尚未同步时完成加载。
- 迁移/清理：当前是 `egress/v1` 初始布局，无自动迁移；不做自动 TTL/淘汰/删除，避免静默丢失历史映射破坏未来缓存一致性。旧 policy/scope 记录保留；如确需清理，只能在明确退役某个 policy 版本后由管理员手动删除对应 `egress/v1/policy/<fingerprint>/` 前缀下记录，且这是显式缓存失效操作。

## 10. 测试与验证

```bash
cargo fmt --check
cargo test -p agent-model -p clevis-agent-model
cargo check --workspace
cargo test --workspace
for p in context model ui tools banana runtime; do
  clevis rpc check "plugins/agent/$p"
done
# 真实 Clevis host + /common/storage e2e（可选，需要 release host 与 storage 插件产物）
./scripts/verify-model-egress.sh
# 真实 Clevis host + mock HTTP 模型端到端（runtime 多轮循环；不调用真实外部 LLM API）
./scripts/e2e-runtime.sh
# 本地 magpie 真实模型端到端（隔离配置，无凭证；需要本地 magpie 网关）
./scripts/e2e-magpie-chat.sh
```

`crates/agent-model` 的 fixture 测试使用 `tests/support/mod.rs` 的本地 mock HTTP 服务器（`TcpListener`），不依赖真实 API key：

- 单元测试 47 项：SSE 解析、配置/别名/密钥解析与脱敏、四种协议的请求/响应/流式映射、usage/finish reason、错误体分类、registry、MockProvider、plan schema/解析、离线目录、能力合并；egress 的 HMAC 向量、literal/custom/allowlist/format、大小写匹配、幂等、策略变更、碰撞检测、storage 无明文、并发首次映射、Debug/错误脱敏。
- 集成测试 39 项：
  - `tests/protocols.rs`（13 项）：OpenAI-compatible Chat Completions、Anthropic、Gemini 的 loopback HTTP 请求/响应/流式、重试/超时/取消/错误映射/plan 适配；
  - `tests/responses.rs`（6 项）：Responses 非流式与 SSE 流式、tools/tool_choice/tool output、JSON Schema、reasoning、usage/finish reason、重试/incomplete/timeout/cancel/stream failure/错误脱敏；
  - `tests/discovery.rs`（10 项）：四种协议列表接口与分页、能力合并/手动覆盖/未知字段、自动探测（含共享 `/v1/models` 形状识别与有界失败）、无列表端点、缺失 key、密钥/敏感 header 不泄露、无 model route 先发现；
  - `tests/egress.rs`（10 项）：四种协议非流式/流式请求体脱敏、重试字节一致、追加消息旧前缀 hash 不变、幂等与占位符保护、策略变更显式改变前缀且旧映射保留、reload/重启与跨进程一致、并发共享 store 单一映射、storage 不可用明确失败、配置解析与 Debug 脱敏。
- 插件测试 6 项：空配置 Mock 兼容、mock run/stream_chat、配置注册表摘要不泄露密钥、非法配置/未知 kind fail-closed、无 model route 通过 `discover` 访问模型列表、egress 开启时缺 storage 显式失败且 provider summary 暴露 policy 元数据而不泄露盐/词表/规则。
- 真实 host e2e：`scripts/verify-model-egress.sh` 加载 `/system/nexusdb`、`/common/storage` 与 `agent-model`，验证未授权显式 `EGRESS_FAILED`、四类规则命中、allowlist 保留、`providers` 策略诊断、storage key/payload 无明文、插件 reload 字节一致、host 重启后同一配置复用持久化映射、策略变更产生新前缀且旧 policy metadata 保留。`scripts/e2e-runtime.sh` 用 mock HTTP 模型端到端覆盖 runtime 多轮工具调用、确认暂停/恢复、preset 过滤、session 隔离、provider 重试、超时、取消与重启后历史持久化；`scripts/e2e-magpie-chat.sh` 通过本地 magpie 网关跑真实模型 tool call + 最终回答（隔离 host 配置、无凭证存储）。

仓库不包含云端真实 API 密钥或测试；本地 magpie 真实模型联调由 `scripts/e2e-magpie-chat.sh` 提供（见下节）。如需手动验证，请通过隔离 host 的插件配置设置 `api_key_env`，不要提交任何密钥或本地配置文件。

### 本地 magpie 真实模型 e2e 调试（隔离配置，不使用凭证）

- 本地 magpie 网关（探测默认 `http://127.0.0.1:3425/v1`；`GET /v1/models` 无认证返回模型列表）可作为 `/agent/model` 的 OpenAI Chat Completions 网关，用于真实模型联调；不会修改 `~/.config/magpie` 或全局 Clevis 配置。
- 先无认证探测模型列表：

  ```bash
  curl -s http://127.0.0.1:3425/v1/models | python3 -m json.tool | head -40
  ```

  确认目标模型存在且 `tool_call` 为 true（脚本默认 `opencode-go/deepseek-v4.1-flash-free`，可用 `MAGPIE_MODEL` 覆盖）。
- `scripts/e2e-magpie-chat.sh` 在临时 `.clevis-magpie-e2e` 运行目录启动隔离 host，通过 `clevis config set agent-model --json ...` 写入仅该隔离 data_dir 生效的配置：kind `openai_chat_completions`、base_url `http://127.0.0.1:3425/v1`、model、timeout 120000、retry 0，以及 `api_key_env: "CLEVIS_LOCAL_MAGPIE_KEY"`。magpie 本身无需认证，但 OpenAI 适配器要求 auth header；脚本仅向该 host 进程环境注入非敏感占位值，不打印、不写入任何真实密钥，也不读取全局凭证；配置文件/证据只记录环境变量名 `api_key_source: "env:CLEVIS_LOCAL_MAGPIE_KEY"` 和 `has_api_key: true`，不包含占位值。
- 端到端覆盖：`/agent/model providers` 路由摘要（不含密钥值）→ home 面 `banana.input` 提交真实模型提示 → runtime 必须调用 `list` 工具并收到 ok 工具结果 → 真实模型最终回答（非 `mock: completed`）→ `/agent/context` 历史与 `/agent/tools audit` ok 事件 → home surface 展示与 3456x2096 非黑截图。证据输出到 `artifacts/magpie-chat/`（`magpie-models.json`, `providers.json`, `model-config.json`, `history-final.json`, `audit-final.json`, `model-tool-evidence.json`, `magpie-home-chat.png` 等）。若网关不可达，脚本写入 `magpie-unavailable.json` 并明确失败，不会回退到 mock。
- 运行：

  ```bash
  cargo build --release --workspace
  export DISPLAY=:0
  ./scripts/e2e-magpie-chat.sh
  # 可选覆盖：MAGPIE_URL=http://127.0.0.1:3425/v1 MAGPIE_MODEL=<tool_call 模型> ./scripts/e2e-magpie-chat.sh
  ```
- 手动调试：在临时 host 上用 `clevis config set agent-model --file <隔离 JSON> --socket <temp socket>` 配置同一 JSON，`/agent/model providers` 检查路由（只返回摘要），再从 home 聊天入口提交；不要把任何真实密钥写入仓库或全局用户配置。

## 11. 未完成项与已知限制

- OpenAI Responses 的 `stop` 不是官方原生参数：默认不发送，仅通过 `openai_responses_send_stop` 或 `extra_body` 兼容网关；`reasoning.budget_tokens` 不支持（返回 `unsupported_option`）；custom tool/grammar tools 未映射。
- 仅文本消息与 function tool call/result；图片/文件 multimodal 输入尚未映射到四种协议的 multimodal 格式。
- Anthropic Messages 的 reasoning 历史回传要求 `reasoning_signature`，缺失时省略 thinking block；DeepSeek Messages 等兼容网关可通过 `anthropic_thinking_mode: "minimal"` 关闭强制 budget。
- OpenAI-compatible 的 reasoning 历史字段因厂商而异，需通过 `openai_reasoning_field` 显式配置；OpenAI Responses 的 reasoning 历史需 `reasoning_signature` 为原 reasoning item JSON。
- Gemini `responseSchema` 只做常见不兼容关键字清理，复杂 JSON Schema 子集仍需调用方确认；Gemini 同时提供 effort 与 budget_tokens 时 effort 优先（thinkingLevel），budget 仅在未提供 effort 时发送。
- 模型发现是启发式而非协议自描述：自动探测对共享 `/v1/models` 的 OpenAI vs Anthropic 通过响应形状判断，OpenAI Chat Completions 与 Responses 共享列表接口，未显式指定时默认 Chat Completions 并给 warning；列表字段命名因网关而异，未识别字段保持 unknown；离线目录只覆盖部分常见模型，可能落后于新模型。
- 阻塞 HTTP 的取消在 socket 阻塞读期间不能立即打断，受 `stream_idle_timeout_ms` 约束；未提供独立 proxy 配置或连接池调优。
- 出站脱敏只覆盖 JSON 请求体的字符串值，不脱敏对象键、URL 或 headers；不做占位符回填（rehydration），模型输出与本地历史不会被还原为原文；不做概率模型/NER，未标注的高熵字符串可能漏检，可通过 literal/custom 规则补充。
- 默认盐是公开固定值以保证跨进程确定性，生产环境应配置稳定自定义盐；修改盐/规则/格式/版本会生成新 policy fingerprint 并保留旧映射，旧占位符不会自动清理，storage 记录会随 policy 版本累积，需要管理员在显式退役旧版本后手动清理。
- 当前只支持 `matching.normalization = "none"`；大小写不敏感匹配使用 Rust regex 的 Unicode simple case folding，不做 locale 转换或 NFKC 归一化。
- 未实现模型目录远程刷新、token 计数、prompt caching 控制、图片预算与更多 provider 特有参数（用 `extra_body` 透传）。
