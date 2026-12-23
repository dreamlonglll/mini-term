//! GUI Agent Session 规范领域模型（无 GPUI / 无运行时依赖）。

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::tree::{PaneStatus, StatusLight};

/// 稳定会话标识（UUID 字符串），独立于 PTY 的自增 `u32`。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AgentSessionId(pub String);

impl AgentSessionId {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 供 `DoneTracker` / `StatusTransition` / 托盘聚合使用的稳定键，与终端 pane id 互不碰撞。
    pub fn tracker_id(&self) -> String {
        format!("agent:{}", self.0)
    }

    /// 从 `tracker_id` 还原 `AgentSessionId`（终端 pane id 返回 `None`）。
    pub fn from_tracker_id(raw: &str) -> Option<Self> {
        raw.strip_prefix("agent:").map(|s| Self(s.to_string()))
    }
}

impl fmt::Display for AgentSessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 跨终端与 GUI Session 的泛化会话主键（供状态灯、提醒中心与未来移动端中转共用）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SessionKey {
    Terminal(u32),
    Agent(AgentSessionId),
}

/// 支持的底层结构化协议驱动种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentDriverKind {
    CodexAppServer,
    ClaudeStream,
    AgyAcp,
    /// pi（earendil-works/pi）的 `pi --mode rpc`：每会话一个进程，严格 JSONL 收发（对标 orca
    /// `src/main/pi/rpc`）。⚠️ 落盘键是 `"pi"`；不认识它的旧版本读库时回落成 Claude。
    PiRpc,
}

impl AgentDriverKind {
    /// 全部结构化 GUI 驱动，按界面展示顺序排列。
    pub const ALL: [Self; 4] = [
        Self::ClaudeStream,
        Self::CodexAppServer,
        Self::AgyAcp,
        Self::PiRpc,
    ];

    /// 供持久化与 `mt_ai::AgentKind` 对齐的短键名。
    pub fn key(self) -> &'static str {
        match self {
            Self::CodexAppServer => "codex",
            Self::ClaudeStream => "claude",
            Self::AgyAcp => "agy",
            Self::PiRpc => "pi",
        }
    }

    /// 对应底层 CLI 的可执行程序名（与 `transport::spawn_stdio_process` 一致）。
    pub fn cli_program(self) -> &'static str {
        self.key()
    }

    /// 界面展示名。
    pub fn label(self) -> &'static str {
        match self {
            Self::CodexAppServer => "Codex",
            Self::ClaudeStream => "Claude Code",
            Self::AgyAcp => "Antigravity",
            Self::PiRpc => "Pi",
        }
    }

    /// 从配置 / 历史会话的 agent 标识解析（`"claude"` / `"claude-code"` / `"codex"` / `"agy"` /
    /// `"antigravity"` / `"pi"`）。
    pub fn from_agent_key(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "codex" | "codex_app_server" => Some(Self::CodexAppServer),
            "claude" | "claude-code" | "claude_stream" => Some(Self::ClaudeStream),
            "agy" | "antigravity" | "agy_acp" => Some(Self::AgyAcp),
            "pi" | "pi_rpc" => Some(Self::PiRpc),
            _ => None,
        }
    }

    /// 权限选择器是否有可选项：pi 只有完全访问一档（orca `agentChatPermissionModes.pi = null`），
    /// 界面上整个权限按钮不出。
    pub fn has_permission_picker(self) -> bool {
        PermissionMode::modes_for(self).len() > 1
    }

    pub fn default_capabilities(self) -> DriverCapabilities {
        match self {
            Self::CodexAppServer => DriverCapabilities {
                can_steer: true,
                can_switch_mode: true,
                can_switch_model: true,
                can_switch_effort: true,
                can_fork: true,
                has_native_turn_diff: true,
                supports_local_image: true,
                supports_thinking_tokens: false,
            },
            Self::ClaudeStream => DriverCapabilities {
                can_steer: false,
                can_switch_mode: true,
                can_switch_model: true,
                can_switch_effort: true,
                can_fork: true,
                has_native_turn_diff: false,
                supports_local_image: true,
                supports_thinking_tokens: true,
            },
            Self::AgyAcp => DriverCapabilities {
                can_steer: false,
                can_switch_mode: true,
                can_switch_model: true,
                can_switch_effort: true,
                can_fork: true,
                has_native_turn_diff: false,
                supports_local_image: true,
                supports_thinking_tokens: true,
            },
            // pi 没有权限档与 Plan（orca 同口径），回合进行中可 `prompt(streamingBehavior=steer)` 插话
            Self::PiRpc => DriverCapabilities {
                can_steer: true,
                can_switch_mode: false,
                can_switch_model: true,
                can_switch_effort: true,
                can_fork: true,
                has_native_turn_diff: false,
                supports_local_image: true,
                supports_thinking_tokens: true,
            },
        }
    }
}

/// 统一的权限/交互模式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PermissionMode {
    /// 手动审批敏感命令与编辑（Claude CLI `--permission-mode manual` ↔ `"default"`；Codex `on-request`）。
    #[default]
    Manual,
    /// 自动放行文件编辑，命令执行仍询问。
    AcceptEdits,
    /// 规划只读模式，不直接落盘修改。
    Plan,
    /// 替你审批（orca「Approve for me」；Codex `never` + 工作区沙箱；Claude `auto`）。
    Auto,
    /// 完全放行（orca「Full access」：从不询问；Claude `bypassPermissions`，Codex `never` +
    /// `danger-full-access`）。B4 新增：旧版本读库时不认识 `fullAccess`，按「手动审批」读出
    /// （收紧，不会放宽）。
    FullAccess,
}

impl PermissionMode {
    pub fn all() -> &'static [Self] {
        &[
            Self::Manual,
            Self::AcceptEdits,
            Self::Plan,
            Self::Auto,
            Self::FullAccess,
        ]
    }

    /// 权限选择器里给这个 agent 列的模式（orca `agentChatPermissionModes`，从少到多）。Plan 不在
    /// 这里——它是独立的「交互模式」维度，由 Plan 芯片 / `/plan` 进出。
    pub fn modes_for(driver: AgentDriverKind) -> &'static [Self] {
        match driver {
            AgentDriverKind::ClaudeStream => &[
                Self::Manual,
                Self::AcceptEdits,
                Self::Auto,
                Self::FullAccess,
            ],
            AgentDriverKind::CodexAppServer => &[Self::Manual, Self::Auto, Self::FullAccess],
            // agy 的 ACP 线缆模式只有 default / accept-edits / auto / plan；
            // FullAccess 底层传 auto，并由宿主按会话自动放行仍升级上来的审批请求
            AgentDriverKind::AgyAcp => &[
                Self::Manual,
                Self::AcceptEdits,
                Self::Auto,
                Self::FullAccess,
            ],
            // pi 没有审批机制，工具一律直接执行
            AgentDriverKind::PiRpc => &[Self::FullAccess],
        }
    }

    /// Claude CLI `--permission-mode` / `set_permission_mode` 线缆取值。
    pub fn as_claude_cli_arg(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::AcceptEdits => "acceptEdits",
            Self::Plan => "plan",
            Self::Auto => "auto",
            Self::FullAccess => "bypassPermissions",
        }
    }

    /// Claude `set_permission_mode` control_request 线缆取值（兼容 `"default"` / `"manual"`）。
    pub fn from_claude_wire(raw: &str) -> Self {
        match raw {
            "acceptEdits" => Self::AcceptEdits,
            "plan" => Self::Plan,
            "auto" => Self::Auto,
            "bypassPermissions" => Self::FullAccess,
            _ => Self::Manual,
        }
    }

    /// Codex `approvalPolicy` 线缆取值。
    pub fn as_codex_approval_policy(self) -> &'static str {
        match self {
            Self::Manual => "untrusted",
            Self::AcceptEdits => "on-request",
            Self::Plan => "on-request",
            Self::Auto | Self::FullAccess => "never",
        }
    }

    /// Codex `sandbox` 线缆取值。
    pub fn as_codex_sandbox(self) -> &'static str {
        match self {
            Self::Plan => "read-only",
            Self::FullAccess => "danger-full-access",
            Self::Manual | Self::AcceptEdits | Self::Auto => "workspace-write",
        }
    }

    pub fn from_codex_wire(approval: &str, sandbox: Option<&str>) -> Self {
        if sandbox == Some("read-only") || sandbox == Some("readOnly") {
            return Self::Plan;
        }
        let full = sandbox == Some("danger-full-access") || sandbox == Some("dangerFullAccess");
        match approval {
            "never" if full => Self::FullAccess,
            "never" => Self::Auto,
            "on-request" => Self::AcceptEdits,
            _ => Self::Manual,
        }
    }

    /// ACP `mode` 配置项线缆取值（实测 `agy acp`: `default` / `accept-edits` / `auto` / `plan`）。
    /// ACP 协议本身没有完全放行档：`FullAccess` 下传 `"auto"`，再由宿主 `AgyAcpProcess` 对该会话
    /// 自动放行仍升级上来的 `session/request_permission`。
    pub fn as_acp_mode(self) -> &'static str {
        match self {
            Self::Manual => "default",
            Self::AcceptEdits => "accept-edits",
            Self::Plan => "plan",
            Self::Auto | Self::FullAccess => "auto",
        }
    }

    /// ACP `mode` 配置项反解析。
    pub fn from_acp_mode(raw: &str) -> Self {
        match raw.trim() {
            "accept-edits" | "acceptEdits" => Self::AcceptEdits,
            "plan" => Self::Plan,
            "auto" | "bypassPermissions" => Self::Auto,
            _ => Self::Manual,
        }
    }
}

