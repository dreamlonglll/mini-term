//! 中转协议 v2:JSON over WebSocket 的消息类型定义。
//!
//! 命名纪律(见 CONTEXT.md):移动端 / 中转服务器 / 配对 / 对话镜像 / 移动端指令 /
//! AI 启动器。所有消息经 `#[serde(tag = "type", rename_all_fields = "camelCase")]`
//! 序列化,与前端 TypeScript 手写镜像类型对齐;字段增删必须保持向后兼容或提升版本号。

use serde::{Deserialize, Serialize};

/// 协议版本。两端握手时严格相等校验,不匹配即拒绝(不静默错乱)。
/// v2:桌面端握手携带共享密钥 + 移动端可发起 AI 会话(docs/adr/0002)。
pub const PROTOCOL_VERSION: u32 = 2;

/// 移动端附件上传单块的原始字节上限(`UploadChunk.data` 解码后的长度)。
///
/// base64 膨胀 4/3 后约 342 KiB,加上 JSON 外壳仍远低于中转对移动端单条消息的 1 MiB 上限
/// (`relay-server/server` 的 `MOBILE_MAX_MESSAGE_BYTES`)。不取更大:中转在全局锁内
/// 重新序列化每条上行消息,块越大其它房间排队越久。移动端按它切块,桌面端拒收超过它的块。
pub const UPLOAD_CHUNK_BYTES: usize = 256 * 1024;

/// 移动端可见的单个 pane(仅处于 AI 会话中的 pane 才会出现,裸 shell 不进快照)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobilePane {
    pub pane_id: String,
    /// 展示名(自定义标题或 shell 名)
    pub title: String,
    /// 与桌面端 PaneStatus 字符串一致:"ai-working" | "ai-idle" | "error"
    pub status: String,
    /// 有事等用户处理(agent 提问待答/等待授权批准),即桌面端黄灯的投影。
    /// 与 status 正交:等待批准时 status 仍可为 ai-working。
    /// 加字段向后兼容:旧桌面端不发 → 缺省 false,移动端不显示徽章。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_attention: bool,
    /// 该 pane 在桌面端进程内累计的「AI 任务完成」次数(单调递增,桌面端重启归零)。
    ///
    /// 判据与桌面端本地 / 远程完成通知同源(`DoneTracker`:hook 的 Stop 下降沿、降级路径
    /// 的回合闩),移动端看到它比上次大就发「任务完成」通知。用计数而不是一条事件消息:
    /// 桌面端结构同步有去抖、移动端会断线重连,计数随快照走,合并与补发都不丢。
    /// 加字段向后兼容:旧桌面端不发 / 旧中转转发时丢掉 → 恒为 0,移动端只是收不到完成通知。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub done_seq: u64,
    /// 会话宿主种类: `"agent"` = 桌面原生 GUI 会话(无终端可切换);缺省 / `"terminal"` = 终端会话。
    /// 加字段向后兼容:旧桌面端 / 旧中转不发 → 缺省按终端会话处理。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_kind: Option<String>,
    /// GUI 会话底层驱动标识(`"claude"` | `"codex"` | `"agy"`),终端会话缺省。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

/// 移动端可见的项目条目。
///
/// v2 起**全部**项目进快照(没有活跃 AI 会话的项目 `panes` 为空数组),
/// 供发起会话弹层选目标;"仅 AI 会话 pane 可见"的规则只作用于 `panes`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileProject {
    pub project_id: String,
    pub name: String,
    pub panes: Vec<MobilePane>,
    /// 能否在该项目发起新 AI 会话(桌面端判定:SSH 远程项目与 WSL 根项目为 false,
    /// 因为它们的对话镜像目前一定是空的)。移动端据此置灰,不自行推断。
    #[serde(default)]
    pub can_start_session: bool,
    /// 该项目在桌面端项目树里的祖先分组名链(根→父),顶层项目为空。
    ///
    /// 只下发组**名**:移动端据此还原桌面端的分组层级,分组 id 与桌面端折叠态都不下发
    /// (手机屏小,跟着桌面折叠反而找不到项目,折叠状态由手机侧自己管)。
    /// 加字段是向后兼容的:旧桌面端不发 → 移动端平铺;旧中转会把它丢掉,同样退化为平铺。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_path: Vec<String>,
}

/// 移动端可见的 AI 启动器条目:**只有** id 与展示名。
/// 命令与 shell 归桌面端配置所有,绝不下发(见 ADR 0002 的边界)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileLauncher {
    pub id: String,
    pub name: String,
}

/// 移动端可见的桌面可用 GUI 会话驱动(本机已探测到的 CLI,如 Claude Code / Codex / Antigravity)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileGuiDriver {
    /// 规范驱动键: `"claude"` | `"codex"` | `"agy"`
    pub id: String,
    /// 展示名: `"Claude Code"` | `"Codex"` | `"Antigravity"`
    pub name: String,
}

/// 移动端对 GUI 会话挂起审批卡片的决策动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ApprovalAction {
    AllowOnce,
    AllowForSession,
    AllowWithSuggestion,
    Deny,
    CancelTurn,
}

/// 移动端指令发送失败的原因。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommandFailReason {
    /// 桌面端离线:中转在路由层直接拒绝(不做存储转发)
    DesktopOffline,
    /// 目标 pane 已关闭/AI 会话已结束
    PaneNotFound,
    /// PTY 写入失败
    WriteFailed,
    /// 点选作答被拒:该提问已不在挂起状态(已作答/被打断/镜像已换绑),
    /// 或题序、选项下标不合法(含多选题——v1 不支持点选)
    QuestionNotPending,
    /// 指令引用的附件不可用:上传标识未知 / 尚未就绪 / 属于别的 pane / 已取消。
    /// 桌面端在写 PTY 之前整体校验,任一附件不可用则整条指令不写。
    AttachmentNotReady,
    /// 审批或提问交互已不在挂起状态(已在桌面端处理 / 会话已重连 / 回合已结束)。
    InteractionNotPending,
    /// 当前会话类型不支持此操作(例如对 PC GUI 会话发送终端应急按键)。
    NotSupported,
}

/// 移动端发起新 AI 会话或恢复历史会话失败的原因。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StartSessionFailReason {
    /// 桌面端离线:中转在路由层直接拒绝(与移动端指令的离线即拒一致)
    DesktopOffline,
    /// 目标项目已不存在
    ProjectNotFound,
    /// 启动器已被删除
    LauncherNotFound,
    /// 目标项目不支持远程发起/恢复(SSH 远程项目 / WSL 根项目:对话镜像不可用)
    NotSupported,
    /// 终端创建失败
    SpawnFailed,
    /// 目标历史会话不存在或不属于该项目
    SessionNotFound,
    /// 该 agent 不支持续接或会话 id 不合法
    ResumeUnsupported,
}

/// 移动端可见的一条历史会话摘要(仅本机宿主来源,与桌面端历史面板口径一致)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileHistorySession {
    pub session_id: String,
    /// 规范标识:"claude" | "codex" | "grok" | "pi" | "omp" | "agy"
    pub agent: String,
    /// 展示名:"Claude Code" | "Codex" | "Grok" | "pi" | "oh-my-pi" | "Antigravity CLI"
    pub agent_label: String,
    pub title: String,
    /// ISO 8601 时间戳(排序与相对时间展示用)
    pub timestamp: String,
    /// 桌面端按 AgentKind::resume 与会话 id 白名单判定是否支持继续对话
    #[serde(default)]
    pub can_resume: bool,
    /// 该会话此刻若正跑在桌面端某个活跃 AI pane 里,携带其 paneId,
    /// 移动端可直接进入实时对话镜像,不必重开新 tab
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_pane_id: Option<String>,
}

/// 移动端拉取历史会话列表或历史正文失败的原因。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HistoryFailReason {
    /// 桌面端离线:中转在路由层直接拒绝
    DesktopOffline,
    /// 目标项目已不存在
    ProjectNotFound,
    /// 目标项目不支持移动端历史会话(SSH 远程项目 / WSL 根项目)
    NotSupported,
    /// 目标会话不存在或不属于该项目
    SessionNotFound,
    /// 该 agent 或会话 id 不支持读取
    UnsupportedAgent,
    /// 桌面端读取磁盘失败
    ReadFailed,
}

/// 移动端输入辅助（`@` 文件引用 / `/` 技能补全）失败的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AssistFailReason {
    /// 桌面端离线:中转在路由层直接拒绝
    DesktopOffline,
    /// 目标 pane 已关闭或不在活跃 AI 会话集合内
    PaneNotFound,
    /// 目标项目不支持本机扫描（如 SSH 远程项目）
    NotSupported,
    /// 桌面端读取目录失败
    ReadFailed,
}

/// 移动端附件上传失败的原因(`UploadAck` / `UploadResult` 携带)。
/// 任一失败都意味着本次上传作废,移动端可整份重传(不做断点续传)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UploadFailReason {
    /// 桌面端离线:中转在路由层直接拒绝
    DesktopOffline,
    /// 目标 pane 已关闭或不在活跃 AI 会话集合内
    PaneNotFound,
    /// 上传标识未知或已失效(桌面端重启 / 已取消 / 闲置超时被回收)
    UploadNotFound,
    /// 分块不合法:序号不连续、base64 解不开、单块超过 `UPLOAD_CHUNK_BYTES`,
    /// 或累计字节超过 `UploadBegin.size`
    InvalidChunk,
    /// 桌面端写本机文件失败
    WriteFailed,
    /// SSH 远程项目:连接不可用,或经 SFTP 传到远端失败(详情见 `UploadResult.detail`)
    RemoteFailed,
}

/// 终端画面里的单个样式片段。默认色与常规样式省略，控制 JSON 体积。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalSpan {
    pub text: String,
    /// 前景色：`"ansi:0"`..`"ansi:15"`（由移动端按亮暗主题映射）或 `"#rrggbb"`；默认色省略
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fg: Option<String>,
    /// 背景色：同 `fg`；默认色省略
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dim: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inverse: bool,
}

/// 终端画面中的一行。`wrapped` 表示本行是上一行的软换行续行（供移动端重排拼接自然段）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalLine {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spans: Vec<TerminalSpan>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wrapped: bool,
}

/// 移动端流式终端的续传位置：代号 + 流序号。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalStreamCursor {
    pub epoch: u64,
    pub seq: u64,
}

/// 移动端可在终端视图下向活跃 AI pane 发送的应急特殊按键白名单。
/// 桌面端按目标终端当前 `TermMode`（如 `APP_CURSOR`）编码为对应字节写入 PTY。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TerminalKey {
    Escape,
    CtrlC,
    CtrlD,
    CtrlU,
    Tab,
    ShiftTab,
    Enter,
    Backspace,
    Space,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    KeyY,
    KeyN,
    KeyA,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
}

/// 移动端 `@` 文件补全返回的一条项目内相对路径（绝不携带文件内容）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileProjectFile {
    /// 相对项目根的 POSIX 风格路径（如 `src/main.rs`）
    pub path: String,
}

/// 移动端 `/` 技能补全返回的一条可用 Skill 摘要（绝不携带完整正文）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileSkillItem {
    /// 技能标识名（如 `commit` / `tdd`）
    pub name: String,
    /// 单行简述（截断上限由桌面端把关）
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// 来源标记：`"project"` | `"user"`
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
}

/// 桌面端握手被拒绝的原因(中转 → 桌面端)。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DesktopRejectReason {
    /// 协议版本不匹配:两端必须同版本升级
    VersionMismatch,
    /// 桌面端密钥缺失或与中转配置的不一致
    InvalidKey,
    /// 中转未配置 `MT_RELAY_DESKTOP_KEY`:fail-closed,拒绝一切桌面连接
    KeyNotConfigured,
    /// 桌面端标识不合法(超长或含非法字符)
    InvalidDesktopId,
    /// 中转活跃桌面端房间数已达上限
    RoomLimitReached,
}

