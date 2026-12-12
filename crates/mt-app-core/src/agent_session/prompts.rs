//! 交互卡（审批卡 / 提问卡）的纯规则，对齐 orca：
//! - 审批卡：选项集合与顺序（`claude-structured-prompt-items.ts` / `codex-structured-prompt-items.ts`）、
//!   标题、页脚倒序与默认项（`NativeChatApprovalActions.tsx`）、详情预览（`approvalDetailPreview`）；
//! - 提问卡：`askConfirmLabel` / `askConfirmAction` / `askUnansweredRequired` / `toggleAskOption`
//!   （`native-chat-ask-card-rules.ts`）、「(Recommended)」拆分、单张卡的作答表单。
//!
//! 只返回结构化结果，文案由 mt-app 走 i18n 组句。

use std::collections::HashMap;

use super::model::{AgentDriverKind, ApprovalDetail, InteractiveQuestion};

/// 单选选中后停留多久再自动跳题 / 提交（orca `NATIVE_CHAT_QUESTION_AUTO_ADVANCE_MS`）。
pub const QUESTION_AUTO_ADVANCE_MS: u64 = 200;

/// quiet 审批卡上请求正文收起时最多显示的行数（orca `line-clamp-3`）。
pub const APPROVAL_DETAIL_CLAMP_LINES: usize = 3;

/// 审批卡上的一个选项（顺序即驱动给出的顺序，第一项是默认项）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ApprovalOption {
    /// 「Allow」。
    Allow,
    /// 「Allow for this session」。Claude 的 `permission_suggestions` 全部并进这一项、
    /// 落点改成 `session` 回传（orca `claude-structured-prompt-replies.ts` 的
    /// `sessionScopedPermission`）：建议不单独成按钮，也绝不写进 settings 文件。
    AllowForSession,
    /// 「Deny」：带理由框时它就是收理由的那一项。
    Deny,
    /// Codex「Stop」：取消整个回合（与卡上 ✕ 同一动作）。
    Stop,
    /// 计划审批「Approve plan」。
    ApprovePlan,
    /// 计划审批「Keep planning」：带理由时变「Send and keep planning」。
    KeepPlanning,
}

impl ApprovalOption {
    /// 理由框的话随这一项发出（orca `approvalDeclineOptionId`）。
    pub fn takes_words(self) -> bool {
        matches!(self, Self::Deny | Self::KeepPlanning)
    }
}

/// 一张审批卡的选项列表（逻辑顺序，第一项为默认项）。orca 三家都是固定集合：
/// Claude「Allow / Allow for this session / Deny」、Codex 再加「Stop」、计划审批两项。
pub fn approval_options(driver: AgentDriverKind, plan: bool) -> Vec<ApprovalOption> {
    if plan {
        return vec![ApprovalOption::ApprovePlan, ApprovalOption::KeepPlanning];
    }
    let mut options = vec![
        ApprovalOption::Allow,
        ApprovalOption::AllowForSession,
        ApprovalOption::Deny,
    ];
    if driver == AgentDriverKind::CodexAppServer {
        options.push(ApprovalOption::Stop);
    }
    options
}

/// 带请求声明的审批选项（orca `codexApprovalOptions` + ACP 选项过滤）：Codex / Agy / pi 请求声明了
/// `availableDecisions` 时只列声明的那几项、按声明顺序（accept → Allow、acceptForSession →
/// Allow for this session、decline → Deny、cancel → Stop）；没声明或一项都不认得时回落固定集合。
/// Claude 忽略声明。pi 的确认框（扩展 `ctx.ui.confirm`）只声明 accept / decline。
pub fn approval_options_for(
    driver: AgentDriverKind,
    available_decisions: &[String],
) -> Vec<ApprovalOption> {
    if matches!(
        driver,
        AgentDriverKind::CodexAppServer | AgentDriverKind::AgyAcp | AgentDriverKind::PiRpc
    ) {
        let offered: Vec<ApprovalOption> = available_decisions
            .iter()
            .filter_map(|d| match d.as_str() {
                "accept" => Some(ApprovalOption::Allow),
                "acceptForSession" => Some(ApprovalOption::AllowForSession),
                "decline" => Some(ApprovalOption::Deny),
                "cancel" if driver == AgentDriverKind::CodexAppServer => Some(ApprovalOption::Stop),
                _ => None,
            })
            .fold(Vec::new(), |mut acc, opt| {
                if !acc.contains(&opt) {
                    acc.push(opt);
                }
                acc
            });
        if !offered.is_empty() {
            return offered;
        }
    }
    approval_options(driver, false)
}