/// 驱动器能力位表，UI 据此自适应显隐控件。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DriverCapabilities {
    pub can_steer: bool,
    pub can_switch_mode: bool,
    pub can_switch_model: bool,
    pub can_switch_effort: bool,
    pub can_fork: bool,
    pub has_native_turn_diff: bool,
    pub supports_local_image: bool,
    pub supports_thinking_tokens: bool,
}

/// 会话运行状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentRunStatus {
    /// 尚未拉起底层进程或空闲已回收（冷态；发消息时自动热醒/resume）。
    #[default]
    Detached,
    /// 正在握手或恢复会话。
    Connecting,
    /// 已连接空闲，等待用户输入。
    Idle,
    /// 回合执行中。
    Working,
    /// 已发送中断指令、等待底层进程收尾（§5.5 停止锁定中间态，期间新消息自动排队）。
    Stopping,
    /// 致命错误或认证失效。
    Error,
}

impl AgentRunStatus {
    /// 映射到与终端 pane 统一的 `PaneStatus`，供五档状态灯与 `DoneTracker` 共用。
    pub fn to_pane_status(self) -> PaneStatus {
        match self {
            Self::Detached => PaneStatus::Idle,
            Self::Connecting | Self::Working | Self::Stopping => PaneStatus::AiWorking,
            Self::Idle => PaneStatus::AiIdle,
            Self::Error => PaneStatus::Error,
        }
    }
}

/// 单个推理强度 / 思考档位选项（如 `low` / `medium` / `high` / `xhigh` / `max`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
pub struct EffortOption {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
}

