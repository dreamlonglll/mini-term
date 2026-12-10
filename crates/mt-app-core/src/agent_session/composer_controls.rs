//! 输入框控件行的纯规则（B4，对齐 orca `NativeChatComposerActions` / `NativeChatComposerToolbar`
//! / `use-native-chat-steer-chord-preview` / `native-chat-composer-placeholder`）：
//! - 发送 / 停止合一圆钮：运行中且输入为空时是 Stop，否则是 Send（运行中有输入也只放 Send，Esc 照样停）；
//! - 运行中 Ctrl/Cmd+Enter 的另一种发送方式（排队 ↔ 插话；不支持插话的 agent 插话 = 「打断并发送」）；
//! - 单独按住 Ctrl/Cmd ≥150ms 时主钮临时改形（Queue / Steer / Steer queued / Interrupt & send）；
//! - 占位文案（运行中不变，停止中「停止后排队」，编辑排队消息「Edit message」）；
//! - 控件行按宽度分级收缩：先 compact（文字隐藏），再按优先级从低到高收进「…」。

use super::model::AgentRunStatus;

/// 按住修饰键多久才预览（orca `NATIVE_CHAT_STEER_CHORD_HOLD_MS`）：Ctrl+C / Ctrl+V 这类快和弦不闪。
pub const STEER_CHORD_HOLD_MS: u64 = 150;

/// 运行中 Ctrl/Cmd+Enter 的「另一种」发送方式（orca `NativeChatFollowUpBehavior`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowUpBehavior {
    Queue,
    /// 插话；agent 不支持回合中插话时是「打断并发送」（见 [`ComposerSendState::steer_interrupts`]）。
    Steer,
}

/// 按住 Ctrl/Cmd 时主钮改成的样子（orca `NativeChatSteerChordPreview`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SteerPreview {
    Queue,
    Steer,
    /// 输入框为空：把排队队首立即发出（插话或打断并发送）。
    SteerQueued,
}

/// 主圆钮此刻的身份。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrimaryButton {
    /// 发送（`disabled`：没有可发的内容或被挡下）。
    Send { disabled: bool },
    /// 停止（`stopping`：停止请求已发出，按钮禁用并写「Stopping…」）。
    Stop { stopping: bool },
}

/// 输入框发送语义的一帧快照。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ComposerSendState {
    pub primary: PrimaryButton,
    /// 运行中 Ctrl/Cmd+Enter 与 Enter 不同时，它做什么（空闲 / 停止中为 `None`）。
    pub alternate: Option<FollowUpBehavior>,
    /// 插话要先取消当前回合（agent 不支持回合中插话）：插话相关文案与改形写成「Interrupt & send」。
    pub steer_interrupts: bool,
}

/// 发送语义的输入。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ComposerSendInput {
    pub status: AgentRunStatus,
    pub can_steer: bool,
    /// 输入框里有文字或附件。
    pub has_draft: bool,
    /// 有挡住发送的原因（缺图、粘贴中…），Send 禁用。
    pub blocked: bool,
    /// 配置「运行中 Enter 排队」（默认开：Enter 排队、Ctrl+Enter 插话）。
    pub enter_to_queue: bool,
}

/// 算这一帧的发送语义（orca `NativeChatComposerActions` 的 `stops` / `alternateSend` / `steerInterrupts`）。
pub fn composer_send_state(input: ComposerSendInput) -> ComposerSendState {
    let stopping = input.status == AgentRunStatus::Stopping;
    let working = matches!(
        input.status,
        AgentRunStatus::Working | AgentRunStatus::Stopping
    );
    let primary = if working && !input.has_draft {
        PrimaryButton::Stop { stopping }
    } else {
        PrimaryButton::Send {
            disabled: !input.has_draft || input.blocked,
        }
    };
    // 停止中发出的消息一律排进队列（「Queue a message to run after the stop」），没有另一种
    let alternate = (input.status == AgentRunStatus::Working).then_some(if input.enter_to_queue {
        FollowUpBehavior::Steer
    } else {
        FollowUpBehavior::Queue
    });
    ComposerSendState {
        primary,
        alternate,
        steer_interrupts: !input.can_steer,
    }
}

