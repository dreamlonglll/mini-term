# GUI Session 协议层本机 Spike 实测报告（Codex `app-server` & Claude `stream-json`）

> **实测日期**：2026-12-09  
> **实测平台**：Windows 10/11 x86_64 (`10.0.26300`)  
> **关联调研**：[2026-12-09-gui-session-interface-research.md](./2026-12-09-gui-session-interface-research.md)  
> **目标**：在进入「方案 A（`WorkbenchArea` 页签挂载）」详细设计前，对本机已安装的 Codex CLI 与 Claude Code CLI 做真实双向 stdio 协议实测，验证握手、流式增量、权限审批、`AskUserQuestion`、模式切换、中断、退出与 Windows 环境坑点，并拍板 Claude Code 接入路线。

---

## 1. 实测结论与拍板建议

| 决策项 | 实测结论 |
|---|---|
| **Codex 接入路线** | **确定直连 `codex app-server --stdio`**。v0.145.0 内置 `generate-json-schema` 完整规范（89 请求 / 10 服务端审批请求 / 70 推送通知 / 18 种 `ThreadItem` / 7 种 `UserInput`），且单进程天然多路复用多条 `threadId`。 |
| **Claude Code 接入路线** | **拍板直连原生 `claude` `stream-json` 双向控制协议，不走 `claude-agent-acp` 桥接**。原生 `claude.exe`（v2.1.340）`initialize` 仅 **~400ms**，一次拿到 103 条命令、模型表与账户态，`AskUserQuestion`、`Write` `can_use_tool`（含 `permission_suggestions`）、`set_permission_mode`（3ms）、`interrupt`（1ms）、`thinking_tokens` 流全部零额外运行时直通；而 `@agentclientprotocol/claude-agent-acp`（原 `@zed-industries/claude-agent-acp` 已更名迁移）需额外分发外部桥接包且会折损这些精细能力。 |
| **核心防坑共识** | 两家 CLI 在非 PTY 协议模式下**仍会触发用户全局 Hook**（含 `miniterm-hook`），因此 `mt-service::agent_session` 拉起任何子进程时**必须显式移除 `MINITERM_PTY_ID` 环境变量**，彻底隔离终端状态机。 |

---

## 2. 本机环境与 Windows 可执行文件解析坑

实测本机已安装版本：
- **Codex**：`C:\Users\12197\AppData\Local\Programs\OpenAI\Codex\bin\codex.exe`（**`codex-cli 0.145.0`**）
- **Claude Code**：`C:\Users\12197\.local\bin\claude.exe`（**`2.1.340`**，原生独立二进制，不依赖 Node）
- **其他**：`node.exe 24.0.2`、`bun.exe 1.3.14`；未预装 `claude-agent-acp`。