/// 将原始推理强度键（如 `"xhigh"` / `"high"`）格式化为友好的默认展示名。
pub fn format_effort_label(id: &str) -> String {
    match id.trim().to_ascii_lowercase().as_str() {
        "none" | "off" => "Off".to_string(),
        // pi 的 `minimal` 档
        "minimal" => "Minimal".to_string(),
        "low" => "Low".to_string(),
        "medium" => "Medium".to_string(),
        "high" => "High".to_string(),
        "xhigh" => "XHigh".to_string(),
        "max" => "Max".to_string(),
        "ultra" => "Ultra".to_string(),
        _ => id.to_string(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
pub struct ModelOption {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
    /// 若该选项是别名（如 Claude 的 `"opus"` → `"claude-opus-5-5"`），记录实际解析的模型 ID，
    /// 便于界面按实测回传模型名反查友好展示名与支持的推理强度档位。
    pub resolved_id: Option<String>,
    /// 该模型自身支持的推理强度列表（Codex / Claude 按模型声明；ACP 由会话级 `available_efforts` 动态驱动）。
    pub supported_efforts: Vec<EffortOption>,
    /// 该模型推荐的默认推理强度（如 Codex `defaultReasoningEffort`）。
    pub default_effort: Option<String>,
    /// CLI 标的默认模型（Codex `isDefault`）：模型弹层里从不折叠 / 隐藏（R1#9）。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_default: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
pub struct SlashCommandOption {
    pub name: String,
    pub description: String,
    /// CLI 自带的命令（Claude `initialize.commands[].builtin`），空查询时排在技能型命令前面。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub builtin: bool,
    /// 同一命令的别名（Claude 报 `clear` 带 `["reset", "new"]`），补全时与主名同样可搜。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// 参数提示（Claude `initialize.commands[].argumentHint`、ACP `input.hint`），菜单里命令名后灰字显示。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub argument_hint: String,
}

/// 单个可用于 `/` 与 `$` 补全菜单的 Agent Skill 摘要（对标 t3code `ServerProviderSkill`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SkillOption {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short_description: Option<String>,
    /// 磁盘 `SKILL.md` 绝对路径（用于 Claude `disable-model-invocation: true` 回退指引及来源判定）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// 来源作用域：`"project"` | `"repo"` | `"user"` | `"personal"` | `"system"` | `"app"` | `"other"`
    pub scope: String,
    pub enabled: bool,
    /// `false` 时（如 Claude frontmatter `user-invocable: false`）从 `/` 与 `$` 菜单中隐藏。
    pub user_invocable: bool,
    /// `true` 时（如 Claude `disable-model-invocation: true`）模型不可自行调用，用户仍可在菜单触发。
    pub user_invocation_only: bool,
}

impl Default for SkillOption {
    fn default() -> Self {
        Self {
            name: String::new(),
            display_name: None,
            description: String::new(),
            short_description: None,
            path: None,
            scope: String::new(),
            enabled: true,
            user_invocable: true,
            user_invocation_only: false,
        }
    }
}

impl SkillOption {
    pub fn from_discovered(skill: &mt_ai::skills::DiscoveredSkill) -> Self {
        Self {
            name: skill.name.clone(),
            display_name: skill.display_name.clone(),
            description: skill.description.clone(),
            short_description: None,
            path: Some(skill.path.to_string_lossy().into_owned()),
            scope: skill.scope.as_str().to_string(),
            enabled: skill.enabled,
            user_invocable: skill.user_invocable,
            user_invocation_only: skill.user_invocation_only,
        }
    }

    pub fn display_label(&self) -> &str {
        self.display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.name)
    }

    pub fn summary_text(&self) -> &str {
        self.short_description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(self.description.trim())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadUsageSummary {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub total_cost_usd: f64,
    /// D7：当前会话已占用的上下文 token 数（最新一次请求或权威报告）。
    #[serde(default)]
    pub context_used_tokens: Option<u64>,
    /// D7：当前模型的上下文窗口上限（tokens；来自驱动报告或生效的自动压缩窗口）。
    #[serde(default)]
    pub context_window_tokens: Option<u64>,
    /// 当前上下文读数来源（`report` / `estimate` / `percentage`）；`None` 兼容旧记录或表示已清空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_usage_kind: Option<super::context_usage::ContextUsageKind>,
    /// provider 直接报出的未钳位百分比（生效窗口未被本地收窄时优先采用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_percentage: Option<i32>,
    /// 权威报告附带的按类别上下文占比（Claude `get_context_usage`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_categories: Vec<super::context_usage::ContextUsageCategory>,
    /// CLI 报告的自动压缩阈值（供诊断/未来扩展，不改变已落盘的 `context_window_tokens`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_auto_compact_at: Option<u64>,
}

impl ThreadUsageSummary {
    /// 计算上下文使用比例 `[0.0, 1.0+]`，缺少任一项、已置空或上限为 0 时返回 `None`。
    pub fn context_usage_ratio(&self) -> Option<f32> {
        if self.context_usage_kind == Some(super::context_usage::ContextUsageKind::Unknown) {
            return None;
        }
        let used = self.context_used_tokens?;
        let window = self.context_window_tokens?;
        if window == 0 {
            return None;
        }
        Some((used as f64 / window as f64) as f32)
    }

    /// 汇总用于上下文环与详情浮卡的完整只读视图。
    pub fn context_usage_summary(&self) -> Option<super::context_usage::ContextUsageSummary> {
        super::context_usage::summarize_context_usage(self)
    }

    /// 显式清空当前上下文读数（压缩 / 清空 / 切模型 / 回退后避免残留旧百分比）。
    /// `clear_window = true` 时连同窗口上限一起清掉。
    pub fn clear_context(&mut self, clear_window: bool) {
        self.context_used_tokens = None;
        self.context_usage_kind = None;
        self.context_percentage = None;
        self.context_categories.clear();
        self.context_auto_compact_at = None;
        if clear_window {
            self.context_window_tokens = None;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentErrorInfo {
    pub code: String,
    pub message: String,
    /// 是否属于认证过期（如 Codex `unauthorized` / Claude `Not logged in`），UI 据此给出登录引导。
    #[serde(default)]
    pub auth_required: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TurnStatus {
    #[default]
    InProgress,
    Completed,
    Interrupted,
    Failed,
}

/// 单个回合的差异来源（Codex 原生 unified diff 或本机隐式 Git Checkpoint 树对象）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum TurnDiffRef {
    UnifiedPatch {
        patch: String,
    },
    GitCheckpoint {
        before_ref: String,
        after_ref: Option<String>,
        before_tree: String,
        after_tree: Option<String>,
        /// P0-6：拍照时超过 16 MiB 阈值而跳过的相对路径列表，回滚时排除保护。
        #[serde(default)]
        skipped_large_files: Vec<String>,
        /// 拍照时会话所在的工作目录。会话中途可能换目录（Claude `EnterWorktree`），回合的 diff /
        /// 回滚必须回到拍照的那棵工作树上做；`None`（旧数据）= 用会话当前目录。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
}

impl TurnDiffRef {
    /// Git checkpoint 拍照时的工作目录（见 [`TurnDiffRef::GitCheckpoint::cwd`]）。
    pub fn checkpoint_cwd(&self) -> Option<PathBuf> {
        match self {
            Self::GitCheckpoint { cwd: Some(cwd), .. } if !cwd.trim().is_empty() => {
                Some(PathBuf::from(cwd))
            }
            _ => None,
        }
    }
}

/// 用户随消息附带的上下文（图片或 `@文件` 引用）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum MessageAttachment {
    LocalImage {
        path: String,
        #[serde(default)]
        name: String,
    },
    FileMention {
        path: String,
        #[serde(default)]
        display: String,
    },
}

/// 用户回复某条消息时附带的结构化引用头（§5.2：渲染进用户气泡顶部紧凑引用块）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReplyQuote {
    /// 被引用消息作者标识（如 `"assistant"` / `"user"` 或友好标题）。
    #[serde(default)]
    pub author: String,
    /// 单行或多行引用摘录（UI 气泡头做单行截断）。
    pub excerpt: String,
    /// 被引用消息在时间线上的定位键（`{回合序号}-{条目 id}`），点引用条时跳回原消息；
    /// 旧数据没有这个字段，引用条照常显示、只是不可跳转。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
}

/// 限流重试的结构化状态（orca `NativeChatRetryStatus`）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RateLimitRetry {
    /// 第几次重试。
    pub attempt: Option<u32>,
    /// 共几次。
    pub max_attempts: Option<u32>,
    /// 下一次重试的时刻（Unix 毫秒）；驱动没报延迟时为 `None`（不显示倒计时）。
    pub retry_at_ms: Option<i64>,
    /// 服务端繁忙（529 / overloaded），文案用「Server busy」而不是「Rate limited」。
    pub server_busy: bool,
    /// 驱动给的原始重试消息（活动行悬停提示用）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_message: Option<String>,
}

/// Composer 提交负载。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ComposerSubmission {
    pub text: String,
    pub attachments: Vec<MessageAttachment>,
    /// 若运行中用户选择 Steer（仅支持的驱动）则为 `true`，否则排队。
    pub steer: bool,
    /// 可选结构化引用回复（发给底层驱动时会附带引用上下文，前端气泡顶部渲染紧凑引用头）。
    #[serde(default)]
    pub reply_to: Option<ReplyQuote>,
}

impl ComposerSubmission {
    /// 供底层协议驱动发送的完整提示词（含结构化引用前缀，避免丢失上下文）。
    pub fn prompt_text_for_driver(&self) -> String {
        let Some(quote) = self
            .reply_to
            .as_ref()
            .filter(|q| !q.excerpt.trim().is_empty())
        else {
            return self.text.clone();
        };
        let quoted: String = quote
            .excerpt
            .lines()
            .take(4)
            .map(|l| format!("> {l}"))
            .collect::<Vec<_>>()
            .join("\n");
        if self.text.trim().is_empty() {
            quoted
        } else {
            format!("{quoted}\n\n{}", self.text)
        }
    }

    /// 内容是否相同（正文、附件、引用回复）；`steer` 只是发送方式，不算内容。
    pub fn same_content(&self, other: &Self) -> bool {
        self.text == other.text
            && self.attachments == other.attachments
            && self.reply_to == other.reply_to
    }

    /// 没有任何可发送的内容（空正文、无附件、无引用）。
    pub fn is_blank(&self) -> bool {
        self.text.trim().is_empty() && self.attachments.is_empty() && self.reply_to.is_none()
    }
}

/// 排队中的一条消息。`id` 在会话内唯一且稳定：编辑 / 删除 / 立即发送都按它定位，不按下标——
/// 回合结束时队首被自动发走，下标会整体前移，按下标写会写到别的条目上。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedPrompt {
    pub id: u64,
    #[serde(flatten)]
    pub submission: ComposerSubmission,
}

impl std::ops::Deref for QueuedPrompt {
    type Target = ComposerSubmission;

    fn deref(&self) -> &ComposerSubmission {
        &self.submission
    }
}

/// 草稿中序列化的行内原子 Token（与 `gpui_component::input::InlineTokenSpan` 对应，零 GPUI 依赖）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DraftInlineToken {
    /// 对应 `ComposerDraft.text` 中的 UTF-8 字节起止范围 `[start, end)`。
    pub start: usize,
    pub end: usize,
    /// 编码后的 token 语义键（见 `composer_logic::encode_pill_token_id`）。
    pub id: String,
    /// 底层纯文本占位。
    pub text: String,
    /// 徽标展示标签。
    pub label: String,
}

/// 按会话持久化的输入框草稿（§5.6：防抖 250ms 落 `agent_sessions.db` 的 `agent_drafts` 表）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ComposerDraft {
    pub text: String,
    pub tokens: Vec<DraftInlineToken>,
    pub attachments: Vec<MessageAttachment>,
    #[serde(default)]
    pub reply_quote: Option<String>,
    /// 回复对象（`"user"` / `"assistant"`），恢复草稿时回复条照样写「Replying to …」（orca R2#25）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_author: Option<String>,
    /// 被回复消息的定位键，恢复后回复条仍能点回原消息。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_message_id: Option<String>,
    pub updated_at_ms: i64,
}

impl ComposerDraft {
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
            && self.tokens.is_empty()
            && self.attachments.is_empty()
            && self
                .reply_quote
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ToolCategory {
    Read,
    Search,
    ListFiles,
    Edit,
    Shell,
    Web,
    Mcp,
    Subagent,
    Todo,
    #[default]
    Other,
}

impl ToolCategory {
    /// 只读类工具在连续出现时可在 UI 自动收束成一组，避免刷屏。
    pub fn is_collapsible_readonly(self) -> bool {
        matches!(
            self,
            Self::Read | Self::Search | Self::ListFiles | Self::Web
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiffChangeKind {
    Added,
    #[default]
    Modified,
    Deleted,
    Renamed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ToolStatus {
    #[default]
    Running,
    WaitingApproval,
    Completed,
    Failed,
    /// 用户拒绝了这次调用（审批被拒 / 驱动回报 declined）。摘要计数里算「失败」（orca 口径：
    /// 被拒的调用就是 `failed` 状态）。
    Denied,
    /// 回合被中断（Stop / 应用重启收尾）时还没跑完的调用：既不是失败也不是成功，摘要里算
    /// 「interrupted」。落盘时由 `agent_sessions.db` 的写入层写成 `failed` + `endedAs`，旧版本读成失败。
    Interrupted,
}

impl ToolStatus {
    /// 落盘 / 线上传输用的取值（与 `Serialize` 一致）。
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::WaitingApproval => "waitingApproval",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Denied => "denied",
            Self::Interrupted => "interrupted",
        }
    }

    /// 读不懂的取值（更新的版本写下的新状态）一律按「失败」收：条目照样显示，不至于整条丢掉，
    /// 也不会被误读成成功或还在跑。
    pub fn from_wire(raw: &str) -> Self {
        match raw {
            "running" => Self::Running,
            "waitingApproval" => Self::WaitingApproval,
            "completed" => Self::Completed,
            "denied" => Self::Denied,
            "interrupted" => Self::Interrupted,
            _ => Self::Failed,
        }
    }
}

impl<'de> Deserialize<'de> for ToolStatus {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::from_wire(&raw))
    }
}

/// 网页搜索工具返回的一条结果链接（orca `NativeChatWebSearchResult`）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WebSearchResult {
    pub title: String,
    pub url: String,
}

/// 子代理（Claude `Task` / `Agent`）跑完后驱动补报的元数据（orca 子代理行「角色 · 12k tokens」）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SubagentMeta {
    /// 子代理类型（Claude `subagent_type`，如 `Explore`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 子代理整趟用掉的 token（Claude `tool_use_result.totalTokens`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    /// 子代理整趟耗时（Claude `tool_use_result.totalDurationMs`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_duration_ms: Option<u64>,
    /// 子代理调了多少次工具（Claude `tool_use_result.totalToolUseCount`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_count: Option<u64>,
    /// 后台子代理（Claude `run_in_background` / 任务帧 `is_backgrounded`）：调用本身立刻返回
    /// 「Async agent launched」，真正的回答与耗时随之后的 `task_notification` 才到。回合收尾时
    /// 不跟着结算（还在跑），等通知或进程退出。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub background: bool,
    /// Claude 任务帧的 `task_id`：停掉这个子代理（`control_request: stop_task`）要用它。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

impl SubagentMeta {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// 工具调用的附加展示数据（驱动按需补报，旧版本读到不认识的 `meta` 字段直接忽略）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToolCallMeta {
    /// agent 看过的图片（Claude Read 读到图片、Codex `imageView`）的本地路径：折叠的运行头下
    /// 直接显示缩略图（orca `nativeChatToolRunViewedImages`）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub output_images: Vec<String>,
    /// 网页搜索结果链接（最多 5 条）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub web_results: Vec<WebSearchResult>,
    #[serde(skip_serializing_if = "SubagentMeta::is_empty")]
    pub subagent: SubagentMeta,
}

impl ToolCallMeta {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// 把后到的补报并进来：图片 / 链接按值去重追加，子代理字段有值才覆盖。
    pub fn merge(&mut self, other: ToolCallMeta) {
        for path in other.output_images {
            if !self.output_images.contains(&path) {
                self.output_images.push(path);
            }
        }
        for hit in other.web_results {
            if !self.web_results.iter().any(|h| h.url == hit.url) {
                self.web_results.push(hit);
            }
        }
        let sub = other.subagent;
        if sub.role.is_some() {
            self.subagent.role = sub.role;
        }
        if sub.model.is_some() {
            self.subagent.model = sub.model;
        }
        if sub.total_tokens.is_some() {
            self.subagent.total_tokens = sub.total_tokens;
        }
        if sub.total_duration_ms.is_some() {
            self.subagent.total_duration_ms = sub.total_duration_ms;
        }
        if sub.tool_use_count.is_some() {
            self.subagent.tool_use_count = sub.tool_use_count;
        }
        if sub.background {
            self.subagent.background = true;
        }
        if sub.task_id.is_some() {
            self.subagent.task_id = sub.task_id;
        }
    }
}

/// 编辑类工具抽取出的精简内联差异摘要（供卡片预览与跳 `DiffTab` / `FileViewer`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
pub struct InlineFileDiff {
    pub file_path: String,
    #[serde(default)]
    pub old_path: Option<String>,
    #[serde(default)]
    pub change_kind: DiffChangeKind,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub preview_patch: String,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PlanStepStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
    Cancelled,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
pub struct PlanStep {
    pub label: String,
    pub status: PlanStepStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NoticeLevel {
    Info,
    Warning,
    Error,
    AuthRequired,
}

/// 通知语义分类（§5.5 / D6），驱动通知条图标、折叠详情与默认动作。
///
/// 反序列化宽容：不认识的分类（更新版本写进库里的新值）一律读成 `Generic`，
/// 免得旧版本读到新分类时整条会话加载失败（同 `ToolStatus`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum NoticeKind {
    #[default]
    Generic,
    AuthRequired,
    ProcessExited,
    RateLimited,
    QuotaExceeded,
    ContextFull,
    ModelUnavailable,
    SessionNotRestored,
    CompactFailed,
    /// P0-4：应用重启后对未收尾回合做的自动中断收尾提示。
    InterruptedOnRestart,
    /// §5.4：审批卡答完后在时间线留下的简洁一行决策记录。
    ApprovalDecision,
    /// 上下文已压缩（Claude `compact_boundary` / Codex `contextCompaction`）：画成居中分隔行，
    /// `details` 存压缩前后 token 数（见 `message_format::parse_compaction_sizes`）。
    ContextCompacted,
    /// 上下文已清空（`/clear`）：画成整宽分隔线。
    ContextCleared,
    /// 消息没发出去（连接 / 握手失败）：画在用户气泡下方的投递失败行，带重试 / 编辑 / 忽略。
    SendFailed,
    /// 要完全访问、CLI 没切进去，退到了别的档（orca `claude-full-access-refusal-notice.ts`）：
    /// 普通警告行，不带动作。用户之后改选别的档时就地改成一行说明（[`DriverEvent::PermissionFallbackSettled`]）。
    PermissionFallback,
}

impl<'de> Deserialize<'de> for NoticeKind {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(match raw.as_str() {
            "authRequired" => Self::AuthRequired,
            "processExited" => Self::ProcessExited,
            "rateLimited" => Self::RateLimited,
            "quotaExceeded" => Self::QuotaExceeded,
            "contextFull" => Self::ContextFull,
            "modelUnavailable" => Self::ModelUnavailable,
            "sessionNotRestored" => Self::SessionNotRestored,
            "compactFailed" => Self::CompactFailed,
            "interruptedOnRestart" => Self::InterruptedOnRestart,
            "approvalDecision" => Self::ApprovalDecision,
            "contextCompacted" => Self::ContextCompacted,
            "contextCleared" => Self::ContextCleared,
            "sendFailed" => Self::SendFailed,
            "permissionFallback" => Self::PermissionFallback,
            _ => Self::Generic,
        })
    }
}

/// 通知条右侧一键动作（§5.5）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NoticeAction {
    SignIn,
    Retry,
    UpdateCli,
    Continue,
}

