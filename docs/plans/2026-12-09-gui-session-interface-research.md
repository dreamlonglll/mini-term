# mini-term 支持类 T3 Code 非终端 GUI Session 界面调研报告

> **调研日期**：2026-12-09  
> **调研范围**：对照 T3 Code (`pingdotgg/t3code`) 产品形态与底层协议，结合 `mini-term` 当前 GPUI 原生架构（`v1.14.20`），评估引入一套「非终端、结构化 GUI Session 界面」的技术可行性、协议适配方案、渲染与交互架构切点、现有资产复用度、主要风险及分阶段落地路径。

---

## 1. 核心结论（TL;DR）

1. **高度可行，且 `mini-term` 具备罕见的架构先发优势**：
   - `mini-term` 已完成**无 GPUI 服务运行时分离**（`mt-service` + `mt-app-core`，由 `tests/layers.test.cjs` 守门）、**7 家 AI CLI 生态认知**（`mt-ai`）、**本机与 SSH 远端对等的 Git + Worktree + 双视图高性能 Diff 引擎**（`mt-project` / `mt-remote` / `mt-git-helper` / `mt-app::git::diff`）、**纯 Rust `russh` 池化非 PTY `exec` 通道**（`mt-ssh` / `mt-remote/src/git.rs`）、**分块 Markdown / Mermaid / Tree-sitter 按需语法包渲染**（`file_viewer/preview.rs` + `mt-syntax-pack`）以及**移动端中转与原生 App**（`relay-server` + `mobile-app`）。
   - 与从零做 T3 Code 相比，`mini-term` 的底层设施已经具备 60%~70%，真正的增量核心是两块：**① 结构化 Agent 协议驱动层（替代 PTY 字节流与旁路猜测）**，**② 面向对话/审批/工具调用的原生 GPUI Session 交互界面**。
2. **协议层结论：全部 7 家 CLI 均已具备原生非 PTY 结构化协议，可收敛为 3+1 套 Driver**：
   - **标准 ACP 驱动（`AcpDriver`，基于官方 Rust crate `agent-client-protocol`）**：一套覆盖 **Grok (`grok agent stdio`) + Antigravity (`agy acp`) + OpenCode (`opencode acp`) + 未来任意 ACP Agent**。
   - **Codex 专用驱动（`CodexAppServerDriver`）**：直连官方 **`codex app-server`**（双向 JSON-RPC 2.0 over stdio），原语最完整（`Thread`/`Turn`/`Item` + 双向审批）。
   - **Claude Code 驱动（`ClaudeStreamDriver` 或 `claude-agent-acp` 桥接）**：需在「直连 CLI `--input-format/--output-format stream-json --permission-prompt-tool stdio`（零 Node 依赖但协议随 CLI 演进）」与「走 `@zed-industries/claude-agent-acp` 桥接（借社区屏蔽变化但引入外部 Node 进程，可走 `mt-extensions` 按需分发）」之间权衡。
   - **Pi 家族驱动（`PiRpcDriver`）**：一套 JSONL-over-stdio 驱动同时覆盖 **`pi --mode rpc`** 与 **`omp --mode rpc`**。
3. **渲染层结论：坚持纯原生 GPUI，不走 WebView**：
   - `gpui-webview` / `wry` 在本仓**仅编译于 Windows / macOS**，Linux 无 WebView（`crates/mt-app/Cargo.toml:193-197`, `crates/mt-app/src/file_viewer/webview.rs:1-4`）；且 WebView 会重新引入本仓弃用 Tauri 时已解决的双套主题、IPC 序列化与 Win32 HWND 遮挡（airspace）问题。
   - 纯 GPUI 的主要工程难点是**高频流式 Markdown 渲染性能**（需做块级冻结缓存，避免每 token 重建 `TextView::markdown`）、**跨消息文本选择受限**以及**富输入 Composer（`@` 文件 / `/` 技能 / 附件 chip）自建**，均在可控工程范围内。
4. **产品挂载与演进结论：采用「服务层独立 + UI 渐进演进（页签 MVP → T3 Code 式工作台）」**：
   - **不要一开始就重构 `SplitNode`**：`SplitNode` / `PaneState` / `layout.db` 当前强耦合 `pty_id` 与 Shell 恢复逻辑（`crates/mt-app-core/src/tree.rs:166-217`, `persist.rs:21-157`）。
   - **Phase 1** 在 `mt-service` 并行建立无 PTY 的 `agent_session` 运行时，UI 先挂载为 `WorkbenchArea` 新页签或独立主视图，与原终端区 100% 隔离共存。
   - **Phase 2** 演进为 T3 Code 式「项目 → Thread 列表 + 中央结构化时间线 + 右侧 Turn Diff + 底部可折叠伴随终端抽屉（直接复用单个 `TerminalPane`）」工作台，并与现有提醒中心、移动端中转打通。
5. **独特差异化红利**：
   - 依托 `mt-ssh` 的池化非 PTY `channel.exec(true, ...)` 与 WSL `wsl.exe` 管道，`mini-term` 可以**无需在远程服务器部署后台 daemon** 就直接以原生 GUI Session 驱动 WSL / SSH 远程机器上的 AI CLI，同时一并打通目前缺失的 **OpenCode 会话记录/镜像** 及 **WSL/SSH 移动端镜像**。

---

## 2. 对标分析：T3 Code 的架构与核心交互范式

### 2.1 T3 Code (`pingdotgg/t3code`) 的本质
根据 T3 Code 官方仓库架构文档（`pingdotgg/t3code`：`docs/internals/01_architecture.md`, `03_providers.md`, `05_remote.md`）：
- **BYOS（Bring Your Own Subscription）控制平面**：不自建模型代理、不转售 Token，直接驱动用户本机已安装并登录的官方 Coding Agent CLI（Claude Code、Codex、OpenCode、Grok Build、Antigravity、Pi、Kiro 及任意 ACP Agent）。
- **控制面与执行面分离**：
  - `apps/server` 运行在工作区所在环境，独占管理 Provider 子进程、终端状态、Git 集成、Turn Checkpoint 与持久化历史；
  - Web / Electron Desktop / Mobile 客户端只作 UI 控制面，通过鉴权 RPC 订阅事件流并下发命令，不绕过宿主凭据与文件系统边界。