/// 选项按钮的外观：实心默认项 / 幽灵按钮（页脚里的拒绝项）/ 其余为弱底按钮。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ApprovalOptionLook {
    pub primary: bool,
    pub ghost: bool,
}

/// 带理由框的审批卡页脚：选项**倒序**、默认项在最右；输入了理由就只剩收理由的那一项并变实心
/// （orca `NativeChatApprovalActions` 的 `footerOptions`）。返回视觉顺序（左 → 右）。
pub fn approval_footer_options(
    options: &[ApprovalOption],
    typed: bool,
) -> Vec<(ApprovalOption, ApprovalOptionLook)> {
    options
        .iter()
        .enumerate()
        .filter(|(_, opt)| !typed || opt.takes_words())
        .rev()
        .map(|(i, opt)| {
            let declines = opt.takes_words();
            (
                *opt,
                ApprovalOptionLook {
                    primary: if typed { declines } else { i == 0 },
                    ghost: !typed && declines,
                },
            )
        })
        .collect()
}

/// 审批卡标题（orca 驱动侧 `title`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalTitle {
    /// 「Allow {tool}?」。
    AllowTool(String),
    /// 「Review proposed plan」。
    ReviewPlan,
    /// Codex 命令审批「Run a command?」。
    RunCommand,
    /// Codex 改文件审批「Apply file changes?」。
    ApplyFileChanges,
    /// 其它「Approve this action?」。
    ApproveAction,
    /// 请求自带的标题原样显示（pi 扩展确认框 `ctx.ui.confirm(title, message)` 的 title）。
    Custom(String),
}

/// 审批卡标题：pi 的确认框是扩展自己写的问句，有标题就原样显示，其余按 [`approval_title`]。
pub fn approval_card_title(
    driver: AgentDriverKind,
    tool_name: &str,
    request_title: &str,
    detail: &ApprovalDetail,
    plan: bool,
) -> ApprovalTitle {
    if !plan && driver == AgentDriverKind::PiRpc && !request_title.trim().is_empty() {
        return ApprovalTitle::Custom(request_title.trim().to_string());
    }
    approval_title(driver, tool_name, detail, plan)
}

pub fn approval_title(
    driver: AgentDriverKind,
    tool_name: &str,
    detail: &ApprovalDetail,
    plan: bool,
) -> ApprovalTitle {
    if plan {
        return ApprovalTitle::ReviewPlan;
    }
    match driver {
        AgentDriverKind::CodexAppServer => match detail {
            ApprovalDetail::Command { .. } => ApprovalTitle::RunCommand,
            ApprovalDetail::FileChange { .. } => ApprovalTitle::ApplyFileChanges,
            ApprovalDetail::Generic { .. } => ApprovalTitle::ApproveAction,
        },
        AgentDriverKind::ClaudeStream => {
            let name = tool_name.trim();
            if name.is_empty() {
                ApprovalTitle::ApproveAction
            } else {
                ApprovalTitle::AllowTool(name.to_string())
            }
        }
        // agy 的 `run_command` / `write_to_file` 是内部工具名：与审批记录（`approval_record_tool`）
        // 同一套友好说法，卡片标题与之后那行记录对得上（12-10 E2E：卡片写「允许 run_command?」、
        // 记录写「运行命令」）
        AgentDriverKind::AgyAcp => match (approval_record_tool(tool_name), detail) {
            (ApprovalRecordTool::Command, _) | (_, ApprovalDetail::Command { .. }) => {
                ApprovalTitle::RunCommand
            }
            (ApprovalRecordTool::FileChanges, _) | (_, ApprovalDetail::FileChange { .. }) => {
                ApprovalTitle::ApplyFileChanges
            }
            (ApprovalRecordTool::Action, _) => ApprovalTitle::ApproveAction,
            (ApprovalRecordTool::Named(name), _) => ApprovalTitle::AllowTool(name),
        },
        // pi 没有工具审批，只有扩展的确认框；标题走 [`approval_card_title`]
        AgentDriverKind::PiRpc => ApprovalTitle::ApproveAction,
    }
}