/// 对话镜像中的一条消息。seq 在一次镜像绑定内从 0 连续递增,分页取数以此为锚。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorMessage {
    pub seq: u64,
    /// 来源:"desktop"(桌面输入)| "assistant"(AI 回复)| "mobile"(移动端指令)
    pub source: String,
    pub content: String,
    /// 会话记录中的 ISO 8601 时间戳,缺失时为空串
    pub timestamp: String,
    /// 消息种类:缺省 = 普通文本;"question" = agent 提问卡片(questions 随行);
    /// "questionAnswered" = 提问已作答标记(ref_seq 指向提问消息,content 为选中项);
    /// "tool" = agent 的一次工具调用(tool_name / tool_target 随行,source 恒为
    /// "assistant",content 是 `工具名 目标` 的纯文本兜底)。
    /// 这些字段都是向后兼容的可选扩展:旧桌面端不发,旧移动端只渲染 content 兜底文本。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// kind = "question" 时的结构化题目(一次提问可含多题,TUI 逐题推进)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<MirrorQuestionItem>,
    /// kind = "question" 时该次提问的稳定身份(tool_use id)。作答请求带回它对账:
    /// seq 在镜像换绑后会从 0 重排,单靠 seq 可能把旧卡片的作答记到新提问头上
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_id: Option<String>,
    /// kind = "questionAnswered" 时指向被作答的提问消息 seq
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_seq: Option<u64>,
    /// kind = "questionAnswered" 时逐题的选中项 label(结构化,label 含逗号也不歧义)。
    /// 为空 = 打断/旧版记录给不出选中项,移动端显示中性的「已处理」
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// kind = "tool" 时的工具名原文(Bash / Edit / shell / apply_patch …)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// kind = "tool" 时的一行目标摘要(文件路径 / 命令首行 / 搜索词…),可缺省
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_target: Option<String>,
    /// kind = "tool" 时的工具实时状态("running" | "waitingApproval" | "completed" | "failed" | "denied" | "interrupted")
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_status: Option<String>,
    /// kind = "approval" 时的结构化审批卡片载荷(工具权限审批或计划审批)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<MirrorApproval>,
    /// kind = "approvalResolved" 时的审批结果("allowed" | "allowedForSession" | "denied" | "cancelled" | "approved" | "keepPlanning")
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_outcome: Option<String>,
}

/// 审批请求附带的协议进阶放行建议(如 Claude setMode / Codex execpolicy)。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorApprovalSuggestion {
    pub label: String,
    /// 桌面端原样消费的序列化载荷
    pub payload_json: String,
}

/// GUI 会话挂起中的工具权限审批或计划审批卡片。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorApproval {
    /// 挂起交互的稳定唯一标识,回复审批时带回对账
    pub request_id: String,
    /// 审批种类: `"tool"`(工具权限审批)| `"plan"`(计划审批)
    pub approval_kind: String,
    /// 工具名(计划审批时为 `"Plan"`)
    pub tool_name: String,
    /// 审批标题 / 摘要
    pub title: String,
    /// 命令正文 / 文件差异预览 / 计划 Markdown 正文
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// 涉及的文件或目录路径
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// 驱动给出的拦截或审批原因
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// 协议建议的进阶放行策略列表
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<MirrorApprovalSuggestion>,
    /// 协议声明的可选决策白名单(空 = 默认全套按钮可用)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available_decisions: Vec<String>,
}

/// agent 提问的一道题。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorQuestionItem {
    pub question: String,
    /// 短标签(如「作答方式」),可为空
    #[serde(default)]
    pub header: String,
    pub options: Vec<MirrorQuestionOption>,
    /// 多选题:桌面端与中转均支持 `supports_question_batch` 时可在对话页勾选后统一提交,
    /// 否则回退到终端视图作答
    #[serde(default)]
    pub multi_select: bool,
    /// GUI 会话提问是否允许填写选项之外的自定义回答(无选项的纯填空题恒为 true)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_other: bool,
    /// 自定义手填框占位文案(缺省由前端使用本地化默认文案)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
}

/// agent 提问的一个选项。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorQuestionOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
}

/// 整组提问作答中的单道题答案(表单草稿统一提交)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionAnswerItem {
    /// 选中的选项下标列表:
    /// - 单选题:长度 1(选自定义兜底项时即尾项下标);
    /// - 多选题:1 个或多个选项下标(桌面端会去重升序后按序勾选;多选题没有兜底项)。
    #[serde(default)]
    pub option_indices: Vec<u32>,
    /// 选中会进文本输入态的自定义兜底项(Claude / agy「Other」、OMP「Other (type your own)」、
    /// Grok「Type your answer here」)时卡片内填写的自由文本,此时**必填**:桌面端打开输入态后
    /// 写入文本、再单独回车确认;没有(清洗后)非空文本的整组提交会被拒收。
    /// Codex 的「None of the above」选中即提交、没有输入态,是普通选项,对 Codex 不得携带。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_text: Option<String>,
}