- **Provider 分层抽象**（`docs/internals/03_providers.md`）：
  - `Driver`（按 Agent 家族的底层协议集成，如 `CodexDriver`/`ClaudeDriver`/`OpenCodeDriver`/`GrokDriver`/ACP）
  - `ProviderInstance` + `Adapter`（将原生协议映射成统一的线程/回合/活动/审批操作）
  - `ProviderService`（对外只暴露统一 `ThreadId` 语义，屏蔽底层 CLI 差异）。

### 2.2 T3 Code Session 界面的核心用户体验要素
综合 T3 Code 仓库实现与文档，用户青睐的「非终端 Session 界面」并非简单把聊天框套在 CLI 外面，而是由 6 项协同体验构成的闭环：

| 体验要素 | T3 Code 实现方式 | 为什么比纯终端 TUI 更顺手 |
|---|---|---|
| **1. Thread 为一等公民** | 左侧按项目聚合多个并发 Thread，展示运行态/待审批态/分支与 Worktree 标记 | 不必记住哪个终端 tab 跑着哪个任务，多 Agent 督工一眼扫清 |
| **2. 结构化 Turn 时间线** | 按 `Thread → Turn → Item/Activity` 渲染：Markdown 回答、折叠 Thinking、工具调用入参/输出卡片、Plan 进度条、内联 Diff | 告别 ANSI 刷屏、折叠长输出、随时回看某一步改了什么 |
| **3. 可视化双向审批 & 提问** | 工具执行权限（命令/文件改动）和澄清问题直接弹出结构化卡片（允许一次/本会话允许/拒绝/单选多选），同步推送到移动端 | 不再卡在终端里等人工敲 `y/n` 或方向键，手机上可安全点按审批 |
| **4. 富输入 Composer** | 多行编辑器 + 拖拽/粘贴图片与文件 + `@文件` / `/` 技能补全 + 模型/权限模式/Plan 模式切换 + 运行中 **Steer（插话转向）/ Queue（排队追问）** | 彻底解决终端粘贴多行/截图、运行中追问易错位的问题 |
| **5. Worktree 隔离 + Turn Checkpoint** | 每个 Thread 可一键绑定独立 `git worktree`；每回合通过隐式 Git Ref（`refs/t3/checkpoints/`）拍工作区快照，支持 **Turn 级 Diff 审阅** 与 **一键回滚（Rewind）** | 并行 Agent 互不踩文件；AI 改坏随时精确回退到上一轮 |
| **6. 伴随式 Terminal Drawer** | 终端退居为当前 Thread/Worktree 底部或侧边按需展开的抽屉，而非主舞台 | 仍可随时跑测试/启 dev server，但日常注意力留在高信息密度的任务流上 |

### 2.3 `mini-term` 范式对比：终端旁路模式 vs GUI 协议模式

| 维度 | `mini-term` 现有模式（终端优先 + 旁路观测） | 目标新增模式（协议优先 + 原生 GUI Session） |
|---|---|---|
| **底层通道** | PTY（ConPTY / Unix PTY）或 SSH PTY 字节流 → `alacritty_terminal` | 非 PTY `stdio` 管道（JSON-RPC 2.0 / JSONL）或本地 HTTP+SSE |
| **状态感知** | 7 套各异的 hook（sidecar / TS 扩展 / OSC 7501）+ 500ms 输出轮询 + 3 条兜底状态机 | **协议原生推送**（`turn/started`, `turn/completed`, `request_permission`, `error`），零启发式猜测 |
| **对话内容获取** | 1s 轮询磁盘 JSONL（`mt-relay/src/mirror.rs`），OpenCode 缺失，WSL/SSH 不支持镜像 | **内存实时事件流**（token delta + thinking + tool input/output），全平台含 OpenCode/WSL/SSH 统一 |
| **用户输入与审批** | 往 PTY 写字节 / 拼方向键序列（`MirrorParser::answer_keys`） | 结构化 RPC 请求（`session/prompt`, `control_response`, `approval`） |
| **定位关系** | **保留为默认/共存能力**（适合重度 CLI/TUI 用户、SSH 裸壳运维、自定义脚本） | **并行提供的新工作台形态**（适合多 Agent 任务编排、代码审阅、移动审批） |

---

## 3. 7 家 AI CLI 原生结构化协议一手调研矩阵

`mini-term` 当前支持 7 家 AI CLI（唯一事实源：`crates/mt-ai/src/agent.rs:24-38, 114-317`）。逐家查验官方一手文档与协议规范，**7 家全部具备原生无 PTY 结构化接入能力**：