/// quiet 审批卡的请求正文：等宽文本（shell 调用只显示命令本身），可选一行说明与其余参数。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApprovalQuietDetail {
    /// 正文前的一段普通说明（`Generic.description`）。
    pub description: Option<String>,
    /// 等宽正文（命令 / 路径 + 改动预览 / 参数 JSON）。
    pub text: Option<String>,
}

pub fn approval_quiet_detail(detail: &ApprovalDetail) -> ApprovalQuietDetail {
    let non_empty = |s: &str| {
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_string())
    };
    match detail {
        // 去掉首尾空行，免得开头的空行把命令挤到收起的三行之外
        ApprovalDetail::Command { command, .. } => ApprovalQuietDetail {
            description: None,
            text: non_empty(command),
        },
        ApprovalDetail::FileChange { path, preview, .. } => {
            let text = match (non_empty(path), non_empty(preview)) {
                (Some(p), Some(pre)) => Some(format!("{p}\n{pre}")),
                (p, pre) => p.or(pre),
            };
            ApprovalQuietDetail {
                description: None,
                text,
            }
        }
        ApprovalDetail::Generic {
            description,
            input_json,
        } => ApprovalQuietDetail {
            description: non_empty(description),
            text: non_empty(input_json),
        },
    }
}

/// 请求正文的预览（orca `approvalDetailPreview`）：最多前 512 字、前 4 行，截了就补「…」。
pub fn approval_detail_preview(detail: &str) -> String {
    let head: String = detail.chars().take(512).collect();
    let prefix = head.split('\n').take(4).collect::<Vec<_>>().join("\n");
    if prefix.len() == detail.len() || prefix.trim_end() == detail.trim_end() {
        return detail.to_string();
    }
    format!("{}…", prefix.trim_end())
}

/// quiet 卡收起时正文是否会被截（决定是否出「Details」）。GPUI 拿不到渲染后的行数，
/// 按「超过 3 行或预览已截断，或单行长到明显会折行」近似 orca 的 `scrollHeight > clientHeight`。
pub fn approval_detail_clamps(text: &str) -> bool {
    const APPROX_CHARS_PER_LINE: usize = 96;
    let lines = text.lines().count();
    let wrapped: usize = text
        .lines()
        .map(|l| l.chars().count().div_ceil(APPROX_CHARS_PER_LINE).max(1))
        .sum();
    lines > APPROVAL_DETAIL_CLAMP_LINES
        || wrapped > APPROVAL_DETAIL_CLAMP_LINES
        || approval_detail_preview(text) != text
}

/// 审批记录展开里的正文：工具入参 JSON 里有 `command` / `cmd` 就只显示命令（orca
/// `approvalRecordDetail`）。
pub fn approval_record_detail(detail: &str) -> String {
    if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(detail) {
        for key in ["command", "cmd"] {
            if let Some(cmd) = map.get(key).and_then(|v| v.as_str())
                && !cmd.trim().is_empty()
            {
                return cmd.to_string();
            }
        }
    }
    detail.to_string()
}

/// 审批记录里「你允许了 {tool}」的那个 tool（orca `approvalRecordTool`：provider 给了工具名就用工具名，
/// 否则用审批卡的标题）。Codex 的 `commandExecution` / `fileChange` / `permissions` 是条目类型、
/// agy 的 `run_command` 之类是内部工具名，都不是给人看的名字 —— orca 对 Codex 没有工具名、记录里
/// 写的就是卡片标题「Run a command」，这里同样换成卡片标题的说法（去掉问号）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalRecordTool {
    /// 工具自己的名字（Claude 的 `Bash` / `Edit`、MCP 工具等），原样显示。
    Named(String),
    /// 运行命令（Codex `commandExecution`、agy `run_command` …）。
    Command,
    /// 应用文件改动（Codex `fileChange`、agy `write_to_file` …）。
    FileChanges,
    /// 其它操作 / 额外权限（Codex `permissions`、空名）。
    Action,
}

pub fn approval_record_tool(tool: &str) -> ApprovalRecordTool {
    let name = tool.trim();
    match name.to_ascii_lowercase().as_str() {
        "" | "permissions" => ApprovalRecordTool::Action,
        "commandexecution" | "execcommand" | "exec_command" | "run_command" | "runcommand" => {
            ApprovalRecordTool::Command
        }
        "filechange"
        | "applypatch"
        | "apply_patch"
        | "write_to_file"
        | "write_file"
        | "edit_file"
        | "replace_file_content"
        | "multi_replace_file_content" => ApprovalRecordTool::FileChanges,
        _ => ApprovalRecordTool::Named(name.to_string()),
    }
}