/// 审批记录行的结论（orca `NativeChatApprovalRecordTone` + 句式）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ApprovalRecordTone {
    /// 「You allowed <tool>」。
    Allowed,
    /// 「You allowed <tool> for this session」。
    AllowedForSession,
    /// 「You denied <tool>」。
    Denied,
    /// 「Request for <tool> cancelled」（✕ / Esc 取消了回合）。
    Cancelled,
}

/// 计划审批的结论。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PlanRecordOutcome {
    Approved,
    KeepPlanning,
    Cancelled,
}

/// 提问回执里的一题。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct QuestionRecordAnswer {
    pub question: String,
    /// 空串 = 跳过 / 空答案（回执显示「Empty answer」）。
    pub answer: String,
    /// 秘密答案：回执不回显原文。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
}

/// 交互卡答完后留在时间线上的结构化记录（存在 `SystemNotice.record`；旧版本不认识这个字段，
/// 照旧显示 `text` 那句英文兜底）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum InteractionRecord {
    /// 工具审批：一行弱色记录（orca `NativeChatApprovalRecord`）。
    Approval {
        tone: ApprovalRecordTone,
        /// 工具名（行内 chip）。
        tool: String,
        /// 命令 / 路径等请求正文，展开后显示。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        /// agent 给的理由（Reason）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// 用户随拒绝写的话，显示在行下。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        said: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_ms: Option<i64>,
    },
    /// 计划审批：保留完整回执（标题、计划前 3 行、结论与时间）。
    Plan {
        outcome: PlanRecordOutcome,
        #[serde(default)]
        plan: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        said: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_ms: Option<i64>,
    },
    /// 提问回执：「Asked:」+ 每题答案 + 「Resolved · Answered on this computer · 时间」。
    Questions {
        #[serde(default)]
        answers: Vec<QuestionRecordAnswer>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        cancelled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_ms: Option<i64>,
    },
}