| Agent | 原生非 PTY 协议入口 | 传输与帧格式 | 双向权限审批 & 提问 | 流式增量 / 中止 / 模式切换 | 与现有磁盘历史互通性 | 接入建议与风险评级 |
|---|---|---|---|---|---|---|
| **Codex** (`codex`) | **`codex app-server`**（OpenAI 官方）<br>*(可选 ACP 桥：`@agentclientprotocol/codex-acp`)* | **JSON-RPC 2.0 over stdio (JSONL)**；核心原语：`Thread` / `Turn` / `Item` | **原生 Server-Initiated Request**：`item/commandExecution/requestApproval`、`item/fileChange/requestApproval`（回复 `accept` / `acceptForSession` / `decline` / `cancel` / `acceptWithExecpolicyAmendment`） | 原生 `item/agentMessage/delta`、`turn/plan/updated`、`thread/start\|resume\|fork\|read` | 直接读写 `~/.codex/sessions`，与 `mt-ai` 100% 互通 | **★★★★★ 强烈建议直连 `codex app-server`**。官方为 IDE/客户端打造的长期协议，Rust 解析轻量且能力最全 |
| **Claude Code** (`claude`) | **路线 1（直连 CLI）**：`claude --print --input-format stream-json --output-format stream-json --verbose --include-partial-messages --permission-prompt-tool stdio`<br>**路线 2（ACP 桥）**：`@zed-industries/claude-agent-acp` | 路线 1：**双向 NDJSON over stdio**（`control_request` / `control_response`）<br>路线 2：**标准 ACP (JSON-RPC 2.0 over stdio)** | 路线 1：`control_request(subtype: "can_use_tool")` 拦截工具权限与 `AskUserQuestion`，写 `control_response` 放行/传回答案<br>路线 2：ACP `session/request_permission` | 路线 1 原生支持 `interrupt`、`set_permission_mode`（default/plan/acceptEdits/auto）、`--resume` / `--fork-session`、partial token delta | 直接读写 `~/.claude/projects/<cwd>/<id>.jsonl`，与 `mt-ai` 100% 互通 | **★★★☆☆ 需重点做 Spike 权衡**。直连零 Node 依赖但 `control_request` 属 SDK 内部线缆协议，CLI/SDK `0.x` 曾发生返回值与字段格式 breaking change；ACP 桥稳定性由社区兜底，但需分发 Node 桥接包 |
| **OpenCode 2.x** (`opencode`) | **`opencode acp`**（官方原生 ACP）<br>*(备选：`opencode serve` HTTP + SSE)* | ACP：**JSON-RPC 2.0 over stdio**；`serve`：本地 HTTP REST + SSE（支持共享后台 daemon） | ACP 原生 `session/request_permission`；HTTP/SSE 对应 `permission.asked/replied`、`form.*` | 支持 `session/prompt\|cancel\|set_mode\|fork`、流式输出 | **重大加分**：直接补齐当前 `mt-ai` 对 OpenCode「无磁盘日志、无对话镜像」（`agent.rs`）的历史短板 | **★★★★☆ 优先走 `opencode acp`**；如需与终端内已开 TUI 共享同一后台服务会话，可二期补 HTTP+SSE 驱动 |
| **Grok Build** (`grok`) | **`grok agent stdio`**（xAI 官方原生 ACP） | **标准 ACP (JSON-RPC 2.0 over stdio)** | 原生 ACP `session/request_permission` | ACP 标准生命周期、流式 chunk、模式切换 | `crates/mt-ai/src/sessions/grok.rs:7` 本身就已解析其 ACP `updates.jsonl` | **★★★★☆ 走 `AcpDriver` 直接复用**，零额外适配成本，复用用户已有 SuperGrok/X OAuth |
| **Antigravity CLI** (`agy`) | **`agy acp`**（Google 官方原生 ACP）<br>*(另支持单轮 `agy -p --output-format stream-json`)* | **标准 ACP (JSON-RPC 2.0 over stdio)** | 原生 ACP 权限与提问交互 | ACP 标准生命周期 + `--mode=default\|plan\|auto` | 共享 `~/.gemini/antigravity-cli`；Google 官方文档/FAQ 已明确允许通过 ACP（含 Zed/T3 Code 等）驱动未修改 `agy`（且 `crates/mt-ai/src/agent.rs:272-286` 已登记 `acp` 子命令） | **★★★★☆ 走 `AcpDriver` 直接复用**，摆脱目前依赖 OSC 7501 抓弹窗的脆弱路径 |
| **pi** (`pi`) | **`pi --mode rpc`**（官方原生 RPC） | **双向 JSONL over stdio**（严格 `\n` 帧定界，禁按 Unicode 行分隔符切分）；4 类记录：Commands / Responses / Session Events / Extension UI | 双向 Extension UI records（承载扩展确认/输入对话框） | 原生 `prompt`、事件流、队列、压缩、重试、会话操作 | 直接复用 `{pi_agent_dir}/sessions/*.jsonl` | **★★★★☆ 协议轻量清晰**，与 OMP 共用一套 Driver |
| **oh-my-pi** (`omp`) | **`omp --mode rpc`**（官方原生 RPC；上游自带 Rust client `sdk/rust/omp-rpc`） | 与 `pi` 同源的 **双向 JSONL over stdio** | 双向 Extension UI records | 与 `pi` 同源，支持 steer / queue / abort / compaction | 直接复用 `{omp_agent_dir}/sessions/*.jsonl` | **★★★★☆ 与 `pi` 共享 `PiRpcDriver`**（类似 `mt-ai` 的 `PiFlavor` 区分少量字段差异） |

### 3.1 协议层收敛设计：3+1 个 Driver + 统一 ACP 底座
不需要为每家 CLI 编写割裂的运行时，协议层可收敛为 **4 个 Driver**（放在无 GPUI 的 `mt-service` 或独立 `mt-agent-protocol` crate）：

```mermaid
flowchart LR
    UI["GPUI AgentSessionView\n(mt-app)"] -->|"commands / replies"| SVC["AgentSessionManager\n(mt-service, 无 GPUI)"]
    SVC -->|"统一 AgentEvent / AgentCommand"| DRV{"AgentDriver trait"}
    DRV --> D1["AcpDriver\n(agent-client-protocol crate)\nGrok / Agy / OpenCode / 通用 ACP"]
    DRV --> D2["CodexAppServerDriver\n(codex app-server JSON-RPC 2.0)"]
    DRV --> D3["ClaudeDriver\n(stream-json 直连 或 claude-agent-acp)"]
    DRV --> D4["PiRpcDriver\n(pi / omp --mode rpc JSONL)"]
    D1 & D2 & D3 & D4 --> TR{"ByteTransport 抽象"}
    TR --> T1["LocalProcess\n(tokio::process)"]
    TR --> T2["WslProcess\n(wsl.exe -d distro)"]
    TR --> T3["SshExecStream\n(mt-remote 复用 SshPool\nchannel.exec 非 PTY)"]
```

**为什么把 `ByteTransport` 从 `AgentDriver` 中拆出来？**
因为上面 4 族协议**全部是纯 stdio 字节流**（无 PTY 依赖）！只要把进程启动/读写抽象成 `AsyncRead + AsyncWrite + Kill`，同一套 Driver 代码就能**天然无缝支持本机、WSL 与 SSH 远程三类项目**，完全不需要像 T3 Code 那样在远端部署常驻 `apps/server`！