/// 桌面端 → 中转
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum DesktopToRelay {
    /// 握手:桌面端连上 WebSocket 后必须发送的第一条消息。
    /// `desktop_key` 是部署方配置在中转上的共享密钥(v2 起必填,不匹配即拒)。
    /// `desktop_id` 标识单台中转上的某台桌面端(缺省 = 兼容旧桌面端,归入内置默认槽位)。
    /// `desktop_name` 为桌面端展示名(如主机名或自定义别名,供移动端区分多台电脑)。
    Hello {
        protocol_version: u32,
        desktop_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        desktop_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        desktop_name: Option<String>,
    },
    /// 请求签发一次性配对码(用于桌面端展示二维码)。旧配对码立即作废。
    RequestPairingCode,
    /// 重置配对:吊销移动端长期凭证与未用配对码,踢掉在线移动端。
    ResetPairing,
    /// 结构全量快照(连上中转后/收到快照请求时/启动器配置变化时发送)。
    /// 含全部项目(无活跃 pane 的 `panes` 为空)与可用 AI 启动器名单。
    SessionsSnapshot {
        projects: Vec<MobileProject>,
        #[serde(default)]
        launchers: Vec<MobileLauncher>,
        /// 桌面端是否支持「历史会话展示与继续对话」。旧桌面端不发 → 缺省 false,
        /// 新 PWA 据此隐藏历史入口,避免对旧桌面端发请求后空等。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        supports_history: bool,
        /// 桌面端是否支持「终端视图与应急按键」(旧桌面端 / 旧中转缺省 false)。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        supports_terminal_view: bool,
        /// 桌面端是否支持「@ 文件引用与 / 技能补全」(旧桌面端 / 旧中转缺省 false)。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        supports_input_assist: bool,
        /// 桌面端是否支持「输入框附件上传」(旧桌面端 / 旧中转缺省 false)。
        /// 旧中转转发快照时会丢掉这个字段,移动端看到 false 就不显示附件入口 ——
        /// 能力位天然与中转版本取「与」,不必升协议版本。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        supports_attachments: bool,
        /// 桌面端是否支持「提问卡片整组批量作答(含多选与自定义文本)」(旧桌面端 / 旧中转缺省 false)。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        supports_question_batch: bool,
        /// 本机探测到的可用 GUI 会话驱动名单(供手机端 `+` 直接发起 PC GUI 会话)。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        gui_drivers: Vec<MobileGuiDriver>,
        /// 桌面端是否支持「PC 原生 GUI 会话」(实时流式更新、审批卡片回复、停止回合与发起 GUI 会话)。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        supports_agent_sessions: bool,
        /// 桌面端是否支持「终端字节流 + 手机端本地模拟器」(旧桌面端 / 旧中转缺省 false)。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        supports_terminal_stream: bool,
    },
    /// 活跃 AI 会话结构增量:整项目 upsert + 项目移除。
    SessionsDelta {
        upserts: Vec<MobileProject>,
        removed_project_ids: Vec<String>,
    },
    /// 对话镜像初始快照(订阅成功/镜像绑定切换时发送,最近若干条)。
    MirrorSnapshot {
        pane_id: String,
        messages: Vec<MirrorMessage>,
        /// 是否还有更早的历史可分页加载
        has_more: bool,
    },
    /// 对话镜像增量:新出现的消息(桌面输入/AI 回复实时回流)。
    MirrorAppend {
        pane_id: String,
        messages: Vec<MirrorMessage>,
    },
    /// 对话镜像原地更新/追加:按 seq 覆盖已有条目或追加新条目(用于 GUI 会话流式输出与工具状态实时刷新)。
    MirrorUpsert {
        pane_id: String,
        messages: Vec<MirrorMessage>,
    },
    /// 分页历史响应:seq 早于请求锚点的一段消息。
    MirrorHistory {
        pane_id: String,
        messages: Vec<MirrorMessage>,
        has_more: bool,
    },
    /// 被订阅的 pane 已关闭/AI 会话已结束:移动端应提示并返回列表。
    PaneClosed { pane_id: String },
    /// 移动端指令回执:ok = 已写入 PTY(不承诺 AI 已接收,以镜像回流为准)。
    CommandReceipt {
        pane_id: String,
        command_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<CommandFailReason>,
    },
    /// 发起会话回执:ok = pane 已创建且启动命令已写入 PTY,**不**承诺 AI 已起来。
    /// 真正的成功信号是该 pane 出现在活跃会话快照里。
    /// 恢复历史会话(`ResumeAiSession`)复用同一回执通道。
    StartSessionReceipt {
        request_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pane_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<StartSessionFailReason>,
    },
    /// 项目的历史会话列表响应(按时间降序)。
    SessionHistory {
        request_id: String,
        project_id: String,
        ok: bool,
        #[serde(default)]
        sessions: Vec<MobileHistorySession>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<HistoryFailReason>,
    },
    /// 单条历史会话的正文响应(复用 MirrorMessage 结构,按 before_seq 分页)。
    SessionContent {
        request_id: String,
        project_id: String,
        session_id: String,
        ok: bool,
        #[serde(default)]
        messages: Vec<MirrorMessage>,
        #[serde(default)]
        has_more: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<HistoryFailReason>,
    },
    /// 活跃 AI pane 的终端屏幕快照（仅移动端切入终端视图并订阅后按需推送）。
    TerminalScreen {
        pane_id: String,
        cols: u16,
        rows: u16,
        cursor_row: u16,
        cursor_col: u16,
        cursor_visible: bool,
        alt_screen: bool,
        #[serde(default)]
        lines: Vec<TerminalLine>,
    },
    /// 流式终端全量快照（重置手机端模拟器）：`data` 为标准 base64 编码的 VT 重建字节，
    /// `seq` 为该快照对应的流位置，后续 `TerminalStreamData` 从这里接续。
    TerminalStreamReset {
        pane_id: String,
        epoch: u64,
        seq: u64,
        cols: u16,
        rows: u16,
        data: String,
    },
    /// 流式终端增量数据：`[seq, end_seq)` 为本段覆盖的流区间（剔除 OSC 52 后 `end_seq - seq`
    /// 可能大于 `data` 解码后的字节数）；`data` 为标准 base64 编码；`sync_release` 为真表示
    /// 手机端应用完本段字节后应强制释放未闭合的同步块。
    TerminalStreamData {
        pane_id: String,
        epoch: u64,
        seq: u64,
        end_seq: u64,
        data: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sync_release: bool,
    },
    /// 流式终端安静期屏幕摘要：供手机端校验本地模拟器是否与桌面端分叉（16 位小写十六进制）。
    TerminalStreamDigest {
        pane_id: String,
        epoch: u64,
        seq: u64,
        digest: String,
    },
    /// 项目内文件引用候选列表响应（仅相对路径，不含正文）。
    ProjectFiles {
        request_id: String,
        pane_id: String,
        ok: bool,
        #[serde(default)]
        files: Vec<MobileProjectFile>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<AssistFailReason>,
    },
    /// 当前 AI 会话可用技能列表响应（仅名称与简短描述，不含全文）。
    ProjectSkills {
        request_id: String,
        pane_id: String,
        ok: bool,
        /// 插入草稿时使用的前缀（Claude/Grok/pi/omp/agy 为 `"/"`，Codex 为 `"$"`）
        #[serde(default)]
        prefix: String,
        #[serde(default)]
        skills: Vec<MobileSkillItem>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<AssistFailReason>,
    },
    /// 附件上传进度确认:`UploadBegin` 的确认 `next_seq = 0`,第 n 块的确认 `next_seq = n + 1`。
    /// 移动端收到确认才发下一块(停等):中转与桌面端的出站队列都按帧数计,
    /// 连发会把桌面端那条连接的队列冲满而被断开。
    /// `ok = false` 时本次上传作废(桌面端已删掉半截文件),`next_seq` 无意义。
    UploadAck {
        upload_id: String,
        ok: bool,
        #[serde(default)]
        next_seq: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<UploadFailReason>,
    },
    /// 附件已就绪:字节收齐并落到目标位置(本机 / WSL 换算路径 / SSH 远端),
    /// 此后可在 `MobileCommand.attachments` 里引用。路径只留在桌面端,不下发。
    /// 失败时 `detail` 是可选的错误原文(如 SFTP 报错),只供展示。
    UploadResult {
        upload_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<UploadFailReason>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
}

/// 中转 → 桌面端
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum RelayToDesktop {
    /// 握手成功。
    HelloAck {
        protocol_version: u32,
        /// 中转是否支持同一实例接入多台桌面端(旧中转不发 → 缺省 false)。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        supports_multi_desktop: bool,
    },
    /// 握手拒绝(版本不匹配 / 密钥不对 / 中转未配置密钥);发送后中转立即关闭连接。
    /// 桌面端据 reason 分别给出"升级"与"配置密钥"的提示,两种都不再自动重连。
    /// 版本字段仅 `VersionMismatch` 时携带。
    HelloReject {
        reason: DesktopRejectReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_version: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actual_version: Option<u32>,
    },
    /// 响应 RequestPairingCode:新签发的一次性配对码。
    PairingCode { code: String },
    /// 配对状态变化:移动端兑换凭证成功(true)/凭证被吊销或重置(false)。
    /// 桌面端握手成功后也会立即收到一次当前状态。
    PairingUpdate { paired: bool },
    /// 移动端上线,请桌面端回发一份最新的 SessionsSnapshot(中转不缓存结构数据)。
    SessionsSnapshotRequest,
    /// 移动端订阅某 pane 的对话镜像(转发自移动端)。
    SubscribePane { pane_id: String },
    /// 移动端退订(显式退出镜像页/移动端断线时由中转代发)。
    UnsubscribePane { pane_id: String },
    /// 移动端请求更早的镜像历史(转发自移动端)。
    RequestMirrorHistory { pane_id: String, before_seq: u64 },
    /// 移动端指令(转发自移动端):到达即写入目标 pane 的 PTY,不排队。
    MobileCommand {
        pane_id: String,
        command_id: String,
        text: String,
        /// 随指令送达的附件(`UploadBegin.upload_id`,按显示顺序)。桌面端先逐个把附件
        /// 路径作为一次粘贴写进终端,再写正文与回车;空 = 普通指令。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<String>,
    },
    /// 移动端点选作答 agent 提问(转发自移动端):桌面端校验该提问仍挂起后
    /// 向 PTY 注入按键完成选择,回执复用 CommandReceipt。
    AnswerQuestion {
        pane_id: String,
        command_id: String,
        /// 提问卡片消息的镜像 seq
        seq: u64,
        /// 提问的稳定身份(卡片消息的 question_id):seq 换绑后会重排,靠它对账
        question_id: String,
        /// 题序(一次提问可含多题,只接受按顺序作答下一题)
        question_index: u32,
        /// 选项下标(0 起)
        option_index: u32,
    },
    /// 移动端整组作答 agent 提问(转发自移动端):一次提交全部题目的单选/多选/自定义文本,
    /// 桌面端校验仍挂起后按目标 CLI 的 TUI 规则分拍注入 PTY,回执复用 CommandReceipt。
    /// 答案不合规(题数不齐、下标越界、选了进输入态的兜底项却没填文本、对 Codex 带了
    /// 自定义文本,见 [`QuestionAnswerItem::custom_text`])时整组拒收,失败原因 QuestionNotPending。
    AnswerQuestionBatch {
        pane_id: String,
        command_id: String,
        /// 提问卡片消息的镜像 seq
        seq: u64,
        /// 提问的稳定身份(卡片消息的 question_id)
        question_id: String,
        /// 按题序排列的整组答案(长度须与提问的题目数一致)
        answers: Vec<QuestionAnswerItem>,
    },
    /// 移动端重命名会话(转发自移动端):改的是目标 pane 的自定义标题。
    RenamePane { pane_id: String, title: String },
    /// 移动端发起新 AI 会话(原样转发自移动端):按 `launcher_id` 引用桌面端配置的
    /// 具名启动器,命令文本从不经过移动端或中转。
    StartAiSession {
        request_id: String,
        project_id: String,
        launcher_id: String,
    },
    /// 移动端请求某项目的本机历史会话列表(转发自移动端)。
    RequestSessionHistory {
        request_id: String,
        project_id: String,
    },
    /// 移动端请求某条历史会话的只读正文(转发自移动端;before_seq 为 None 取最近一页)。
    RequestSessionContent {
        request_id: String,
        project_id: String,
        agent: String,
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before_seq: Option<u64>,
    },
    /// 移动端请求基于某条历史会话继续对话(转发自移动端)。
    /// 移动端只传会话标识,桌面端校验其归属该项目后由本地白名单模板生成 resume 命令,
    /// 命令文本不经过移动端或中转(与 ADR 0002 同一红线)。
    ResumeAiSession {
        request_id: String,
        project_id: String,
        agent: String,
        session_id: String,
    },
    /// 移动端切入终端视图：订阅指定活跃 AI pane 的终端屏幕快照流。
    SubscribeTerminal { pane_id: String },
    /// 移动端切入流式终端视图：订阅指定活跃 AI pane 的终端字节流（可选带续传游标）。
    SubscribeTerminalStream {
        pane_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume: Option<TerminalStreamCursor>,
    },
    /// 移动端流式终端确认：已应用至 `(epoch, seq)`，用于推进桌面端流控窗口。
    TerminalStreamAck {
        pane_id: String,
        epoch: u64,
        seq: u64,
    },
    /// 移动端退出终端视图或断线时由中转代发：退订终端快照流或字节流。
    UnsubscribeTerminal { pane_id: String },
    /// 移动端在终端视图下发送应急特殊按键（回执复用 CommandReceipt）。
    SendTerminalKey {
        pane_id: String,
        command_id: String,
        key: TerminalKey,
    },
    /// 移动端在 alt screen 下滑动转发滚动事件（负数向上，正数向下；回执复用 CommandReceipt）。
    TerminalScroll {
        pane_id: String,
        command_id: String,
        lines: i32,
    },
    /// 移动端输入框 `@` 补全：按查询词检索目标 pane 所属项目的文件相对路径。
    RequestProjectFiles {
        request_id: String,
        pane_id: String,
        #[serde(default)]
        query: String,
    },
    /// 移动端输入框 `/` 补全：列出目标 pane 所属项目与当前 agent 的可用技能。
    RequestProjectSkills { request_id: String, pane_id: String },
    /// 附件上传开始(转发自移动端):桌面端校验 pane 后回 `UploadAck { next_seq: 0 }`;
    /// `size = 0` 的空文件确认后直接落盘并回 `UploadResult`。
    UploadBegin {
        upload_id: String,
        pane_id: String,
        /// 移动端的原始文件名,只作展示与扩展名参考:落盘名由桌面端生成并清洗
        file_name: String,
        #[serde(default)]
        mime: String,
        size: u64,
    },
    /// 附件分块(转发自移动端):`seq` 从 0 连续递增,`data` 为原始字节的标准 base64。
    UploadChunk {
        upload_id: String,
        seq: u32,
        data: String,
    },
    /// 取消上传(转发自移动端):无回执。未随指令发出过的附件连文件一并删掉;
    /// 已发出过的只摘掉登记,文件留给 agent 继续读(由临时目录的 24h 清理收尾)。
    UploadCancel { upload_id: String },
    /// 移动端响应 GUI 会话的工具权限审批或计划审批(转发自移动端),回执复用 CommandReceipt。
    ReplyApproval {
        pane_id: String,
        command_id: String,
        request_id: String,
        action: ApprovalAction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suggestion_payload: Option<String>,
    },
    /// 移动端打断/停止正在执行的会话回合(转发自移动端),回执复用 CommandReceipt。
    InterruptSession { pane_id: String, command_id: String },
    /// 移动端在指定项目发起新的 PC 原生 GUI 会话(转发自移动端),回执复用 StartSessionReceipt。
    StartGuiSession {
        request_id: String,
        project_id: String,
        driver: String,
    },
}

/// 移动端 → 中转
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum MobileToRelay {
    /// 握手:二选一携带一次性配对码(扫码首连)或长期凭证(重连)。
    Hello {
        protocol_version: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pairing_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential: Option<String>,
    },
    /// 订阅某 pane 的对话镜像(进入镜像页)。
    SubscribePane { pane_id: String },
    /// 退订(返回列表)。
    UnsubscribePane { pane_id: String },
    /// 上拉加载更早的镜像历史。
    RequestMirrorHistory { pane_id: String, before_seq: u64 },
    /// 移动端指令:写穿目标 pane 的 PTY(等价桌面敲入同样内容并回车)。
    /// command_id 由移动端生成,用于回执关联。
    MobileCommand {
        pane_id: String,
        command_id: String,
        text: String,
        /// 随指令送达的已就绪附件(`UploadBegin.upload_id`,按显示顺序)。
        /// 有附件时 `text` 可以为空;任一附件不可用回执 `AttachmentNotReady`。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<String>,
    },
    /// 点选作答 agent 的提问:按镜像消息 seq + 提问身份(question_id)定位提问卡片,
    /// 按题序+选项下标选择。桌面端向 PTY 注入 ↓×option_index + 回车完成选择;
    /// 回执复用 CommandReceipt,提问已不挂起时失败原因为 QuestionNotPending。
    /// command_id 由移动端生成。
    AnswerQuestion {
        pane_id: String,
        command_id: String,
        seq: u64,
        question_id: String,
        question_index: u32,
        option_index: u32,
    },
    /// 整组作答 agent 的提问:用户在移动端草稿表单内完成全部题目(含单选、多选与自定义文本)后
    /// 一次性提交。桌面端校验提问仍挂起后分拍注入 PTY,回执复用 CommandReceipt。
    AnswerQuestionBatch {
        pane_id: String,
        command_id: String,
        seq: u64,
        question_id: String,
        answers: Vec<QuestionAnswerItem>,
    },
    /// 重命名会话:改目标 pane 的自定义标题(桌面端 tab 栏同步显示)。
    ///
    /// 无回执:改名成功与否由结构增量把新 title 推回来体现——那既是反馈也是真相,
    /// 再加一条回执只是把同一件事说两遍。空 title = 清除自定义名(回落 shell 名),
    /// 与桌面端右键重命名留空同义。
    RenamePane { pane_id: String, title: String },
    /// 发起新 AI 会话:在 `project_id` 项目里按 `launcher_id` 启动器新开一个 tab。
    /// request_id 由移动端生成,用于回执关联。
    StartAiSession {
        request_id: String,
        project_id: String,
        launcher_id: String,
    },
    /// 请求某项目的本机历史会话列表。
    RequestSessionHistory {
        request_id: String,
        project_id: String,
    },
    /// 请求某条历史会话的正文(before_seq 缺省取最近一页,带值取更早一页)。
    RequestSessionContent {
        request_id: String,
        project_id: String,
        agent: String,
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before_seq: Option<u64>,
    },
    /// 基于历史会话发起继续对话(回执复用 StartSessionReceipt)。
    ResumeAiSession {
        request_id: String,
        project_id: String,
        agent: String,
        session_id: String,
    },
    /// 切入终端视图：按需订阅活跃 AI pane 的实时终端屏幕快照。
    SubscribeTerminal { pane_id: String },
    /// 切入流式终端视图：按需订阅活跃 AI pane 的终端字节流（断线重连时可携带 `resume` 续传）。
    SubscribeTerminalStream {
        pane_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume: Option<TerminalStreamCursor>,
    },
    /// 流式终端确认：手机端已将字节流应用至 `(epoch, seq)`，通知桌面端推进发流窗口。
    TerminalStreamAck {
        pane_id: String,
        epoch: u64,
        seq: u64,
    },
    /// 退出终端视图：停止推送终端屏幕快照或字节流。
    UnsubscribeTerminal { pane_id: String },
    /// 发送应急特殊按键（Esc / Ctrl+C / 方向键 / Tab / Shift+Tab 等），回执复用 CommandReceipt。
    SendTerminalKey {
        pane_id: String,
        command_id: String,
        key: TerminalKey,
    },
    /// 在 alt screen 下转发滑动滚动（负数向上，正数向下），回执复用 CommandReceipt。
    TerminalScroll {
        pane_id: String,
        command_id: String,
        lines: i32,
    },
    /// 输入框 `@` 文件引用补全请求。
    RequestProjectFiles {
        request_id: String,
        pane_id: String,
        #[serde(default)]
        query: String,
    },
    /// 输入框 `/` 技能补全请求。
    RequestProjectSkills { request_id: String, pane_id: String },
    /// 附件上传开始:`upload_id` 由移动端生成,后续分块、取消与指令附件都用它引用。
    /// 桌面端离线时中转直接回 `UploadAck { ok: false, reason: DesktopOffline }`。
    UploadBegin {
        upload_id: String,
        pane_id: String,
        file_name: String,
        #[serde(default)]
        mime: String,
        size: u64,
    },
    /// 附件分块:原始字节 ≤ `UPLOAD_CHUNK_BYTES`,收到上一块的 `UploadAck` 才发下一块。
    UploadChunk {
        upload_id: String,
        seq: u32,
        data: String,
    },
    /// 取消上传(删除附件卡片时发送),无回执。
    UploadCancel { upload_id: String },
    /// 响应 GUI 会话的工具权限审批或计划审批(回执复用 CommandReceipt)。
    ReplyApproval {
        pane_id: String,
        command_id: String,
        request_id: String,
        action: ApprovalAction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suggestion_payload: Option<String>,
    },
    /// 停止/打断当前执行中的 AI 回合(回执复用 CommandReceipt)。
    InterruptSession { pane_id: String, command_id: String },
    /// 在指定项目新建一个 PC 原生 GUI AI 会话(回执复用 StartSessionReceipt)。
    StartGuiSession {
        request_id: String,
        project_id: String,
        driver: String,
    },
}

/// 中转 → 移动端
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum RelayToMobile {
    /// 握手成功。首次配对兑换时携带新签发的长期凭证,重连时为 None。
    HelloAck {
        protocol_version: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential: Option<String>,
        /// 当前连接绑定的桌面端标识(支持多桌面端的中转总是下发;旧中转缺省为 None)。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        desktop_id: Option<String>,
        /// 桌面端展示名(桌面端握手时上报;未上报时省略)。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        desktop_name: Option<String>,
    },
    /// 握手拒绝;发送后中转立即关闭连接。
    HelloReject { reason: MobileRejectReason },
    /// 已建立的连接被吊销(新设备配对顶替 / 桌面端重置配对),随后关闭连接。
    /// 移动端应清除本地凭证并提示重新扫码。
    Revoked,
    /// 桌面端在线状态(握手成功后立即推一次,此后变化或桌面端改名重连时推送)。
    Presence {
        desktop_online: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        desktop_name: Option<String>,
    },
    /// 结构全量快照(转发自桌面端):全部项目 + 可用 AI 启动器名单。
    SessionsSnapshot {
        projects: Vec<MobileProject>,
        #[serde(default)]
        launchers: Vec<MobileLauncher>,
        /// 桌面端是否支持「历史会话展示与继续对话」(旧桌面端缺省 false)。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        supports_history: bool,
        /// 桌面端是否支持「终端视图与应急按键」(旧桌面端 / 旧中转缺省 false)。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        supports_terminal_view: bool,
        /// 桌面端是否支持「@ 文件引用与 / 技能补全」(旧桌面端 / 旧中转缺省 false)。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        supports_input_assist: bool,
        /// 桌面端是否支持「输入框附件上传」(旧桌面端 / 旧中转缺省 false)。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        supports_attachments: bool,
        /// 桌面端是否支持「提问卡片整组批量作答(含多选与自定义文本)」(旧桌面端 / 旧中转缺省 false)。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        supports_question_batch: bool,
        /// 本机探测到的可用 GUI 会话驱动名单(旧桌面端 / 旧中转缺省为空)。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        gui_drivers: Vec<MobileGuiDriver>,
        /// 桌面端是否支持「PC 原生 GUI 会话」(旧桌面端 / 旧中转缺省 false)。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        supports_agent_sessions: bool,
        /// 桌面端是否支持「终端字节流 + 手机端本地模拟器」(旧桌面端 / 旧中转缺省 false)。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        supports_terminal_stream: bool,
    },
    /// 活跃 AI 会话结构增量(转发自桌面端)。
    SessionsDelta {
        upserts: Vec<MobileProject>,
        removed_project_ids: Vec<String>,
    },
    /// 对话镜像初始快照(转发自桌面端;仅已订阅 pane)。
    MirrorSnapshot {
        pane_id: String,
        messages: Vec<MirrorMessage>,
        has_more: bool,
    },
    /// 对话镜像增量(转发自桌面端;仅已订阅 pane)。
    MirrorAppend {
        pane_id: String,
        messages: Vec<MirrorMessage>,
    },
    /// 对话镜像原地更新/追加(转发自桌面端;仅已订阅 pane)。
    MirrorUpsert {
        pane_id: String,
        messages: Vec<MirrorMessage>,
    },
    /// 分页历史响应(转发自桌面端)。
    MirrorHistory {
        pane_id: String,
        messages: Vec<MirrorMessage>,
        has_more: bool,
    },
    /// 被订阅的 pane 已关闭/AI 会话结束(转发自桌面端)。
    PaneClosed { pane_id: String },
    /// 移动端指令回执:桌面端写入结果,或中转在桌面离线时的路由层拒绝。
    CommandReceipt {
        pane_id: String,
        command_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<CommandFailReason>,
    },
    /// 发起/恢复会话回执:桌面端的创建结果,或中转在桌面离线时的路由层拒绝。
    StartSessionReceipt {
        request_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pane_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<StartSessionFailReason>,
    },
    /// 项目的历史会话列表响应(转发自桌面端,或离线时中转路由层直接拒绝)。
    SessionHistory {
        request_id: String,
        project_id: String,
        ok: bool,
        #[serde(default)]
        sessions: Vec<MobileHistorySession>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<HistoryFailReason>,
    },
    /// 单条历史会话的正文响应(转发自桌面端,或离线时中转路由层直接拒绝)。
    SessionContent {
        request_id: String,
        project_id: String,
        session_id: String,
        ok: bool,
        #[serde(default)]
        messages: Vec<MirrorMessage>,
        #[serde(default)]
        has_more: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<HistoryFailReason>,
    },
    /// 活跃 AI pane 的实时终端屏幕快照（转发自桌面端，仅已订阅终端视图时路由）。
    TerminalScreen {
        pane_id: String,
        cols: u16,
        rows: u16,
        cursor_row: u16,
        cursor_col: u16,
        cursor_visible: bool,
        alt_screen: bool,
        #[serde(default)]
        lines: Vec<TerminalLine>,
    },
    /// 流式终端全量快照（转发自桌面端，仅已订阅终端视图时路由）。
    TerminalStreamReset {
        pane_id: String,
        epoch: u64,
        seq: u64,
        cols: u16,
        rows: u16,
        data: String,
    },
    /// 流式终端增量字节流（转发自桌面端，仅已订阅终端视图时路由）。
    TerminalStreamData {
        pane_id: String,
        epoch: u64,
        seq: u64,
        end_seq: u64,
        data: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sync_release: bool,
    },
    /// 流式终端安静期屏幕摘要（转发自桌面端，仅已订阅终端视图时路由）。
    TerminalStreamDigest {
        pane_id: String,
        epoch: u64,
        seq: u64,
        digest: String,
    },
    /// `@` 文件补全响应（转发自桌面端，或桌面离线时中转直接拒绝）。
    ProjectFiles {
        request_id: String,
        pane_id: String,
        ok: bool,
        #[serde(default)]
        files: Vec<MobileProjectFile>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<AssistFailReason>,
    },
    /// `/` 技能补全响应（转发自桌面端，或桌面离线时中转直接拒绝）。
    ProjectSkills {
        request_id: String,
        pane_id: String,
        ok: bool,
        #[serde(default)]
        prefix: String,
        #[serde(default)]
        skills: Vec<MobileSkillItem>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<AssistFailReason>,
    },
    /// 附件上传进度确认(转发自桌面端,或桌面离线时中转直接拒绝)。
    UploadAck {
        upload_id: String,
        ok: bool,
        #[serde(default)]
        next_seq: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<UploadFailReason>,
    },
    /// 附件已就绪 / 落盘失败(转发自桌面端)。
    UploadResult {
        upload_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<UploadFailReason>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
}

/// 移动端握手被拒绝的原因。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MobileRejectReason {
    /// 协议版本不匹配
    VersionMismatch,
    /// 配对码无效/已用/已过期
    InvalidPairingCode,
    /// 凭证无效或已被吊销
    InvalidCredential,
    /// 既无配对码也无凭证
    MissingAuth,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_version_is_v2() {
        // 两端严格相等校验:版本号是唯一的兼容性闸门,改动必须是有意的
        assert_eq!(PROTOCOL_VERSION, 2);
    }

    #[test]
    fn desktop_hello_camel_case_round_trip() {
        let msg = DesktopToRelay::Hello {
            protocol_version: PROTOCOL_VERSION,
            desktop_key: "s3cret".into(),
            desktop_id: None,
            desktop_name: None,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(
            json.contains(r#""type":"hello""#)
                && json.contains(r#""protocolVersion":2"#)
                && json.contains(r#""desktopKey":"s3cret""#)
                && !json.contains("desktopId")
                && !json.contains("desktopName"),
            "serde camelCase 对齐被破坏: {json}"
        );
        let parsed: DesktopToRelay = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, msg);

        // 带多桌面端标识与展示名
        let named = DesktopToRelay::Hello {
            protocol_version: PROTOCOL_VERSION,
            desktop_key: "s3cret".into(),
            desktop_id: Some("desk-a".into()),
            desktop_name: Some("家里 PC".into()),
        };
        let json = serde_json::to_string(&named).unwrap();
        assert!(
            json.contains(r#""desktopId":"desk-a""#) && json.contains(r#""desktopName":"家里 PC""#),
            "{json}"
        );
        assert_eq!(
            serde_json::from_str::<DesktopToRelay>(&json).unwrap(),
            named
        );

        // 旧桌面端载荷(缺 desktopId / desktopName)必须照常解析
        let legacy = r#"{"type":"hello","protocolVersion":2,"desktopKey":"s3cret"}"#;
        assert_eq!(serde_json::from_str::<DesktopToRelay>(legacy).unwrap(), msg);
    }

    #[test]
    fn hello_ack_round_trip() {
        let msg = RelayToDesktop::HelloAck {
            protocol_version: PROTOCOL_VERSION,
            supports_multi_desktop: false,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains(r#""type":"helloAck""#), "{json}");
        assert!(!json.contains("supportsMultiDesktop"), "{json}");
        let parsed: RelayToDesktop = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, msg);

        let multi = RelayToDesktop::HelloAck {
            protocol_version: PROTOCOL_VERSION,
            supports_multi_desktop: true,
        };
        let json = serde_json::to_string(&multi).unwrap();
        assert!(json.contains(r#""supportsMultiDesktop":true"#), "{json}");
        assert_eq!(
            serde_json::from_str::<RelayToDesktop>(&json).unwrap(),
            multi
        );
    }

    #[test]
    fn hello_reject_round_trip() {
        let msg = RelayToDesktop::HelloReject {
            reason: DesktopRejectReason::VersionMismatch,
            expected_version: Some(2),
            actual_version: Some(99),
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(
            json.contains(r#""reason":"versionMismatch""#)
                && json.contains(r#""expectedVersion":2"#)
                && json.contains(r#""actualVersion":99"#),
            "{json}"
        );
        let parsed: RelayToDesktop = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, msg);
    }

    #[test]
    fn hello_reject_key_reasons_omit_versions() {
        for reason in [
            DesktopRejectReason::InvalidKey,
            DesktopRejectReason::KeyNotConfigured,
            DesktopRejectReason::InvalidDesktopId,
            DesktopRejectReason::RoomLimitReached,
        ] {
            let msg = RelayToDesktop::HelloReject {
                reason,
                expected_version: None,
                actual_version: None,
            };
            let json = serde_json::to_string(&msg).unwrap();
            assert!(
                !json.contains("Version"),
                "非版本类拒绝不应携带版本字段: {json}"
            );
            assert_eq!(serde_json::from_str::<RelayToDesktop>(&json).unwrap(), msg);
        }
        // camelCase 枚举值口径(前端手写镜像按此匹配)
        assert_eq!(
            serde_json::to_string(&DesktopRejectReason::KeyNotConfigured).unwrap(),
            r#""keyNotConfigured""#
        );
        assert_eq!(
            serde_json::to_string(&DesktopRejectReason::InvalidDesktopId).unwrap(),
            r#""invalidDesktopId""#
        );
        assert_eq!(
            serde_json::to_string(&DesktopRejectReason::RoomLimitReached).unwrap(),
            r#""roomLimitReached""#
        );
    }

    #[test]
    fn unknown_message_type_is_error_not_panic() {
        let err = serde_json::from_str::<DesktopToRelay>(r#"{"type":"noSuchMessage"}"#);
        assert!(err.is_err());
    }

    #[test]
    fn mobile_hello_with_pairing_code_round_trip() {
        let msg = MobileToRelay::Hello {
            protocol_version: PROTOCOL_VERSION,
            pairing_code: Some("abc123".into()),
            credential: None,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(
            json.contains(r#""pairingCode":"abc123""#) && !json.contains("credential"),
            "{json}"
        );
        let parsed: MobileToRelay = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, msg);
    }

    #[test]
    fn mobile_hello_with_credential_round_trip() {
        let msg = MobileToRelay::Hello {
            protocol_version: PROTOCOL_VERSION,
            pairing_code: None,
            credential: Some("tok".into()),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let parsed: MobileToRelay = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, msg);
    }

    #[test]
    fn mobile_reject_reason_serializes_camel_case() {
        let msg = RelayToMobile::HelloReject {
            reason: MobileRejectReason::InvalidPairingCode,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains(r#""reason":"invalidPairingCode""#), "{json}");
        let parsed: RelayToMobile = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, msg);
    }

    #[test]
    fn pairing_messages_round_trip() {
        let code = RelayToDesktop::PairingCode {
            code: "deadbeef".into(),
        };
        let json = serde_json::to_string(&code).unwrap();
        assert!(json.contains(r#""type":"pairingCode""#), "{json}");
        assert_eq!(serde_json::from_str::<RelayToDesktop>(&json).unwrap(), code);

        let update = RelayToDesktop::PairingUpdate { paired: true };
        let json = serde_json::to_string(&update).unwrap();
        assert!(json.contains(r#""type":"pairingUpdate""#), "{json}");
        assert_eq!(serde_json::from_str::<RelayToDesktop>(&json).unwrap(), update);

        let req = DesktopToRelay::RequestPairingCode;
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"type":"requestPairingCode"}"#);

        let ack = RelayToMobile::HelloAck {
            protocol_version: PROTOCOL_VERSION,
            credential: Some("secret".into()),
            desktop_id: Some("desk-1".into()),
            desktop_name: Some("Office Mac".into()),
        };
        let json = serde_json::to_string(&ack).unwrap();
        assert!(
            json.contains(r#""desktopId":"desk-1""#)
                && json.contains(r#""desktopName":"Office Mac""#),
            "{json}"
        );
        assert_eq!(serde_json::from_str::<RelayToMobile>(&json).unwrap(), ack);

        // 旧中转的 helloAck(无 desktopId/desktopName)照常解析
        let legacy_ack = r#"{"type":"helloAck","protocolVersion":2,"credential":"secret"}"#;
        assert_eq!(
            serde_json::from_str::<RelayToMobile>(legacy_ack).unwrap(),
            RelayToMobile::HelloAck {
                protocol_version: PROTOCOL_VERSION,
                credential: Some("secret".into()),
                desktop_id: None,
                desktop_name: None,
            }
        );
    }

    fn sample_project() -> MobileProject {
        MobileProject {
            project_id: "p1".into(),
            name: "demo".into(),
            panes: vec![MobilePane {
                pane_id: "pane-1".into(),
                title: "claude".into(),
                status: "ai-working".into(),
                needs_attention: false,
                done_seq: 0,
                session_kind: None,
                driver: None,
            }],
            can_start_session: true,
            group_path: vec!["工作".into(), "后端".into()],
        }
    }

    #[test]
    fn sessions_snapshot_camel_case_round_trip() {
        let msg = DesktopToRelay::SessionsSnapshot {
            projects: vec![sample_project()],
            launchers: vec![MobileLauncher {
                id: "l1".into(),
                name: "Claude".into(),
            }],
            supports_history: true,
            supports_terminal_view: true,
            supports_input_assist: true,
            supports_attachments: true,
            supports_question_batch: true,
            gui_drivers: vec![MobileGuiDriver {
                id: "claude".into(),
                name: "Claude Code".into(),
            }],
            supports_agent_sessions: true,
            supports_terminal_stream: true,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains(r#""supportsAttachments":true"#), "{json}");
        assert!(json.contains(r#""supportsQuestionBatch":true"#), "{json}");
        assert!(json.contains(r#""supportsAgentSessions":true"#), "{json}");
        assert!(json.contains(r#""supportsTerminalStream":true"#), "{json}");
        assert!(
            json.contains(r#""guiDrivers":[{"id":"claude","name":"Claude Code"}]"#),
            "{json}"
        );
        assert!(
            json.contains(r#""projectId":"p1""#)
                && json.contains(r#""paneId":"pane-1""#)
                && json.contains(r#""status":"ai-working""#)
                && json.contains(r#""canStartSession":true"#)
                && json.contains(r#""groupPath":["工作","后端"]"#)
                && json.contains(r#""launchers":[{"id":"l1","name":"Claude"}]"#)
                && json.contains(r#""supportsHistory":true"#)
                && json.contains(r#""supportsTerminalView":true"#)
                && json.contains(r#""supportsInputAssist":true"#),
            "serde camelCase 对齐被破坏: {json}"
        );
        // 启动器只下发 id 与展示名:命令/shell 绝不出现在 wire 上
        assert!(!json.contains("command") && !json.contains("shell"), "{json}");
        assert_eq!(serde_json::from_str::<DesktopToRelay>(&json).unwrap(), msg);
    }

    #[test]
    fn snapshot_carries_project_without_panes() {
        // v2:没有活跃 AI 会话的项目也进快照(panes 空数组),供发起弹层选目标
        let empty = MobileProject {
            project_id: "p2".into(),
            name: "idle-proj".into(),
            panes: vec![],
            can_start_session: false,
            group_path: vec![],
        };
        let msg = RelayToMobile::SessionsSnapshot {
            projects: vec![empty.clone()],
            launchers: vec![],
            supports_history: false,
            supports_terminal_view: false,
            supports_input_assist: false,
            supports_attachments: false,
            supports_question_batch: false,
            gui_drivers: vec![],
            supports_agent_sessions: false,
            supports_terminal_stream: false,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains(r#""panes":[]"#) && json.contains(r#""canStartSession":false"#), "{json}");
        // 顶层项目不占 wire:空 groupPath 与 false 能力位整个字段省略
        assert!(!json.contains("groupPath"), "{json}");
        assert!(!json.contains("supportsHistory"), "{json}");
        assert!(!json.contains("supportsTerminalView"), "{json}");
        assert!(!json.contains("supportsInputAssist"), "{json}");
        assert!(!json.contains("supportsAttachments"), "{json}");
        assert!(!json.contains("supportsQuestionBatch"), "{json}");
        assert!(!json.contains("guiDrivers"), "{json}");
        assert!(!json.contains("supportsAgentSessions"), "{json}");
        assert!(!json.contains("supportsTerminalStream"), "{json}");
        assert_eq!(serde_json::from_str::<RelayToMobile>(&json).unwrap(), msg);

        // 旧桌面端发来的不带新能力位的快照按 false 解析
        let legacy = r#"{"type":"sessionsSnapshot","projects":[],"launchers":[]}"#;
        assert_eq!(
            serde_json::from_str::<DesktopToRelay>(legacy).unwrap(),
            DesktopToRelay::SessionsSnapshot {
                projects: vec![],
                launchers: vec![],
                supports_history: false,
                supports_terminal_view: false,
                supports_input_assist: false,
                supports_attachments: false,
                supports_question_batch: false,
                gui_drivers: vec![],
                supports_agent_sessions: false,
                supports_terminal_stream: false,
            }
        );
    }

    #[test]
    fn project_without_group_path_field_parses_as_flat() {
        // 旧桌面端 / 旧中转发来的载荷不含 groupPath:必须解析成空链(平铺),不是报错
        let json = r#"{"projectId":"p3","name":"legacy","panes":[],"canStartSession":true}"#;
        let parsed: MobileProject = serde_json::from_str(json).unwrap();
        assert!(parsed.group_path.is_empty());
    }

    #[test]
    fn start_ai_session_and_receipt_round_trip() {
        let req = MobileToRelay::StartAiSession {
            request_id: "req-1".into(),
            project_id: "p1".into(),
            launcher_id: "l1".into(),
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(
            json.contains(r#""type":"startAiSession""#)
                && json.contains(r#""requestId":"req-1""#)
                && json.contains(r#""launcherId":"l1""#),
            "{json}"
        );
        assert_eq!(serde_json::from_str::<MobileToRelay>(&json).unwrap(), req);

        let fwd = RelayToDesktop::StartAiSession {
            request_id: "req-1".into(),
            project_id: "p1".into(),
            launcher_id: "l1".into(),
        };
        let json = serde_json::to_string(&fwd).unwrap();
        assert_eq!(serde_json::from_str::<RelayToDesktop>(&json).unwrap(), fwd);

        // 成功回执携带 paneId、不携带 reason
        let ok = DesktopToRelay::StartSessionReceipt {
            request_id: "req-1".into(),
            ok: true,
            pane_id: Some("pane-9".into()),
            reason: None,
        };
        let json = serde_json::to_string(&ok).unwrap();
        assert!(json.contains(r#""paneId":"pane-9""#) && !json.contains("reason"), "{json}");
        assert_eq!(serde_json::from_str::<DesktopToRelay>(&json).unwrap(), ok);

        // 失败回执携带 reason、不携带 paneId
        let fail = RelayToMobile::StartSessionReceipt {
            request_id: "req-2".into(),
            ok: false,
            pane_id: None,
            reason: Some(StartSessionFailReason::LauncherNotFound),
        };
        let json = serde_json::to_string(&fail).unwrap();
        assert!(
            json.contains(r#""reason":"launcherNotFound""#) && !json.contains("paneId"),
            "{json}"
        );
        assert_eq!(serde_json::from_str::<RelayToMobile>(&json).unwrap(), fail);
    }

    #[test]
    fn start_session_fail_reasons_serialize_camel_case() {
        let cases = [
            (StartSessionFailReason::DesktopOffline, r#""desktopOffline""#),
            (StartSessionFailReason::ProjectNotFound, r#""projectNotFound""#),
            (StartSessionFailReason::LauncherNotFound, r#""launcherNotFound""#),
            (StartSessionFailReason::NotSupported, r#""notSupported""#),
            (StartSessionFailReason::SpawnFailed, r#""spawnFailed""#),
            (
                StartSessionFailReason::SessionNotFound,
                r#""sessionNotFound""#,
            ),
            (
                StartSessionFailReason::ResumeUnsupported,
                r#""resumeUnsupported""#,
            ),
        ];
        for (reason, expected) in cases {
            assert_eq!(serde_json::to_string(&reason).unwrap(), expected);
        }
    }

    #[test]
    fn history_and_resume_messages_round_trip() {
        let req_list = MobileToRelay::RequestSessionHistory {
            request_id: "h-1".into(),
            project_id: "p1".into(),
        };
        let json = serde_json::to_string(&req_list).unwrap();
        assert!(
            json.contains(r#""type":"requestSessionHistory""#)
                && json.contains(r#""requestId":"h-1""#)
                && json.contains(r#""projectId":"p1""#),
            "{json}"
        );
        assert_eq!(
            serde_json::from_str::<MobileToRelay>(&json).unwrap(),
            req_list
        );

        let res_list = DesktopToRelay::SessionHistory {
            request_id: "h-1".into(),
            project_id: "p1".into(),
            ok: true,
            sessions: vec![MobileHistorySession {
                session_id: "sess-1".into(),
                agent: "claude".into(),
                agent_label: "Claude Code".into(),
                title: "重构登录".into(),
                timestamp: "2026-11-21T08:00:00Z".into(),
                can_resume: true,
                live_pane_id: Some("pane-2".into()),
            }],
            reason: None,
        };
        let json = serde_json::to_string(&res_list).unwrap();
        assert!(
            json.contains(r#""type":"sessionHistory""#)
                && json.contains(r#""sessionId":"sess-1""#)
                && json.contains(r#""agentLabel":"Claude Code""#)
                && json.contains(r#""canResume":true"#)
                && json.contains(r#""livePaneId":"pane-2""#)
                && !json.contains("reason"),
            "{json}"
        );
        assert_eq!(
            serde_json::from_str::<DesktopToRelay>(&json).unwrap(),
            res_list
        );

        let req_content = MobileToRelay::RequestSessionContent {
            request_id: "c-1".into(),
            project_id: "p1".into(),
            agent: "codex".into(),
            session_id: "sess-2".into(),
            before_seq: Some(50),
        };
        let json = serde_json::to_string(&req_content).unwrap();
        assert!(
            json.contains(r#""type":"requestSessionContent""#)
                && json.contains(r#""beforeSeq":50"#),
            "{json}"
        );
        assert_eq!(
            serde_json::from_str::<MobileToRelay>(&json).unwrap(),
            req_content
        );

        let req_content_head = RelayToDesktop::RequestSessionContent {
            request_id: "c-2".into(),
            project_id: "p1".into(),
            agent: "codex".into(),
            session_id: "sess-2".into(),
            before_seq: None,
        };
        let json = serde_json::to_string(&req_content_head).unwrap();
        assert!(!json.contains("beforeSeq"), "{json}");
        assert_eq!(
            serde_json::from_str::<RelayToDesktop>(&json).unwrap(),
            req_content_head
        );

        let res_content = RelayToMobile::SessionContent {
            request_id: "c-1".into(),
            project_id: "p1".into(),
            session_id: "sess-2".into(),
            ok: false,
            messages: vec![],
            has_more: false,
            reason: Some(HistoryFailReason::SessionNotFound),
        };
        let json = serde_json::to_string(&res_content).unwrap();
        assert!(
            json.contains(r#""type":"sessionContent""#)
                && json.contains(r#""reason":"sessionNotFound""#),
            "{json}"
        );
        assert_eq!(
            serde_json::from_str::<RelayToMobile>(&json).unwrap(),
            res_content
        );

        let resume = MobileToRelay::ResumeAiSession {
            request_id: "r-1".into(),
            project_id: "p1".into(),
            agent: "claude".into(),
            session_id: "sess-1".into(),
        };
        let json = serde_json::to_string(&resume).unwrap();
        assert!(
            json.contains(r#""type":"resumeAiSession""#)
                && json.contains(r#""sessionId":"sess-1""#)
                && !json.contains("command"),
            "{json}"
        );
        assert_eq!(
            serde_json::from_str::<MobileToRelay>(&json).unwrap(),
            resume
        );

        for (reason, expected) in [
            (HistoryFailReason::DesktopOffline, r#""desktopOffline""#),
            (HistoryFailReason::ProjectNotFound, r#""projectNotFound""#),
            (HistoryFailReason::NotSupported, r#""notSupported""#),
            (HistoryFailReason::SessionNotFound, r#""sessionNotFound""#),
            (HistoryFailReason::UnsupportedAgent, r#""unsupportedAgent""#),
            (HistoryFailReason::ReadFailed, r#""readFailed""#),
        ] {
            assert_eq!(serde_json::to_string(&reason).unwrap(), expected);
        }
    }

    #[test]
    fn sessions_delta_and_presence_round_trip() {
        // 增量不带 launchers:启动器变化走重发全量快照(不为它单开增量消息)
        let delta = RelayToMobile::SessionsDelta {
            upserts: vec![sample_project()],
            removed_project_ids: vec!["p9".into()],
        };
        let json = serde_json::to_string(&delta).unwrap();
        assert!(json.contains(r#""removedProjectIds":["p9"]"#), "{json}");
        assert_eq!(serde_json::from_str::<RelayToMobile>(&json).unwrap(), delta);

        let presence = RelayToMobile::Presence {
            desktop_online: true,
            desktop_name: Some("Home PC".into()),
        };
        let json = serde_json::to_string(&presence).unwrap();
        assert!(
            json.contains(r#""desktopOnline":true"#) && json.contains(r#""desktopName":"Home PC""#),
            "{json}"
        );
        assert_eq!(
            serde_json::from_str::<RelayToMobile>(&json).unwrap(),
            presence
        );
        let legacy_presence = r#"{"type":"presence","desktopOnline":false}"#;
        assert_eq!(
            serde_json::from_str::<RelayToMobile>(legacy_presence).unwrap(),
            RelayToMobile::Presence {
                desktop_online: false,
                desktop_name: None,
            }
        );

        let req = RelayToDesktop::SessionsSnapshotRequest;
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"type":"sessionsSnapshotRequest"}"#);
    }

    #[test]
    fn mirror_messages_camel_case_round_trip() {
        let snapshot = DesktopToRelay::MirrorSnapshot {
            pane_id: "pane-1".into(),
            messages: vec![MirrorMessage {
                seq: 42,
                source: "desktop".into(),
                content: "hello".into(),
                timestamp: "2026-07-24T12:00:00Z".into(),
                ..Default::default()
            }],
            has_more: true,
        };
        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(
            json.contains(r#""paneId":"pane-1""#)
                && json.contains(r#""hasMore":true"#)
                && json.contains(r#""seq":42"#),
            "serde camelCase 对齐被破坏: {json}"
        );
        assert_eq!(
            serde_json::from_str::<DesktopToRelay>(&json).unwrap(),
            snapshot
        );

        let sub = MobileToRelay::SubscribePane {
            pane_id: "pane-1".into(),
        };
        let json = serde_json::to_string(&sub).unwrap();
        assert_eq!(json, r#"{"type":"subscribePane","paneId":"pane-1"}"#);

        let req = MobileToRelay::RequestMirrorHistory {
            pane_id: "pane-1".into(),
            before_seq: 70,
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(json.contains(r#""beforeSeq":70"#), "{json}");
        assert_eq!(serde_json::from_str::<MobileToRelay>(&json).unwrap(), req);

        let closed = RelayToMobile::PaneClosed {
            pane_id: "pane-1".into(),
        };
        let json = serde_json::to_string(&closed).unwrap();
        assert_eq!(serde_json::from_str::<RelayToMobile>(&json).unwrap(), closed);
    }

    #[test]
    fn rename_pane_round_trip() {
        let req = MobileToRelay::RenamePane {
            pane_id: "pane-1".into(),
            title: "重构登录".into(),
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(
            json.contains(r#""type":"renamePane""#) && json.contains(r#""paneId":"pane-1""#),
            "{json}"
        );
        assert_eq!(serde_json::from_str::<MobileToRelay>(&json).unwrap(), req);

        // 转发到桌面端的那一跳字段同名;空 title 合法(= 清除自定义名)
        let fwd = RelayToDesktop::RenamePane {
            pane_id: "pane-1".into(),
            title: String::new(),
        };
        let json = serde_json::to_string(&fwd).unwrap();
        assert!(json.contains(r#""type":"renamePane""#), "{json}");
        assert_eq!(serde_json::from_str::<RelayToDesktop>(&json).unwrap(), fwd);
    }

    #[test]
    fn mobile_command_and_receipt_round_trip() {
        let cmd = MobileToRelay::MobileCommand {
            pane_id: "pane-1".into(),
            command_id: "cmd-1".into(),
            text: "继续".into(),
            attachments: vec![],
        };
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(
            json.contains(r#""type":"mobileCommand""#) && json.contains(r#""commandId":"cmd-1""#),
            "{json}"
        );
        // 不带附件的指令与旧形状逐字一致:空 attachments 不上 wire
        assert!(!json.contains("attachments"), "{json}");
        assert_eq!(serde_json::from_str::<MobileToRelay>(&json).unwrap(), cmd);

        let ok = RelayToMobile::CommandReceipt {
            pane_id: "pane-1".into(),
            command_id: "cmd-1".into(),
            ok: true,
            reason: None,
        };
        let json = serde_json::to_string(&ok).unwrap();
        assert!(!json.contains("reason"), "成功回执不应携带 reason: {json}");
        assert_eq!(serde_json::from_str::<RelayToMobile>(&json).unwrap(), ok);

        let fail = RelayToMobile::CommandReceipt {
            pane_id: "pane-1".into(),
            command_id: "cmd-2".into(),
            ok: false,
            reason: Some(CommandFailReason::DesktopOffline),
        };
        let json = serde_json::to_string(&fail).unwrap();
        assert!(json.contains(r#""reason":"desktopOffline""#), "{json}");
        assert_eq!(serde_json::from_str::<RelayToMobile>(&json).unwrap(), fail);
    }

    /// 点选作答:移动端与桌面端两个方向的变体都要 camelCase 对齐并可往返。
    #[test]
    fn answer_question_round_trip() {
        let mobile = MobileToRelay::AnswerQuestion {
            pane_id: "pane-1".into(),
            command_id: "cmd-9".into(),
            seq: 7,
            question_id: "toolu_q1".into(),
            question_index: 0,
            option_index: 2,
        };
        let json = serde_json::to_string(&mobile).unwrap();
        assert!(
            json.contains(r#""type":"answerQuestion""#)
                && json.contains(r#""seq":7"#)
                && json.contains(r#""questionId":"toolu_q1""#)
                && json.contains(r#""questionIndex":0"#)
                && json.contains(r#""optionIndex":2"#),
            "{json}"
        );
        assert_eq!(serde_json::from_str::<MobileToRelay>(&json).unwrap(), mobile);

        let desktop = RelayToDesktop::AnswerQuestion {
            pane_id: "pane-1".into(),
            command_id: "cmd-9".into(),
            seq: 7,
            question_id: "toolu_q1".into(),
            question_index: 0,
            option_index: 2,
        };
        let json = serde_json::to_string(&desktop).unwrap();
        assert_eq!(serde_json::from_str::<RelayToDesktop>(&json).unwrap(), desktop);

        // 新失败原因可往返
        let reason: CommandFailReason =
            serde_json::from_str(r#""questionNotPending""#).unwrap();
        assert_eq!(reason, CommandFailReason::QuestionNotPending);
    }

    /// 整组提问批量作答(单选 + 多选 + 自定义文本):双向变体 camelCase 对齐并可往返。
    #[test]
    fn answer_question_batch_round_trip() {
        let answers = vec![
            QuestionAnswerItem {
                option_indices: vec![2],
                custom_text: Some("自定义方案".into()),
            },
            QuestionAnswerItem {
                option_indices: vec![0, 2],
                custom_text: None,
            },
        ];
        let mobile = MobileToRelay::AnswerQuestionBatch {
            pane_id: "pane-1".into(),
            command_id: "cmd-10".into(),
            seq: 9,
            question_id: "agy:5:0".into(),
            answers: answers.clone(),
        };
        let json = serde_json::to_string(&mobile).unwrap();
        assert!(
            json.contains(r#""type":"answerQuestionBatch""#)
                && json.contains(r#""questionId":"agy:5:0""#)
                && json.contains(r#""optionIndices":[2]"#)
                && json.contains(r#""customText":"自定义方案""#)
                && json.contains(r#""optionIndices":[0,2]"#),
            "{json}"
        );
        // None 的 customText 不占 wire
        assert_eq!(json.matches("customText").count(), 1, "{json}");
        assert_eq!(
            serde_json::from_str::<MobileToRelay>(&json).unwrap(),
            mobile
        );

        let desktop = RelayToDesktop::AnswerQuestionBatch {
            pane_id: "pane-1".into(),
            command_id: "cmd-10".into(),
            seq: 9,
            question_id: "agy:5:0".into(),
            answers,
        };
        let json = serde_json::to_string(&desktop).unwrap();
        assert_eq!(
            serde_json::from_str::<RelayToDesktop>(&json).unwrap(),
            desktop
        );
    }

    /// 镜像消息的提问扩展:新字段 camelCase 往返;普通文本消息不携带新字段;
    /// 旧桌面端发来的无新字段 JSON 必须照常解析(向后兼容红线)。
    #[test]
    fn mirror_message_question_fields_round_trip_and_stay_optional() {
        let card = MirrorMessage {
            seq: 3,
            source: "assistant".into(),
            content: "[方案] 选哪个?".into(),
            timestamp: "2026-09-01T03:30:00Z".into(),
            kind: Some("question".into()),
            questions: vec![MirrorQuestionItem {
                question: "选哪个?".into(),
                header: "方案".into(),
                options: vec![MirrorQuestionOption {
                    label: "方案A".into(),
                    description: "稳".into(),
                }],
                multi_select: false,
                allow_other: false,
                placeholder: None,
            }],
            question_id: Some("toolu_q1".into()),
            ref_seq: None,
            labels: Vec::new(),
            tool_name: None,
            tool_target: None,
            tool_status: None,
            approval: None,
            approval_outcome: None,
        };
        let json = serde_json::to_string(&card).unwrap();
        assert!(
            json.contains(r#""kind":"question""#)
                && json.contains(r#""multiSelect":false"#)
                && json.contains(r#""questions":["#)
                && json.contains(r#""questionId":"toolu_q1""#)
                && !json.contains("refSeq")
                && !json.contains("labels"),
            "{json}"
        );
        assert_eq!(serde_json::from_str::<MirrorMessage>(&json).unwrap(), card);

        let plain = MirrorMessage {
            seq: 0,
            source: "desktop".into(),
            content: "hi".into(),
            timestamp: String::new(),
            ..Default::default()
        };
        let json = serde_json::to_string(&plain).unwrap();
        assert!(
            !json.contains("kind") && !json.contains("questions") && !json.contains("refSeq"),
            "普通消息不应携带提问字段: {json}"
        );

        // 旧桌面端的载荷(没有新字段)
        let legacy = r#"{"seq":1,"source":"assistant","content":"done","timestamp":""}"#;
        let msg: MirrorMessage = serde_json::from_str(legacy).unwrap();
        assert_eq!(msg.kind, None);
        assert!(msg.questions.is_empty());
        assert_eq!(msg.question_id, None);
        assert_eq!(msg.ref_seq, None);
        assert!(msg.labels.is_empty());
    }

    /// 镜像消息的工具活动扩展:toolName / toolTarget camelCase 往返;None 不上 wire;
    /// 旧桌面端 / 旧中转发来的不带这两个字段的 JSON 照常解析成 None。
    #[test]
    fn mirror_message_tool_fields_round_trip_and_stay_optional() {
        let tool = MirrorMessage {
            seq: 5,
            source: "assistant".into(),
            content: "Edit src/main.rs".into(),
            timestamp: "2026-10-11T08:00:00Z".into(),
            kind: Some("tool".into()),
            tool_name: Some("Edit".into()),
            tool_target: Some("src/main.rs".into()),
            ..Default::default()
        };
        let json = serde_json::to_string(&tool).unwrap();
        assert!(
            json.contains(r#""kind":"tool""#)
                && json.contains(r#""toolName":"Edit""#)
                && json.contains(r#""toolTarget":"src/main.rs""#)
                && !json.contains("tool_name")
                && !json.contains("questions"),
            "{json}"
        );
        assert_eq!(serde_json::from_str::<MirrorMessage>(&json).unwrap(), tool);

        // 目标缺省(TodoWrite 之类):toolTarget 整个字段省略,toolName 照发
        let bare = MirrorMessage {
            tool_target: None,
            content: "TodoWrite".into(),
            tool_name: Some("TodoWrite".into()),
            ..tool.clone()
        };
        let json = serde_json::to_string(&bare).unwrap();
        assert!(
            json.contains(r#""toolName":"TodoWrite""#) && !json.contains("toolTarget"),
            "{json}"
        );
        assert_eq!(serde_json::from_str::<MirrorMessage>(&json).unwrap(), bare);

        // 普通文本消息两个字段都不上 wire
        let plain = MirrorMessage {
            seq: 0,
            source: "desktop".into(),
            content: "hi".into(),
            timestamp: String::new(),
            ..Default::default()
        };
        let json = serde_json::to_string(&plain).unwrap();
        assert!(
            !json.contains("toolName") && !json.contains("toolTarget"),
            "{json}"
        );

        // 旧载荷(没有这两个字段,含旧版提问卡片)必须照常解析
        let legacy = r#"{"seq":2,"source":"assistant","content":"done","timestamp":"","kind":"question","questionId":"toolu_q1"}"#;
        let msg: MirrorMessage = serde_json::from_str(legacy).unwrap();
        assert_eq!(msg.kind.as_deref(), Some("question"));
        assert_eq!(msg.tool_name, None);
        assert_eq!(msg.tool_target, None);
    }

    /// pane 黄灯字段:false 不上 wire(省流量),旧载荷缺字段按 false 解析。
    #[test]
    fn mobile_pane_needs_attention_is_backward_compatible() {
        let calm = MobilePane {
            pane_id: "p1".into(),
            title: "claude".into(),
            status: "ai-working".into(),
            needs_attention: false,
            done_seq: 0,
            session_kind: None,
            driver: None,
        };
        let json = serde_json::to_string(&calm).unwrap();
        assert!(!json.contains("needsAttention"), "{json}");

        let hot = MobilePane {
            needs_attention: true,
            ..calm.clone()
        };
        let json = serde_json::to_string(&hot).unwrap();
        assert!(json.contains(r#""needsAttention":true"#), "{json}");
        assert_eq!(serde_json::from_str::<MobilePane>(&json).unwrap(), hot);

        let legacy = r#"{"paneId":"p1","title":"claude","status":"ai-idle"}"#;
        let pane: MobilePane = serde_json::from_str(legacy).unwrap();
        assert!(!pane.needs_attention);
    }

    /// 完成计数:0 不上 wire,旧载荷缺字段按 0 解析;非 0 以 camelCase `doneSeq` 往返。
    #[test]
    fn mobile_pane_done_seq_is_backward_compatible() {
        let fresh = MobilePane {
            pane_id: "p1".into(),
            title: "claude".into(),
            status: "ai-idle".into(),
            needs_attention: false,
            done_seq: 0,
            session_kind: None,
            driver: None,
        };
        let json = serde_json::to_string(&fresh).unwrap();
        assert!(!json.contains("doneSeq"), "{json}");

        let done = MobilePane {
            done_seq: 3,
            ..fresh.clone()
        };
        let json = serde_json::to_string(&done).unwrap();
        assert!(json.contains(r#""doneSeq":3"#), "{json}");
        assert_eq!(serde_json::from_str::<MobilePane>(&json).unwrap(), done);

        let legacy = r#"{"paneId":"p1","title":"claude","status":"ai-idle","needsAttention":true}"#;
        let pane: MobilePane = serde_json::from_str(legacy).unwrap();
        assert_eq!(pane.done_seq, 0);
        assert_eq!(pane.session_kind, None);
        assert_eq!(pane.driver, None);
    }

    #[test]
    fn agent_session_messages_and_approval_round_trip() {
        let pane = MobilePane {
            pane_id: "agent:abc".into(),
            title: "Claude Code".into(),
            status: "ai-idle".into(),
            needs_attention: true,
            done_seq: 1,
            session_kind: Some("agent".into()),
            driver: Some("claude".into()),
        };
        let pjson = serde_json::to_string(&pane).unwrap();
        assert!(pjson.contains(r#""sessionKind":"agent""#), "{pjson}");
        assert!(pjson.contains(r#""driver":"claude""#), "{pjson}");
        assert_eq!(serde_json::from_str::<MobilePane>(&pjson).unwrap(), pane);

        let upsert = DesktopToRelay::MirrorUpsert {
            pane_id: "agent:abc".into(),
            messages: vec![MirrorMessage {
                seq: 7,
                source: "assistant".into(),
                content: "Approve Bash".into(),
                timestamp: "2026-12-11T05:00:00Z".into(),
                kind: Some("approval".into()),
                approval: Some(MirrorApproval {
                    request_id: "req-42".into(),
                    approval_kind: "tool".into(),
                    tool_name: "Bash".into(),
                    title: "Run cargo test".into(),
                    detail: "cargo test --workspace".into(),
                    path: Some("/repo".into()),
                    reason: Some("Shell command".into()),
                    suggestions: vec![MirrorApprovalSuggestion {
                        label: "Allow Bash".into(),
                        payload_json: r#"{"type":"setMode"}"#.into(),
                    }],
                    available_decisions: vec!["allowOnce".into(), "deny".into()],
                }),
                ..Default::default()
            }],
        };
        let ujson = serde_json::to_string(&upsert).unwrap();
        assert!(ujson.contains(r#""type":"mirrorUpsert""#), "{ujson}");
        assert!(ujson.contains(r#""approvalKind":"tool""#), "{ujson}");
        assert_eq!(
            serde_json::from_str::<DesktopToRelay>(&ujson).unwrap(),
            upsert
        );

        let reply = MobileToRelay::ReplyApproval {
            pane_id: "agent:abc".into(),
            command_id: "c1".into(),
            request_id: "req-42".into(),
            action: ApprovalAction::AllowWithSuggestion,
            reason: None,
            suggestion_payload: Some(r#"{"type":"setMode"}"#.into()),
        };
        let rjson = serde_json::to_string(&reply).unwrap();
        assert!(rjson.contains(r#""type":"replyApproval""#), "{rjson}");
        assert!(
            rjson.contains(r#""action":"allowWithSuggestion""#),
            "{rjson}"
        );
        assert!(!rjson.contains("reason"), "{rjson}");
        assert_eq!(
            serde_json::from_str::<MobileToRelay>(&rjson).unwrap(),
            reply
        );

        let interrupt = MobileToRelay::InterruptSession {
            pane_id: "agent:abc".into(),
            command_id: "c2".into(),
        };
        assert_eq!(
            serde_json::to_string(&interrupt).unwrap(),
            r#"{"type":"interruptSession","paneId":"agent:abc","commandId":"c2"}"#
        );

        let start_gui = MobileToRelay::StartGuiSession {
            request_id: "r1".into(),
            project_id: "p1".into(),
            driver: "claude".into(),
        };
        assert_eq!(
            serde_json::to_string(&start_gui).unwrap(),
            r#"{"type":"startGuiSession","requestId":"r1","projectId":"p1","driver":"claude"}"#
        );
    }

    #[test]
    fn terminal_view_and_input_assist_messages_round_trip() {
        let sub = MobileToRelay::SubscribeTerminal {
            pane_id: "pane-1".into(),
        };
        assert_eq!(
            serde_json::to_string(&sub).unwrap(),
            r#"{"type":"subscribeTerminal","paneId":"pane-1"}"#
        );
        let unsub = RelayToDesktop::UnsubscribeTerminal {
            pane_id: "pane-1".into(),
        };
        assert_eq!(
            serde_json::to_string(&unsub).unwrap(),
            r#"{"type":"unsubscribeTerminal","paneId":"pane-1"}"#
        );

        let key = MobileToRelay::SendTerminalKey {
            pane_id: "pane-1".into(),
            command_id: "k-1".into(),
            key: TerminalKey::ShiftTab,
        };
        let json = serde_json::to_string(&key).unwrap();
        assert!(
            json.contains(r#""type":"sendTerminalKey""#)
                && json.contains(r#""commandId":"k-1""#)
                && json.contains(r#""key":"shiftTab""#),
            "{json}"
        );
        assert_eq!(serde_json::from_str::<MobileToRelay>(&json).unwrap(), key);

        for (variant, wire) in [
            (TerminalKey::KeyY, "keyY"),
            (TerminalKey::KeyN, "keyN"),
            (TerminalKey::KeyA, "keyA"),
            (TerminalKey::Digit1, "digit1"),
            (TerminalKey::Digit2, "digit2"),
            (TerminalKey::Digit3, "digit3"),
            (TerminalKey::Digit4, "digit4"),
        ] {
            let msg = MobileToRelay::SendTerminalKey {
                pane_id: "pane-1".into(),
                command_id: "k-confirm".into(),
                key: variant,
            };
            let s = serde_json::to_string(&msg).unwrap();
            assert!(
                s.contains(&format!(r#""key":"{wire}""#)),
                "expected {wire} in {s}"
            );
            assert_eq!(serde_json::from_str::<MobileToRelay>(&s).unwrap(), msg);
        }

        let screen = DesktopToRelay::TerminalScreen {
            pane_id: "pane-1".into(),
            cols: 120,
            rows: 36,
            cursor_row: 12,
            cursor_col: 4,
            cursor_visible: true,
            alt_screen: false,
            lines: vec![
                TerminalLine {
                    spans: vec![TerminalSpan {
                        text: "$ cargo test".into(),
                        fg: Some("ansi:2".into()),
                        bg: None,
                        bold: true,
                        dim: false,
                        inverse: false,
                    }],
                    wrapped: false,
                },
                TerminalLine {
                    spans: vec![TerminalSpan {
                        text: "continued".into(),
                        ..Default::default()
                    }],
                    wrapped: true,
                },
            ],
        };
        let json = serde_json::to_string(&screen).unwrap();
        assert!(
            json.contains(r#""type":"terminalScreen""#)
                && json.contains(r#""cursorRow":12"#)
                && json.contains(r#""cursorCol":4"#)
                && json.contains(r#""cursorVisible":true"#)
                && json.contains(r#""altScreen":false"#)
                && json.contains(r#""wrapped":true"#),
            "{json}"
        );
        assert_eq!(
            serde_json::from_str::<DesktopToRelay>(&json).unwrap(),
            screen
        );

        let req_files = MobileToRelay::RequestProjectFiles {
            request_id: "f-1".into(),
            pane_id: "pane-1".into(),
            query: "src/app".into(),
        };
        let json = serde_json::to_string(&req_files).unwrap();
        assert!(json.contains(r#""type":"requestProjectFiles""#), "{json}");
        assert_eq!(
            serde_json::from_str::<MobileToRelay>(&json).unwrap(),
            req_files
        );

        let res_files = RelayToMobile::ProjectFiles {
            request_id: "f-1".into(),
            pane_id: "pane-1".into(),
            ok: true,
            files: vec![MobileProjectFile {
                path: "src/App.tsx".into(),
            }],
            truncated: true,
            reason: None,
        };
        let json = serde_json::to_string(&res_files).unwrap();
        assert!(
            json.contains(r#""type":"projectFiles""#)
                && json.contains(r#""truncated":true"#)
                && !json.contains("reason"),
            "{json}"
        );
        assert_eq!(
            serde_json::from_str::<RelayToMobile>(&json).unwrap(),
            res_files
        );

        let res_skills = DesktopToRelay::ProjectSkills {
            request_id: "s-1".into(),
            pane_id: "pane-1".into(),
            ok: true,
            prefix: "$".into(),
            skills: vec![MobileSkillItem {
                name: "tdd".into(),
                description: "Test-driven development".into(),
                source: "user".into(),
            }],
            reason: None,
        };
        let json = serde_json::to_string(&res_skills).unwrap();
        assert!(
            json.contains(r#""type":"projectSkills""#)
                && json.contains(r#""prefix":"$""#)
                && json.contains(r#""name":"tdd""#),
            "{json}"
        );
        assert_eq!(
            serde_json::from_str::<DesktopToRelay>(&json).unwrap(),
            res_skills
        );
    }

    #[test]
    fn upload_messages_round_trip_with_camel_case_wire_shape() {
        let begin = MobileToRelay::UploadBegin {
            upload_id: "u-1".into(),
            pane_id: "pane-1".into(),
            file_name: "截图 1.png".into(),
            mime: "image/png".into(),
            size: 300_000,
        };
        assert_eq!(
            serde_json::to_string(&begin).unwrap(),
            r#"{"type":"uploadBegin","uploadId":"u-1","paneId":"pane-1","fileName":"截图 1.png","mime":"image/png","size":300000}"#
        );
        assert_eq!(
            serde_json::from_str::<MobileToRelay>(&serde_json::to_string(&begin).unwrap()).unwrap(),
            begin
        );
        // mime 缺省按空串收(浏览器给不出类型时移动端可以不发)
        let no_mime =
            r#"{"type":"uploadBegin","uploadId":"u-2","paneId":"p","fileName":"a.bin","size":0}"#;
        assert!(matches!(
            serde_json::from_str::<RelayToDesktop>(no_mime).unwrap(),
            RelayToDesktop::UploadBegin { mime, size: 0, .. } if mime.is_empty()
        ));

        let chunk = RelayToDesktop::UploadChunk {
            upload_id: "u-1".into(),
            seq: 3,
            data: "aGVsbG8=".into(),
        };
        assert_eq!(
            serde_json::to_string(&chunk).unwrap(),
            r#"{"type":"uploadChunk","uploadId":"u-1","seq":3,"data":"aGVsbG8="}"#
        );

        let cancel = MobileToRelay::UploadCancel {
            upload_id: "u-1".into(),
        };
        assert_eq!(
            serde_json::to_string(&cancel).unwrap(),
            r#"{"type":"uploadCancel","uploadId":"u-1"}"#
        );

        // 确认:nextSeq 总会写出,成功时不带 reason
        let ack = DesktopToRelay::UploadAck {
            upload_id: "u-1".into(),
            ok: true,
            next_seq: 4,
            reason: None,
        };
        assert_eq!(
            serde_json::to_string(&ack).unwrap(),
            r#"{"type":"uploadAck","uploadId":"u-1","ok":true,"nextSeq":4}"#
        );
        let offline = RelayToMobile::UploadAck {
            upload_id: "u-1".into(),
            ok: false,
            next_seq: 0,
            reason: Some(UploadFailReason::DesktopOffline),
        };
        let json = serde_json::to_string(&offline).unwrap();
        assert!(json.contains(r#""reason":"desktopOffline""#), "{json}");
        assert_eq!(
            serde_json::from_str::<RelayToMobile>(&json).unwrap(),
            offline
        );

        let ready = RelayToMobile::UploadResult {
            upload_id: "u-1".into(),
            ok: true,
            reason: None,
            detail: None,
        };
        assert_eq!(
            serde_json::to_string(&ready).unwrap(),
            r#"{"type":"uploadResult","uploadId":"u-1","ok":true}"#
        );
        let remote_fail = DesktopToRelay::UploadResult {
            upload_id: "u-1".into(),
            ok: false,
            reason: Some(UploadFailReason::RemoteFailed),
            detail: Some("Permission denied".into()),
        };
        let json = serde_json::to_string(&remote_fail).unwrap();
        assert!(
            json.contains(r#""reason":"remoteFailed""#)
                && json.contains(r#""detail":"Permission denied""#),
            "{json}"
        );
        assert_eq!(
            serde_json::from_str::<DesktopToRelay>(&json).unwrap(),
            remote_fail
        );
    }

    #[test]
    fn mobile_command_carries_attachments_and_accepts_legacy_shape() {
        let cmd = RelayToDesktop::MobileCommand {
            pane_id: "pane-1".into(),
            command_id: "cmd-1".into(),
            text: String::new(),
            attachments: vec!["u-1".into(), "u-2".into()],
        };
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(json.contains(r#""attachments":["u-1","u-2"]"#), "{json}");
        assert_eq!(serde_json::from_str::<RelayToDesktop>(&json).unwrap(), cmd);

        // 旧移动端 / 旧中转发来的指令不带 attachments:按空列表解析
        let legacy = r#"{"type":"mobileCommand","paneId":"p","commandId":"c","text":"hi"}"#;
        assert!(matches!(
            serde_json::from_str::<MobileToRelay>(legacy).unwrap(),
            MobileToRelay::MobileCommand { attachments, .. } if attachments.is_empty()
        ));

        let receipt = RelayToMobile::CommandReceipt {
            pane_id: "pane-1".into(),
            command_id: "cmd-1".into(),
            ok: false,
            reason: Some(CommandFailReason::AttachmentNotReady),
        };
        let json = serde_json::to_string(&receipt).unwrap();
        assert!(json.contains(r#""reason":"attachmentNotReady""#), "{json}");
    }

    #[test]
    fn upload_chunk_limit_fits_mobile_frame_budget() {
        // 单块 base64 后加 JSON 外壳必须远低于中转对移动端单条消息的 1 MiB 上限
        let data = "A".repeat(UPLOAD_CHUNK_BYTES.div_ceil(3) * 4);
        let json = serde_json::to_string(&MobileToRelay::UploadChunk {
            upload_id: "0123456789abcdef0123456789abcdef".into(),
            seq: u32::MAX,
            data,
        })
        .unwrap();
        assert!(
            json.len() < 512 * 1024,
            "chunk frame too large: {}",
            json.len()
        );
    }

    #[test]
    fn terminal_stream_messages_round_trip_camel_case() {
        let sub_fresh = MobileToRelay::SubscribeTerminalStream {
            pane_id: "pane-1".into(),
            resume: None,
        };
        let json = serde_json::to_string(&sub_fresh).unwrap();
        assert_eq!(
            json,
            r#"{"type":"subscribeTerminalStream","paneId":"pane-1"}"#
        );
        assert_eq!(
            serde_json::from_str::<RelayToDesktop>(&json).unwrap(),
            RelayToDesktop::SubscribeTerminalStream {
                pane_id: "pane-1".into(),
                resume: None,
            }
        );

        let sub_resume = MobileToRelay::SubscribeTerminalStream {
            pane_id: "pane-1".into(),
            resume: Some(TerminalStreamCursor {
                epoch: 7,
                seq: 4096,
            }),
        };
        let json = serde_json::to_string(&sub_resume).unwrap();
        assert_eq!(
            json,
            r#"{"type":"subscribeTerminalStream","paneId":"pane-1","resume":{"epoch":7,"seq":4096}}"#
        );
        assert_eq!(
            serde_json::from_str::<MobileToRelay>(&json).unwrap(),
            sub_resume
        );

        let ack = MobileToRelay::TerminalStreamAck {
            pane_id: "pane-1".into(),
            epoch: 7,
            seq: 8192,
        };
        let json = serde_json::to_string(&ack).unwrap();
        assert_eq!(
            json,
            r#"{"type":"terminalStreamAck","paneId":"pane-1","epoch":7,"seq":8192}"#
        );
        assert_eq!(
            serde_json::from_str::<RelayToDesktop>(&json).unwrap(),
            RelayToDesktop::TerminalStreamAck {
                pane_id: "pane-1".into(),
                epoch: 7,
                seq: 8192,
            }
        );

        let scroll = MobileToRelay::TerminalScroll {
            pane_id: "pane-1".into(),
            command_id: "cmd-9".into(),
            lines: -3,
        };
        let json = serde_json::to_string(&scroll).unwrap();
        assert_eq!(
            json,
            r#"{"type":"terminalScroll","paneId":"pane-1","commandId":"cmd-9","lines":-3}"#
        );
        assert_eq!(
            serde_json::from_str::<RelayToDesktop>(&json).unwrap(),
            RelayToDesktop::TerminalScroll {
                pane_id: "pane-1".into(),
                command_id: "cmd-9".into(),
                lines: -3,
            }
        );

        let reset = DesktopToRelay::TerminalStreamReset {
            pane_id: "pane-1".into(),
            epoch: 7,
            seq: 120,
            cols: 120,
            rows: 36,
            data: "aGVsbG8=".into(),
        };
        let json = serde_json::to_string(&reset).unwrap();
        assert_eq!(
            json,
            r#"{"type":"terminalStreamReset","paneId":"pane-1","epoch":7,"seq":120,"cols":120,"rows":36,"data":"aGVsbG8="}"#
        );
        assert_eq!(
            serde_json::from_str::<RelayToMobile>(&json).unwrap(),
            RelayToMobile::TerminalStreamReset {
                pane_id: "pane-1".into(),
                epoch: 7,
                seq: 120,
                cols: 120,
                rows: 36,
                data: "aGVsbG8=".into(),
            }
        );

        let data_plain = DesktopToRelay::TerminalStreamData {
            pane_id: "pane-1".into(),
            epoch: 7,
            seq: 120,
            end_seq: 130,
            data: "d29ybGQ=".into(),
            sync_release: false,
        };
        let json = serde_json::to_string(&data_plain).unwrap();
        assert_eq!(
            json,
            r#"{"type":"terminalStreamData","paneId":"pane-1","epoch":7,"seq":120,"endSeq":130,"data":"d29ybGQ="}"#
        );
        assert_eq!(
            serde_json::from_str::<RelayToMobile>(&json).unwrap(),
            RelayToMobile::TerminalStreamData {
                pane_id: "pane-1".into(),
                epoch: 7,
                seq: 120,
                end_seq: 130,
                data: "d29ybGQ=".into(),
                sync_release: false,
            }
        );

        let data_sync = DesktopToRelay::TerminalStreamData {
            pane_id: "pane-1".into(),
            epoch: 7,
            seq: 130,
            end_seq: 131,
            data: String::new(),
            sync_release: true,
        };
        let json = serde_json::to_string(&data_sync).unwrap();
        assert!(json.contains(r#""syncRelease":true"#), "{json}");
        assert_eq!(
            serde_json::from_str::<DesktopToRelay>(&json).unwrap(),
            data_sync
        );

        let digest = DesktopToRelay::TerminalStreamDigest {
            pane_id: "pane-1".into(),
            epoch: 7,
            seq: 131,
            digest: "0123456789abcdef".into(),
        };
        let json = serde_json::to_string(&digest).unwrap();
        assert_eq!(
            json,
            r#"{"type":"terminalStreamDigest","paneId":"pane-1","epoch":7,"seq":131,"digest":"0123456789abcdef"}"#
        );
        assert_eq!(
            serde_json::from_str::<RelayToMobile>(&json).unwrap(),
            RelayToMobile::TerminalStreamDigest {
                pane_id: "pane-1".into(),
                epoch: 7,
                seq: 131,
                digest: "0123456789abcdef".into(),
            }
        );
    }
}