/// 时间线上的原子展示条目。
// 不 Box `ToolCall`：它是落盘 / 跨 crate 的 serde 类型，构造与解构点遍布三个 crate，换 Box 改动面过大
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum TimelineItem {
    UserMessage {
        id: String,
        text: String,
        #[serde(default)]
        attachments: Vec<MessageAttachment>,
        #[serde(default)]
        reply_to: Option<ReplyQuote>,
    },
    Thinking {
        id: String,
        #[serde(default)]
        text: String,
        #[serde(default)]
        estimated_tokens: Option<u64>,
        #[serde(default)]
        duration_ms: Option<u64>,
        #[serde(default)]
        finished: bool,
        /// 子代理自己的思考：归属的 Task 工具调用 id（同 `ToolCall::parent_tool_use_id`）。
        /// 主线思考为 `None`；带归属的条目不进主时间线，留给子代理视图。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tool_use_id: Option<String>,
    },
    AssistantText {
        id: String,
        #[serde(default)]
        markdown: String,
        #[serde(default)]
        finished: bool,
        /// 子代理自己的正文：归属的 Task 工具调用 id。主线回复为 `None`；带归属的条目
        /// 不拼进主回复、不算「最终答案」。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tool_use_id: Option<String>,
    },
    ToolCall {
        id: String,
        #[serde(default)]
        category: ToolCategory,
        name: String,
        #[serde(default)]
        summary: String,
        #[serde(default)]
        input_json: String,
        #[serde(default)]
        output_text: String,
        #[serde(default)]
        file_diff: Option<InlineFileDiff>,
        #[serde(default)]
        status: ToolStatus,
        #[serde(default)]
        exit_code: Option<i32>,
        #[serde(default)]
        duration_ms: Option<u64>,
        #[serde(default)]
        started_at_ms: Option<i64>,
        /// 子代理归属标识（D4：Claude `--forward-subagent-text` 的 `parent_tool_use_id`）。
        #[serde(default)]
        parent_tool_use_id: Option<String>,
        /// 驱动补报的附加展示数据（看过的图片、网页搜索结果、子代理元数据）。
        #[serde(default, skip_serializing_if = "ToolCallMeta::is_empty")]
        meta: ToolCallMeta,
    },
    Plan {
        id: String,
        #[serde(default)]
        steps: Vec<PlanStep>,
        /// 上一版任务列表快照，供时间线行内增量展示（Added / Started / Completed）。
        #[serde(default)]
        prev_steps: Vec<PlanStep>,
    },
    SystemNotice {
        id: String,
        level: NoticeLevel,
        text: String,
        #[serde(default)]
        notice_kind: NoticeKind,
        #[serde(default)]
        details: Option<String>,
        #[serde(default)]
        action: Option<NoticeAction>,
        /// 交互卡答完留下的结构化记录（审批记录行 / 计划回执 / 提问回执）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        record: Option<InteractionRecord>,
    },
}

impl TimelineItem {
    pub fn id(&self) -> &str {
        match self {
            Self::UserMessage { id, .. }
            | Self::Thinking { id, .. }
            | Self::AssistantText { id, .. }
            | Self::ToolCall { id, .. }
            | Self::Plan { id, .. }
            | Self::SystemNotice { id, .. } => id,
        }
    }

    /// 子代理（Claude `Task` 派出的子 agent）自己产出的条目归属的 Task 工具调用 id；
    /// 主线条目为 `None`。
    pub fn subagent_parent(&self) -> Option<&str> {
        match self {
            Self::Thinking {
                parent_tool_use_id, ..
            }
            | Self::AssistantText {
                parent_tool_use_id, ..
            }
            | Self::ToolCall {
                parent_tool_use_id, ..
            } => parent_tool_use_id.as_deref(),
            Self::UserMessage { .. } | Self::Plan { .. } | Self::SystemNotice { .. } => None,
        }
    }

    /// 子代理自己的正文 / 思考：不进主回复，也不算主线的「最终答案」。
    pub fn is_subagent_prose(&self) -> bool {
        matches!(
            self,
            Self::Thinking {
                parent_tool_use_id: Some(_),
                ..
            } | Self::AssistantText {
                parent_tool_use_id: Some(_),
                ..
            }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
pub struct AgentTurn {
    pub id: String,
    pub seq: u64,
    pub status: TurnStatus,
    pub started_at_ms: i64,
    pub completed_at_ms: Option<i64>,
    pub items: Vec<TimelineItem>,
    pub turn_diff: Option<TurnDiffRef>,
    pub cost_usd: Option<f64>,
    /// 驱动侧「截断到本回合为止」的锚点（Claude：本回合最后一条主线 assistant 消息的 transcript
    /// uuid，交给 `--resume-session-at`）。Codex 直接用 [`Self::id`]（`thread/fork` 的 `lastTurnId`），
    /// Antigravity 没有截断能力，二者都不填。
    pub cli_anchor: Option<String>,
}

/// 「回到此处」截断对话后，下次连接驱动时怎么续上下文。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum PendingRewind {
    /// 从保留下来的最后一个回合 fork 出新的 CLI 会话（Codex `thread/fork` + `lastTurnId`，
    /// Claude `--resume --fork-session --resume-session-at`）。原会话不动。
    Fork {
        anchor: String,
        /// 从哪个 CLI 会话 fork（「Fork from this response」分叉出的新会话自己还没有 CLI id，
        /// 记的是源会话的）；缺省 = 本会话自己的 `cli_session_id`（「回到此处」）。
        /// 前向兼容：旧版本读到不认识的字段忽略，退化成开新上下文。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_cli_session_id: Option<String>,
    },
    /// 开全新的 CLI 会话：截断点之前没有回合，或驱动不支持按回合截断（Antigravity）、
    /// 或拿不到锚点。
    Fresh,
}

impl PendingRewind {
    /// 截断到 `kept_last` 为止（`None` = 一个回合都不留）时应留下的续接意图。
    pub fn after_truncation(driver: AgentDriverKind, kept_last: Option<&AgentTurn>) -> Self {
        match kept_last.and_then(|t| t.fork_anchor(driver)) {
            Some(anchor) => Self::Fork {
                anchor: anchor.to_string(),
                source_cli_session_id: None,
            },
            None => Self::Fresh,
        }
    }

    /// 截断点之前还有回合，却只能开新上下文——agent 会忘掉保留下来的那些回合，需要明确告诉用户。
    pub fn loses_kept_context(&self, kept_any: bool) -> bool {
        kept_any && matches!(self, Self::Fresh)
    }
}

impl AgentTurn {
    /// 让驱动「从本回合结束处」续上上下文所需的锚点；拿不到就只能开新上下文。
    /// - Codex：真实回合 id（宿主乐观占位的 `optimistic-*`、首屏回放的 `hist-*` 都不是 Codex 认的 id）；
    /// - Claude：[`Self::cli_anchor`]；
    /// - Antigravity：ACP 没有按回合截断的能力，恒为 `None`；
    /// - pi：与 orca 同口径走「可移植」回退（新上下文），恒为 `None`。
    pub fn fork_anchor(&self, driver: AgentDriverKind) -> Option<&str> {
        match driver {
            AgentDriverKind::CodexAppServer => Some(self.id.as_str()).filter(|id| {
                !id.is_empty() && !id.starts_with("optimistic-") && !id.starts_with("hist-")
            }),
            AgentDriverKind::ClaudeStream => self.cli_anchor.as_deref().filter(|a| !a.is_empty()),
            AgentDriverKind::AgyAcp | AgentDriverKind::PiRpc => None,
        }
    }
}

/// 权限审批请求携带的展示载荷。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum ApprovalDetail {
    Command {
        command: String,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        reason: Option<String>,
    },
    FileChange {
        path: String,
        #[serde(default)]
        preview: String,
        #[serde(default)]
        reason: Option<String>,
    },
    Generic {
        #[serde(default)]
        description: String,
        #[serde(default)]
        input_json: String,
    },
}

/// 底层协议建议的「进阶放行策略」（如 Claude `setMode(acceptEdits)` 或 Codex `execpolicy_amendment`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalSuggestion {
    pub label: String,
    /// 驱动原样消费的序列化负载（JSON 字符串），避免领域层耦合各家专有字段。
    pub payload_json: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
pub struct InteractiveQuestionOption {
    pub label: String,
    pub description: String,
    /// 选项预览（Claude `AskUserQuestion` 单选题的 `options[].preview`：示意稿 / 代码片段），
    /// 原样按等宽显示，只在该选项被选中时出现（orca `NativeChatQuestionOption`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InteractiveQuestion {
    /// 协议侧用于回填 answers 的键（Codex 是 `id`，Claude `AskUserQuestion` 是 `question` 原文）。
    pub key: String,
    pub header: String,
    pub question: String,
    pub multi_select: bool,
    pub options: Vec<InteractiveQuestionOption>,
    /// 是否接受选项以外的手填答案（Codex `isOther`；没有选项的题恒可手填）。缺省 `true`：
    /// Claude 的 `AskUserQuestion` 总带「Other」。
    pub allow_other: bool,
    /// 手填答案是秘密（Codex `isSecret`）：输入框遮蔽显示，回执里不回显原文。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_secret: bool,
    /// 必答：没答就不让「Skip」越过（orca `askUnansweredRequired`）。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
    /// 手填答案是多行文本（Enter 换行，按钮提交）。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub multiline: bool,
    /// 手填框占位（缺省「Type your answer」）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
}

impl Default for InteractiveQuestion {
    fn default() -> Self {
        Self {
            key: String::new(),
            header: String::new(),
            question: String::new(),
            multi_select: false,
            options: Vec::new(),
            allow_other: true,
            is_secret: false,
            required: false,
            multiline: false,
            placeholder: None,
        }
    }
}

impl InteractiveQuestion {
    /// 卡上显示手填框（orca：`isOther` 或题目没有任何选项）。
    pub fn shows_answer_field(&self) -> bool {
        self.allow_other || self.options.is_empty()
    }