> **关于 Rust ACP 生态的核验**：官方已发布纯 Rust crate `agent-client-protocol`、`agent-client-protocol-schema` 与 `agent-client-protocol-tokio`（Zed 与 JetBrains 联合推动的开放标准，支持 `Client` / `Agent` / `Proxy` trait 与 stdio JSON-RPC 2.0 传输）。接入该 crate 后，`mini-term` 不仅能驱动 Grok / Agy / OpenCode，还自动具备对接**任何遵循 ACP 规范的新 Coding Agent**（如 Kiro、Goose、GitHub Copilot CLI、Gemini CLI 等）的通用能力。

---

## 4. `mini-term` 代码库一手盘点：可复用资产与现有耦合点

以下事实全部核验自当前仓库源码：

### 4.1 高度可复用的成熟底座（立省数月研发）

| 能力域 | 现有实现与源码位置 | 对 GUI Session 的直接复用价值 |
|---|---|---|
| **无 GPUI 服务运行时** | `crates/mt-service/src/lib.rs:10-21`；共享 2-worker tokio 运行时 `mt_remote::shared_runtime_handle()`（`crates/mt-remote/src/lib.rs:333-341`）；`TerminalSession` 的 `Arc` + `UnboundedReceiver` + `AbortOnDrop` 模式（`crates/mt-service/src/terminal_session/mod.rs:94-136`） | 新增 `mt-service::agent_session` 与 `terminal_session` 完全平级，自动进无头快速测试集，不破坏 `tests/layers.test.cjs` 守门规则 |
| **非终端工作区挂载** | `WorkbenchArea` + `WorkbenchTabBar`（`crates/mt-app/src/workbench_area.rs:196-212, 2326-2335`），已承载 `FileViewer` 与 `DiffTab`，切换时终端后台保活、右抽屉自动挤占布局（`workspace/render.rs:905-960`） | Phase 1 可零侵入新增 `TabKey::AgentSession`，无需大动 `SplitNode` |
| **Git + Worktree（本机 & 远端对等）** | 本机 `crates/mt-project/src/git/worktree.rs:54-183`；远端 `crates/mt-git-helper/src/operations.rs:8-188` & `crates/mt-remote/src/git_service.rs:177-219`；桌面管理 UI `crates/mt-app/src/git/worktree.rs:1-29` | **一 Thread 一 Worktree** 几乎开箱即用，且已带目录占用预检、远端项目级默认拒绝授权与异常恢复机制 |
| **高性能 Diff 渲染** | `crates/mt-app/src/git/diff/`（`InlineView` / `SideBySideView`、`uniform_list` 虚拟化、S 曲线连接带 `ribbon.rs`、词级高亮 `mt-app-core::git::diff_word`、块/行级 stage/discard） | Turn Diff 审阅、内联文件改动审阅与提交前检查可直接复用，画质与性能远超一般 Electron Diff 组件 |
| **Markdown + 高亮 + 图表** | `file_viewer/preview.rs`（`MdCache` 分块缓存 + `gpui::list` 变高虚拟列表 + 自绘自适应表格 + `TextView::markdown`）、`mermaid-rs-renderer 0.3.1`（纯 Rust Mermaid→SVG）、22+3 内置 tree-sitter 语言 + 16 语言按需 `mt-syntax-pack`、`image_lightbox.rs` | 对话正文的代码块高亮、Mermaid 架构图、Markdown 表格与图片点击放大全部现成 |
| **多行输入 / 粘贴 / 拖拽** | `gpui_component::input::{Textarea, TextareaState}`（`.auto_grow(3, 8)` 已在 `git/changes/commit.rs:778` 验证）；`clipboard.rs`（已解决 Windows 截图 `CF_DIB` → PNG）；`workspace/render.rs:1066-1070`（外部文件拖拽） | Composer 底座齐备，特别是 Windows 截图粘贴这种常见深坑已经填平 |
| **SSH 非 PTY 双向管道** | `mt-ssh::SshPool`（`crates/mt-ssh/src/pool.rs`）+ `RemoteGitClient`（`crates/mt-remote/src/git.rs:78-228` 已在池化连接上做 `channel_open_session()` + `channel.exec(true, cmd)` 并隔离 stdout/stderr） | 远端 GUI Session 的传输通道已有生产先例，仅需封装全双工读写分离流 |
| **通知、五档灯与移动端中转** | `mt-service::notify`（`DoneTracker`/`AlertPlan`）、`remote_notify`（Bark/Telegram/Webhook）、`relay-server/protocol`（`MobilePane`/`MirrorMessage`/`UploadBegin` 分块附件上传、`@` 文件与 `/` 技能补全协议） | 审批提醒、任务完成推送、手机端同步查看与回复均可在既有体系内扩展 |
| **分支树与用量统计** | `mt-app-core::session_branch`、`session_panel.rs` 分支树 UI、`mt-usage` SQLite 用量账本与 models.dev 计价 | GUI Session 的 Fork 分支可视化与实时单会话成本展示可无缝衔接 |

### 4.2 必须正视的现有耦合点与能力缺口

1. **`SplitNode` / `PaneState` / `layout.db` 强绑定终端与 `pty_id`**（`crates/mt-app-core/src/tree.rs:166-217`, `persist.rs:21-157`, `crates/mt-app/src/terminal_area/leaf.rs:55-141`）：
   - `PaneState` 与 `SavedPane` 假定每个 pane 必有 `shell_name` 与 `pty_id: Option<u32>`，且恢复时必调 `resolve_shell_name`。因此**不应将 GUI Session 硬塞进现有 `PaneState`**，而应先独立建模。
2. **`AppStore`、通知与中转以 `pty_id: u32` 为主键**（`crates/mt-app/src/store/mod.rs:135-149`, `crates/mt-relay/src/host.rs:71-120`, `crates/mt-service/src/relay.rs:77-90`）：
   - `DoneTracker`、项目状态灯汇总、移动端 `RelayHost`（`write_pty`/`answer_keys`）都以 `pty_id: u32` 为索引。
   - **解法**：在 `mt-app-core` 定义泛化会话键 `enum SessionKey { Terminal(u32), Agent(AgentSessionId) }`（或统一字符串 ID，对外中转协议 `MobilePane.pane_id: String` 可保持完全向后兼容），在 `AppStore`、`DoneTracker` 与 `RelayHost` 中分别路由到 PTY 或 `AgentSession`。
