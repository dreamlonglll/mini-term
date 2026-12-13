//! 会话视图上 B7 起新增的输入框附加状态，集中放一个字段（`AgentSessionView::aux`），各功能的
//! 逻辑在各自文件里（`goal.rs` / `async_questions.rs` …）。

use std::collections::HashMap;

/// 输入框附加状态。
#[derive(Default)]
pub(super) struct AuxUi {
    /// 异步提问卡上点选的选项：(提问消息 id, 题号) → 选项下标。
    pub async_picks: HashMap<(String, usize), usize>,
    /// Goal 模式（R5#7）：草稿是目标，发送 = 设定目标（orca `goal-entry`）。
    pub goal_mode: bool,
    /// 目标横幅展开（完整目标 + 最近一次检查）。
    pub goal_expanded: bool,
    /// 有一次目标改动在路上（宿主协议回执未到）：横幅按钮先置灰，防重复点。
    pub goal_pending: bool,
    /// 输入框底部工作目录芯片探到的检出信息：(探的是哪个目录, 结果)。结果 `None` = 正在探。
    pub workspace_probe: Option<(
        std::path::PathBuf,
        Option<super::workspace_chip::WorkspaceProbe>,
    )>,
}