    /// 单选且至少一个选项带预览：选中只是选中，不自动跳题，数字键只聚焦该行（orca
    /// `askQuestionShowsPreviews`）。
    pub fn shows_previews(&self) -> bool {
        !self.multi_select && self.options.iter().any(|o| o.preview.is_some())
    }
}

/// 等待用户操作的挂起交互（非空时会话进入 Attention 黄灯态）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum PendingInteraction {
    ToolApproval {
        request_id: String,
        #[serde(default)]
        tool_use_id: Option<String>,
        tool_name: String,
        title: String,
        detail: ApprovalDetail,
        #[serde(default)]
        suggestions: Vec<ApprovalSuggestion>,
        /// D5：协议给出的决策/拦截理由（Reason）。
        #[serde(default)]
        decision_reason: Option<String>,
        /// D5：被拦截访问的文件或目录路径（Needs access to）。
        #[serde(default)]
        blocked_path: Option<String>,
        /// Codex 请求声明可选的决定（`availableDecisions`：accept / acceptForSession / decline /
        /// cancel，按声明顺序）；空 = 没声明，四项全给（orca `codexApprovalOptions`）。
        /// 前向兼容：旧数据没有这个字段，读出来是空。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        available_decisions: Vec<String>,
    },
    /// D5 / §5.4：Claude `ExitPlanMode` 计划审批请求。
    PlanApproval {
        request_id: String,
        #[serde(default)]
        tool_use_id: Option<String>,
        #[serde(default)]
        plan_markdown: String,
        /// 批准后恢复进入 Plan 前的原权限模式。
        #[serde(default)]
        restore_mode: Option<PermissionMode>,
    },
    UserQuestion {
        request_id: String,
        #[serde(default)]
        tool_use_id: Option<String>,
        questions: Vec<InteractiveQuestion>,
    },
}

impl PendingInteraction {
    pub fn request_id(&self) -> &str {
        match self {
            Self::ToolApproval { request_id, .. }
            | Self::PlanApproval { request_id, .. }
            | Self::UserQuestion { request_id, .. } => request_id,
        }
    }

    pub fn attention_cause(&self) -> &'static str {
        match self {
            Self::ToolApproval { .. } | Self::PlanApproval { .. } => "PermissionRequest",
            Self::UserQuestion { .. } => "Elicitation",
        }
    }
}

/// 用户对权限审批的决定。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum ApprovalDecision {
    AllowOnce,
    AllowForSession,
    /// 采用协议给出的某条建议策略（下标或序列化负载）。
    AllowWithSuggestion {
        payload_json: String,
    },
    Deny {
        #[serde(default)]
        reason: Option<String>,
    },
    CancelTurn,
}

/// 用户对交互请求的回复。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum InteractionReply {
    Approval {
        request_id: String,
        decision: ApprovalDecision,
    },
    QuestionAnswers {
        request_id: String,
        /// `question.key` -> 选中项标签（多选以 `", "` 拼装或各自驱动解析）。
        answers: HashMap<String, String>,
    },
}