3. **现有消息数据模型极简，无法支撑富时间线**（`crates/mt-ai/src/sessions/mod.rs:769-795`, `tool_activity.rs:34-41`, `relay-server/protocol/src/lib.rs:292-326`）：
   - `AiSessionMessage` 仅含 `role/content/timestamp`，丢弃了 `thinking`、完整 `tool_use` 入参、`tool_result` 输出、执行状态与错误详情；`AiToolCall` 仅提取单行 160 字符摘要；桌面端甚至从未渲染过 `AiQuestion` 提问卡片（`sessions/mod.rs:1007`）。
   - **解法**：重新定义面向 GUI Session 的一等规范时间线模型（`TimelineItem`），历史加载器按需扩展富解析（兼容现有轻量列表扫描性能）。
4. **`TextView::markdown` 性能与选区约束**（`crates/mt-app/src/session_panel.rs:100-106, 1412-1425`）：
   - 源码实测注释：每个 `TextView::markdown` 构造时会**同步解析整段 Markdown** 且每个实例常驻 **2 个后台 task**，同时**选区无法跨多个 `TextView` 实例**。
   - **解法**：绝不可在流式 delta 到来时重建整条消息或整列表的 `TextView`，见第 5.3 节流式渲染方案。
5. **`RemoteGitClient` 为半双工同步阻塞模型**（`crates/mt-remote/src/git.rs:78-228`）：
   - 当前 `RemoteGitClient` 是 `&mut self` 请求-响应 + `runtime.block_on`；Agent 协议存在持续推送与 server-initiated 请求，需在 `mt-remote` 新增全双工异步流句柄 `ExecStream`（基于 `russh::Channel` 拆分读写任务）。
6. **无 PR 创建/审查能力**：
   - 全仓无 `pull_request` / `gh pr` 实现；若对标 T3 Code 的一键提交/开 PR 闭环，后续可作为独立增强项接入 `gh` / `glab` 或 GitHub REST API。

---

## 5. 核心技术路线对比与架构设计

### 5.1 渲染技术栈：纯原生 GPUI vs 内嵌 WebView（`gpui-webview`）

| 评估维度 | 方案 1：纯原生 GPUI（`gpui-fast` + `gpui-component`） | 方案 2：内嵌 `gpui-webview`（React/TS 前端） |
|---|---|---|
| **平台覆盖** | **Windows / macOS / Linux 全平台一致** | **Linux 缺失**：本仓 `gpui-webview`/`wry` 仅 `cfg(any(windows, target_os = "macos"))`（`crates/mt-app/Cargo.toml:193-197`） |
| **性能与内存** | 毫秒级打开、共享进程内存、零 IPC、120Hz 原生渲染 | 每个 WebView 实例额外拉起 WebView2/WKWebView 进程与 JS 堆（+80~200MB） |
| **与既有 UI 协同** | **100% 原生共享**：点击改动文件直接开内置 `DiffTab`/`FileViewer`、复用 `dialog_host`/右键菜单/主题包/毛玻璃 | 存在 Win32 HWND 叠层遮挡（`native_view.rs` 已踩过坑）、双套主题同步、跨边界通信胶水 |
| **富交互开发成本** | 较高：需自建流式增量 Markdown 块缓存、Composer `@`/`/` 浮层与附件栏；跨消息拖选受限于单 `TextView` | 较低：HTML/CSS 现成生态（跨消息自然拖选、Tiptap 富输入、丰富动效） |
| **与项目演进方向一致性** | **高度一致**（本仓已整体放弃 Tauri+WebView 转向 GPUI 原生架构） | 逆转架构主线；除非战略目标是把桌面/Web/移动端合并为一套 Web UI |

**结论**：**推荐方案 1（纯原生 GPUI）**。仅当未来明确要将「桌面 GUI + 浏览器远程 Web 客户端」做成同一套 Web 前端并愿意承担 Linux WebKitGTK 打包与双栈维护时，才考虑方案 2。

### 5.2 界面整合形态：三种 UI 架构路径对比

| 形态 | 说明 | 改动面 | 体验与取舍 |
|---|---|---|---|
| **路线 A：工作区页签模式**（`WorkbenchArea`） | 在 `TabKey` 新增 `AgentSession(AgentSessionId)`，与常驻「终端」页、文件页签、Diff 页签平铺在标题栏 `WorkbenchTabBar` | **最小**（不动 `SplitNode`、`layout.db` 与左栏） | 终端后台保活、零回归风险；但多 Thread 并发时标题栏页签会拥挤，缺少 T3 Code 式的左侧 Thread 导航感，且页签暂不持久化 |
| **路线 B：双模式工作台（推荐目标态）** | 左侧 `ActivityBar` / 顶部支持在「终端视图」与「Session 工作台（T3 Code 形态）」之间切换（或同一左栏中项目下直接展开 **Threads 列表**）；主区渲染完整 Session 对话流 + 右侧 Turn Diff 抽屉 + 底部可折叠「伴随终端抽屉」（嵌入单个 `TerminalPane`） | **中等**（新增 `AgentWorkspace` 视图与 `agent_sessions.db` 持久化，不破坏原 `TerminalArea`） | **最贴近 T3 Code 的高效督工体验**；老用户保留 100% 原生多终端分屏工作流，新工作流不委屈在页签条里 |
| **路线 C：泛化 `SplitNode` 混排分屏** | 把 `PaneState` 升级为 `PaneKind::{Terminal, AgentSession}`，支持任意自由分屏混排 | **最大**（波及 `mt-app-core::tree`、`persist.rs`、`mt-layout`、`terminal_area`、`AppStore` 全链路） | 理论上最自由，但重构成本与存量终端回归风险最高；实际上「Session 主区 + 底部/侧边伴随终端抽屉」已能覆盖 90% 的并排看日志场景 |

**推荐策略**：**A 做 Phase 1 极速验证 → B 作为正式发布形态**；C 列为远期按需评估，不作为前提阻塞。

### 5.3 纯原生 GPUI 的关键交互与性能设计要点