### 发现的 Windows 真实坑点
- **PATH 同名 Shim 与原生 `.exe` 冲突**：`Get-Command codex` 优先命中 npm shim `C:\nvm4w\nodejs\codex.ps1`，而 `where.exe codex` 命中原生二进制 `...\OpenAI\Codex\bin\codex.exe`。Rust `tokio::process::Command::new("codex")` 底层走 `CreateProcessW`，无法直接拉起 `.ps1`，且若回落 `.cmd` 需经 `cmd.exe` 包装并带来引号与进程树清理复杂度。
- **设计约束**：在 `mt-service::agent_session::transport` 中实现 Windows 二进制解析策略：
  1. 允许用户显式覆盖二进制路径；
  2. 自动探测时按 `PATHEXT` 优先匹配真实 `.exe`（跳过 `.ps1`），仅在仅有 `.cmd`/`.bat` 时经 `cmd.exe /d /s /c` 拉起；
  3. Windows 子进程统一挂载 Job Object（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`），防止宿主异常退出遗留常驻 CLI 进程。

---

## 3. Codex `app-server`（v0.145.0）实测记录

### 3.1 协议能力全景（来自 `codex app-server generate-json-schema` 一手导出）
- **线缆格式**：JSONL over stdio（`codex app-server --stdio`），简化 JSON-RPC 2.0 形态——**线缆不包含 `"jsonrpc": "2.0"` 字段**，仅靠字段组合区分：
  - 请求：`{ id, method, params }`
  - 响应：`{ id, result }` 或 `{ id, error }`
  - 通知：`{ method, params }`
- **接口规模**：
  - **89 个 `ClientRequest`**：含 `initialize`、`thread/{start,resume,fork,read,list,loaded/list,name/set,compact/start,rollback,archive,delete,unsubscribe}`、`turn/{start,steer,interrupt}`、`model/list`、`skills/list`、`fuzzyFileSearch`、`account/{read,login/start,login/cancel,logout,usage/read,rateLimits/read}`、`review/start`、`mcpServerStatus/list`。
  - **1 个 `ClientNotification`**：`initialized`。
  - **10 个 `ServerRequest`**（双向等待宿主应答）：
    - `item/commandExecution/requestApproval`（回复 `decision`: `"accept"` | `"acceptForSession"` | `"decline"` | `"cancel"` | `{ acceptWithExecpolicyAmendment }` | `{ applyNetworkPolicyAmendment }`）
    - `item/fileChange/requestApproval`
    - `item/tool/requestUserInput`（结构化提问表单）
    - `item/permissions/requestApproval`、`mcpServer/elicitation/request` 等。
  - **70 个 `ServerNotification`**：含 `item/agentMessage/delta`、`item/reasoning/{textDelta,summaryTextDelta}`、`item/commandExecution/outputDelta`、`item/fileChange/{outputDelta,patchUpdated}`、`turn/{started,completed,diff/updated,plan/updated}`、`thread/{status/changed,tokenUsage/updated,compacted}`、`serverRequest/resolved`、`error`。
- **一等富输入 `UserInput`（7 种）**：`text`（带 `text_elements` UI span）、`localImage`（直接传本地 PNG 路径，与本仓 `clipboard.rs` 无缝对接）、`image`、`skill`、`mention`（原生 `@文件` 引用）、`audio`、`localAudio`。
- **一等时间线 `ThreadItem`（18 种）**：`userMessage`、`agentMessage`、`reasoning`、`plan`、`commandExecution`、`fileChange`、`mcpToolCall`、`dynamicToolCall`、`collabAgentToolCall`、`subAgentActivity`、`webSearch`、`imageView`、`imageGeneration`、`contextCompaction`、`enteredReviewMode`、`exitedReviewMode`、`hookPrompt`、`sleep`。

### 3.2 实测时序与性能指标

| 操作 | 实测耗时 | 实测响应 / 观察 |
|---|---|---|
| `initialize` → `initialized` | **3,547 ms** | 返回 `userAgent`, `codexHome`, `platformFamily`, `platformOs` |
| `account/read` | **12 ms** | 返回 `{ account: { type, email, planType }, requiresOpenaiAuth }` |
| `model/list` | **2,963 ms** | 返回 5 个模型列表 |
| `thread/list (limit=3)` | **96 ms** | 返回本机已有线程摘要（含 `id`, `cwd`, `preview`, `createdAt`） |
| `thread/start (ephemeral=true)` | **1,700 ms** | 返回 `threadId`, `model`, `approvalPolicy`, `sandbox`；期间启动 MCP 推送 10 次 `mcpServer/startupStatus/updated` |
| `turn/start` ack | **20 ms** | 立即推 `thread/status/changed` → `turn/started` → `item/started(userMessage)` → `item/completed(userMessage)` |
| `stdin.end()` 优雅退出 | **802 ms** | `code = 0, sig = null`，无残留子进程 |

### 3.3 实测发现的 4 个关键设计要点
1. **常驻进程池（不可每页签起一进程）**：冷启动 `initialize` 约 3.5s，但单条 `codex app-server` 原生按 `threadId` 多路复用（且自带 `daemon`/`proxy` 架构）。`mt-service` 应按环境（本机 / 各 WSL / 各 SSH）维护**共享长驻 `codex app-server` 实例**，新开页签仅走 `thread/start`，大幅降低首屏等待。
2. **结构化认证过期体验**：本机实测时 OAuth refresh token 恰好过期，服务端精准返回 `error { codexErrorInfo: "unauthorized", willRetry: false }` + `thread/status/changed: systemError` + `turn/completed: failed`。GUI 应识别 `codexErrorInfo == "unauthorized"` 并内联提供「重新登录」入口（调用 `account/login/start`）。
3. **历史分页限制（坑！）**：对未加载到内存的磁盘历史线程调用 `thread/read(includeTurns: true)` 会报错 `-32600: "paginated threads do not support thread/read(includeTurns=true)"`。因此：
   - **只读浏览历史**：继续走 `mt-ai` 现有 rollout JSONL 解析器（零进程启动开销）；
   - **在 GUI 中续接历史线程**：直接走 **`thread/resume(threadId)`**（由 `app-server` 从磁盘载入并把 `thread` 与历史 turns 一并返回）。
4. **Hook 触发隔离**：实测期间触发了 3 次 `hook/started` & `hook/completed`，必须移除 `MINITERM_PTY_ID`。

---

## 4. Claude Code `stream-json`（v2.1.340）实测记录

### 4.1 经实测验证的最小完整启动参数

```text
claude --print \
  --output-format stream-json \
  --input-format stream-json \
  --verbose \
  --include-partial-messages \
  --replay-user-messages \
  --permission-mode manual \
  --permission-prompt-tool stdio
