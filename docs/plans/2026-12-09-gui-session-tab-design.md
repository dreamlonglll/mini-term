# 方案 A 详细设计：mini-term GUI Session 页签（`WorkbenchArea` 挂载 · Codex & Claude Code）

> **文档状态**：设计草案（待评审拍板）
> **日期**：2026-12-09
> **前置输入**：
> - 架构调研：[2026-12-09-gui-session-interface-research.md](./2026-12-09-gui-session-interface-research.md)
> - 本机协议实测：[2026-12-09-gui-session-protocol-spike.md](./2026-12-09-gui-session-protocol-spike.md)

---

## 1. 设计目标与非目标

### 1.1 目标
在**完全不破坏现有终端分屏工作流（`SplitNode` / `TerminalArea` / `layout.db` / 中栏布局）**的前提下，以 **方案 A（`WorkbenchArea` 页签挂载）** 为 mini-term 增加一套原生 GPUI 的结构化 AI 会话界面：

1. **非终端、协议驱动**：通过原生双向结构化 stdio 协议驱动本机 **Codex (`codex app-server --stdio`)** 与 **Claude Code (`claude --print --input-format/--output-format stream-json --permission-prompt-tool stdio`)**，不经 PTY/ConPTY，不依赖 hook 猜测或 1s 轮询磁盘日志。
2. **类 T3 Code 核心体验**：
   - 结构化对话时间线（流式 Markdown、Thinking 折叠与实时 token 进度、连续只读工具自动收束、编辑类工具内联 Diff + 一键打开 `DiffTab` / `FileViewer`、Plan 进度条）；
   - 原生双向交互卡片（命令/文件写入权限审批含「本会话允许」快捷按钮、`AskUserQuestion` / `requestUserInput` 表单作答）；
   - 富输入 Composer（多行自动增高、Windows `CF_DIB`/文件图片粘贴与拖拽、`@文件` 与 `/` 技能补全、模型/权限模式/Worktree 切换、运行中 Steer 或 Queue 与极速中断）；
   - 可选一页签一 Worktree 隔离、Turn 级 Diff 审阅与一键打开伴随终端（快速回到对应 Worktree 终端）。
3. **无缝融入既有体系**：GUI Session 页签的状态与提醒统一接入现有五档状态灯（`StatusLight`）、`DoneTracker` / `AlertHub`（声音/toast/任务栏闪烁/远程推送）、项目行与标题栏胶囊状态聚合，以及 `SessionPanel` 历史会话双向去重与续接。
4. **架构前向演进友好**：服务层（`mt-service::agent_session`）与纯逻辑（`mt-app-core::agent_session`）**与页签容器解耦**；未来如需叠加「方案 B 双模式工作台」或「方案 C 左栏 Thread 树」，只需新增导航壳，核心引擎与 `AgentSessionView` 零返工。

### 1.2 首版明确非目标（Out of Scope for v1）
- 不改造 `SplitNode` / `PaneState` / `layout.db`（不做终端与 GUI Session 同画布分屏）。
- 首版不接入其余 5 家 CLI（ACP: Grok/Agy/OpenCode 与 RPC: pi/omp 留作 v1.1，但驱动接口直接预留 `AgentDriver` trait）。
- 首版不覆盖 WSL 与 SSH 远程 GUI Session（`ByteTransport` 抽象预留接口，远端 `mt-remote::exec_stream` 留作 v1.2）。
- 首版不做 PR 创建/审查（`gh pr`），不做跨 Agent 同线程模型接力。
- 移动端中转协议（`relay-server/protocol`）接入拆为独立后续里程碑（v1.2），但本设计确保会话主键与事件流可直接桥接 `RelayHost`。

---

## 2. 产品交互与 `WorkbenchArea` 整合设计

### 2.1 入口设计（解决无页签时 `WorkbenchTabBar` 折叠为纯拖拽区的问题）