1. **流式 Markdown 的 60fps 防卡顿架构（最关键渲染难题）**：
   - **问题根因**：`session_panel.rs:1419` 证实 `TextView::markdown` 每次新建都会同步解析全文并常驻 2 个 task。流式输出 30~60 token/s 时若每次重建整条消息的 `TextView`，必然掉帧。
   - **解法（增量块级冻结 + 尾块节流）**：
     - 复用并升级 `file_viewer/markdown.rs` 的块级切分思想，将一条正在流式生成的 `AssistantText` 拆成 `frozen_blocks: Vec<CachedMdBlock>`（已闭合的段落、代码块、表格、Mermaid 块，一旦闭合永久缓存不重解析）+ `streaming_tail: String`（仅最后一段未闭合文本）。
     - 对 `streaming_tail` 按 **33~50ms 合并节流**渲染（甚至在极快输出期对未闭合尾部用轻量样式文本渲染，段落/代码块闭合瞬间升级为 `TextView::markdown`）。
     - 整条时间线走 **`gpui::list`（`ListState::measure_all()` 变高虚拟列表）**，每条 `TimelineItem` 对应 1~N 个扁平列表项，保证 500 轮长会话依然只渲染视口内十几个块，并用仓库自带 `cargo build -p mt-app --features frame-profiler` 实测帧时间 p50/p99。
2. **结构化时间线条目卡片设计**：
   - `Thinking`：默认折叠单行摘要（耗时 + 字数），点击展开灰色引用样式正文。
   - `ToolCall`：按工具类别分组/折叠（如连续 5 次 `Read`/`Grep` 自动收束成一行「读取了 5 个文件」），展开看结构化参数 + 截断/可展开 stdout/stderr；若是文件编辑类工具（`Edit`/`Write`/`ApplyPatch`），内联展示精简 unified diff 并支持一键跳到完整 `DiffTab` 或 `FileViewer`。
   - `PermissionRequest` / `UserQuestion`：高亮待办边框（与现有五档状态灯的 `attention` 黄灯同色系），支持快捷键（`Y`/`N` 或数字键）与按钮直接响应，未决状态置顶或固定在 Composer 上方防滚丢。
   - `PlanUpdate`：粘性折叠卡片展示当前步骤 checklist（`pending`/`in_progress`/`done`）。
3. **富输入 Composer 设计**：
   - 布局结构：顶部**上下文与附件栏**（图片缩略图、拖拽文件、`@` 引用文件 chip，可逐个 `×` 移除） + 中间 **`TextareaState::auto_grow(2, 10)`** + 底部**控制条**（Agent/模型选择、权限模式 `Default/Plan/Auto`、Worktree 开关、运行中切换 `Steer` / `Queue` / `Stop` 按钮）。
   - `@` 文件与 `/` 技能补全：监听 `Textarea` 光标前触发字符，复用移动端已有的项目文件/技能扫描索引（`RequestProjectFiles` / `RequestProjectSkills` 同源逻辑）+ `popover_reveal` 浮层实现键盘上下选择与回车插入。
4. **每回合 Checkpoint & Turn Diff（不与 Agent 抢 Git 锁）**：
   - **严禁直接写工作区主 `.git/index`**（Agent 执行 `git` 命令时会产生 `.git/index.lock` 冲突，甚至误提交未暂存内容）。
   - **正确做法**：每回合前/后使用**独立的内存或临时 index**（本机 `git2::Index::new()` + 遍历工作区构建 `Tree`，远端 `mt-git-helper` 用独立临时 `GIT_INDEX_FILE`）写入隐藏 Git 对象树，并更新隐式引用 `refs/miniterm/checkpoints/<thread_id>/<turn_seq>`（用户 `git branch` / `git log` 均不可见，不影响工作区）。
   - **Turn Diff** = `diff_tree_to_tree(before_turn_tree, after_turn_tree)`，直接喂给现有 `DiffTab` / `InlineView`；**Rewind** = 将指定文件或工作区恢复到目标 checkpoint tree，并受与现有远端 Git 相同的写保护与确认约束。
   - **清理策略**：线程删除或超过保留天数时后台 `git update-ref -d` 清理孤立隐式引用。

---

## 6. 建议的模块分层与 Crate 落位

严格遵循 `AGENTS.md` 与 `tests/layers.test.cjs` 的全部依赖红线（`mt-service` 禁 `gpui`/`mt-ui`、`mt-app-core` 禁 `gpui`/`mt-ui`/`mt-remote`、`mt-core` 保持三依赖叶子、`mt-ssh` 仅依 `mt-core`/`mt-secret`）：

| 层级 / Crate | 新增模块 | 职责 | 依赖约束 |
|---|---|---|---|
| **`mt-app-core`** | `agent_session/` | 规范领域模型（`AgentThread`, `AgentTurn`, `TimelineItem`, `PendingInteraction`, `DriverCapabilities`, `SessionKey`）、纯事件归并状态机 `reduce_event`、流式 Markdown 尾块切分纯逻辑 | 无 GPUI / 无 `tokio` / 无 `mt-remote`，全纯函数可毫秒级单测 |
| **`mt-remote`** | `exec_stream.rs` | 复用 `SshPool` + `channel_open_session()` + `channel.exec(true, ...)` 的全双工异步非 PTY stdio 流句柄（读写分离 + stderr 独立采集 + 断线信号） | 无 GPUI；不改 `mt-ssh` 对外依赖白名单 |
| **`mt-service`** | `agent_session/`<br>├─ `mod.rs` / `manager.rs`<br>├─ `transport.rs`<br>├─ `drivers/{acp,codex,claude,pi_rpc}.rs`<br>├─ `checkpoint.rs`<br>└─ `store.rs` | 无 GPUI 的 Agent Session 运行时：进程/传输管理（本机/WSL/SSH）、4 族协议驱动、请求排队与转向、Checkpoint 触发、SQLite 持久化（独立 `agent_sessions.db`，严守不污染 `config.db` 纪律）、向 `DoneTracker` / `RelayEngine` 发事件 | **零 GPUI 依赖**，自动纳入非 GPUI 快速单测集，可编写无窗口端到端 mock driver 集成测试 |
| **`mt-relay` & `relay-server/protocol`** | 向后兼容扩展 `MirrorMessage` & `RelayHost` | `RelayHost` 主键从 `pty_id: u32` 泛化为 `SessionKey`；GUI Session 直接内存推镜像、审批与问答直走 Driver RPC（不再拼 PTY 方向键）；`MirrorMessage.kind` 向后兼容扩充 `thinking` / `toolResult` / `permission` | 保持 v2 协议旧客户端向前兼容，或按需升 v3 |
| **`mt-app`** | `agent_session/`<br>├─ `view.rs`（时间线主视图）<br>├─ `timeline.rs`（虚拟列表与增量 Markdown 块）<br>├─ `cards.rs`（Thinking/Tool/Approval/Question/Plan）<br>├─ `composer.rs`（多行输入 + `@`/`/` + 附件）<br>└─ `drawer.rs`（伴随终端抽屉 & Turn Diff 联动） | 纯 GPUI 视图壳，订阅 `AgentSession` 事件流并渲染；复用现有 `DiffTab`、`FileViewer`、`TerminalPane`、`dialog_host` 与主题系统 | 保持 `mt-app` 为唯一 GPUI 宿主壳 |