/// 拆分选项标签首尾的「(Recommended)」（大小写不敏感；兼容中文「（推荐）」），答案仍用完整标签。
/// Claude 常写在末尾（`"Tabs (Recommended)"`），agy 的 `ask_question` 常写在开头（`"(Recommended) Red"`）。
pub fn question_option_label(label: &str) -> (&str, bool) {
    let trimmed_end = label.trim_end();
    for suffix in ["（推荐）", "(推荐)"] {
        if let Some(shown) = trimmed_end.strip_suffix(suffix) {
            let shown = shown.trim_end();
            if !shown.is_empty() {
                return (shown, true);
            }
        }
    }
    const TAG: &str = "(recommended)";
    if trimmed_end.len() >= TAG.len() {
        let cut = trimmed_end.len() - TAG.len();
        if trimmed_end.is_char_boundary(cut) && trimmed_end[cut..].eq_ignore_ascii_case(TAG) {
            let shown = trimmed_end[..cut].trim_end();
            if !shown.is_empty() {
                return (shown, true);
            }
        }
    }
    let trimmed_start = label.trim_start();
    for prefix in ["（推荐）", "(推荐)"] {
        if let Some(shown) = trimmed_start.strip_prefix(prefix) {
            let shown = shown.trim_start();
            if !shown.is_empty() {
                return (shown, true);
            }
        }
    }
    if trimmed_start.len() >= TAG.len()
        && trimmed_start.is_char_boundary(TAG.len())
        && trimmed_start[..TAG.len()].eq_ignore_ascii_case(TAG)
    {
        let shown = trimmed_start[TAG.len()..].trim_start();
        if !shown.is_empty() {
            return (shown, true);
        }
    }
    (label, false)
}

/// 选中 / 取消一个选项（orca `toggleAskOption`）：多选按选项顺序排；`keep_chosen` 时再点已选项保持选中。
pub fn toggle_ask_option(
    picked: &[usize],
    option_index: usize,
    multi_select: bool,
    keep_chosen: bool,
) -> Vec<usize> {
    if picked.contains(&option_index) {
        return if keep_chosen {
            picked.to_vec()
        } else {
            picked
                .iter()
                .copied()
                .filter(|&i| i != option_index)
                .collect()
        };
    }
    if multi_select {
        let mut next = picked.to_vec();
        next.push(option_index);
        next.sort_unstable();
        next
    } else {
        vec![option_index]
    }
}

/// 确认按钮按下后的去向（orca `askConfirmAction`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AskConfirmAction {
    /// 跳下一题，末题则提交。
    Proceed,
    /// 末题且一题没答的「Skip」：撤下这次提问（取消回合）。
    Cancel,
    /// 原地不动（必答题没答 / 键盘 Enter 在空的末题上）。
    Stay,
}

pub fn ask_confirm_action(
    is_last: bool,
    any_answered: bool,
    from_keyboard: bool,
    waits_for_answer: bool,
) -> AskConfirmAction {
    if waits_for_answer && (!is_last || any_answered) {
        return AskConfirmAction::Stay;
    }
    if !is_last || any_answered {
        return AskConfirmAction::Proceed;
    }
    if from_keyboard {
        AskConfirmAction::Stay
    } else {
        AskConfirmAction::Cancel
    }
}

/// 确认按钮的文案档（orca `askConfirmLabel`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AskConfirmLabel {
    Submit,
    Next,
    Skip,
}

pub fn ask_confirm_label(
    current_answered: bool,
    is_last: bool,
    any_answered: bool,
    returns_to_required: bool,
) -> AskConfirmLabel {
    if is_last {
        return if any_answered {
            if returns_to_required {
                AskConfirmLabel::Next
            } else {
                AskConfirmLabel::Submit
            }
        } else {
            AskConfirmLabel::Skip
        };
    }
    if current_answered {
        AskConfirmLabel::Next
    } else {
        AskConfirmLabel::Skip
    }
}

/// 第一道还没答的必答题（orca `askUnansweredRequired`）。
pub fn ask_unanswered_required(
    questions: &[InteractiveQuestion],
    answered: impl Fn(usize) -> bool,
) -> Option<usize> {
    questions
        .iter()
        .enumerate()
        .position(|(i, q)| q.required && !answered(i))
}