```

> 可按需追加：`--forward-subagent-text`（转发子代理正文与思考并带 `parent_tool_use_id`）、`--prompt-suggestions`（每回合后给建议追问）、`--effort <low|medium|high|xhigh|max>`、`--resume <session_id>`、`--fork-session`、`--no-session-persistence`（仅单测用）。  
> **切勿加 `--bare`**：`--help` 明示 `--bare` 会跳过 OAuth 与 Keychain 读取，破坏用户 Claude Max/Pro 订阅复用。

### 4.2 实测全链路数据（2 轮对照实测：无 `--permission-prompt-tool` vs 带 `--permission-prompt-tool stdio`）

| 能力验证项 | 实测耗时 | 实测结果 |
|---|---|---|
| `control_request { subtype: "initialize" }` | **339 ~ 480 ms** | **一次返回全部宿主元数据**：`commands`（实测 103 条含全部 Skills）、`models`（5 个）、`account`（`Claude Max` / `firstParty`）、`current_permission_mode`、`fast_mode_state`、`capabilities`、`claude_code_version` |
| 流式输出与思考进度 | 实时 | 实测收到 **195 条 `stream_event`**（`content_block_delta` 逐字流）+ **135 条 `system:thinking_tokens`**（实时估算思考 token 数与增量）+ `rate_limit_event`（5 小时额度状态） |
| **`AskUserQuestion` 双向交互** | **79 ms** 往返 | 收到 `control_request(subtype: "can_use_tool", tool_name: "AskUserQuestion", requires_user_interaction: true, input.questions: [...])` → 回写 `control_response { behavior: "allow", updatedInput: { ...input, answers: { [question]: label } } }` → Claude 立即拿到答案继续执行 |
| **`Write` 工具权限审批** | **181 ms** 完成写入 | 收到 `control_request(subtype: "can_use_tool", tool_name: "Write", input: { file_path, content }, description: "spike.txt", permission_suggestions: [{ type: "setMode", mode: "acceptEdits", destination: "session" }])` → 回写 `allow` 后文件成功落盘 |
| **`set_permission_mode` 动态切模式** | **3 ms** | 发送 `{ subtype: "set_permission_mode", mode: "plan" }` → 返回 `{"mode":"plan"}` 并推送 `system:status(permissionMode: "plan")` |
| **`interrupt` 流式中途打断** | **1 ms** 响应 / **3 ms** 收口 | 首个 `text_delta` 到达即发 `{ subtype: "interrupt" }` → 1ms 返回 `{"still_queued":[]}` → 推送 `user("[Request interrupted by user]")` + `result(subtype: "error_during_execution", is_error: true)` |
| `stdin.end()` 优雅退出 | **129 ~ 142 ms** | 正常回合后 `code = 0`；中断回合后 `code = 1`（见下方坑点 #3） |

### 4.3 实测抓到的 4 个关键坑点（未实测必踩）

1. **【决定性坑点】必须显式传 `--permission-prompt-tool stdio`**：
   - 尽管 `claude --help`（v2.1.340）列出了 `--permission-prompts host`（默认即 `host`）且不再突出显示 `--permission-prompt-tool`，**对照实测证明**：只传 `--permission-prompts host` 不传 `--permission-prompt-tool stdio` 时，`AskUserQuestion` **根本不会注册进 `system:init.tools`**，模型调 `ToolSearch` 也找不到它，且 `can_use_tool` 不会经 stdio 回调！加上 `--permission-prompt-tool stdio` 后两者立即全通。
2. **权限模式名归一化**：
   - CLI 启动参数在 v2.1.340 使用 `--permission-mode manual`（可选 `acceptEdits` / `auto` / `bypassPermissions` / `manual` / `dontAsk` / `plan`），但 `system:init` 回传的 `permissionMode` 却是 `"default"`。驱动层需做双向映射（`Manual` ↔ `"manual"` / `"default"`）。
3. **中断后的优雅退出码为 `1`**：
   - 当会话最后一个回合以 `interrupt` 结束（`result.is_error == true`）后关闭 `stdin`，`claude.exe` 会在 129ms 内正常退出但返回 **`exit code = 1`**。驱动层必须在「宿主主动关闭 `stdin` 收场」时忽略退出码 `1`，避免向用户误报进程崩溃。
4. **Hook 触发与安全命令放行**：
   - 启动期会触发 `~/.claude/settings.json` 中的全局 hooks（实测 3 组 `system:hook_started` / `system:hook_response`），故同样**必须清除 `MINITERM_PTY_ID`**。
   - 类似 `echo` 这类只读安全命令在 `manual` 模式下会被 Claude Code 内置安全分类器自动放行而不弹 `can_use_tool`，属正常预期；文件写入（`Write`/`Edit`）、变更型命令与 `AskUserQuestion` 均稳定触发 `can_use_tool`。

---

## 5. 两家协议对照：给「方案 A 详细设计」的统一抽象输入

两家 CLI 虽然线缆格式不同（Codex 为多路复用 JSON-RPC 2.0，Claude 为单会话 NDJSON + `control_request`），但核心交互语义可以 1:1 映射到同一套 `mt-app-core::agent_session` 领域模型：

| 统一抽象能力 | Codex `app-server` 映射 | Claude `stream-json` 映射 |
|---|---|---|
| **进程模型** | **共享长驻池**（1 进程复用多 `threadId`） | **每活跃会话 1 进程**（冷启 ~400ms，空闲可按需回收后 `--resume` 唤醒） |
| **会话建立 / 续接 / Fork** | `thread/start` / `thread/resume` / `thread/fork` | 启动进程 / `--resume <id>` / `--resume <id> --fork-session` |
| **发起回合** | `turn/start`（支持 `localImage`/`mention`/`skill`） | `{"type":"user","message":{...}}`（文本 + base64/路径内容块） |
| **文本与思考流** | `item/agentMessage/delta` + `item/reasoning/*Delta` | `stream_event(text_delta / thinking_delta)` + `system:thinking_tokens` |
| **工具调用流** | `item/started` → `item/*/outputDelta` → `item/completed` | `assistant(tool_use)` → `user(tool_result)` |
| **权限审批（黄灯）** | `ServerRequest`: `item/{commandExecution,fileChange,permissions}/requestApproval` | `control_request(can_use_tool)`（非 `AskUserQuestion`，带 `permission_suggestions`） |
| **提问卡片（黄灯）** | `ServerRequest`: `item/tool/requestUserInput` | `control_request(can_use_tool, tool_name="AskUserQuestion")` |
| **中途打断** | `turn/interrupt { threadId, turnId }` | `control_request { subtype: "interrupt" }` |
| **运行中插话 / 排队** | 原生 `turn/steer`（插话）+ 宿主侧 Queue | 宿主侧 Queue（回合 `result` 后自动发下一条） |
| **动态切模式** | 下一回合 `turn/start` 传入 `approvalPolicy` / `effort` / `model` | `control_request { subtype: "set_permission_mode", mode }` |
| **发现命令与模型** | `model/list` + `skills/list` + `fuzzyFileSearch` | `initialize` 一次性返回 `models` + `commands`（含 Skills） |
| **环境隔离要求** | 清除 `MINITERM_PTY_ID`；Windows 优先解析 `.exe` | 清除 `MINITERM_PTY_ID`；务必传 `--permission-prompt-tool stdio` |

---

## 6. 下一步建议

本机协议 Spike 已全部验证通过，关键未知数与真坑均已落地成确定约束。下一步可直接进入 **方案 A（`WorkbenchArea` 页签挂载）详细设计文档**，逐项敲定：
1. `WorkbenchArea` 页签扩展细节（新建入口、页签状态灯、关闭确认、与 `SessionPanel` 历史续接联动、可选的页签恢复持久化）；
2. `mt-app-core::agent_session` 统一数据模型与 `mt-service::agent_session` 运行时设计（含 Codex 进程池 + Claude 单会话进程 + Windows Job Object）；
3. `mt-app::agent_session` GPUI 视图细节（增量流式 Markdown 块缓存、工具/审批/提问卡片、Composer `@`/`/`/截图粘贴、Turn Diff / `DiffTab` 联动）；
4. 与现有五档状态灯、`AlertHub` 提醒及移动端中转的接线边界。