> **关键设计红线提示**：
> - **数据落盘隔离**：GUI Session 的线程元数据、消息快照与 Checkpoint 索引应放入独立 SQLite 库 `{active_data_dir}/agent_sessions.db`（与 `layout.db` / `usage.db` 同级，采用 WAL 模式），**绝不写入 `config.db`**（遵循 `AGENTS.md`「配置是月级数据，高频交互态拆库」的原则）。
> - **子进程树防孤儿**：Windows 上拉起 `codex app-server` / `claude` / `node`（ACP 桥）等长驻子进程时，必须配合 Windows Job Object（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）与 Unix 进程组 `killpg`，防止主程序崩溃或关闭会话后留下僵尸 CLI 进程。

---

## 7. 关键技术风险与前置 Spike 清单

在投入正式功能开发前，强烈建议先用 3~5 天完成以下 5 个小型实测 Spike，把所有外部不确定性消灭在设计阶段：

| # | Spike 主题 | 要验证的具体问题 | 验收判据 |
|---|---|---|---|
| **S1** | **Codex `app-server` 端到端实测** | 在 Windows / WSL / SSH 下实测 Rust tokio 驱动 `codex app-server`：`initialize` → `thread/start` → `thread/resume` → 流式 `delta` → `item/commandExecution/requestApproval` 审批与拒绝 → `turn` 中止与进程退出 | 跑通一轮真实问答 + 1 次命令审批拦截 + 1 次中断，退出后无残留子进程 |
| **S2** | **Claude Code 接入路线决策实测** | 并排实测：① 直连 `claude --print --input-format stream-json --output-format stream-json --verbose --include-partial-messages --permission-prompt-tool stdio`；② 走 `@zed-industries/claude-agent-acp`。重点核验 `can_use_tool`、`AskUserQuestion`、`ExitPlanMode`、`interrupt`、Windows 路径/引号/换行与退出清理 | 产出一份对比表，拍板「直连为主 vs ACP 桥为主（按需扩展分发）」 |
| **S3** | **ACP 三家真实互操作实测** | 用 Rust `agent-client-protocol` crate 分别直连本机 `agy acp`、`grok agent stdio`、`opencode acp`，核对握手能力字段、`session/update` 事件差异、`session/request_permission` 结构与 `session/cancel` 行为 | 确认一套 `AcpDriver` 能否以少量 dialect 开关覆盖三家，记录不兼容项 |
| **S4** | **GPUI 流式 Markdown 压测** | 在独立 demo 视图中用 `gpui::list` + 块级冻结缓存模拟 200 轮历史 + 尾部 60 tokens/s 高频追加，开启 `--features frame-profiler` 测帧耗时与内存增长 | 稳定 60fps（p99 < 16ms），无后台 task 泄漏 |
| **S5** | **非侵入 Checkpoint 锁安全测试** | 用 `git2` 独立内存/临时 index 写 `refs/miniterm/checkpoints/...`，同时在同仓库高频并发执行 `git status` / `git add`，测量 1 万文件仓库单次快照耗时与是否触发 `index.lock` 错误 | 单次快照 < 150ms、零 `index.lock` 冲突、不影响 `git status` |

---

## 8. 分阶段落地路线图建议

### Phase 0：前置验证（1 周）
- 完成 S1~S5 五个 Spike，冻结以下三项拍板结论：
  1. Claude Code 首版走直连 `stream-json` 还是 `claude-agent-acp`；
  2. 首版界面挂载在 `WorkbenchArea` 页签还是直接做独立 Session 工作台视图；
  3. 首版支持的 CLI 范围（建议优先 **Codex + Claude Code + 通用 ACP**，快速覆盖主力用户）。

### Phase 1：最小闭环 MVP（2~3 周）
- **`mt-app-core`**：定义 `AgentThread` / `AgentTurn` / `TimelineItem` / `SessionKey` 与事件归并状态机。
- **`mt-service`**：实现 `AgentSessionManager` + `LocalProcess` 传输 + **Codex (`app-server`)** 与 **Claude**（或 **ACP**）两套 Driver + `agent_sessions.db` 基础持久化。
- **`mt-app`**：挂载到 `WorkbenchArea`（新页签）或独立视图，实现基础时间线（文本/Thinking/工具卡片/权限审批/提问卡片）+ Composer（多行文本 + 图片粘贴 + `@` 文件引用 + Stop）。
- 接入现有 `DoneTracker` / 五档状态灯 / `AlertHub`（实现 GUI Session 完成提醒与待审批黄灯）。