/// Enter（`ctrl_or_cmd = false`）/ Ctrl+Enter（`true`）在运行中各做什么：`enter_to_queue` 时
/// Enter 排队、Ctrl+Enter 插话，反之互换。停止中一律排队。
pub fn running_send_behavior(
    status: AgentRunStatus,
    enter_to_queue: bool,
    ctrl_or_cmd: bool,
) -> FollowUpBehavior {
    if status != AgentRunStatus::Working {
        return FollowUpBehavior::Queue;
    }
    if enter_to_queue == ctrl_or_cmd {
        FollowUpBehavior::Steer
    } else {
        FollowUpBehavior::Queue
    }
}

/// 按住 Ctrl/Cmd 已过 150ms 时主钮改成什么（orca `useNativeChatSteerChordPreview` 的 `preview`）：
/// 补全菜单开着时不改；有输入时是另一种发送方式；输入为空、运行中且有排队时是「立即发出队首」。
pub fn steer_chord_preview(
    held: bool,
    picker_open: bool,
    state: ComposerSendState,
    has_draft: bool,
    running_with_queue: bool,
) -> Option<SteerPreview> {
    if !held || picker_open {
        return None;
    }
    if has_draft {
        return state.alternate.map(|alt| match alt {
            FollowUpBehavior::Queue => SteerPreview::Queue,
            FollowUpBehavior::Steer => SteerPreview::Steer,
        });
    }
    running_with_queue.then_some(SteerPreview::SteerQueued)
}

/// 改形后的主钮读作「Interrupt & send」（插话要先打断当前回合）。
pub fn steer_preview_interrupts(preview: SteerPreview, state: ComposerSendState) -> bool {
    state.steer_interrupts && matches!(preview, SteerPreview::Steer | SteerPreview::SteerQueued)
}

/// Send 的悬停提示里那句快捷键说明（orca `alternate{Steer,Queue,Interrupt}Hint`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlternateSendHint {
    Steer,
    Queue,
    InterruptAndSend,
}

pub fn alternate_send_hint(state: ComposerSendState) -> Option<AlternateSendHint> {
    if matches!(state.primary, PrimaryButton::Stop { .. }) {
        return None;
    }
    state.alternate.map(|alt| match alt {
        FollowUpBehavior::Queue => AlternateSendHint::Queue,
        FollowUpBehavior::Steer if state.steer_interrupts => AlternateSendHint::InterruptAndSend,
        FollowUpBehavior::Steer => AlternateSendHint::Steer,
    })
}

/// 占位文案的种类（orca `nativeChatComposerPlaceholder`）：运行中不变；停止中发出的消息
/// 排进队列，写「停止后排队」。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComposerPlaceholder {
    Default,
    QueueAfterStop,
}

pub fn composer_placeholder(status: AgentRunStatus) -> ComposerPlaceholder {
    if status == AgentRunStatus::Stopping {
        ComposerPlaceholder::QueueAfterStop
    } else {
        ComposerPlaceholder::Default
    }
}

// ─── 模型 pill 与模型搜索 ───────────────────────────────────────

/// 模型 pill 上 effort 的短名（orca 选项值用短档名：Min / Low / Med / High / XHigh / Max）。
pub fn effort_short_label(id: &str) -> String {
    match id.trim().to_ascii_lowercase().as_str() {
        "none" | "off" => "Off".to_string(),
        "minimal" | "min" => "Min".to_string(),
        "low" => "Low".to_string(),
        "medium" | "med" => "Med".to_string(),
        "high" => "High".to_string(),
        "xhigh" => "XHigh".to_string(),
        "max" => "Max".to_string(),
        "ultra" => "Ultra".to_string(),
        _ => id.trim().to_string(),
    }
}

/// 模型 pill 的两段文字：模型名（正文色）+ 选项值（淡色，effort 短名）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelPillLabel {
    pub model: String,
    /// 空串 = 没有要显示的选项值。
    pub options: String,
}

/// 算模型 pill 的文字（orca `nativeChatModelPillLabel` + `nativeChatOptionValuesLabel`）。
/// effort 只要会话支持切换且有当前值就显示 —— 不要求档位目录已到（重启后目录还没回来时
/// 也不该把 effort 藏起来，B0 E2E「重启后 effort 不显示」）。
pub fn model_pill_label(
    state: &super::model::AgentThreadState,
    default_model: &str,
) -> ModelPillLabel {
    let model = state
        .display_model_label()
        .unwrap_or_else(|| default_model.to_string());
    let options = if state.capabilities.can_switch_effort {
        state
            .reasoning_effort
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(effort_short_label)
            .unwrap_or_default()
    } else {
        String::new()
    };
    ModelPillLabel { model, options }
}