/// 一张提问卡的作答表单：每题已选的选项、手填文本，以及手填文本是否是选中的答案
/// （单选里选项与手填互斥，但改选选项不清空已打的字，orca `TYPED_ANSWER`）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuestionForm {
    pub picked: Vec<Vec<usize>>,
    pub typed: Vec<String>,
    pub typed_chosen: Vec<bool>,
}

impl QuestionForm {
    pub fn new(count: usize) -> Self {
        Self {
            picked: vec![Vec::new(); count],
            typed: vec![String::new(); count],
            typed_chosen: vec![false; count],
        }
    }

    /// 题数变了（驱动补发同一请求）时补齐，不丢已答内容。
    pub fn ensure_len(&mut self, count: usize) {
        if self.picked.len() < count {
            self.picked.resize(count, Vec::new());
            self.typed.resize(count, String::new());
            self.typed_chosen.resize(count, false);
        }
    }

    pub fn typed_text(&self, q: usize) -> &str {
        self.typed.get(q).map(|s| s.trim()).unwrap_or("")
    }

    /// 手填文本是这一题的选中答案（且非空）。
    pub fn typed_answer_chosen(&self, q: usize) -> bool {
        self.typed_chosen.get(q).copied().unwrap_or(false) && !self.typed_text(q).is_empty()
    }

    pub fn answered_at(&self, q: usize) -> bool {
        self.picked.get(q).is_some_and(|p| !p.is_empty()) || self.typed_answer_chosen(q)
    }

    pub fn any_answered(&self) -> bool {
        (0..self.picked.len()).any(|q| self.answered_at(q))
    }

    /// 点一个选项，返回这次是否**新选中**了它（供单选自动跳题判断）。单选里选项会顶掉手填答案。
    pub fn pick(&mut self, q: usize, option: usize, multi_select: bool, keep_chosen: bool) -> bool {
        self.ensure_len(q + 1);
        let was = self.picked[q].contains(&option);
        self.picked[q] = toggle_ask_option(&self.picked[q], option, multi_select, keep_chosen);
        let now = self.picked[q].contains(&option);
        if now && !multi_select {
            self.typed_chosen[q] = false;
        }
        !was && now
    }

    /// 手填框内容变了：非空就成为选中答案（单选里顶掉已选选项）。
    pub fn set_typed(&mut self, q: usize, text: String, multi_select: bool) {
        self.ensure_len(q + 1);
        self.typed[q] = text;
        if !self.typed_text(q).is_empty() {
            self.choose_typed(q, multi_select);
        }
    }

    /// 点进手填框：已有文字时把它重新选为答案。
    pub fn choose_typed(&mut self, q: usize, multi_select: bool) {
        self.ensure_len(q + 1);
        if self.typed_text(q).is_empty() {
            return;
        }
        self.typed_chosen[q] = true;
        if !multi_select {
            self.picked[q].clear();
        }
    }

    /// 一题的答案文本：选中的选项标签（按选项顺序）加手填答案，`", "` 拼接；没答返回 `None`。
    pub fn answer_text(&self, q: usize, question: &InteractiveQuestion) -> Option<String> {
        let mut parts: Vec<String> = self
            .picked
            .get(q)
            .map(|p| {
                p.iter()
                    .filter_map(|&i| question.options.get(i).map(|o| o.label.clone()))
                    .collect()
            })
            .unwrap_or_default();
        if self.typed_answer_chosen(q) {
            parts.push(self.typed_text(q).to_string());
        }
        (!parts.is_empty()).then(|| parts.join(", "))
    }

    /// 交给驱动的答案表：`question.key -> 答案`，没答的题不出现。
    pub fn answers(&self, questions: &[InteractiveQuestion]) -> HashMap<String, String> {
        questions
            .iter()
            .enumerate()
            .filter_map(|(i, q)| self.answer_text(i, q).map(|a| (q.key.clone(), a)))
            .collect()
    }
}

/// 末题提交前的去向：还有必答题没答就跳过去，否则提交（orca `advanceOrSubmit`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AskAdvance {
    /// 跳到这一题。
    GoTo(usize),
    /// 提交全部答案。
    Submit,
}