### Phase 2：T3 Code 核心体验闭齐（3~4 周）
- **升级为 T3 Code 式工作台视图**：左栏支持按项目展示 Thread 列表（含状态灯、分支、Worktree 标签、历史会话一键用 GUI 续接/Fork）；底部增加可折叠**伴随终端抽屉**（复用 `TerminalPane`）。
- **接入 Worktree + Turn Checkpoint + Turn Diff**：新建 Thread 一键开独立 Worktree；每回合自动拍隐式 Git Checkpoint，支持逐回合在右侧抽屉/主区调用 `DiffTab` 审阅与一键 Rewind。
- **补齐全部 7 家 CLI**：上线 `AcpDriver`（Grok / Agy / OpenCode / 通用 ACP）与 `PiRpcDriver`（pi / omp）。
- **增强 Composer**：`/` 技能补全、模型与权限模式（Default/Plan/Auto）切换、Steer/Queue 跟随输入队列。

### Phase 3：跨环境与移动端全打通（2~3 周）
- **WSL & SSH 远程原生 GUI Session**：在 `mt-remote` 落地 `ExecStream`，实现「无需远端装 server，直接经 SSH 非 PTY 通道驱动远端 Agent CLI」，并联动 `mt-git-helper` 的远端 Worktree 与远端 Checkpoint。
- **移动端中转升级**：`RelayHost` 路由支持 `SessionKey::Agent`，移动端直接消费内存事件流并在手机上**原生点击审批工具权限与回答问题**，一并解锁 OpenCode、WSL 与 SSH 远程项目的移动端实时镜像。
- **可选增强**：PR 工作流（创建/查看 PR 状态）、跨 Thread/多 Agent 交接（同一 Worktree 切换 Claude ↔ Codex 接力）。

---

## 9. 参考来源汇总

### 外部一手资料
- **T3 Code 官方仓库与内部文档**：`https://github.com/pingdotgg/t3code`（`docs/README.md`, `docs/internals/00_glossary.md`, `docs/internals/01_architecture.md`, `docs/internals/03_providers.md`, `docs/internals/05_remote.md`, `apps/server/src/provider/Layers/`）
- **Agent Client Protocol (ACP) 规范与 Rust SDK**：`https://agentclientprotocol.com/`；crates.io `agent-client-protocol` / `agent-client-protocol-schema` / `agent-client-protocol-tokio`；适配器 `@zed-industries/claude-agent-acp`、`@agentclientprotocol/codex-acp`
- **OpenAI Codex App Server**：`openai/codex` 官方 `codex app-server` 双向 JSON-RPC 2.0 协议文档（`Thread` / `Turn` / `Item` / `requestApproval`）
- **Anthropic Claude Code / Claude Agent SDK**：`claude.com` 官方 Agent SDK 文档（`--input-format stream-json` / `--output-format stream-json` / `--include-partial-messages` / `--permission-prompt-tool stdio` / `can_use_tool` / `AskUserQuestion` / `interrupt` / `setPermissionMode`）
- **OpenCode 2.x**：官方 `opencode acp` 与 `opencode serve`（HTTP + SSE）文档
- **Google Antigravity CLI (`agy`)**：`antigravity.google` 官方文档（`agy acp`、`agy -p --output-format stream-json`、`--mode=default|plan|auto` 及 ACP 合规说明）
- **Grok Build**：xAI 官方 ACP 入口 `grok agent stdio`
- **pi (`earendil-works/pi`) & oh-my-pi (`can1357/oh-my-pi`)**：`pi.dev` 官方 `--mode rpc` JSONL 协议规范及 `sdk/rust/omp-rpc`
- **`gpui-component` / `gpui-kit` (Longbridge)**：`TextView` / `markdown` / `VirtualList` / `Editor` / `Textarea` 官方文档与本仓锁定版本 `0.10.0`

### 本仓库一手源码引用
- 架构与红线：`AGENTS.md`、`Cargo.toml`、`crates/mt-app/Cargo.toml`、`crates/mt-service/Cargo.toml`、`tests/layers.test.cjs`
- 布局与工作区：`crates/mt-app-core/src/tree.rs:166-217`、`crates/mt-app-core/src/persist.rs:21-157`、`crates/mt-layout/src/lib.rs:59-63, 339-358`、`crates/mt-app/src/workbench_area.rs:1-23, 196-212, 2326-2335`、`crates/mt-app/src/workspace/render.rs:880-1070`、`crates/mt-app/src/terminal_area/leaf.rs:55-141`
- 服务运行时与状态：`crates/mt-service/src/lib.rs:10-21`、`crates/mt-service/src/terminal_session/mod.rs:94-136`、`crates/mt-service/src/store/events.rs:11-72`、`crates/mt-app/src/store/mod.rs:135-149`、`crates/mt-app/src/store/panes.rs:969-1217`
- AI 生态与对话模型：`crates/mt-ai/src/agent.rs:24-38, 114-317`、`crates/mt-ai/src/sessions/mod.rs:769-795, 1007-1055`、`crates/mt-ai/src/sessions/tool_activity.rs:34-41`、`crates/mt-ai/src/sessions/agy.rs:1-50`、`crates/mt-ai/src/sessions/grok.rs:1-30`、`crates/mt-app/src/session_panel.rs:100-106, 1412-1617`
- 渲染与组件底座：`crates/mt-app/src/file_viewer/mod.rs:1-86, 468, 627`、`crates/mt-app/src/file_viewer/preview.rs:1-80, 1559-1570`、`crates/mt-app/src/file_viewer/webview.rs:1-4, 44`、`crates/mt-app/src/git/diff/mod.rs:1-38`、`crates/mt-app/src/git/changes/commit.rs:778`、`crates/mt-app/src/clipboard.rs`
- Git / Worktree / 远端 SSH：`crates/mt-project/src/git/worktree.rs:54-183`、`crates/mt-git-helper/src/lib.rs:5, 57, 100-297`、`crates/mt-git-helper/src/operations.rs:8-188`、`crates/mt-remote/src/git.rs:78-228`、`crates/mt-remote/src/git_service.rs:177-219`、`crates/mt-remote/src/lib.rs:333-341`、`crates/mt-ssh/src/pool.rs:18-20, 112-113, 1316`
- 移动端中转协议：`relay-server/protocol/src/lib.rs:18-69, 292-326, 391-418, 522-686`、`crates/mt-relay/src/host.rs:71-120`、`crates/mt-relay/src/mirror.rs:3-21, 94-162`、`crates/mt-service/src/relay.rs:77-90`、`crates/mt-app/src/mobile_relay.rs:148-325`