/// 单个 GUI Agent 会话的权威状态快照。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentThreadState {
    pub id: AgentSessionId,
    pub project_id: String,
    pub driver: AgentDriverKind,
    pub cwd: PathBuf,
    #[serde(default)]
    pub worktree_branch: Option<String>,
    #[serde(default)]
    pub cli_session_id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub custom_title: bool,
    #[serde(default)]
    pub model: Option<String>,
    /// 当前选中的推理强度档位（如 `"low"` / `"medium"` / `"high"` / `"xhigh"` / `"max"`）。
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub permission_mode: PermissionMode,
    /// 进入 `PermissionMode::Plan` 前的原权限模式，计划批准后自动恢复（§5.4）。
    #[serde(default)]
    pub pre_plan_mode: Option<PermissionMode>,
    #[serde(default)]
    pub status: AgentRunStatus,
    /// 运行中限流/重试横幅文案（显示在活动行，回合结束自动清空）。
    #[serde(default)]
    pub rate_limit_banner: Option<String>,
    /// 运行中限流重试的结构化状态（活动行倒计时 / 次数 / Server busy 用），清空时机同
    /// `rate_limit_banner`，另外流式内容恢复（正文 / 思考 / 工具开始）时也清空（orca 口径）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_retry: Option<RateLimitRetry>,
    /// CLI 正在压缩上下文（活动行画「Compacting context…」压缩行）。回合结束 / 进程退出清空。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacting: bool,
    #[serde(default)]
    pub capabilities: DriverCapabilities,
    #[serde(default)]
    pub available_models: Vec<ModelOption>,
    /// 当前会话 / 当前模型可用的推理强度选项（ACP 随 `configOptions` 实时更新；Codex/Claude 随所选模型同步）。
    #[serde(default)]
    pub available_efforts: Vec<EffortOption>,
    #[serde(default)]
    pub available_commands: Vec<SlashCommandOption>,
    /// 当前会话工作目录与驱动可用的 Skills（供 `/` 与 `$` 补全菜单以及 Claude 派发使用）。
    #[serde(default)]
    pub available_skills: Vec<SkillOption>,
    #[serde(default)]
    /// 历史分页标记（§5.1）：`true` 表示 `agent_sessions.db` 中还有更早回合未载入内存。
    pub has_older_turns: bool,
    pub turns: Vec<AgentTurn>,
    #[serde(default)]
    pub pending_interactions: Vec<PendingInteraction>,
    #[serde(default)]
    pub queued_prompts: Vec<QueuedPrompt>,
    /// §5.6：回合失败时自动暂停排队发送，待用户点击 Resume 或编辑/重发后恢复。
    #[serde(default)]
    pub queue_paused: bool,
    /// 正在编辑的那条排队消息（编辑租约，见 `agent_session::queue`）：自动冲刷排到它时停住，
    /// 既不发它、也不越过它发后面的；编辑结束（保存 / 取消）才放行。
    #[serde(default)]
    pub queue_edit_hold: Option<u64>,
    /// 有一次回合收尾的自动冲刷被编辑租约挡下了：租约放开时补发队首。
    #[serde(default)]
    pub queue_drain_blocked: bool,
    /// CLI 在后台跑着的命令 / 监视器 / 工作流（R4#43 名册；子代理不在这里，它们是时间线里的
    /// Task 调用）。只活在进程里，不落盘：进程退出时还在跑的记「已停止」，下一回合开始时清掉已结束的。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub background_tasks: Vec<super::background_tasks::BackgroundTask>,
    /// 「打断并发送」（orca `Interrupt & send`）：这条排队消息等当前回合被打断后立即发出
    /// （agent 不支持回合中插话时，插话 = 先取消当前回合再发）。回合一收尾就清。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_after_interrupt: Option<u64>,
    /// 下一条排队消息的 id（会话内自增；排队不落盘，重启后从 0 重新数即可）。
    #[serde(default)]
    pub next_queue_id: u64,
    #[serde(default)]
    pub usage: ThreadUsageSummary,
    #[serde(default)]
    pub last_error: Option<AgentErrorInfo>,
    /// 「回到此处」留下的续接意图，下次连接驱动时兑现、连上后清空。随会话落盘——
    /// 用户回退完直接关掉应用，重启后也不能接回包含被丢弃回合的旧会话。
    #[serde(default)]
    pub pending_rewind: Option<PendingRewind>,
    /// 本会话是从哪个会话「Fork from this response」分叉出来的（R3#34；落库 `fork_json`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<super::fork::ForkOrigin>,
    /// 会话目标（R5#7 / R1#45，见 `thread_goal`；落 `extras_json.threadGoal`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_goal: Option<super::thread_goal::ThreadGoal>,
    /// 还等着用户答的异步提问（R4#22，见 `async_questions`；落 `extras_json.asyncQuestions`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub async_questions: Vec<super::async_questions::AsyncQuestionSet>,
    /// agent 猜的下一句（R1#42，见 `prompt_suggestion`）：只活在内存里，不落库。
    #[serde(skip)]
    pub prompt_suggestion: Option<super::prompt_suggestion::PromptSuggestion>,
    /// 当前订阅额度快照（5h / 7d 等，来自驱动响应或账户额度查询；只活在内存里，不落库）。
    #[serde(skip)]
    pub subscription_quota: Option<super::subscription_quota::SubscriptionQuota>,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl AgentThreadState {
    pub fn new(
        id: AgentSessionId,
        project_id: String,
        driver: AgentDriverKind,
        cwd: PathBuf,
        worktree_branch: Option<String>,
        now_ms: i64,
    ) -> Self {
        Self {
            id,
            project_id,
            driver,
            cwd,
            worktree_branch,
            cli_session_id: None,
            title: format!("{} 会话", driver.label()),
            custom_title: false,
            model: None,
            reasoning_effort: None,
            permission_mode: PermissionMode::Manual,
            pre_plan_mode: None,
            status: AgentRunStatus::Detached,
            rate_limit_banner: None,
            rate_limit_retry: None,
            compacting: false,
            capabilities: driver.default_capabilities(),
            available_models: Vec::new(),
            available_efforts: Vec::new(),
            available_commands: Vec::new(),
            available_skills: Vec::new(),
            has_older_turns: false,
            turns: Vec::new(),
            pending_interactions: Vec::new(),
            queued_prompts: Vec::new(),
            queue_paused: false,
            queue_edit_hold: None,
            queue_drain_blocked: false,
            background_tasks: Vec::new(),
            send_after_interrupt: None,
            next_queue_id: 0,
            usage: ThreadUsageSummary::default(),
            last_error: None,
            pending_rewind: None,
            forked_from: None,
            thread_goal: None,
            async_questions: Vec::new(),
            prompt_suggestion: None,
            subscription_quota: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        }
    }

    /// 还能换工作目录吗：会话还没开始（输入框底部的工作目录芯片只在这时可选 worktree）。
    ///
    /// CLI 会话按工作目录记账（Claude 的 transcript 在 `~/.claude/projects/<编码目录>/`），开聊
    /// 之后再换目录，续接就找不到原会话。「开始」= 有过回合（含库里没载入的）、排着消息、
    /// 正在跑、是分叉 / 回退续接出来的，或 Claude 已有 CLI 会话 id（Claude 只在发过第一条消息
    /// 后才回报 id，有 id 就是从历史续接来的；Codex / pi 预热连上就有 id，空会话照样能换）。
    pub fn workspace_switchable(&self) -> bool {
        self.turns.is_empty()
            && !self.has_older_turns
            && self.queued_prompts.is_empty()
            && self.forked_from.is_none()
            && self.pending_rewind.is_none()
            && !matches!(
                self.status,
                AgentRunStatus::Working | AgentRunStatus::Stopping
            )
            && !(self.driver == AgentDriverKind::ClaudeStream && self.cli_session_id.is_some())
    }

    /// 是否有挂起待办（权限审批或提问），决定五档状态灯是否点亮黄灯。
    pub fn needs_attention(&self) -> bool {
        !self.pending_interactions.is_empty()
    }

    /// 映射到五档 `StatusLight`（与终端页签、项目树、标题栏胶囊统一口径）。
    pub fn status_light(&self) -> StatusLight {
        StatusLight::of(self.status.to_pane_status(), self.needs_attention())
    }

    /// 关闭页签前是否需要二次确认（运行中 / 正在停止 / 有未决审批）。
    pub fn requires_close_confirm(&self) -> bool {
        matches!(
            self.status,
            AgentRunStatus::Working | AgentRunStatus::Stopping
        ) || self.needs_attention()
    }

    /// 查找与当前 `model` 对应的 `ModelOption`（优先精确匹配 `id`，其次匹配非 `default` 的 `resolved_id`）。
    pub fn active_model_option(&self) -> Option<&ModelOption> {
        let cur = self.model.as_deref()?.trim();
        if cur.is_empty() {
            return None;
        }
        if let Some(exact) = self
            .available_models
            .iter()
            .find(|m| m.id.eq_ignore_ascii_case(cur))
        {
            return Some(exact);
        }
        if let Some(non_default) = self.available_models.iter().find(|m| {
            !m.id.eq_ignore_ascii_case("default")
                && m.resolved_id
                    .as_deref()
                    .is_some_and(|r| r.eq_ignore_ascii_case(cur))
        }) {
            return Some(non_default);
        }
        self.available_models.iter().find(|m| {
            m.resolved_id
                .as_deref()
                .is_some_and(|r| r.eq_ignore_ascii_case(cur))
        })
    }

    /// 供底部 Composer 显示的友好模型名（命中目录时返回 `label`，否则回落原始 ID）。
    ///
    /// 目录要等 CLI 连上才有：重启后还没唤醒的 Claude 会话手里只有原始 ID（`claude-haiku-5-5`），
    /// 按 orca 的静态目录（`CLAUDE_SESSION_OPTION_CATALOG` 只列 Fable / Opus / Sonnet / Haiku 四个
    /// 家族别名）认出家族名，与连上之后 CLI 目录给的名字一致。
    pub fn display_model_label(&self) -> Option<String> {
        if let Some(opt) = self.active_model_option() {
            return Some(opt.label.clone());
        }
        let raw = self.model.clone().filter(|s| !s.trim().is_empty())?;
        Some(claude_family_label(&raw).map(String::from).unwrap_or(raw))
    }

    /// 供底部 Composer 显示的友好推理强度名（命中 `available_efforts` 返回 `label`，否则格式化原 ID）。
    pub fn display_effort_label(&self) -> Option<String> {
        let cur = self.reasoning_effort.as_deref()?.trim();
        if cur.is_empty() {
            return None;
        }
        if let Some(opt) = self
            .available_efforts
            .iter()
            .find(|e| e.id.eq_ignore_ascii_case(cur))
        {
            return Some(opt.label.clone());
        }
        Some(format_effort_label(cur))
    }
}

/// Claude 模型 ID / 别名 → orca 静态目录里的家族名（`claude-haiku-5-5`、`haiku`、
/// `claude-opus-5-5[1m]` → Haiku / Opus）；认不出的返回 `None`。
pub fn claude_family_label(model: &str) -> Option<&'static str> {
    let id = model.trim().to_ascii_lowercase();
    let rest = id.strip_prefix("claude-").unwrap_or(&id);
    let family = rest.split(['-', '[', '@']).next().unwrap_or("");
    match family {
        "fable" => Some("Fable"),
        "opus" => Some("Opus"),
        "sonnet" => Some("Sonnet"),
        "haiku" => Some("Haiku"),
        _ => None,
    }
}

/// 回合收尾原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnOutcome {
    Completed,
    Interrupted,
    Failed,
}