pub fn ask_advance_or_submit(
    questions: &[InteractiveQuestion],
    form: &QuestionForm,
    step: usize,
) -> AskAdvance {
    let total = questions.len();
    if total == 0 || step + 1 >= total {
        return match ask_unanswered_required(questions, |i| form.answered_at(i)) {
            Some(i) => AskAdvance::GoTo(i),
            None => AskAdvance::Submit,
        };
    }
    AskAdvance::GoTo(step + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_session::InteractiveQuestionOption;

    fn q(key: &str, options: &[&str], multi: bool, required: bool) -> InteractiveQuestion {
        InteractiveQuestion {
            key: key.into(),
            question: format!("{key}?"),
            multi_select: multi,
            required,
            options: options
                .iter()
                .map(|l| InteractiveQuestionOption {
                    label: (*l).into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    /// Codex 审批卡只列请求声明的决定（B3 E2E：固定四项没按 `availableDecisions` 过滤）。
    #[test]
    fn codex_approval_options_follow_available_decisions() {
        let decl = |ds: &[&str]| ds.iter().map(|d| d.to_string()).collect::<Vec<_>>();
        assert_eq!(
            approval_options_for(
                AgentDriverKind::CodexAppServer,
                &decl(&["accept", "decline"])
            ),
            vec![ApprovalOption::Allow, ApprovalOption::Deny]
        );
        assert_eq!(
            approval_options_for(
                AgentDriverKind::CodexAppServer,
                &decl(&["cancel", "acceptForSession", "somethingNew"])
            ),
            vec![ApprovalOption::Stop, ApprovalOption::AllowForSession]
        );
        // 没声明 / 一项都不认得：四项全给
        assert_eq!(
            approval_options_for(AgentDriverKind::CodexAppServer, &[]),
            approval_options(AgentDriverKind::CodexAppServer, false)
        );
        assert_eq!(
            approval_options_for(AgentDriverKind::CodexAppServer, &decl(&["weird"])).len(),
            4
        );
        // agy 也按 availableDecisions 过滤（例如只给 allow_once/reject_once 的命令不虚列「本会话允许」）
        assert_eq!(
            approval_options_for(AgentDriverKind::AgyAcp, &decl(&["accept", "decline"])),
            vec![ApprovalOption::Allow, ApprovalOption::Deny]
        );
        assert_eq!(
            approval_options_for(
                AgentDriverKind::AgyAcp,
                &decl(&["accept", "acceptForSession", "decline"])
            ),
            vec![
                ApprovalOption::Allow,
                ApprovalOption::AllowForSession,
                ApprovalOption::Deny
            ]
        );
        assert_eq!(
            approval_options_for(AgentDriverKind::AgyAcp, &[]),
            approval_options(AgentDriverKind::AgyAcp, false)
        );
        // Claude 忽略声明
        assert_eq!(
            approval_options_for(AgentDriverKind::ClaudeStream, &decl(&["accept"])),
            approval_options(AgentDriverKind::ClaudeStream, false)
        );
    }

    #[test]
    fn 审批选项按驱动给出_codex多一个stop_计划只有两项() {
        use ApprovalOption::*;
        assert_eq!(
            approval_options(AgentDriverKind::ClaudeStream, false),
            vec![Allow, AllowForSession, Deny]
        );
        assert_eq!(
            approval_options(AgentDriverKind::CodexAppServer, false),
            vec![Allow, AllowForSession, Deny, Stop]
        );
        assert_eq!(
            approval_options(AgentDriverKind::ClaudeStream, true),
            vec![ApprovePlan, KeepPlanning]
        );
    }

    #[test]
    fn 页脚选项倒序_默认项最右_打字后只剩拒绝项且实心() {
        use ApprovalOption::*;
        let opts = approval_options(AgentDriverKind::CodexAppServer, false);
        let footer = approval_footer_options(&opts, false);
        let order: Vec<_> = footer.iter().map(|(o, _)| *o).collect();
        assert_eq!(order, vec![Stop, Deny, AllowForSession, Allow]);
        assert!(
            footer.last().unwrap().1.primary,
            "默认项 Allow 在最右且实心"
        );
        assert_eq!(
            footer[1].1,
            ApprovalOptionLook {
                primary: false,
                ghost: true
            },
            "未打字时 Deny 是幽灵按钮"
        );
        let typed = approval_footer_options(&opts, true);
        assert_eq!(
            typed,
            vec![(
                Deny,
                ApprovalOptionLook {
                    primary: true,
                    ghost: false
                }
            )]
        );
        let plan = approval_footer_options(&[ApprovePlan, KeepPlanning], true);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].0, KeepPlanning);
    }

    #[test]
    fn 审批标题按驱动与请求种类() {
        let cmd = ApprovalDetail::Command {
            command: "ls".into(),
            cwd: None,
            reason: None,
        };
        assert_eq!(
            approval_title(AgentDriverKind::ClaudeStream, "Bash", &cmd, false),
            ApprovalTitle::AllowTool("Bash".into())
        );
        assert_eq!(
            approval_title(AgentDriverKind::CodexAppServer, "shell", &cmd, false),
            ApprovalTitle::RunCommand
        );
        let file = ApprovalDetail::FileChange {
            path: "a.rs".into(),
            preview: String::new(),
            reason: None,
        };
        assert_eq!(
            approval_title(AgentDriverKind::CodexAppServer, "", &file, false),
            ApprovalTitle::ApplyFileChanges
        );
        assert_eq!(
            approval_title(AgentDriverKind::ClaudeStream, "", &cmd, false),
            ApprovalTitle::ApproveAction
        );
        assert_eq!(
            approval_title(AgentDriverKind::ClaudeStream, "ExitPlanMode", &cmd, true),
            ApprovalTitle::ReviewPlan
        );
        // agy 的内部工具名换成与审批记录同一套友好说法
        assert_eq!(
            approval_title(AgentDriverKind::AgyAcp, "run_command", &cmd, false),
            ApprovalTitle::RunCommand
        );
        assert_eq!(
            approval_title(AgentDriverKind::AgyAcp, "write_to_file", &file, false),
            ApprovalTitle::ApplyFileChanges
        );
        let generic = ApprovalDetail::Generic {
            description: String::new(),
            input_json: String::new(),
        };
        assert_eq!(
            approval_title(AgentDriverKind::AgyAcp, "", &generic, false),
            ApprovalTitle::ApproveAction
        );
        assert_eq!(
            approval_title(AgentDriverKind::AgyAcp, "browser_open", &generic, false),
            ApprovalTitle::AllowTool("browser_open".into())
        );
    }

    #[test]
    fn 详情预览与截断判定() {
        assert_eq!(approval_detail_preview("a\nb"), "a\nb");
        assert_eq!(approval_detail_preview("1\n2\n3\n4\n5"), "1\n2\n3\n4…");
        let long = "x".repeat(600);
        assert!(approval_detail_preview(&long).ends_with('…'));
        assert!(!approval_detail_clamps("echo 1\necho 2\necho 3"));
        assert!(approval_detail_clamps("echo 1\necho 2\necho 3\necho 4"));
        assert!(approval_detail_clamps(&"y".repeat(400)));
        let quiet = approval_quiet_detail(&ApprovalDetail::Command {
            command: "\n\n  npm test  \n".into(),
            cwd: Some("/tmp".into()),
            reason: None,
        });
        assert_eq!(quiet.text.as_deref(), Some("npm test"));
        assert_eq!(approval_record_detail(r#"{"command":"ls -la"}"#), "ls -la");
        assert_eq!(approval_record_detail("plain"), "plain");
    }

    /// 审批记录的工具名：Codex 条目类型 / agy 内部工具名换成卡片标题的说法，Claude 工具名原样。
    #[test]
    fn 审批记录工具名_内部名换成友好说法() {
        assert_eq!(
            approval_record_tool("commandExecution"),
            ApprovalRecordTool::Command
        );
        assert_eq!(
            approval_record_tool("run_command"),
            ApprovalRecordTool::Command
        );
        assert_eq!(
            approval_record_tool("fileChange"),
            ApprovalRecordTool::FileChanges
        );
        assert_eq!(
            approval_record_tool("replace_file_content"),
            ApprovalRecordTool::FileChanges
        );
        assert_eq!(
            approval_record_tool("permissions"),
            ApprovalRecordTool::Action
        );
        assert_eq!(approval_record_tool("  "), ApprovalRecordTool::Action);
        assert_eq!(
            approval_record_tool("Bash"),
            ApprovalRecordTool::Named("Bash".into())
        );
        assert_eq!(
            approval_record_tool("mcp__github__create_issue"),
            ApprovalRecordTool::Named("mcp__github__create_issue".into())
        );
    }

    #[test]
    fn recommended_后缀拆分() {
        assert_eq!(question_option_label("Tabs (Recommended)"), ("Tabs", true));
        assert_eq!(question_option_label("Tabs (recommended)"), ("Tabs", true));
        assert_eq!(question_option_label("(Recommended) Red"), ("Red", true));
        assert_eq!(question_option_label("（推荐）稳妥"), ("稳妥", true));
        assert_eq!(question_option_label("稳妥（推荐）"), ("稳妥", true));
        assert_eq!(
            question_option_label("(Recommended)"),
            ("(Recommended)", false)
        );
        assert_eq!(question_option_label("Spaces"), ("Spaces", false));
    }

    #[test]
    fn 选项切换_多选按选项顺序_保持已选() {
        assert_eq!(toggle_ask_option(&[2], 0, true, false), vec![0, 2]);
        assert_eq!(toggle_ask_option(&[0, 2], 2, true, false), vec![0]);
        assert_eq!(toggle_ask_option(&[1], 0, false, false), vec![0]);
        assert_eq!(
            toggle_ask_option(&[1], 1, false, false),
            Vec::<usize>::new()
        );
        assert_eq!(toggle_ask_option(&[1], 1, false, true), vec![1]);
    }

    #[test]
    fn 确认按钮文案与去向() {
        use AskConfirmAction::*;
        use AskConfirmLabel::*;
        assert_eq!(ask_confirm_label(false, false, false, false), Skip);
        assert_eq!(ask_confirm_label(true, false, true, false), Next);
        assert_eq!(ask_confirm_label(false, true, true, false), Submit);
        assert_eq!(ask_confirm_label(false, true, true, true), Next);
        assert_eq!(ask_confirm_label(false, true, false, false), Skip);

        assert_eq!(ask_confirm_action(false, false, false, false), Proceed);
        assert_eq!(ask_confirm_action(true, false, false, false), Cancel);
        assert_eq!(ask_confirm_action(true, false, true, false), Stay);
        assert_eq!(ask_confirm_action(false, false, false, true), Stay);
        assert_eq!(ask_confirm_action(true, true, false, false), Proceed);
    }

    #[test]
    fn 表单_单选选项与手填互斥但不清空文字_答案表() {
        let qs = vec![
            q("env", &["Staging", "Prod"], false, false),
            q("tags", &["a", "b", "c"], true, false),
        ];
        let mut form = QuestionForm::new(2);
        assert!(!form.any_answered());
        assert!(form.pick(0, 1, false, false), "新选中");
        assert_eq!(form.answer_text(0, &qs[0]).as_deref(), Some("Prod"));
        form.set_typed(0, "Canary".into(), false);
        assert!(form.picked[0].is_empty(), "单选里手填顶掉选项");
        assert_eq!(form.answer_text(0, &qs[0]).as_deref(), Some("Canary"));
        form.pick(0, 0, false, false);
        assert_eq!(form.typed[0], "Canary", "改选选项不清空已打的字");
        assert_eq!(form.answer_text(0, &qs[0]).as_deref(), Some("Staging"));
        form.choose_typed(0, false);
        assert_eq!(form.answer_text(0, &qs[0]).as_deref(), Some("Canary"));

        form.pick(1, 2, true, false);
        form.pick(1, 0, true, false);
        form.set_typed(1, "  z ".into(), true);
        assert_eq!(form.answer_text(1, &qs[1]).as_deref(), Some("a, c, z"));
        let answers = form.answers(&qs);
        assert_eq!(answers.len(), 2);
        assert_eq!(answers["tags"], "a, c, z");
    }

    #[test]
    fn 末题提交前先跳到未答的必答题() {
        let qs = vec![q("a", &["x"], false, true), q("b", &["y"], false, false)];
        let mut form = QuestionForm::new(2);
        assert_eq!(ask_advance_or_submit(&qs, &form, 0), AskAdvance::GoTo(1));
        form.pick(1, 0, false, false);
        assert_eq!(ask_advance_or_submit(&qs, &form, 1), AskAdvance::GoTo(0));
        form.pick(0, 0, false, false);
        assert_eq!(ask_advance_or_submit(&qs, &form, 1), AskAdvance::Submit);
        assert_eq!(ask_unanswered_required(&qs, |i| form.answered_at(i)), None);
    }
}