/// 模型搜索的归一化：小写，去掉 `-_/.:` 与空白分隔（两个数字之间的分隔统一成 `.` 保留，
/// 免得 `4-5` 与 `45` 混成一个）。
fn normalize_model_search(text: &str) -> String {
    let chars: Vec<char> = text.to_lowercase().chars().collect();
    let mut out = String::with_capacity(chars.len());
    for (i, &c) in chars.iter().enumerate() {
        if matches!(c, '-' | '_' | '/' | '.' | ':') || c.is_whitespace() {
            let prev_digit = i > 0 && chars[i - 1].is_ascii_digit();
            let next_digit = chars.get(i + 1).is_some_and(|n| n.is_ascii_digit());
            if prev_digit && next_digit && !c.is_whitespace() {
                out.push('.');
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// 模型搜索匹配（orca `shared/native-chat/input/session-options/native-chat-model-search.ts`）：
/// 查询按空白拆成多个词，每个词（同样归一化）都要整个出现在某一个字段里；分隔符不计，字段之间
/// 不连读（归一化后的词不含空白，字段用空格隔开即可）。空查询全匹配。
pub fn model_search_matches_fields(query: &str, fields: &[&str]) -> bool {
    let hay = fields
        .iter()
        .map(|f| normalize_model_search(f))
        .collect::<Vec<_>>()
        .join(" ");
    query
        .split_whitespace()
        .map(normalize_model_search)
        .filter(|w| !w.is_empty())
        .all(|w| hay.contains(&w))
}

/// 只比对「显示名 + id」（没有完整模型选项时用）。
pub fn model_search_matches(query: &str, label: &str, id: &str) -> bool {
    model_search_matches_fields(query, &[label, id])
}

/// 一个模型选项是否命中搜索：orca 比对 id、显示名、描述三项（`nativeChatModelSearchIndex`）；
/// 这里另加别名解析到的实际模型 id —— Claude 目录里的 id 是别名（`opus`），完整型号
/// `claude-opus-5-5` 只在 `resolved_id` 里，不加的话搜「opus 5」一条都不出（B4 E2E）。
pub fn model_option_search_matches(query: &str, model: &super::model::ModelOption) -> bool {
    model_search_matches_fields(
        query,
        &[
            &model.id,
            &model.label,
            model.description.as_deref().unwrap_or(""),
            model.resolved_id.as_deref().unwrap_or(""),
        ],
    )
}

// ─── 菜单首字母跳转 ─────────────────────────────────────────────

/// 下拉菜单的首字母跳转：从当前项的下一项起（绕回）找第一项「某个名字以所按字符开头」的，
/// 同一字母连按就在同字母的几项间轮转。找不到返回 `None`（高亮不动）。
///
/// 口径来自 orca 权限下拉（`NC/session/options/controls/NativeChatPermissionModePicker.tsx`，
/// Radix `DropdownMenuRadioItem` 自带 typeahead，按渲染出来的文字匹配）。Radix 只认界面上的
/// 文字，中文界面下按 A / F 一项也匹配不上（B4 E2E）；这里每项可给多个名字 —— 界面语言的
/// 标签 + 英文标签，中文界面照样能按 A（Ask / Accept / Approve 轮转）、F（Full access）跳。
pub fn menu_typeahead_target(names: &[Vec<&str>], current: usize, key: &str) -> Option<usize> {
    let len = names.len();
    let needle = key.to_lowercase();
    if len == 0 || needle.chars().count() != 1 || needle.trim().is_empty() {
        return None;
    }
    let cur = current.min(len - 1);
    (1..=len).map(|step| (cur + step) % len).find(|&i| {
        names[i]
            .iter()
            .any(|n| n.trim_start().to_lowercase().starts_with(&needle))
    })
}

// ─── 控件行分级收缩 ─────────────────────────────────────────────

/// 控件行上的一个控件（宽度由调用方按当前字号算好）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToolbarControl {
    pub id: &'static str,
    /// 越小越先收进「…」；`None` = 钉在发送钮旁、不收（模型 pill）。
    pub priority: Option<u8>,
    pub width: f32,
    /// compact 档（文字隐藏只留图标）时的宽度。
    pub compact_width: f32,
}

/// 控件行的固定量（orca 工具条：左组 gap-0.5、右组 gap-1.5、两组之间 gap-2）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToolbarMetrics {
    pub available: f32,
    pub primary_width: f32,
    pub more_width: f32,
    pub left_gap: f32,
    pub right_gap: f32,
    pub group_gap: f32,
}

/// 控件行这一帧的排法。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolbarFit {
    pub compact: bool,
    /// 收进「…」的控件 id（按收起顺序）。
    pub hidden: Vec<&'static str>,
    /// 收完还放不下：换行（orca `terminal` 档）。
    pub wraps: bool,
}

impl ToolbarFit {
    pub fn hides(&self, id: &str) -> bool {
        self.hidden.contains(&id)
    }
}

/// 按宽度给控件行分档（orca `NativeChatComposerToolbar.measure`）：放得下就原样；放不下先进
/// compact；还放不下按优先级从低到高收进「…」（`keep_open` = 正在展开弹层的那个不收）；
/// 收完仍放不下就换行。
pub fn fit_composer_toolbar(
    left: &[ToolbarControl],
    right: &[ToolbarControl],
    metrics: ToolbarMetrics,
    keep_open: Option<&str>,
) -> ToolbarFit {
    let required = |compact: bool, hidden: &[&'static str]| -> f32 {
        let width = |c: &ToolbarControl| if compact { c.compact_width } else { c.width };
        let leading: Vec<&ToolbarControl> =
            left.iter().filter(|c| !hidden.contains(&c.id)).collect();
        let trailing: Vec<&ToolbarControl> =
            right.iter().filter(|c| !hidden.contains(&c.id)).collect();
        let more = !hidden.is_empty();
        let controls: f32 = leading
            .iter()
            .chain(trailing.iter())
            .map(|c| width(c))
            .sum();
        controls
            + metrics.primary_width
            + if more { metrics.more_width } else { 0.0 }
            + (leading.len() + usize::from(more)).saturating_sub(1) as f32 * metrics.left_gap
            + trailing.len() as f32 * metrics.right_gap
            + if !leading.is_empty() || more {
                metrics.group_gap
            } else {
                0.0
            }
    };
    if required(false, &[]) <= metrics.available {
        return ToolbarFit::default();
    }
    let mut fit = ToolbarFit {
        compact: true,
        ..ToolbarFit::default()
    };
    if required(true, &[]) <= metrics.available {
        return fit;
    }
    let mut candidates: Vec<&ToolbarControl> = left
        .iter()
        .chain(right.iter())
        .filter(|c| c.priority.is_some() && Some(c.id) != keep_open)
        .collect();
    candidates.sort_by_key(|c| c.priority);
    for c in candidates {
        if required(true, &fit.hidden) <= metrics.available {
            break;
        }
        fit.hidden.push(c.id);
    }
    fit.wraps = required(true, &fit.hidden) > metrics.available;
    fit
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(status: AgentRunStatus, has_draft: bool) -> ComposerSendInput {
        ComposerSendInput {
            status,
            can_steer: true,
            has_draft,
            blocked: false,
            enter_to_queue: true,
        }
    }

    #[test]
    fn 运行中空输入是停止_有输入只放发送() {
        let s = composer_send_state(input(AgentRunStatus::Working, false));
        assert_eq!(s.primary, PrimaryButton::Stop { stopping: false });
        let s = composer_send_state(input(AgentRunStatus::Working, true));
        assert_eq!(s.primary, PrimaryButton::Send { disabled: false });
        let s = composer_send_state(input(AgentRunStatus::Stopping, false));
        assert_eq!(s.primary, PrimaryButton::Stop { stopping: true });
        let s = composer_send_state(input(AgentRunStatus::Idle, false));
        assert_eq!(s.primary, PrimaryButton::Send { disabled: true });
        let mut blocked = input(AgentRunStatus::Idle, true);
        blocked.blocked = true;
        assert_eq!(
            composer_send_state(blocked).primary,
            PrimaryButton::Send { disabled: true }
        );
    }

    #[test]
    fn 另一种发送方式随配置互换_停止中没有() {
        let s = composer_send_state(input(AgentRunStatus::Working, true));
        assert_eq!(s.alternate, Some(FollowUpBehavior::Steer));
        let mut swapped = input(AgentRunStatus::Working, true);
        swapped.enter_to_queue = false;
        assert_eq!(
            composer_send_state(swapped).alternate,
            Some(FollowUpBehavior::Queue)
        );
        assert_eq!(
            composer_send_state(input(AgentRunStatus::Stopping, true)).alternate,
            None
        );
        assert_eq!(
            composer_send_state(input(AgentRunStatus::Idle, true)).alternate,
            None
        );
        assert_eq!(
            running_send_behavior(AgentRunStatus::Working, true, true),
            FollowUpBehavior::Steer
        );
        assert_eq!(
            running_send_behavior(AgentRunStatus::Working, true, false),
            FollowUpBehavior::Queue
        );
        assert_eq!(
            running_send_behavior(AgentRunStatus::Working, false, false),
            FollowUpBehavior::Steer
        );
        assert_eq!(
            running_send_behavior(AgentRunStatus::Stopping, false, false),
            FollowUpBehavior::Queue
        );
    }

    #[test]
    fn 按住修饰键的改形与打断提示() {
        let mut no_steer = input(AgentRunStatus::Working, true);
        no_steer.can_steer = false;
        let s = composer_send_state(no_steer);
        assert!(s.steer_interrupts);
        assert_eq!(
            steer_chord_preview(true, false, s, true, false),
            Some(SteerPreview::Steer)
        );
        assert!(steer_preview_interrupts(SteerPreview::Steer, s));
        assert_eq!(
            alternate_send_hint(s),
            Some(AlternateSendHint::InterruptAndSend)
        );
        // 没按够 / 菜单开着：不改
        assert_eq!(steer_chord_preview(false, false, s, true, false), None);
        assert_eq!(steer_chord_preview(true, true, s, true, false), None);
        // 空输入 + 有排队：立即发队首
        let empty = composer_send_state(input(AgentRunStatus::Working, false));
        assert_eq!(
            steer_chord_preview(true, false, empty, false, true),
            Some(SteerPreview::SteerQueued)
        );
        assert_eq!(steer_chord_preview(true, false, empty, false, false), None);
        // 停止钮上没有快捷键提示
        assert_eq!(alternate_send_hint(empty), None);
        let steer = composer_send_state(input(AgentRunStatus::Working, true));
        assert_eq!(alternate_send_hint(steer), Some(AlternateSendHint::Steer));
        assert!(!steer_preview_interrupts(SteerPreview::Steer, steer));
    }

    #[test]
    fn 占位文案运行中不变_停止中写停止后排队() {
        assert_eq!(
            composer_placeholder(AgentRunStatus::Working),
            ComposerPlaceholder::Default
        );
        assert_eq!(
            composer_placeholder(AgentRunStatus::Connecting),
            ComposerPlaceholder::Default
        );
        assert_eq!(
            composer_placeholder(AgentRunStatus::Stopping),
            ComposerPlaceholder::QueueAfterStop
        );
    }

    #[test]
    fn 模型搜索多词匹配且忽略分隔符() {
        assert!(model_search_matches(
            "",
            "Claude Sonnet 4.5",
            "claude-sonnet-4-5"
        ));
        assert!(model_search_matches(
            "sonnet 4.5",
            "Sonnet",
            "claude-sonnet-4-5"
        ));
        assert!(model_search_matches("gpt5", "GPT-5", "gpt-5"));
        assert!(model_search_matches(
            "GPT 5 codex",
            "GPT-5 Codex",
            "gpt-5-codex"
        ));
        assert!(model_search_matches(
            "claude_sonnet",
            "Sonnet",
            "claude-sonnet-4-5"
        ));
        assert!(!model_search_matches("opus", "Sonnet", "claude-sonnet-4-5"));
        // 数字之间的分隔保留：4.5 不等于 45
        assert!(!model_search_matches(
            "45",
            "Sonnet 4.5",
            "claude-sonnet-4-5"
        ));
    }

    #[test]
    fn 首字母跳转认英文名且同字母轮转() {
        // 中文界面：标签是中文，第二个名字是英文标签
        let names = vec![
            vec!["请求审批", "Ask for approval"],
            vec!["接受编辑", "Accept edits"],
            vec!["代我审批", "Approve for me"],
            vec!["完全访问", "Full access"],
        ];
        assert_eq!(menu_typeahead_target(&names, 0, "f"), Some(3));
        assert_eq!(
            menu_typeahead_target(&names, 3, "F"),
            Some(3),
            "只有一项时停在原处"
        );
        // A 从当前项之后找起，依次轮转
        assert_eq!(menu_typeahead_target(&names, 0, "a"), Some(1));
        assert_eq!(menu_typeahead_target(&names, 1, "a"), Some(2));
        assert_eq!(menu_typeahead_target(&names, 2, "a"), Some(0));
        // 中文标签本身照样能匹配（直接上屏的汉字）
        assert_eq!(menu_typeahead_target(&names, 0, "完"), Some(3));
        assert_eq!(menu_typeahead_target(&names, 0, "z"), None);
        assert_eq!(menu_typeahead_target(&names, 0, "ab"), None, "只认单个字符");
        assert_eq!(menu_typeahead_target(&names, 0, " "), None);
        assert_eq!(menu_typeahead_target(&[], 0, "a"), None);
    }

    #[test]
    fn 模型选项搜索比对id显示名描述与解析后的实际id() {
        let opus = super::super::model::ModelOption {
            id: "opus".into(),
            label: "Opus".into(),
            description: Some("Most capable for complex work".into()),
            resolved_id: Some("claude-opus-5-5".into()),
            ..Default::default()
        };
        // 完整型号只在 resolved_id 里（B4 E2E：搜「opus 5」无结果）
        assert!(!model_search_matches("opus 5", &opus.label, &opus.id));
        assert!(model_option_search_matches("opus 5", &opus));
        assert!(model_option_search_matches("claude-opus-5-5", &opus));
        // 描述也算（orca 三项之一）
        assert!(model_option_search_matches("complex", &opus));
        // 词不跨字段连读：「opusmost」不是任何一个字段的子串
        assert!(!model_option_search_matches("opusmost", &opus));
        assert!(!model_option_search_matches("sonnet", &opus));
        assert!(model_option_search_matches("", &opus));
    }

    #[test]
    fn 模型pill文字在档位目录缺席时仍显示effort短名() {
        use super::super::model::{AgentDriverKind, AgentSessionId, AgentThreadState};
        let mut st = AgentThreadState::new(
            AgentSessionId("s".into()),
            "p".into(),
            AgentDriverKind::ClaudeStream,
            std::path::PathBuf::from("/repo"),
            None,
            0,
        );
        st.model = Some("claude-sonnet-5-5".into());
        st.reasoning_effort = Some("medium".into());
        st.capabilities.can_switch_effort = true;
        let label = model_pill_label(&st, "Default");
        // 目录缺席时按 orca 静态目录认出家族名（`claude_family_label`）
        assert_eq!(label.model, "Sonnet");
        assert_eq!(label.options, "Med");
        st.capabilities.can_switch_effort = false;
        assert_eq!(model_pill_label(&st, "Default").options, "");
        st.model = None;
        assert_eq!(model_pill_label(&st, "Default").model, "Default");
        assert_eq!(effort_short_label("xhigh"), "XHigh");
        assert_eq!(effort_short_label("minimal"), "Min");
    }

    fn ctl(id: &'static str, priority: Option<u8>, width: f32, compact: f32) -> ToolbarControl {
        ToolbarControl {
            id,
            priority,
            width,
            compact_width: compact,
        }
    }

    fn metrics(available: f32) -> ToolbarMetrics {
        ToolbarMetrics {
            available,
            primary_width: 32.0,
            more_width: 24.0,
            left_gap: 2.0,
            right_gap: 6.0,
            group_gap: 8.0,
        }
    }

    #[test]
    fn 控件行先compact再按优先级收进更多() {
        let left = [
            ctl("attach", Some(6), 32.0, 32.0),
            ctl("permissions", Some(5), 28.0, 28.0),
            ctl("plan", Some(4), 60.0, 28.0),
        ];
        let right = [
            ctl("model", None, 180.0, 28.0),
            ctl("context", Some(0), 20.0, 20.0),
        ];
        // 全部放得下：32+28+60 + 180+20 + 32 + 2*2 + 2*6 + 8 = 376
        assert_eq!(
            fit_composer_toolbar(&left, &right, metrics(400.0), None),
            ToolbarFit::default()
        );
        // compact：32+28+28 + 28+20 + 32 + 4 + 12 + 8 = 192
        let fit = fit_composer_toolbar(&left, &right, metrics(200.0), None);
        assert!(fit.compact && fit.hidden.is_empty() && !fit.wraps);
        // 再窄：先收上下文环（0）—— 「…」本身也占位，于是连 Plan（4）一起收
        let fit = fit_composer_toolbar(&left, &right, metrics(180.0), None);
        assert_eq!(fit.hidden, vec!["context", "plan"]);
        let fit = fit_composer_toolbar(&left, &right, metrics(150.0), None);
        assert_eq!(fit.hidden, vec!["context", "plan", "permissions"]);
        // 弹层开着的那个不收
        let fit = fit_composer_toolbar(&left, &right, metrics(150.0), Some("plan"));
        assert!(!fit.hides("plan"));
        // 收完还放不下：换行
        let fit = fit_composer_toolbar(&left, &right, metrics(40.0), None);
        assert!(fit.wraps);
        assert!(!fit.hides("model"));
    }
}