/// 底层协议驱动向状态归并器发射的统一事件流。
#[derive(Clone, Debug, PartialEq)]
pub enum DriverEvent {
    Connecting,
    /// 拉起 / 握手没成（CLI 起不来、initialize 超时等）：从「连接中」落到错误态。只收状态，
    /// 不往时间线里放东西 —— 怎么告诉用户由发起连接的那条路决定（发消息的收成投递失败，
    /// 后台热连的放一条「连接失败」通知）。
    ConnectFailed {
        message: String,
    },
    /// 宿主已下发中断指令、等待底层进程收尾（§5.5）。
    Stopping,
    Initialized {
        cli_session_id: Option<String>,
        model: Option<String>,
        effort: Option<String>,
        permission_mode: Option<PermissionMode>,
        models: Vec<ModelOption>,
        efforts: Vec<EffortOption>,
        commands: Vec<SlashCommandOption>,
        skills: Vec<SkillOption>,
    },
    /// 协议动态刷新配置项（如 ACP `config_option_update` / `session/set_config_option` 返回值）。
    ConfigOptionsUpdated {
        model: Option<String>,
        effort: Option<String>,
        models: Option<Vec<ModelOption>>,
        efforts: Option<Vec<EffortOption>>,
        permission_mode: Option<PermissionMode>,
    },
    /// 协议异步刷新斜杠命令列表（如 ACP `available_commands_update`）。
    CommandsUpdated(Vec<SlashCommandOption>),
    /// 刷新当前会话可用的 Skills 列表（冷态预扫、握手补齐、或 `/reload-skills` 后触发）。
    SkillsUpdated(Vec<SkillOption>),
    /// agent 自己换了工作目录（Claude `EnterWorktree` / `ExitWorktree`，或主线 `system/init`
    /// 报的 cwd 与会话记的不同）。会话 `cwd` 跟着走：Claude 进 worktree 后会把 transcript 整份
    /// 搬进 worktree 路径的桶，下次 `--resume` 必须在新目录里起；界面上的工作目录芯片与
    /// worktree 项目的「关联」也按它算。
    WorkingDirectoryChanged {
        cwd: PathBuf,
    },
    /// 恢复历史时一次灌入历史回合（如 Codex `thread/resume` 或本地历史回放）。
    HistoryLoaded {
        cli_session_id: String,
        turns: Vec<AgentTurn>,
    },
    /// 记录当前（最后一个）回合的驱动侧截断锚点，见 [`AgentTurn::cli_anchor`]。
    TurnAnchor {
        anchor: String,
    },
    TurnStarted {
        turn_id: String,
        user_submission: Option<ComposerSubmission>,
        now_ms: i64,
    },
    ThinkingDelta {
        item_id: String,
        delta: String,
    },
    ThinkingTokens {
        item_id: String,
        estimated_tokens: u64,
    },
    ThinkingFinished {
        item_id: String,
        duration_ms: Option<u64>,
    },
    TextDelta {
        item_id: String,
        delta: String,
    },
    TextReplaced {
        item_id: String,
        markdown: String,
        finished: bool,
    },
    /// 子代理（Claude `Task` / `Agent` 派出的子 agent）自己的正文 / 思考。`event` 是普通的
    /// `TextDelta` / `TextReplaced` / `ThinkingDelta` / `ThinkingFinished`；新建的条目记下
    /// `parent_tool_use_id`（挂到那个 Task 调用名下），不拼进主回复。其它事件原样归约。
    SubagentContent {
        parent_tool_use_id: String,
        event: Box<DriverEvent>,
    },
    ToolStarted {
        item_id: String,
        name: String,
        summary: String,
        input_json: String,
        file_diff: Option<InlineFileDiff>,
        started_at_ms: Option<i64>,
        parent_tool_use_id: Option<String>,
    },
    ToolOutputDelta {
        item_id: String,
        delta: String,
    },
    ToolCompleted {
        item_id: String,
        output_text: Option<String>,
        file_diff: Option<InlineFileDiff>,
        status: ToolStatus,
        exit_code: Option<i32>,
        duration_ms: Option<u64>,
    },
    /// 驱动给某个工具调用补报附加数据（看过的图片 / 搜索结果 / 子代理元数据），并进
    /// `ToolCall.meta`。找不到这个调用就丢掉。
    ToolMetaUpdated {
        item_id: String,
        meta: ToolCallMeta,
    },
    /// 后台任务（命令 / 监视器 / 工作流）开始或状态变化：按 `task_id` 并进
    /// `AgentThreadState::background_tasks`（见 [`super::background_tasks::upsert_background_task`]）。
    BackgroundTaskUpdated(super::background_tasks::BackgroundTask),
    PlanUpdated {
        item_id: String,
        steps: Vec<PlanStep>,
    },
    TurnDiffUpdated {
        /// 差异属于哪个回合（[`AgentTurn::seq`]）；`None` = 当前回合。回合后的快照是异步拍的，
        /// 拍完时排队的下一回合多半已经开了，不能按「当前」认。
        turn_seq: Option<u64>,
        diff: TurnDiffRef,
    },
    InteractionRequested(PendingInteraction),
    InteractionResolved {
        request_id: String,
        denied: bool,
        summary_text: Option<String>,
        /// 结构化记录（有它时时间线按 orca 记录行 / 回执渲染，`summary_text` 只作旧版兜底文本）。
        record: Option<InteractionRecord>,
    },
    ModeChanged(PermissionMode),
    /// Plan 模式期间在权限选择器里改了权限档：只改「退出 Plan 后回到的那一档」
    /// （orca 的 Plan 是独立的 interactionMode 维度，权限选择器显示与修改的是底下那一档）。
    /// 不在 Plan 模式时忽略。
    PlanBaseModeChanged(PermissionMode),
    /// 用户改选了完全访问以外的档：还挂着的「完全访问没切进去」警告（[`NoticeKind::PermissionFallback`]）
    /// 文案已不成立，就地改成这句说明（降为 Info）。没有挂着的警告时什么都不做。
    PermissionFallbackSettled {
        text: String,
    },
    ModelChanged(String),
    EffortChanged(Option<String>),
    UsageUpdated {
        input_tokens: Option<u64>,
        output_tokens: Option<u64>,
        cache_read_tokens: Option<u64>,
        turn_cost_usd: Option<f64>,
        total_cost_usd: Option<f64>,
        /// D7：当前上下文已用 token 数。
        context_used_tokens: Option<u64>,
        /// D7：当前模型上下文窗口大小（tokens）。
        context_window_tokens: Option<u64>,
    },
    /// 结构化上下文窗口用量状态机事件（对齐 orca `AgentSessionContextUsage`）。
    ContextUsageUpdated(super::context_usage::ContextUsageUpdate),
    Notice {
        level: NoticeLevel,
        text: String,
    },
    StructuredNotice {
        level: NoticeLevel,
        kind: NoticeKind,
        text: String,
        details: Option<String>,
        action: Option<NoticeAction>,
    },
    /// D6：限流或自动重试事件（同时刷新活动行与时间线通知）。
    RateLimited {
        message: String,
        retry_attempt: Option<u32>,
        max_attempts: Option<u32>,
        details: Option<String>,
        /// 下一次重试的时刻（Unix 毫秒；驱动按 `retry_delay_ms` 算），活动行倒计时用。
        retry_at_ms: Option<i64>,
        /// 服务端繁忙（5xx / overloaded）而不是限流（429）：活动行文案用「Server busy」。
        server_busy: bool,
    },
    /// CLI 开始 / 结束压缩上下文（Claude `system/status=compacting`、Codex `contextCompaction`）。
    /// 压缩完成后的「Context compacted」分隔行由 `StructuredNotice{kind: ContextCompacted}` 另报。
    Compacting {
        active: bool,
    },
    /// 宿主管的目标快照（Codex `thread/goal/updated` / `thread/goal/cleared`、`thread/goal/set`
    /// 的回包）；`None` = 目标没了。
    ThreadGoalUpdated {
        goal: Option<super::thread_goal::ThreadGoal>,
    },
    /// Claude `/goal` 的合成回复：`Some` = 目标在跑（新设或仍是这个），`None` = 清掉了。
    ClaudeGoalReported {
        objective: Option<String>,
        now_ms: i64,
    },
    /// Claude 注入的「Stop hook feedback:」用户消息（目标检查或别的 Stop hook 反馈），原文。
    StopHookFeedback {
        text: String,
    },
    /// Codex 的异步提问（`agentMessage.delivery == "async"`）：回合不等，用户下一条消息作答。
    AsyncQuestionsAsked {
        item_id: String,
        questions: Vec<super::async_questions::AsyncQuestion>,
    },
    /// 用户在卡片上点了「跳过」（或已作答）：收起全部异步提问。
    AsyncQuestionsDismissed,
    /// agent 猜的下一句（Claude `prompt_suggestion` / Codex `thread/sample`）。回合进行中到的不算。
    PromptSuggestion(super::prompt_suggestion::PromptSuggestion),
    /// 作废当前建议（关了「提示建议」设置）。
    PromptSuggestionCleared,
    /// 驱动回报的订阅额度快照（Claude `rate_limit_event` / `get_usage`，
    /// Codex `account/rateLimits/updated` / `account/rateLimits/read`，AGY `agy usage --json`）。
    SubscriptionQuotaUpdated(super::subscription_quota::SubscriptionQuota),
    TurnCompleted {
        outcome: TurnOutcome,
        error: Option<AgentErrorInfo>,
        cost_usd: Option<f64>,
        now_ms: i64,
    },
    AuthExpired {
        message: String,
    },
    /// 底层进程退出。`graceful` 为 `true`（空闲回收或宿主关闭 stdin）时仅回落 `Detached`，不标错。
    ProcessExited {
        graceful: bool,
        exit_code: Option<i32>,
        stderr_tail: Option<String>,
    },
}