核验源码 [workbench_area.rs:2450-2459](file:///D:/Git/mini-term/crates/mt-app/src/workbench_area.rs#L2450-L2459) 可知：当当前项目没有打开文件/Diff 页签时，`WorkbenchTabBar` 退化为整段标题栏 `drag_area()`。因此新建 GUI Session 的入口不能只藏在页签条里，设计以下 4 处自然入口：

1. **标题栏常驻轻量入口 `[+ ✦]`**（位于 [title_bar.rs](file:///D:/Git/mini-term/crates/mt-app/src/title_bar.rs) 项目胶囊右侧、`WorkbenchTabBar` 最左分隔线前，或无页签时紧邻胶囊右侧的独立小图标按钮，不包在 `drag_area` 内）：
   - 单击弹出极轻 Popover（复用 `popover_reveal`）：选 `Claude Code` / `Codex`、勾选「在独立 Worktree 启动」（可选分支名）、或直接按上次默认 Agent 秒开；
   - 已有打开页签时，`WorkbenchTabBar` 滚动区尾端同样带一颗 `+` 按钮用于快速追加新 GUI Session 页签。
2. **快捷键**：新增全局 action `NewAgentSession`（建议 `Ctrl+Shift+A`，经 [workspace/mod.rs:60-77](file:///D:/Git/mini-term/crates/mt-app/src/workspace/mod.rs#L60-L77) 的 `yields_to_overlay` 闸管理，输入框聚焦时让路）。
3. **项目右键菜单**：在 `ProjectList` 项目右键菜单新增「新建 GUI 会话」子项（列出 Codex / Claude Code；对当前不支持的 SSH 远程项目暂置灰并附提示）。
4. **右侧 `SessionPanel` 历史抽屉联动**（[session_panel.rs:130-210](file:///D:/Git/mini-term/crates/mt-app/src/session_panel.rs#L130-L210)）：
   - 对本机来源的 `claude` / `codex` 历史会话，在右键菜单与详情预览顶栏增加 **「在 GUI 页签中续接」** 与 **「在 GUI 页签中 Fork」**；
   - **活会话双向去重**：`jump_to_session` 先查是否已在活跃 GUI 页签中运行（按 `cli_session_id` 匹配）→ 若命中则直接切项目并激活该 GUI 页签，绝不重复起进程或再开终端；
   - **Claude Cwd 反查复用**：在 GUI 页签续接 Claude 历史会话时，沿用 [session_panel.rs:180-191](file:///D:/Git/mini-term/crates/mt-app/src/session_panel.rs#L180-L191) 的 `mt_ai::sessions::lookup_ai_session_cwd` 反查原始启动目录，避免 `claude --resume` 报 `No conversation found`。

### 2.2 标题栏页签视觉与交互行为

在 [workbench_area.rs:195-212](file:///D:/Git/mini-term/crates/mt-app/src/workbench_area.rs#L195-L212) 扩展页签枚举：

```rust
pub enum TabKey {
    Document(DocumentKey),
    Diff(DiffKey),
    AgentSession(AgentSessionId), // 新增：UUID 字符串，稳定跨重启
}

enum TabContent {
    File(Entity<FileViewer>),
    Diff(Entity<DiffTab>),
    AgentSession(Entity<AgentSessionView>), // 新增
}
```

**页签渲染规范（`WorkbenchTabBar`）**：
- **图标与状态灯**：左侧绘 Agent 品牌小图标或 5 档状态点（复用 `mt_ui::icons::StatusDot`）：
  - `Working` → 脉动工作色（同终端 `ai-working`）；
  - `WaitingApproval / WaitingQuestion` → **实心黄灯 + 叹号**（`StatusLight::Attention`，最高优先级仅次于 `Error`）；
  - `UnseenDone` → 未读完成绿点（切回查看即清）；
  - `Idle` → 静态低饱和 Agent 图标；
  - `Error` → 错误红点。
- **标题自动命名**：新建空会话显示 `新会话 · Claude` / `新会话 · Codex`；发送首条消息后按前 24 字素自动截取为标题（支持右键「重命名」覆盖）。
- **关闭语义与保护**：
  - 空闲/已结束的 GUI Session 点 `×` 直接关闭页签（历史记录仍在 CLI 磁盘与 `agent_sessions.db` 中，可随时从历史抽屉重开）；
  - **正在运行中（`Working`）或有未决审批（`Attention`）的页签**：关闭前走 `Confirm` 弹窗二次确认（「会话仍在执行中，确定中止并关闭页签？」），避免误关打断长任务；
  - 批量关闭（`关闭其他` / `关闭所有`）：对运行中的 GUI Session 页签默认跳过或在一次批量确认框中列出（与文件页签脏检查同模式，见 [workbench_area.rs:32-36](file:///D:/Git/mini-term/crates/mt-app/src/workbench_area.rs#L32-L36)）。
- **快捷键分流**（[workspace/mod.rs:69-77](file:///D:/Git/mini-term/crates/mt-app/src/workspace/mod.rs#L69-L77)）：
  - `HotkeyPage` 保持对 `TabKey::AgentSession` 走 `Document` 分支：`Ctrl+Tab` / `Ctrl+Shift+Tab` 在「终端 + GUI 会话 + 文件 + Diff」间循环，``Ctrl+` `` 在终端与最近页签间秒切；
  - 当焦点在 Composer `Textarea` 内时，常规全局单键让路，`Esc` 在运行中触发确认/打断，`Ctrl+Enter` 或 `Enter`（可配）发送消息。
- **右抽屉布局自动继承**：`WorkbenchArea` 非终端页签下，右侧 `Git` / `Sessions` 抽屉已自动切换为**挤占宽度**而非遮挡内容（[workspace/render.rs:905-960](file:///D:/Git/mini-term/crates/mt-app/src/workspace/render.rs#L905-L960)），正好适合一边看 GUI Session 一边在右侧看 Git 变更。

### 2.3 页签持久化与重启恢复（轻量持久化）
文件与 Diff 页签在 `WorkbenchArea` 中是纯运行时态（重启清空），但 GUI AI 会话承载长任务上下文，用户预期重启后仍能回到上次开着的会话页签：
- 每个项目在独立 SQLite 库 `agent_sessions.db` 的 `open_tabs` 表中记录已打开的 `AgentSessionId` 列表、顺序及活动页（不含文件/Diff 页签）；
- **启动惰性恢复**：重启 mini-term 切到某项目时，恢复该项目的 GUI Session 页签条目并**从 `agent_sessions.db` 秒级渲染上次落盘的对话快照（零 CLI 进程启动开销）**；直到用户实际发送下一条消息（或点击「连接」）时，才按需唤起底层 CLI 并执行 `thread/resume` / `--resume <cli_session_id>`。
- **收益**：即使开着 10 个 GUI 会话页签，冷启动 mini-term **多占 0 个子进程、0ms 启动延迟**。

---

## 3. 架构分层与 Crate 落位

严格遵守 [tests/layers.test.cjs](file:///D:/Git/mini-term/tests/layers.test.cjs) 全部守门红线：
- `mt-app-core`：禁 `gpui-fast` / `mt-ui` / `mt-remote`；
- `mt-service`：禁 `gpui-fast` / `mt-ui`；
- `mt-core` / `mt-ssh` / `mt-extensions` / `mt-ui`：完全不新增任何依赖。

```mermaid
flowchart TB
    subgraph APP["mt-app (GPUI 壳)"]
        WB["WorkbenchArea / WorkbenchTabBar"]
        VIEW["agent_session::AgentSessionView\n(Timeline / Cards / Composer / WorktreeBar)"]
        STORE["AppStore\n(sessions + agent_sessions + 聚合状态灯)"]
        DIFF["已有 DiffTab / FileViewer / TerminalPane"]
        WB --> VIEW
        VIEW --> DIFF
        STORE <--> WB
    end

    subgraph SVC["mt-service (无 GPUI 服务运行时)"]
        MGR["agent_session::AgentSessionManager\n(生命周期 / 队列 / 重试 / 持久化)"]
        CODEX_POOL["CodexServerPool\n(共享长驻 codex app-server)"]
        CLAUDE_DRV["ClaudeStreamDriver\n(单会话 claude.exe 进程)"]
        TRANS["transport.rs\n(Windows .exe 解析 + Job Object + 环境清理)"]
        DB["agent_sessions.db (rusqlite WAL)"]
        NOTIFY["已有 notify::DoneTracker / AlertPlan"]
        MGR --> CODEX_POOL & CLAUDE_DRV
        CODEX_POOL & CLAUDE_DRV --> TRANS
        MGR --> DB
        MGR --> NOTIFY
    end

    subgraph CORE["mt-app-core (纯逻辑, 无 GPUI/tokio/mt-remote)"]
        MODEL["agent_session::model\n(AgentThread / Turn / TimelineItem / Interaction)"]
        REDUCER["agent_session::reducer\n(纯函数 apply_event 状态归并)"]
        MD_CHUNK["agent_session::stream_md\n(流式 Markdown 尾块稳定切分)"]
    end

    APP --> SVC
    APP --> CORE
    SVC --> CORE
```

---

## 4. 领域模型与状态机设计（`mt-app-core::agent_session`）

放在 `crates/mt-app-core/src/agent_session/`，全纯数据结构 + 纯函数，毫秒级单测覆盖。

### 4.1 核心数据结构

```rust
/// 稳定会话标识（UUID v4 字符串），独立于 PTY 的 u32。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AgentSessionId(pub String);

/// 供通知、状态灯汇总、未来移动端路由共用的泛化目标键。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SessionKey {
    Terminal(u32),
    Agent(AgentSessionId),
}

impl SessionKey {
    /// 供 DoneTracker / StatusTransition 使用的稳定字符串键，与终端 pane_id 永不碰撞。
    pub fn tracker_id(&self) -> String { ... }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentDriverKind {
    CodexAppServer,
    ClaudeStream,
    // 预留：Acp, PiRpc
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PermissionMode {
    /// 手动审批（Codex: untrusted/on-request；Claude CLI: --permission-mode manual ↔ "default"）
    Manual,
    /// 自动允许文件编辑，命令仍审批（Claude: acceptEdits；Codex: on-request + workspace-write）
    AcceptEdits,
    /// 规划只读模式（Claude: plan；Codex: plan/read-only）
    Plan,
    /// 自动放行（Codex: never；Claude: auto / bypassPermissions）
    Auto,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DriverCapabilities {
    pub can_steer: bool,          // Codex: true; Claude: false (走宿主 Queue)
    pub can_switch_mode: bool,    // 两者均 true
    pub can_switch_model: bool,   // 两者均 true
    pub can_fork: bool,           // 两者均 true
    pub has_native_turn_diff: bool, // Codex: true (turn/diff/updated); Claude: false (走 git2)
    pub supports_local_image: bool, // 两者均 true
    pub supports_thinking_tokens: bool, // Claude: true
}
```

### 4.2 规范时间线模型（`AgentThread` → `AgentTurn` → `TimelineItem`）

```rust
pub struct AgentThreadState {
    pub id: AgentSessionId,
    pub project_id: String,
    pub driver: AgentDriverKind,
    /// 工作目录（可能是项目根目录，也可能是该会话独占的 Worktree 目录）。
    pub cwd: PathBuf,
    /// 若在独立 Worktree 启动，记录分支名与 worktree 路径以便 UI 展示和一键清理。
    pub worktree_branch: Option<String>,
    /// 底层 CLI 持久化 ID（Codex threadId / Claude session_id），续接与去重主键。
    pub cli_session_id: Option<String>,
    pub title: String,
    pub custom_title: bool,
    pub model: Option<String>,
    pub permission_mode: PermissionMode,
    pub status: AgentRunStatus,
    pub capabilities: DriverCapabilities,
    pub available_models: Vec<ModelOption>,
    pub available_commands: Vec<SlashCommandOption>,
    pub turns: Vec<AgentTurn>,
    /// 当前挂起待用户响应的审批或提问队列（FIFO，非空即点亮 Attention 黄灯）。
    pub pending_interactions: Vec<PendingInteraction>,
    /// 宿主侧排队待发的用户消息（回合结束后自动顺序发出）。
    pub queued_prompts: Vec<ComposerSubmission>,
    /// 累计用量与花费。
    pub usage: ThreadUsageSummary,
    /// 最近一次可恢复错误（如 Codex OAuth unauthorized 需重新登录）。
    pub last_error: Option<AgentErrorInfo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentRunStatus {
    /// 尚未拉起底层进程或空闲已回收（冷态，发消息时自动 resume）
    Detached,
    /// 正在握手 / 恢复线程
    Connecting,
    /// 就绪等待用户输入（映射 PaneStatus::AiIdle）
    Idle,
    /// 回合执行中（映射 PaneStatus::AiWorking）
    Working,
    /// 致命错误或认证失效（映射 PaneStatus::Error）
    Error,
}

pub struct AgentTurn {
    pub id: String,
    pub seq: u64,
    pub status: TurnStatus, // InProgress | Completed | Interrupted | Failed
    pub started_at_ms: i64,
    pub completed_at_ms: Option<i64>,
    pub items: Vec<TimelineItem>,
    /// 本回合开始前/结束后的隐式 Checkpoint（或 Codex 原生 turn/diff/updated 补丁）。
    pub turn_diff: Option<TurnDiffRef>,
    pub cost_usd: Option<f64>,
}

pub enum TimelineItem {
    UserMessage {
        id: String,
        text: String,
        attachments: Vec<MessageAttachment>,
    },
    Thinking {
        id: String,
        text: String,
        /// Claude `system:thinking_tokens` 提供的实时估算（正文未完整下发时仍可展示进度）
        estimated_tokens: Option<u64>,
        duration_ms: Option<u64>,
        finished: bool,
    },
    AssistantText {
        id: String,
        markdown: String,
        finished: bool,
    },
    ToolCall {
        id: String,
        /// 用于渲染分类（Read/Search/Edit/Shell/Mcp/Subagent/Other），支持连续只读工具折叠
        category: ToolCategory,
        name: String,
        summary: String,
        input_json: String,
        output_text: String,
        /// 编辑类工具（Edit/Write/fileChange）抽取出的精简预览 diff 与路径
        file_diff: Option<InlineFileDiff>,
        status: ToolStatus, // Running | WaitingApproval | Completed | Failed | Denied
    },
    Plan {
        id: String,
        steps: Vec<PlanStep>,
    },
    SystemNotice {
        id: String,
        level: NoticeLevel, // Info | Warning | Error | AuthRequired
        text: String,
    },
}

pub enum PendingInteraction {
    ToolApproval {
        request_id: String,
        tool_use_id: Option<String>,
        tool_name: String,
        title: String,
        detail: ApprovalDetail, // Command { command, cwd } | FileChange { path, preview } | GenericJson
        /// 来自协议的快捷策略建议（如 Claude `permission_suggestions: setMode(acceptEdits)`、
        /// Codex `proposedExecpolicyAmendment`）
        suggestions: Vec<ApprovalSuggestion>,
    },
    UserQuestion {
        request_id: String,
        tool_use_id: Option<String>,
        questions: Vec<InteractiveQuestion>, // 与 mt_ai::AiQuestion 同构，支持单选/多选/自定义输入
    },
}
```

### 4.3 纯事件归并函数（`reduce_event`）
所有驱动器只向 `AgentSessionManager` 发射统一的 **`DriverEvent`**（如 `Initialized`, `TurnStarted`, `TextDelta`, `ThinkingDelta`, `ThinkingTokens`, `ToolStarted`, `ToolOutputDelta`, `ToolCompleted`, `PlanUpdated`, `TurnDiffUpdated`, `InteractionRequested`, `InteractionResolved`, `UsageUpdated`, `ModeChanged`, `TurnCompleted { outcome }`, `AuthExpired`, `ProcessExited`）。
`mt_app_core::agent_session::reduce_event(&mut AgentThreadState, DriverEvent) -> ReduceEffects` 为纯函数，同步产出副作用指令（如 `NotifyStatusTransition`, `FlushNextQueuedPrompt`, `PersistSnapshot`, `UpdateTabTitle`），确保状态转换与通知边沿 100% 可单测、无竞态。

---

## 5. 服务层与双驱动实现设计（`mt-service::agent_session`）

放在 `crates/mt-service/src/agent_session/`，复用 `mt_remote::shared_runtime_handle()`（[mt-remote/src/lib.rs:333-341](file:///D:/Git/mini-term/crates/mt-remote/src/lib.rs#L333-L341)）的 tokio 运行时。

### 5.1 进程传输层与防坑基础设施（`transport.rs`）

针对 Spike 实测发现的 Windows 与环境真坑，统一收敛到 `transport.rs`：

1. **环境变量净化**：
   - 启动任何 GUI Session CLI 子进程前，**强制 `cmd.env_remove("MINITERM_PTY_ID")`**，防止全局注册的 `miniterm-hook` 把 GUI 会话事件串入终端状态机；
   - 保持用户 `HOME` / `USERPROFILE` / `APPDATA` / `LOCALAPPDATA` / `PATH` 完整透传（复用 BYOS OAuth 登录态）。
2. **Windows 可执行文件解析器**：
   - 解析顺序：用户设置里显式配置的路径 → 遍历 `PATH` **优先匹配 `.exe`**（跳过 `.ps1`，解决本机 `codex.ps1` 压住 `codex.exe` 的实测坑）→ 回退 `.cmd`/`.bat`（经 `cmd.exe /d /s /c` 拉起，且参数严格转义）。
   - **2026-12-12 修订**：改为按 `PATH` 顺序取第一个可运行的（目录内 `.exe` → `.bat` → `.cmd`，`.ps1` 仍跳过），与终端一致。跨目录先抢 `.exe` 会让 Codex 桌面版附带的旧 `codex.exe`（用户 PATH）压住 npm 全局装的 `codex.cmd`（系统 PATH，在前）：用户升级 npm 版后终端是 0.177.3，GUI 会话却一直跑 0.145.0。见 `mt-service/src/agent_session/transport.rs::search_windows_path`。
3. **进程树防孤儿机制**：
   - **Windows**：为每个托管子进程创建匿名 Job Object（`CreateJobObjectW` + `SetInformationJobObject(JobObjectExtendedLimitInformation, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)`），句柄保存在驱动结构体中，进程退出或 mini-term 崩溃时内核自动清理整棵进程树；
   - **Unix**：子进程 `process_group(0)`，收场时 `stdin` 关闭后等待 1.5s 优雅退出，超时发 `SIGTERM` → 再超时 `SIGKILL` 整组。
4. **严格按 `\n` 切帧**：
   - 使用 `tokio::io::BufReader::read_until(b'\n', ...)` 逐行读 JSONL（去掉可选尾部 `\r`），绝不把 Unicode 行分隔符当帧边界；单行上限 32 MiB 防异常输出 OOM；`stderr` 独立异步任务采集进环形缓冲（最近 200 行，用于错误诊断与日志，绝不污染 stdout 协议流）。

### 5.2 Codex 驱动：`CodexServerPool`（共享长驻池）

基于 Spike 实测（冷启动 `initialize` 3.55s，但单进程原生按 `threadId` 多路复用）：

- **进程池粒度**：按环境键（v1 仅 `Local`）维护 **1 个懒启动、长驻的 `CodexServerProcess`**（`codex.exe app-server --stdio`），并在进程异常退出时自动退避重建，向受影响的活跃线程标记 `Detached`（下次发消息时自动 `thread/resume` 无感重连）。
- **协议封装（JSON-RPC 2.0-lite）**：
  - 线缆省略 `"jsonrpc": "2.0"` 字段（严格匹配 v0.145.0 导出 Schema）；
  - 单飞握手：`initialize { clientInfo: { name: "mini-term", version }, capabilities: { experimentalApi: true } }` → `initialized` → 并行拉 `model/list`、`account/read` 缓存；
  - **多路分发器**：维护 `HashMap<RequestId, oneshot::Sender<Result<Value>>>`（客户端请求关联）与 `HashMap<String /* threadId */, mpsc::UnboundedSender<DriverEvent>>`（通知与 `ServerRequest` 路由）。
- **核心动作映射**：
  - 新建：`thread/start { cwd, approvalPolicy, sandbox: "workspace-write", model }`；
  - 续接历史：`thread/resume { threadId, approvalPolicy }`（**绝不**对分页线程调 `thread/read(includeTurns: true)`，规避实测 `-32600` 坑）；
  - Fork：`thread/fork { threadId }`；
  - 发消息：`turn/start { threadId, input: Vec<CodexUserInput>, effort, model, approvalPolicy }`（图片走原生 `localImage { path }`，`@文件` 走 `mention { name, path }`）；
  - 运行中插话：`turn/steer { threadId, expectedTurnId, input }`；
  - 中断：`turn/interrupt { threadId, turnId }`；
  - 审批应答：收到 `ServerRequest`（`item/commandExecution/requestApproval`、`item/fileChange/requestApproval`、`item/permissions/requestApproval`）转发为 `PendingInteraction::ToolApproval`，用户点击后原 `id` 回发 `{ id, result: { decision } }`；
  - 提问应答：收到 `item/tool/requestUserInput` 转发为 `PendingInteraction::UserQuestion`，用户作答后回发 `{ id, result: { answers } }`；
  - 认证过期识别：收到 `error { codexErrorInfo: "unauthorized" }` 发射 `DriverEvent::AuthExpired`，UI 呈现「重新登录」按钮触发 `account/login/start`。
- **退出清理**：app 退出时（`on_app_quit`）关闭池的 `stdin`，等待最多 2s 优雅退出（实测 802ms `code=0`），超时由 Job Object 强杀。

### 5.3 Claude Code 驱动：`ClaudeStreamDriver`（单会话按需进程）

基于 Spike 实测（冷启动 `initialize` 339~480ms，单进程绑定单会话）：

- **进程生命周期**：
  - 每个活跃 Claude GUI Session 页签在发送消息或激活交互时独占 1 条 `claude.exe` 进程；
  - **空闲自动回收（可配，默认空闲 10 分钟且无挂起审批）**：优雅关闭 `stdin` 释放内存，页签切回 `Detached` 状态但保留界面完整内容；用户再次输入时以 `--resume <session_id>` 在 ~400ms 内无感热醒，体验等价常驻。
- **经 Spike 验证的固定启动参数**：
  ```text
  --print
  --output-format stream-json
  --input-format stream-json
  --verbose
  --include-partial-messages
  --replay-user-messages
  --permission-mode <mapped_mode>
  --permission-prompt-tool stdio          # ⚠️ 实测必传！缺它 AskUserQuestion 不注册且 can_use_tool 不触发
  --forward-subagent-text
  [--resume <cli_session_id>]
  [--fork-session]
  [--model <model>]
  [--effort <effort>]
  ```
  - **权限模式双向映射**：入参 `Manual` → `--permission-mode manual`；解析 `system:init.permissionMode` 时将 `"default"` 与 `"manual"` 均归一为 `PermissionMode::Manual`。
- **核心动作映射**：
  - 握手：立即发送 `{"type":"control_request","request_id":"init","request":{"subtype":"initialize"}}`，解析返回里的 `commands`（含全部 Skills，直接喂给 Composer `/` 补全）、`models`、`account`、`current_permission_mode`、`capabilities`；
  - 发消息：写入 `{"type":"user","message":{"role":"user","content": ...}}`（纯文本或含图片 base64 content block 数组）；
  - 流式解析：
    - `stream_event` → `content_block_start/delta/stop` 驱动逐字 `TextDelta` / `ThinkingDelta`；
    - `system:thinking_tokens` → 更新当前 `Thinking` 块的实时 `estimated_tokens`；
    - `assistant` → 补齐完整 `tool_use` 块与最终正文对账；
    - `user` → 匹配 `tool_result` 更新对应 `ToolCall` 输出与完成态；
    - `result` → 写入 `total_cost_usd`、结束回合；
  - 双向审批 & 提问：
    - 拦截 `control_request(subtype == "can_use_tool")`：
      - 若 `tool_name == "AskUserQuestion"` → 转为 `PendingInteraction::UserQuestion`，用户作答后回写 `control_response { subtype: "success", request_id, response: { behavior: "allow", updatedInput: { ...orig_input, answers } } }`；
      - 其余工具（`Write`/`Edit`/`Bash`/`PowerShell`/MCP 等）→ 转为 `PendingInteraction::ToolApproval`（透传 `permission_suggestions`），用户选择允许/按建议切模式/拒绝后回写 `control_response`（拒绝传 `behavior: "deny", message: ...`；允许必带 `updatedInput: orig_input` 满足严格校验）；
  - 动态切模式：`control_request { subtype: "set_permission_mode", mode }`（实测 3ms）；
  - 中断：`control_request { subtype: "interrupt" }`（实测 1ms 返回 `still_queued`）；
  - **优雅退出码宽容**：若 `graceful_shutdown == true`（宿主主动关 `stdin`），将 `exit code == 0 || exit code == 1` 均视为正常退出（修复 Spike 实测「中断后退 1」的误报坑）。
- **宽松反序列化防线**：所有入站 JSON 使用 `#[serde(default)]` + 保留未识别字段，未知事件类型记 `tracing::debug!` 并跳过，确保未来 Claude CLI 小版本新增字段不会导致解析崩溃。

### 5.4 SQLite 持久化（`{active_data_dir}/agent_sessions.db`）

严格遵循本仓「配置与高频状态分库」原则，独立建库 `agent_sessions.db`（WAL 模式，损坏时挪为 `.corrupt` 重建，永不阻塞启动）：

```sql
CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

-- 会话线程本体与页签打开态
CREATE TABLE agent_threads (
    id              TEXT PRIMARY KEY,          -- AgentSessionId (UUID)
    project_id      TEXT NOT NULL,
    driver          TEXT NOT NULL,             -- "codex" | "claude"
    cwd             TEXT NOT NULL,
    worktree_branch TEXT,
    cli_session_id  TEXT,
    title           TEXT NOT NULL,
    custom_title    INTEGER NOT NULL DEFAULT 0,
    model           TEXT,
    permission_mode TEXT NOT NULL DEFAULT 'manual',
    is_open_tab     INTEGER NOT NULL DEFAULT 1,-- 重启时是否自动恢复为 WorkbenchArea 页签
    tab_order       INTEGER NOT NULL DEFAULT 0,
    usage_json      TEXT,
    created_at_ms   INTEGER NOT NULL,
    updated_at_ms   INTEGER NOT NULL
);
CREATE INDEX idx_agent_threads_project ON agent_threads(project_id, is_open_tab, tab_order);
CREATE INDEX idx_agent_threads_cli     ON agent_threads(driver, cli_session_id);

-- 回合与时间线快照（按 turn 整行存 JSON，避免高频 delta 碎写）
CREATE TABLE agent_turns (
    thread_id       TEXT NOT NULL REFERENCES agent_threads(id) ON DELETE CASCADE,
    seq             INTEGER NOT NULL,
    turn_id         TEXT NOT NULL,
    status          TEXT NOT NULL,
    started_at_ms   INTEGER NOT NULL,
    completed_at_ms INTEGER,
    items_json      TEXT NOT NULL,             -- Vec<TimelineItem>
    turn_diff_json  TEXT,                      -- TurnDiffRef
    cost_usd        REAL,
    PRIMARY KEY (thread_id, seq)
);
```

**写盘频率控制**：流式 delta 只更新内存状态；仅在 `TurnStarted` / `ToolCompleted` / `TurnCompleted` / `InteractionRequested` 等离散节点通过单后台写线程做 upsert（300ms 合并防抖），绝不每 token 写 SQLite。

### 5.5 非侵入 Turn Checkpoint 与 Turn Diff

- **Codex**：直接消费原生 `turn/diff/updated` 通知即可零开销呈现本回合统一 Diff；若用户启用 Rewind 能力，同样可补隐式 Git Checkpoint。
- **Claude Code & 通用 Checkpoint**：
  - 仅在 `cwd` 位于 Git 仓库内时自动启用；
  - 每回合 `TurnStarted` 前、以及 `TurnCompleted` 后，在后台线程用 `git2::Index::new()`（**纯内存临时 index，绝不碰工作区主 `.git/index`**，避免与 Agent 跑 `git` 产生 `.git/index.lock` 冲突）构建树对象并写入隐式引用 `refs/miniterm/checkpoints/<session_id>/turn-<seq>-{before,after}`（超出文件数阈值如 >20,000 文件或 >200ms 时自动降级仅做 `git diff HEAD` 并提示）；
  - 点击任意回合卡片的「查看本轮 Diff」→ 直接打开 `WorkbenchArea` 的 **`DiffTab`**（新增轻量 `DiffTarget::TreePair { before_oid, after_oid }` 复用现有全套 `InlineView`/`SideBySideView`！）；
  - 点击「回滚到此回合前」→ 弹出确认框，明确展示受影响文件列表，确认后从 `before` 树检出还原对应文件。

---

## 6. GPUI 视图与高性能渲染设计（`mt-app::agent_session`）

放在 `crates/mt-app/src/agent_session/`，完全遵循 `mt-app` 现有主题 Token（`crate::ui`）与动效规范（`popover_reveal` / `dialog_host`）。

### 6.1 视图结构拆分

| 文件 | 职责 |
|---|---|
| `mod.rs` | `AgentSessionView` 主实体：订阅 `AppStore` 中对应会话的增量更新通知、维护 `ListState` 与折叠状态、协调 Composer / 顶部栏 / 审批区 / 快捷键 |
| `header.rs` | 顶栏条（36px）：Agent 徽标 + 可编辑标题 + Worktree 分支胶囊（点击可「在终端中打开此目录」或打开 Worktree 弹窗）+ 累计费用/Token 徽章 + 「查看变更 Diff」按钮 |
| `timeline.rs` | 扁平化列表投影器 + **增量流式 Markdown 块缓存** + `gpui::list(ListState::measure_all())` 渲染 |
| `cards.rs` | Thinking 折叠条、只读工具收束组、单工具详情卡、内联 File Diff 卡片（点文件名直接 `workbench_area::open_file` / `open_diff`）、Plan 步骤卡、AuthExpired 登录卡 |
| `interaction.rs` | 粘性固定在 Composer 正上方的**待处理交互卡**（`ToolApproval` 带 `Y/A/N` 快捷键与 `permission_suggestions` 一键策略按钮；`UserQuestion` 支持单选/多选/自定义文本输入，多题步进或同屏展示） |
| `composer.rs` | 底部输入区：附件与 `@引用` Chip 条 + `TextareaState::auto_grow(2, 10)` + 粘贴拦截（复用 `clipboard.rs` 截图落 PNG）+ 拖拽文件接收 + `@`/`/` 触发 `popover_reveal` 补全浮层 + 底部控制栏（模型 / 权限模式 / Effort / Worktree / Send·Steer·Queue·Stop） |

### 6.2 高频流式 Markdown 60fps 防卡顿方案（核心技术难点）

针对源码 [session_panel.rs:100-106, 1412-1425](file:///D:/Git/mini-term/crates/mt-app/src/session_panel.rs#L100-L106) 暴露的瓶颈（每个 `TextView::markdown` 同步解析且常驻 2 个 task），设计**三级缓存 + 扁平化列表**：

1. **扁平化列表项（Flat Row Projection）**：
   - 不把「一条长回复」作为一个大列表项，而是把 `AgentTurn` 的每个 `TimelineItem` 进一步展开成多个小列表项：
     - `Row::UserBubble`
     - `Row::ThinkingBar`
     - `Row::ToolGroup` / `Row::ToolCard` / `Row::InlineDiff`
     - `Row::MarkdownBlock(Arc<FrozenMdBlock>)`（每个已闭合段落/代码块/表格/Mermaid 独立成一行！）
     - `Row::StreamingTail(SharedString)`（正在吐字的最后一段）
   - 这样 `gpui::list` 仅渲染当前视口内的 10~20 个小块，500 轮长会话依然零压力。
2. **增量块级冻结（`mt-app-core::agent_session::stream_md`）**：
   - 复用 [file_viewer/markdown.rs](file:///D:/Git/mini-term/crates/mt-app/src/file_viewer/markdown.rs) 的顶层块切分逻辑（GFM 表格自绘、Mermaid→SVG、代码块复制按钮、22+16 种语法高亮）；
   - 流式输出期间，每当检测到顶层块边界闭合（如双换行 `\n\n` 且不在未闭合围栏 ```` ``` ```` 内、或围栏刚刚闭合），将该段送入只读 `frozen_blocks` 并**一次性构造 `MdBlock` 缓存**，后续帧永不重解析；
   - 仅保留最后 1 个未闭合片段作为 `streaming_tail`。
3. **33ms 尾块节流合并**：
   - 后台 delta 到达时先攒进内存字符串，主线程按 **33ms（30Hz）** 节流刷新 `streaming_tail`；
   - 尾块若处于未闭合代码块或高速吐字阶段，直接以等宽/轻量文本先画，块闭合瞬间无缝切换成完整高亮的 `TextView::markdown`；
   - **视口外清理**：`gpui::list` 仅对可见行创建/保留 `TextView`，严格控制同时存活的 `TextView` 实例数在 ~20 个以内，杜绝后台 task 堆积。
4. **自动贴底（Smart Auto-Scroll）**：
   - 仅当用户当前处于列表底部（距离底缘 ≤ 24px）时，新输出自动滚动到底部；用户向上翻看历史时立刻暂停自动贴底，并在右下角浮出「↓ 回到底部」小胶囊。

---

## 7. 与现有全局状态、提醒中心及移动端边界的接线

### 7.1 `AppStore` 与 `StoreEvent` 增量扩展
- 在 [mt-service/src/store/events.rs](file:///D:/Git/mini-term/crates/mt-service/src/store/events.rs#L11-L47) 新增 2 个粗粒度事件（保持无载荷零分配规范）：
  - `StoreEvent::AgentSessionsChanged`（页签增删/状态切换/审批挂起/标题变化，加入 `touches_tray` 与项目列表状态灯过滤谓词）；
  - `StoreEvent::AgentSessionContentChanged`（**静默事件**，仅唤醒对应活跃 `AgentSessionView`，不惊动 `TitleBar` / `ProjectList` / `TerminalArea`）。
- 在 `AppStore` 新增：
  - `agent_manager: Arc<AgentSessionManager>`
  - `agent_pumps: HashMap<AgentSessionId, Task<()>>`（消费会话事件，与 `session_pumps` 同构）
  - 进程退出钩子 `on_app_quit`（[main.rs:554-565](file:///D:/Git/mini-term/crates/mt-app/src/main.rs#L554-L565)）在 `shutdown_all_sessions` 旁追加 `agent_manager.shutdown_all()`。

### 7.2 五档状态灯与 `AlertHub` 提醒零破坏复用
- **项目级状态灯聚合**（`mt-service::store::pure`）：计算某项目的 `StatusLight` 时，将该项目所有终端 pane 的状态与所有活跃 GUI Session 页签的状态取同一套优先级最大值（`Error > Attention > AiWorking > AiIdle > Idle`）。项目树行、标题栏胶囊、系统托盘与任务栏徽章自动生效。
- **提醒状态机复用**（[mt-service/src/notify.rs:56-72](file:///D:/Git/mini-term/crates/mt-service/src/notify.rs#L56-L72)）：
  - `StatusTransition` 本身接收字符串 `pane_id: &str`，直接传入 `SessionKey::Agent(id).tracker_id()`：
    - 回合正常完成 → `AiWorking → AiIdle`, `cause = Some("Stop")` → 触发提示音 / toast / 任务栏闪烁 / 远程通知（Bark/Telegram/Webhook）；
    - 收到权限审批 → `cause = Some("PermissionRequest")` → 触发黄灯 + 待处理提醒；
    - 收到 `AskUserQuestion` / `requestUserInput` → `cause = Some("Elicitation")` → 触发黄灯 + 待处理提醒；
    - 用户点击中断 → `cause = Some("Interrupt")` → 不播报假完成。
  - 点击完成/待处理 toast → 切到对应项目并**直接激活该 GUI Session 页签**（`workbench_area::activate_agent_session`）。

### 7.3 移动端中转预留接口（v1.2 实施）
- 本阶段不改 `relay-server/protocol` v2 线缆协议；
- 仅在架构上确保 `AgentSessionManager` 暴露统一的只读快照与命令入口（`send_prompt` / `reply_interaction` / `interrupt`），v1.2 只需将 `mt-relay::RelayHost` 的 `pty_id: u32` 泛化为 `SessionKey`，即可把 GUI Session 的实时流和按钮式权限审批同步到手机端。

---

## 8. 分步实施计划与验证标准

建议拆成 **5 个可独立合入、逐步可运行验收的里程碑（约 4~5 周）**，每个里程碑均可独立跑 `cargo test --workspace` 与 `node --test tests/layers.test.cjs`：

### Milestone 1：纯领域模型 + 传输层 + Codex & Claude 双驱动无头闭环（无 UI）
- **交付物**：
  - `crates/mt-app-core/src/agent_session/{mod,model,reducer,stream_md}.rs`
  - `crates/mt-service/src/agent_session/{mod,transport,store,manager,codex,claude}.rs`
  - `agent_sessions.db` 建表与 CRUD
- **验收标准**：
  - `tests/layers.test.cjs` 全部通过（零 GPUI 渗入 `mt-service` / `mt-app-core`）；
  - 新增 `crates/mt-service/tests/agent_session_smoke.rs`（使用本地 mock stdio 脚本假进程，无网络无 token，跨平台 CI 必跑）：覆盖 Codex JSON-RPC 握手/多路复用/审批/中断/OAuth 错误，以及 Claude `stream-json` 初始化/`can_use_tool`/`AskUserQuestion`/模式切换/中断后退 `1` 容错/孤儿清理；
  - 实机可选 `#[ignore]` 集成测试验证真实 `codex.exe` 与 `claude.exe`。

### Milestone 2：`WorkbenchArea` 页签骨架 + 基础时间线与 Composer（MVP 可对话）
- **交付物**：
  - `WorkbenchArea` 扩展 `TabKey::AgentSession` / `TabContent::AgentSession` + 页签状态灯 + 运行中关闭确认 + 重启惰性恢复；
  - 标题栏 `[+ ✦]` 新建入口 + `Ctrl+Shift+A` + 项目右键新建；
  - `AgentSessionView` 基础版：虚拟列表时间线 + 增量流式 Markdown 块缓存 + Thinking/Tool 基础卡片 + Composer（多行输入 / Send / Stop / 模型与权限模式切换）。
- **验收标准**：
  - 能在 mini-term 内不开终端，直接用原生页签跟 Claude Code 与 Codex 完成多轮对话、流式输出、代码高亮、打断并随时切回 `[终端]` 互不干扰；
  - 开启 `--features frame-profiler` 压测 200 轮历史 + 尾部 60 tokens/s 流式输出，帧耗时 p99 < 16ms 且存活 `TextView` 数受控。

### Milestone 3：双向交互卡片 + Composer 富能力（`@` / `/` / 图片 / 排队）
- **交付物**：
  - 粘性 `ToolApproval` 卡片（含 `Y/A/N` 快捷键与 `permission_suggestions` 一键策略）与 `UserQuestion` 表单卡片；
  - 接通五档状态灯、`DoneTracker`、`AlertHub`（声音/toast/闪烁/远程推送）与点击 toast 直跳页签；
  - Composer 集成 `clipboard.rs` 截图粘贴、外部文件拖入、`@文件` 补全与 `/` 技能补全（Claude 直接读 `initialize.commands`，Codex 调 `skills/list`）、Steer/Queue 控制。
- **验收标准**：
  - 实测 Claude `AskUserQuestion` + `Write` 审批、Codex 命令与文件审批全流程点亮黄灯并正常响应；
  - 截图粘贴与 `@文件` 发送到 Claude 和 Codex 均能正确识别。

### Milestone 4：Worktree 隔离 + Turn Diff / `DiffTab` 联动 + `SessionPanel` 互通
- **交付物**：
  - 新建会话弹窗支持一键勾选「在独立 Worktree 启动」（复用 `mt-project::git::worktree::add_worktree`），顶栏显示分支并支持「在终端中打开该 Worktree」；
  - 内联编辑工具 Diff 卡片 + 一键跳 `FileViewer` / `DiffTab`；
  - 隐式 Git Checkpoint（独立内存 `git2::Index`，`refs/miniterm/checkpoints/...`）+ Codex 原生 `turn/diff/updated` 展示 + 单轮 Rewind；
  - `SessionPanel` 增加「在 GUI 中续接 / Fork」及活会话双向去重（含 Claude Cwd 反查）。
- **验收标准**：
  - 连续多轮编辑后可按轮查看精确 Diff、跳转 `DiffTab` 并无损回滚单轮改动；
  - 大仓库下后台并发 `git status` 零 `index.lock` 冲突；
  - 从历史抽屉点击已开在 GUI 页签的会话直接跳页签不重复起进程。

### Milestone 5：打磨、多语言文案与边界收尾
- **交付物**：
  - 全量双语文案入 `crates/mt-i18n/locales/{zh-CN,en}.ts` 并重跑 `gen_from_ts.mjs`；
  - Windows / macOS / Linux 路径与二进制解析全平台核查（含 Codex OAuth 过期重登引导、CLI 未安装友好空态、空闲 Claude 进程自动回收与透明热醒）；
  - 补齐 `docs/features.zh-CN.md` / `docs/features.md` 与架构注释。

---

## 9. 需在编码前确认的 3 个小细节

在启动 Milestone 1 编码前，以下 3 处交互细节如有偏好可先拍板（未指定则按括号内默认值实现）：

1. **标题栏入口位置**：无非终端页签时，是在项目胶囊右侧常驻一颗极轻的 `✦` 按钮（默认），还是同时在左侧 `ActivityBar` 放一颗「新建 GUI 会话」图标？
2. **发送快捷键习惯**：Composer 默认 `Enter` 发送 / `Shift+Enter` 换行（默认，同主流聊天/T3 Code），还是 `Ctrl+Enter` 发送？
3. **重启是否自动恢复打开的 GUI 页签**：默认重启时按惰性快照恢复上次未关的 GUI Session 页签（零子进程开销），还是像文件页签一样重启清空、仅从历史面板重开？
