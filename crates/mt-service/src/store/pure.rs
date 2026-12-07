//! 核心状态服务的无 GPUI 纯函数与领域聚合类型（AI 项目聚合 / 标题栏状态灯 /
//! 移动端改名与反查 / 终端回滚与字号缩放 / 环境变量合并 / 会话续接与分支自记账 /
//! OSC 标题收敛 / 最近使用序）。

use std::collections::{HashMap, HashSet};
use std::path::Path;

use mt_app_core::ssh_conn;
use mt_app_core::tree::{AiSessionRef, PaneState, PaneStatus, SplitNode};
use mt_config::{ProjectConfig, ProjectEnvVar};
use unicode_segmentation::UnicodeSegmentation;

use crate::notify::PaneRef;

use super::ProjectState;

// ─── AI 项目聚合 / 标题栏状态灯的纯函数(可测) ────────────────

/// AI 项目聚合的 done 判据取哪一套。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DoneScope {
    /// 全部完成记录（不看窗口焦点）—— 标题栏胶囊与全局状态灯用这一套。
    All,
    /// 未读完成（聚焦即清）—— 托盘用这一套。
    Unread,
}

/// 一个项目在托盘菜单 / 标题栏胶囊里的档位（声明顺序即排序：attention > working > done > idle）。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum AiProjectKind {
    Attention,
    Working,
    Done,
    Idle,
}

impl AiProjectKind {
    #[cfg(test)]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Attention => "attention",
            Self::Working => "working",
            Self::Done => "done",
            Self::Idle => "idle",
        }
    }

    /// 下拉行右侧那句状态文案的 key（`app.trayStatus.{kind}`，与托盘菜单共用）。
    pub fn tray_status_key(self) -> &'static str {
        match self {
            Self::Attention => "trayStatus.attention",
            Self::Working => "trayStatus.working",
            Self::Done => "trayStatus.done",
            Self::Idle => "trayStatus.idle",
        }
    }
}

/// 进入 AI agent 的一个项目。
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AiProjectEntry {
    pub id: String,
    pub name: String,
    pub kind: AiProjectKind,
}

/// [`collect_ai_projects`] 的产物：三个 **pane 级**计数 + 按项目聚合的明细。
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct AiProjects {
    pub attention: usize,
    pub working: usize,
    pub done: usize,
    pub entries: Vec<AiProjectEntry>,
}

/// 按项目聚合出「进入 AI agent 的项目」。
pub fn collect_ai_projects<'a>(
    panes: impl IntoIterator<Item = PaneRef<'a>>,
    projects: &[ProjectConfig],
    is_done: impl Fn(&str) -> bool,
) -> AiProjects {
    let mut acc: HashMap<&'a str, [bool; 4]> = HashMap::new();
    let mut out = AiProjects::default();

    for pane in panes {
        let slot = acc.entry(pane.project_id).or_insert([false; 4]);
        if pane.status == PaneStatus::Error || pane.attention {
            out.attention += 1;
            slot[0] = true;
        } else if pane.status == PaneStatus::AiWorking {
            out.working += 1;
            slot[1] = true;
        } else if pane.status == PaneStatus::AiIdle {
            slot[3] = true;
        }
        if is_done(pane.pane_id) && pane.status != PaneStatus::AiWorking {
            out.done += 1;
            slot[2] = true;
        }
    }

    let rank = |id: &str| {
        projects
            .iter()
            .position(|p| p.id == id)
            .unwrap_or(usize::MAX)
    };
    let mut entries: Vec<(usize, AiProjectEntry)> = acc
        .into_iter()
        .filter_map(|(id, [attention, working, done, idle])| {
            if !(attention || working || done || idle) {
                return None;
            }
            let kind = if attention {
                AiProjectKind::Attention
            } else if working {
                AiProjectKind::Working
            } else if done {
                AiProjectKind::Done
            } else {
                AiProjectKind::Idle
            };
            let name = projects
                .iter()
                .find(|p| p.id == id)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| id.to_string());
            Some((
                rank(id),
                AiProjectEntry {
                    id: id.to_string(),
                    name,
                    kind,
                },
            ))
        })
        .collect();
    entries.sort_by(|a, b| a.1.kind.cmp(&b.1.kind).then(a.0.cmp(&b.0)));
    out.entries = entries.into_iter().map(|(_, e)| e).collect();
    out
}

/// 标题栏那颗全局状态灯的五档（声明顺序即优先级：idle 最低、error 最高）。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Debug)]
pub enum TitleBarLight {
    #[default]
    Idle,
    Done,
    Working,
    Attention,
    Error,
}

impl TitleBarLight {
    #[cfg(test)]
    pub fn i18n_key(self) -> &'static str {
        match self {
            Self::Error => "titleBar.status.error",
            Self::Attention => "titleBar.status.attention",
            Self::Working => "titleBar.status.working",
            Self::Done => "titleBar.status.done",
            Self::Idle => "titleBar.status.idle",
        }
    }
}

/// 遍历所有项目所有 pane，取最紧急的一档。
pub fn compute_title_bar_light<'a>(
    panes: impl IntoIterator<Item = PaneRef<'a>>,
    is_done: impl Fn(&str) -> bool,
) -> TitleBarLight {
    let mut light = TitleBarLight::Idle;
    for pane in panes {
        let bump = if pane.status == PaneStatus::Error {
            TitleBarLight::Error
        } else if pane.attention {
            TitleBarLight::Attention
        } else if pane.status == PaneStatus::AiWorking {
            TitleBarLight::Working
        } else if is_done(pane.pane_id) {
            TitleBarLight::Done
        } else {
            continue;
        };
        light = light.max(bump);
    }
    light
}

// ─── 最大化 / 移动端改名 / pty 反查 ───────────────────────────

/// 最大化开关的三态口径：传 `Some(id)` 且当前不是它 → 换成它；传 `None` 或与当前相同 → 还原。
pub fn next_maximized(current: Option<&str>, requested: Option<&str>) -> Option<String> {
    match requested {
        Some(id) if current != Some(id) => Some(id.to_string()),
        _ => None,
    }
}

/// 目标 pane 是不是被最大化折掉了：别的组正铺满，它所在的组缩在折叠条里。
pub fn folded_by_maximize(layout: &SplitNode, maximized: Option<&str>, pane_id: &str) -> bool {
    let Some(max_leaf) = maximized.and_then(|id| layout.leaf_of_pane(id)) else {
        return false;
    };
    layout
        .leaf_of_pane(pane_id)
        .is_some_and(|leaf| leaf.id() != max_leaf.id())
}

/// 在**全部项目**的布局里按 `pane_id` 定位并改自定义名。返回「有没有真改动」。
pub fn rename_pane_in_states(
    states: &mut HashMap<String, ProjectState>,
    pane_id: &str,
    title: &str,
) -> bool {
    let next = if title.is_empty() {
        None
    } else {
        Some(title.to_string())
    };
    for state in states.values_mut() {
        let Some(pane) = state.pane_mut(pane_id) else {
            continue;
        };
        if pane.custom_title == next {
            return false;
        }
        pane.custom_title = next;
        return true;
    }
    false
}

/// `pty_id` → `(project_id, pane_id)`。
pub fn find_pane_of_pty(
    states: &HashMap<String, ProjectState>,
    pty_id: u32,
) -> Option<(String, String)> {
    states.iter().find_map(|(project_id, state)| {
        state
            .layouts()
            .find_map(|layout| layout.pane_by_pty(pty_id))
            .map(|pane| (project_id.clone(), pane.id.clone()))
    })
}

// ─── 终端回滚与字号缩放的纯函数(可测) ────────────────────────

/// 回滚行数上限。
pub const MAX_SCROLLBACK: u32 = 200_000;
/// 回滚行数缺省值。
pub const DEFAULT_SCROLLBACK: u32 = 10_000;

/// 回滚行数的钳制：非数字 / NaN / 负数 → 回落 10000；否则 `min(round(v), 200000)`。
pub fn resolve_scrollback(raw: f64) -> u32 {
    if !raw.is_finite() || raw < 0.0 {
        return DEFAULT_SCROLLBACK;
    }
    (raw.round() as u64).min(MAX_SCROLLBACK as u64) as u32
}

/// 终端字号的可调范围（设置页滑杆与快捷缩放同一把尺子）。
pub const TERMINAL_FONT_SIZE_MIN: f64 = 10.0;
pub const TERMINAL_FONT_SIZE_MAX: f64 = 24.0;
/// 默认终端字号（Ctrl+0 回到这里）。
pub const DEFAULT_TERMINAL_FONT_SIZE: f64 = 14.0;

/// 终端字号快捷缩放的三个方向。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalZoom {
    In,
    Out,
    Reset,
}

/// 缩放之后的字号。一档 = 1px，结果取整并钳在滑杆范围里。
pub fn zoomed_terminal_font_size(current: f64, zoom: TerminalZoom) -> f64 {
    let (min, max) = (TERMINAL_FONT_SIZE_MIN, TERMINAL_FONT_SIZE_MAX);
    match zoom {
        TerminalZoom::Reset => DEFAULT_TERMINAL_FONT_SIZE,
        TerminalZoom::In if current >= max => current,
        TerminalZoom::Out if current <= min => current,
        TerminalZoom::In => (current.round() + 1.0).clamp(min, max),
        TerminalZoom::Out => (current.round() - 1.0).clamp(min, max),
    }
}

// ─── 终端环境变量与会话续接/分支自记账 ───────────────────────

/// 新建本地终端要注入的环境变量：设置页的全局表打底，项目级表覆盖同名项。
pub fn merge_terminal_env(
    global: &[ProjectEnvVar],
    project: &[ProjectEnvVar],
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for var in global.iter().chain(project).filter(|v| v.enabled) {
        let entry = (var.key.clone(), var.value.clone());
        match out.iter_mut().find(|(key, _)| same_env_key(key, &var.key)) {
            Some(slot) => *slot = entry,
            None => out.push(entry),
        }
    }
    out
}

fn same_env_key(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// 启动恢复某个 pane 时该不该自动续接、续接命令是什么。
pub fn resolve_auto_resume_command(
    enabled: bool,
    resume_pending: bool,
    session: Option<&AiSessionRef>,
    remote: bool,
) -> Option<String> {
    if !enabled || !resume_pending || remote {
        return None;
    }
    let session = session?;
    mt_ai::agent::resume_command(session.agent.as_deref(), &session.session_id)
}

/// 续接时 PTY 该以哪个目录启动。
pub fn resolve_resume_cwd(session: &AiSessionRef) -> Option<String> {
    resolve_resume_cwd_with(
        session,
        mt_ai::sessions::claude_session_in_cwd_bucket,
        mt_ai::sessions::lookup_ai_session_cwd,
    )
}

fn resolve_resume_cwd_with(
    session: &AiSessionRef,
    in_bucket: impl FnOnce(&str, &str) -> bool,
    lookup: impl FnOnce(String) -> Option<String>,
) -> Option<String> {
    let looks_up = mt_ai::AgentKind::from_session_agent(session.agent.as_deref())
        .is_some_and(|k| k.looks_up_session_cwd());
    if let Some(cwd) = session.cwd.as_deref() {
        if !Path::new(cwd).is_dir() {
            return None;
        }
        if looks_up
            && !in_bucket(cwd, &session.session_id)
            && let Some(found) = lookup(session.session_id.clone())
        {
            return Some(found);
        }
        return Some(cwd.to_string());
    }
    if !looks_up {
        return None;
    }
    lookup(session.session_id.clone())
}

/// 启动恢复时，续接 pane 的 PTY 该在哪个目录起 + 反查到的会话 cwd。
pub fn decide_resume_cwd(
    pane_cwd: Option<String>,
    session: &AiSessionRef,
    resolve: impl FnOnce(&AiSessionRef) -> Option<String>,
) -> (Option<String>, Option<String>) {
    let session_cwd = resolve(session);
    let start = pane_cwd.or_else(|| session_cwd.clone());
    (start, session_cwd)
}

/// 把后台反查所得的会话 cwd 写回 pane 的会话身份。返回「真改了」。
pub fn apply_resolved_session_cwd(session: &mut AiSessionRef, session_id: &str, cwd: &str) -> bool {
    if session.session_id != session_id || session.cwd.as_deref() == Some(cwd) {
        return false;
    }
    session.cwd = Some(cwd.to_string());
    true
}

/// fork 出的新 PTY 该以哪个目录启动（同步磁盘遍历，调用方必须丢后台）。
pub fn resolve_fork_cwd(session: &AiSessionRef) -> Option<String> {
    resolve_resume_cwd(session)
}

/// 一条待落账的 fork 登记。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingFork {
    /// 归一化（小写）的 agent 标识。
    pub agent: String,
    /// 被 fork 的那个会话 id。
    pub parent_session_id: String,
}

/// 一次 pending 登记遇上新会话身份时该不该落边。
pub fn resolve_fork_edge(
    pending: &PendingFork,
    session: &AiSessionRef,
) -> Option<mt_config::SavedLineageEdge> {
    let agent = session
        .agent
        .as_deref()
        .unwrap_or("claude")
        .to_ascii_lowercase();
    if agent != pending.agent {
        return None;
    }
    if session.session_id.is_empty() || session.session_id == pending.parent_session_id {
        return None;
    }
    Some(mt_config::SavedLineageEdge {
        agent,
        session_id: session.session_id.clone(),
        parent_session_id: pending.parent_session_id.clone(),
        fork_point_uuid: None,
    })
}

/// 把一条边并进自记账表；child 已有边就**不覆盖**，返回是否真写了。
pub fn push_lineage_edge(
    existing: &mut Vec<mt_config::SavedLineageEdge>,
    edge: mt_config::SavedLineageEdge,
) -> bool {
    if existing.iter().any(|e| e.session_id == edge.session_id) {
        return false;
    }
    existing.push(edge);
    true
}

pub fn collect_node_ids(node: &SplitNode, out: &mut HashSet<String>) {
    out.insert(node.id().to_string());
    if let SplitNode::Split { children, .. } = node {
        for c in children {
            collect_node_ids(c, out);
        }
    }
}

/// 从 projectTree 里摘掉一个项目（递归进分组）。
pub fn remove_from_tree(tree: &mut Vec<mt_config::ProjectTreeItem>, project_id: &str) {
    tree.retain_mut(|item| match item {
        mt_config::ProjectTreeItem::ProjectId(id) => id != project_id,
        mt_config::ProjectTreeItem::Group(group) => {
            remove_from_tree(&mut group.children, project_id);
            true
        }
    });
}

// ─── 页签标题跟随 shell(OSC 0/2)的纯函数(可测) ──────────────

/// OSC 标题的字符数上限（按字素）。
pub const MAX_OSC_TITLE_GRAPHEMES: usize = 48;

/// 收敛 shell 报上来的窗口标题：砍控制字符 → 去首尾空白 → 按**字素**限长。
pub fn sanitize_osc_title(raw: &str) -> Option<String> {
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let graphemes: Vec<&str> = UnicodeSegmentation::graphemes(trimmed, true).collect();
    if graphemes.len() <= MAX_OSC_TITLE_GRAPHEMES {
        return Some(trimmed.to_string());
    }
    let mut out = graphemes[..MAX_OSC_TITLE_GRAPHEMES - 1].concat();
    out.push('…');
    Some(out)
}

/// 「这条标题就是 shell 自己的默认标题」—— 等于什么信息都没给，副段不该显示它。
pub fn is_default_shell_title(title: &str, shell_name: &str) -> bool {
    let title = title.trim();
    if title.is_empty() {
        return true;
    }
    if default_shell_title_core(title, shell_name) {
        return true;
    }
    const ADMIN_PREFIX: &str = "Administrator: ";
    if title.len() > ADMIN_PREFIX.len()
        && title.is_char_boundary(ADMIN_PREFIX.len())
        && title[..ADMIN_PREFIX.len()].eq_ignore_ascii_case(ADMIN_PREFIX)
    {
        let rest = title[ADMIN_PREFIX.len()..].trim();
        return rest.is_empty() || default_shell_title_core(rest, shell_name);
    }
    false
}

fn default_shell_title_core(title: &str, shell_name: &str) -> bool {
    let lower = title.to_lowercase();
    if !shell_name.trim().is_empty() && lower == shell_name.trim().to_lowercase() {
        return true;
    }
    if lower.starts_with("powershell") {
        return true;
    }
    if matches!(
        lower.as_str(),
        "pwsh" | "windows powershell" | "command prompt" | "bash" | "zsh" | "fish" | "nu"
    ) {
        return true;
    }
    lower == "cmd.exe" || lower.ends_with("\\cmd.exe")
}

/// 页签副段的口径。返回 `None` = 这个 pane 不显示副段。
pub fn osc_subtitle(pane: &PaneState, enabled: bool) -> Option<String> {
    subtitle_for_title(pane, pane.osc_title.as_deref(), enabled)
}

fn subtitle_for_title(pane: &PaneState, title: Option<&str>, enabled: bool) -> Option<String> {
    if !enabled {
        return None;
    }
    if pane.custom_title.as_deref().is_some_and(|t| !t.is_empty()) {
        return None;
    }
    let title = title?.trim();
    if title.is_empty() || is_default_shell_title(title, &pane.shell_name) {
        return None;
    }
    Some(strip_shell_in_prefix(title, &pane.shell_name).to_string())
}

/// OSC 标题从 `pane.osc_title` 换成 `next` 之后，页签上**看得见**的副段变没变。
pub fn visible_subtitle_changes(pane: &PaneState, next: Option<&str>, enabled: bool) -> bool {
    subtitle_for_title(pane, pane.osc_title.as_deref(), enabled)
        != subtitle_for_title(pane, next, enabled)
}

/// 这个 pane 现在该不该显示副段：开关开着，**且 tab 上没在显示 AI 会话身份**。
pub fn subtitle_enabled(config: &mt_config::AppConfig, pane: &PaneState) -> bool {
    config.tab_title_follows_shell.unwrap_or(true)
        && !pane.shows_ai_session(config.ai_auto_resume.unwrap_or(true))
}

fn strip_shell_in_prefix<'a>(title: &'a str, shell_name: &str) -> &'a str {
    let shell = shell_name.trim();
    if shell.is_empty() {
        return title;
    }
    let prefix = format!("{shell} in ");
    if title.len() > prefix.len()
        && title.is_char_boundary(prefix.len())
        && title[..prefix.len()].eq_ignore_ascii_case(&prefix)
    {
        let rest = title[prefix.len()..].trim();
        if !rest.is_empty() {
            return rest;
        }
    }
    title
}

/// pane 显示名**主段**的判定本体：自定义名 > 远程连接名 > shell 名。
pub fn pane_primary_label_of(
    project: Option<&ProjectConfig>,
    connections: &[mt_config::SshConnection],
    pane: &PaneState,
) -> String {
    if let Some(title) = pane.custom_title.as_deref().filter(|t| !t.is_empty()) {
        return title.to_string();
    }
    if let Some(project) = project.filter(|p| ssh_conn::is_remote_project(p)) {
        return ssh_conn::remote_pane_label(project, connections);
    }
    pane.shell_name.clone()
}

/// pane 显示名两段（主段 + 副段）的判定本体。
pub fn pane_title_parts_of(
    project: Option<&ProjectConfig>,
    connections: &[mt_config::SshConnection],
    pane: &PaneState,
    enabled: bool,
) -> (String, Option<String>) {
    (
        pane_primary_label_of(project, connections, pane),
        osc_subtitle(pane, enabled),
    )
}

/// 把两段拼成一行 —— `pane_display_label` 与移动端快照共用这一个拼法。
pub fn join_title_parts(primary: &str, subtitle: Option<&str>) -> String {
    match subtitle {
        Some(sub) if !sub.is_empty() => format!("{primary} · {sub}"),
        _ => primary.to_string(),
    }
}

// ─── 项目的最近使用序(项目切换器空查询的排序) ─────────────────

/// 激活一个项目：把它提到最近使用序的最前（已在表里就挪上来，不重复）。
pub fn touch_recent_project(recent: &mut Vec<String>, id: &str) {
    recent.retain(|existing| existing != id);
    recent.insert(0, id.to_string());
}

/// 项目被移除：从最近使用序里摘掉，其余次序不动。
pub fn forget_recent_project(recent: &mut Vec<String>, id: &str) {
    recent.retain(|existing| existing != id);
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_app_core::tree::{ProjectPanel, SplitDirection};

    fn project(id: &str, name: &str) -> ProjectConfig {
        ProjectConfig::new(id, name, format!("/tmp/{id}"))
    }

    #[test]
    fn 终端字号快捷缩放() {
        use TerminalZoom::*;
        assert_eq!(zoomed_terminal_font_size(14.0, In), 15.0);
        assert_eq!(zoomed_terminal_font_size(14.0, Out), 13.0);
        assert_eq!(zoomed_terminal_font_size(13.6, In), 15.0);
        assert_eq!(zoomed_terminal_font_size(TERMINAL_FONT_SIZE_MAX, In), 24.0);
        assert_eq!(zoomed_terminal_font_size(TERMINAL_FONT_SIZE_MIN, Out), 10.0);
        assert_eq!(zoomed_terminal_font_size(30.0, In), 30.0);
        assert_eq!(zoomed_terminal_font_size(30.0, Out), 24.0);
        assert_eq!(zoomed_terminal_font_size(8.0, In), 10.0);
        assert_eq!(
            zoomed_terminal_font_size(22.0, Reset),
            DEFAULT_TERMINAL_FONT_SIZE
        );
        assert_eq!(
            mt_config::AppConfig::default().terminal_font_size,
            DEFAULT_TERMINAL_FONT_SIZE
        );
    }

    fn pane<'a>(
        project_id: &'a str,
        pane_id: &'a str,
        status: PaneStatus,
        attention: bool,
    ) -> PaneRef<'a> {
        PaneRef {
            project_id,
            pane_id,
            status,
            attention,
        }
    }

    fn kinds(projects: &AiProjects) -> Vec<(&str, &'static str)> {
        projects
            .entries
            .iter()
            .map(|e| (e.id.as_str(), e.kind.as_str()))
            .collect()
    }

    #[test]
    fn ai项目入选只看有没有_ai会话() {
        let projects = [
            project("p1", "一"),
            project("p2", "二"),
            project("p3", "三"),
        ];
        let panes = vec![
            pane("p1", "a", PaneStatus::Idle, false),
            pane("p2", "b", PaneStatus::AiIdle, false),
            pane("p3", "c", PaneStatus::AiWorking, false),
        ];
        let out = collect_ai_projects(panes, &projects, |_| false);
        assert_eq!(kinds(&out), vec![("p3", "working"), ("p2", "idle")]);
        assert_eq!((out.attention, out.working, out.done), (0, 1, 0));
    }

    #[test]
    fn ai项目档位取项目内最高一档() {
        let projects = [project("p1", "一")];
        let panes = vec![
            pane("p1", "a", PaneStatus::AiIdle, false),
            pane("p1", "b", PaneStatus::AiWorking, false),
            pane("p1", "c", PaneStatus::AiIdle, true),
        ];
        let out = collect_ai_projects(panes, &projects, |_| false);
        assert_eq!(kinds(&out), vec![("p1", "attention")]);
        assert_eq!((out.attention, out.working, out.done), (1, 1, 0));
    }

    #[test]
    fn 异常_pane_算待确认() {
        let projects = [project("p1", "一")];
        let out = collect_ai_projects(
            vec![pane("p1", "a", PaneStatus::Error, false)],
            &projects,
            |_| false,
        );
        assert_eq!(kinds(&out), vec![("p1", "attention")]);
        assert_eq!(out.attention, 1);
    }

    #[test]
    fn 已完成判据排除又开始跑的() {
        let projects = [project("p1", "一"), project("p2", "二")];
        let panes = vec![
            pane("p1", "a", PaneStatus::AiIdle, false),
            pane("p2", "b", PaneStatus::AiWorking, false),
        ];
        let out = collect_ai_projects(panes, &projects, |_| true);
        assert_eq!(out.done, 1);
        assert_eq!(kinds(&out), vec![("p2", "working"), ("p1", "done")]);
    }

    #[test]
    fn ai项目排序按档位再按配置次序() {
        let projects = [
            project("p1", "一"),
            project("p2", "二"),
            project("p3", "三"),
            project("p4", "四"),
            project("p5", "五"),
        ];
        let panes = vec![
            pane("p5", "e", PaneStatus::AiIdle, false),
            pane("p4", "d", PaneStatus::AiIdle, false),
            pane("p3", "c", PaneStatus::AiWorking, false),
            pane("p2", "b", PaneStatus::AiWorking, false),
            pane("p1", "a", PaneStatus::AiIdle, true),
        ];
        let out = collect_ai_projects(panes, &projects, |_| false);
        assert_eq!(
            kinds(&out),
            vec![
                ("p1", "attention"),
                ("p2", "working"),
                ("p3", "working"),
                ("p4", "idle"),
                ("p5", "idle"),
            ]
        );
    }

    #[test]
    fn ai项目名缺配置时退回_id() {
        let projects = [project("p1", "正经名字")];
        let panes = vec![
            pane("p1", "a", PaneStatus::AiIdle, false),
            pane("ghost", "b", PaneStatus::AiIdle, false),
        ];
        let out = collect_ai_projects(panes, &projects, |_| false);
        let names: Vec<&str> = out.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["正经名字", "ghost"]);
    }

    #[test]
    fn ai项目列表不做截断() {
        let projects: Vec<ProjectConfig> = (0..30)
            .map(|i| project(&format!("p{i}"), &format!("项目{i}")))
            .collect();
        let ids: Vec<String> = (0..30).map(|i| format!("p{i}")).collect();
        let panes: Vec<PaneRef<'_>> = ids
            .iter()
            .map(|id| pane(id.as_str(), id.as_str(), PaneStatus::AiIdle, false))
            .collect();
        let out = collect_ai_projects(panes, &projects, |_| false);
        assert_eq!(out.entries.len(), 30);
    }

    #[test]
    fn 没有_ai_会话时列表为空() {
        let out = collect_ai_projects(Vec::new(), &[], |_| false);
        assert_eq!(out, AiProjects::default());
    }

    #[test]
    fn 状态灯取最紧急一档() {
        let done = |id: &str| id == "d";
        assert_eq!(
            compute_title_bar_light(Vec::new(), done),
            TitleBarLight::Idle
        );
        assert_eq!(
            compute_title_bar_light(vec![pane("p", "d", PaneStatus::Idle, false)], done),
            TitleBarLight::Done
        );
        assert_eq!(
            compute_title_bar_light(
                vec![
                    pane("p", "d", PaneStatus::Idle, false),
                    pane("p", "w", PaneStatus::AiWorking, false),
                ],
                done
            ),
            TitleBarLight::Working
        );
        assert_eq!(
            compute_title_bar_light(
                vec![
                    pane("p", "w", PaneStatus::AiWorking, false),
                    pane("p", "a", PaneStatus::AiIdle, true),
                ],
                done
            ),
            TitleBarLight::Attention
        );
        assert_eq!(
            compute_title_bar_light(
                vec![
                    pane("p", "a", PaneStatus::AiIdle, true),
                    pane("p", "e", PaneStatus::Error, false),
                ],
                done
            ),
            TitleBarLight::Error
        );
    }

    #[test]
    fn 状态灯一个_pane_只贡献一档() {
        assert_eq!(
            compute_title_bar_light(vec![pane("p", "x", PaneStatus::AiIdle, true)], |_| true),
            TitleBarLight::Attention
        );
        assert_eq!(
            compute_title_bar_light(vec![pane("p", "x", PaneStatus::AiWorking, false)], |_| true),
            TitleBarLight::Working
        );
    }

    #[test]
    fn 一份_pane_快照喂两个聚合器与各扫一遍等价() {
        let projects = vec![project("a", "A"), project("b", "B")];
        let panes = vec![
            pane("a", "w", PaneStatus::AiWorking, false),
            pane("a", "d", PaneStatus::Idle, false),
            pane("b", "x", PaneStatus::AiIdle, true),
        ];
        let done = |id: &str| id == "d";

        let light_merged = compute_title_bar_light(panes.iter().copied(), done);
        let projects_merged = collect_ai_projects(panes.iter().copied(), &projects, done);
        let light_split = compute_title_bar_light(panes.clone(), done);
        let projects_split = collect_ai_projects(panes.clone(), &projects, done);

        assert_eq!(light_merged, light_split);
        assert_eq!(projects_merged, projects_split);
        assert_eq!(light_merged, TitleBarLight::Attention);
        assert_eq!(projects_merged.attention, 1);
        assert_eq!(projects_merged.working, 1);
        assert_eq!(projects_merged.done, 1);
        assert_eq!(projects_merged.entries.len(), 2);
    }

    #[test]
    fn 状态灯文案_key_齐全() {
        for (light, key) in [
            (TitleBarLight::Error, "titleBar.status.error"),
            (TitleBarLight::Attention, "titleBar.status.attention"),
            (TitleBarLight::Working, "titleBar.status.working"),
            (TitleBarLight::Done, "titleBar.status.done"),
            (TitleBarLight::Idle, "titleBar.status.idle"),
        ] {
            assert_eq!(light.i18n_key(), key);
            for locale in mt_i18n::Locale::ALL {
                assert!(
                    mt_i18n::lookup(locale, "app", key).is_some(),
                    "字典缺条目 app.{key}({locale})"
                );
            }
        }
        for kind in [
            AiProjectKind::Attention,
            AiProjectKind::Working,
            AiProjectKind::Done,
            AiProjectKind::Idle,
        ] {
            for locale in mt_i18n::Locale::ALL {
                assert!(
                    mt_i18n::lookup(locale, "app", kind.tray_status_key()).is_some(),
                    "字典缺条目 app.{}({locale})",
                    kind.tray_status_key()
                );
            }
        }
    }

    fn session(agent: Option<&str>, id: &str) -> AiSessionRef {
        AiSessionRef {
            agent: agent.map(str::to_string),
            session_id: id.to_string(),
            cwd: None,
        }
    }

    fn two_projects() -> (HashMap<String, ProjectState>, String, String) {
        let mut a = PaneState::new("pwsh");
        a.pty_id = Some(1);
        let mut b = PaneState::new("bash");
        b.pty_id = Some(2);
        let (a_id, b_id) = (a.id.clone(), b.id.clone());

        let mut states = HashMap::new();
        let mut sa = ProjectState::new();
        sa.panels.push(ProjectPanel::new(SplitNode::leaf(a)));
        states.insert("p-a".to_string(), sa);
        let mut sb = ProjectState::new();
        sb.panels.push(ProjectPanel::new(SplitNode::leaf(b)));
        states.insert("p-b".to_string(), sb);
        states.insert("p-empty".to_string(), ProjectState::new());
        (states, a_id, b_id)
    }

    fn title_of(states: &HashMap<String, ProjectState>, pane_id: &str) -> Option<String> {
        states
            .values()
            .find_map(|s| s.pane(pane_id))
            .and_then(|p| p.custom_title.clone())
    }

    #[test]
    fn 改会话名按_pane_id_跨项目定位() {
        let (mut states, _a_id, b_id) = two_projects();
        assert!(rename_pane_in_states(&mut states, &b_id, "手机改的名"));
        assert_eq!(title_of(&states, &b_id).as_deref(), Some("手机改的名"));
    }

    #[test]
    fn 改会话名传空串等于清除自定义名() {
        let (mut states, a_id, _) = two_projects();
        assert!(rename_pane_in_states(&mut states, &a_id, "X"));
        assert!(rename_pane_in_states(&mut states, &a_id, ""));
        assert_eq!(title_of(&states, &a_id), None);
        assert!(!rename_pane_in_states(&mut states, &a_id, ""));
    }

    #[test]
    fn 改会话名未命中时什么都不改() {
        let (mut states, a_id, b_id) = two_projects();
        assert!(!rename_pane_in_states(&mut states, "pane-不存在", "X"));
        assert_eq!(title_of(&states, &a_id), None);
        assert_eq!(title_of(&states, &b_id), None);
    }

    #[test]
    fn 改会话名同名时不算改动() {
        let (mut states, a_id, _) = two_projects();
        assert!(rename_pane_in_states(&mut states, &a_id, "同一个名"));
        assert!(!rename_pane_in_states(&mut states, &a_id, "同一个名"));
    }

    #[test]
    fn pty_反查得到项目与_pane() {
        let (states, a_id, b_id) = two_projects();
        assert_eq!(
            find_pane_of_pty(&states, 1),
            Some(("p-a".to_string(), a_id))
        );
        assert_eq!(
            find_pane_of_pty(&states, 2),
            Some(("p-b".to_string(), b_id))
        );
        assert_eq!(find_pane_of_pty(&states, 99), None);
    }

    #[test]
    fn 自动续接命令按_agent_分派() {
        let s = session(Some("codex"), "rollout_9");
        assert_eq!(
            resolve_auto_resume_command(true, true, Some(&s), false).as_deref(),
            Some("codex resume rollout_9")
        );
        let s = session(Some("grok"), "0199-x");
        assert_eq!(
            resolve_auto_resume_command(true, true, Some(&s), false).as_deref(),
            Some("grok --resume 0199-x")
        );
        let s = session(Some("omp"), "1f9d2a6b9c0d1234");
        assert_eq!(
            resolve_auto_resume_command(true, true, Some(&s), false).as_deref(),
            Some("omp --resume 1f9d2a6b9c0d1234")
        );
        let s = session(Some("pi"), "01a17c02-730e-74db-ab0c-337bb007000f");
        assert_eq!(
            resolve_auto_resume_command(true, true, Some(&s), false).as_deref(),
            Some("pi --session 01a17c02-730e-74db-ab0c-337bb007000f")
        );
        let s = session(Some("agy"), "7e54f704-1278-4123-8ad4-11e8f6922c82");
        assert_eq!(
            resolve_auto_resume_command(true, true, Some(&s), false).as_deref(),
            Some("agy --conversation 7e54f704-1278-4123-8ad4-11e8f6922c82")
        );
        let s = session(Some("opencode"), "ses_dd90b895ffferq4eFbf1HlpwE3");
        assert_eq!(
            resolve_auto_resume_command(true, true, Some(&s), false).as_deref(),
            Some("opencode -s ses_dd90b895ffferq4eFbf1HlpwE3")
        );
        for agent in [None, Some(""), Some("claude-code")] {
            let s = session(agent, "abc-123");
            assert_eq!(
                resolve_auto_resume_command(true, true, Some(&s), false).as_deref(),
                Some("claude --resume abc-123"),
                "{agent:?}"
            );
        }
    }

    #[test]
    fn 自动续接认不出的_agent_不续() {
        for agent in ["gemini", "open-code"] {
            let s = session(Some(agent), "abc-123");
            assert!(
                resolve_auto_resume_command(true, true, Some(&s), false).is_none(),
                "{agent}"
            );
        }
    }

    #[test]
    fn 自动续接的四条否决() {
        let s = session(Some("claude"), "abc-123");
        assert!(resolve_auto_resume_command(false, true, Some(&s), false).is_none());
        assert!(resolve_auto_resume_command(true, false, Some(&s), false).is_none());
        assert!(resolve_auto_resume_command(true, true, Some(&s), true).is_none());
        assert!(resolve_auto_resume_command(true, true, None, false).is_none());
    }

    #[test]
    fn 自动续接的_id_白名单() {
        for bad in [
            "a b",
            "a;rm -rf /",
            "a|b",
            "a\nb",
            "a$(x)",
            "a`x`",
            "a'b",
            "",
        ] {
            let s = session(Some("claude"), bad);
            assert!(
                resolve_auto_resume_command(true, true, Some(&s), false).is_none(),
                "应拒绝: {bad:?}"
            );
        }
    }

    #[test]
    fn 会话目录不存在时不作数() {
        let mut s = session(Some("claude"), "abc-123");
        s.cwd = Some("D:/definitely-not-here/xyz".into());
        assert_eq!(resolve_resume_cwd(&s), None);

        let tmp = std::env::temp_dir();
        s.cwd = Some(tmp.to_string_lossy().to_string());
        assert_eq!(
            resolve_resume_cwd(&s),
            Some(tmp.to_string_lossy().to_string())
        );
    }

    #[test]
    fn codex_会话不反查目录() {
        let s = session(Some("codex"), "rollout_9");
        assert_eq!(resolve_resume_cwd(&s), None);
    }

    #[test]
    fn 续接启动目录_pane_优先会话兜底() {
        let s = session(Some("claude"), "abc-123");
        let found = || Some("D:/proj/sub".to_string());

        assert_eq!(
            decide_resume_cwd(Some("D:/wt".into()), &s, |_| found()),
            (Some("D:/wt".into()), Some("D:/proj/sub".into()))
        );
        assert_eq!(
            decide_resume_cwd(None, &s, |_| found()),
            (Some("D:/proj/sub".into()), Some("D:/proj/sub".into()))
        );
        assert_eq!(decide_resume_cwd(None, &s, |_| None), (None, None));
        assert_eq!(
            decide_resume_cwd(Some("D:/wt".into()), &s, |_| None),
            (Some("D:/wt".into()), None)
        );
    }

    #[test]
    fn 续接启动目录_codex_omp_不反查() {
        use std::cell::Cell;
        let calls = Cell::new(0);
        let lookup = |_: String| {
            calls.set(calls.get() + 1);
            Some("D:/from-jsonl".to_string())
        };
        let in_bucket = |_: &str, _: &str| true;
        for agent in ["codex", "omp", "pi", "grok", "agy", "opencode", "gemini"] {
            let mut s = session(Some(agent), "rollout_9");
            assert_eq!(
                decide_resume_cwd(None, &s, |s| resolve_resume_cwd_with(s, in_bucket, lookup)),
                (None, None),
                "{agent} 不该反查"
            );
            let tmp = std::env::temp_dir().to_string_lossy().to_string();
            s.cwd = Some(tmp.clone());
            assert_eq!(
                resolve_resume_cwd_with(&s, |_, _| panic!("{agent} 不该查桶"), lookup),
                Some(tmp)
            );
        }
        assert_eq!(calls.get(), 0, "非 claude 系一次都不许翻盘");

        for agent in [Some("claude"), None, Some("claude-code")] {
            let s = session(agent, "abc-123");
            assert_eq!(
                decide_resume_cwd(None, &s, |s| resolve_resume_cwd_with(s, in_bucket, lookup)).0,
                Some("D:/from-jsonl".into())
            );
        }
        assert_eq!(calls.get(), 3);

        let tmp = std::env::temp_dir().to_string_lossy().to_string();
        let mut s = session(Some("claude"), "abc-123");
        s.cwd = Some(tmp.clone());
        assert_eq!(
            decide_resume_cwd(None, &s, |s| resolve_resume_cwd_with(s, in_bucket, lookup)),
            (Some(tmp.clone()), Some(tmp))
        );
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn 续接启动目录_会话被搬进_worktree_桶时以反查为准() {
        let tmp = std::env::temp_dir().to_string_lossy().to_string();
        let mut s = session(Some("claude"), "abc-123");
        s.cwd = Some(tmp.clone());

        let moved = resolve_resume_cwd_with(
            &s,
            |cwd, id| {
                assert_eq!((cwd, id), (tmp.as_str(), "abc-123"));
                false
            },
            |_| Some("D:/proj/.claude/worktrees/wt".to_string()),
        );
        assert_eq!(moved.as_deref(), Some("D:/proj/.claude/worktrees/wt"));

        let not_found = resolve_resume_cwd_with(&s, |_, _| false, |_| None);
        assert_eq!(not_found, Some(tmp));
    }

    #[test]
    fn 反查所得目录只写回同一个会话() {
        let mut s = session(Some("claude"), "abc-123");
        assert!(apply_resolved_session_cwd(&mut s, "abc-123", "D:/p"));
        assert_eq!(s.cwd.as_deref(), Some("D:/p"));
        assert!(
            !apply_resolved_session_cwd(&mut s, "abc-123", "D:/p"),
            "没变不落盘"
        );
        let mut other = session(Some("claude"), "new-456");
        assert!(!apply_resolved_session_cwd(&mut other, "abc-123", "D:/p"));
        assert_eq!(other.cwd, None);
    }

    #[test]
    fn 回滚行数钳制的四个分支() {
        assert_eq!(resolve_scrollback(0.0), 0);
        assert_eq!(resolve_scrollback(-1.0), DEFAULT_SCROLLBACK);
        assert_eq!(resolve_scrollback(999_999.0), MAX_SCROLLBACK);
        assert_eq!(resolve_scrollback(f64::NAN), DEFAULT_SCROLLBACK);
        assert_eq!(resolve_scrollback(f64::INFINITY), DEFAULT_SCROLLBACK);
        assert_eq!(resolve_scrollback(1234.6), 1235);
        assert_eq!(resolve_scrollback(MAX_SCROLLBACK as f64), MAX_SCROLLBACK);
    }

    fn env_var(key: &str, value: &str, enabled: bool) -> ProjectEnvVar {
        ProjectEnvVar {
            key: key.into(),
            value: value.into(),
            enabled,
        }
    }

    fn env_pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn 终端环境变量_项目级覆盖全局同名() {
        let global = [
            env_var("A", "global", true),
            env_var("B", "global", true),
            env_var("OFF", "global", false),
        ];
        let project = [
            env_var("B", "project", true),
            env_var("C", "project", true),
            env_var("A", "project-off", false),
        ];
        assert_eq!(
            merge_terminal_env(&global, &project),
            env_pairs(&[("A", "global"), ("B", "project"), ("C", "project")])
        );
        assert_eq!(
            merge_terminal_env(&global, &[]),
            env_pairs(&[("A", "global"), ("B", "global")])
        );
        assert_eq!(
            merge_terminal_env(&[], &project),
            env_pairs(&[("B", "project"), ("C", "project")])
        );
        assert!(merge_terminal_env(&[], &[]).is_empty());
    }

    #[test]
    fn 终端环境变量_同名判定随平台() {
        let merged =
            merge_terminal_env(&[env_var("Path", "g", true)], &[env_var("PATH", "p", true)]);
        if cfg!(windows) {
            assert_eq!(merged, env_pairs(&[("PATH", "p")]));
        } else {
            assert_eq!(merged, env_pairs(&[("Path", "g"), ("PATH", "p")]));
        }
    }

    fn pending(agent: &str, parent: &str) -> PendingFork {
        PendingFork {
            agent: agent.to_string(),
            parent_session_id: parent.to_string(),
        }
    }

    fn identity(agent: Option<&str>, id: &str) -> AiSessionRef {
        AiSessionRef {
            agent: agent.map(str::to_string),
            session_id: id.to_string(),
            cwd: None,
        }
    }

    #[test]
    fn fork_登记遇上新身份落边() {
        let edge = resolve_fork_edge(
            &pending("claude", "parent-1"),
            &identity(Some("claude"), "child-1"),
        )
        .expect("该落边");
        assert_eq!(edge.agent, "claude");
        assert_eq!(edge.session_id, "child-1");
        assert_eq!(edge.parent_session_id, "parent-1");
        assert_eq!(edge.fork_point_uuid, None);

        assert!(
            resolve_fork_edge(
                &pending("claude-code", "p"),
                &identity(Some("Claude-Code"), "c")
            )
            .is_some()
        );
        assert!(resolve_fork_edge(&pending("claude", "p"), &identity(None, "c")).is_some());
    }

    #[test]
    fn fork_登记的三条否决() {
        assert!(
            resolve_fork_edge(&pending("claude", "p"), &identity(Some("codex"), "c")).is_none()
        );
        assert!(
            resolve_fork_edge(&pending("claude", "p"), &identity(Some("claude"), "")).is_none()
        );
        assert!(
            resolve_fork_edge(
                &pending("claude", "same"),
                &identity(Some("claude"), "same")
            )
            .is_none()
        );
    }

    #[test]
    fn 自记账表按_child_去重() {
        let mut table = Vec::new();
        let edge = |child: &str, parent: &str| mt_config::SavedLineageEdge {
            agent: "claude".into(),
            session_id: child.into(),
            parent_session_id: parent.into(),
            fork_point_uuid: None,
        };
        assert!(push_lineage_edge(&mut table, edge("c", "p1")));
        assert!(!push_lineage_edge(&mut table, edge("c", "p2")));
        assert_eq!(table.len(), 1);
        assert_eq!(table[0].parent_session_id, "p1");
        assert!(push_lineage_edge(&mut table, edge("c2", "p2")));
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn 自记账边磁盘格式与_tauri_版互读() {
        let edge = mt_config::SavedLineageEdge {
            agent: "claude".into(),
            session_id: "child-1".into(),
            parent_session_id: "parent-1".into(),
            fork_point_uuid: None,
        };
        assert_eq!(
            serde_json::to_string(&edge).unwrap(),
            r#"{"agent":"claude","sessionId":"child-1","parentSessionId":"parent-1"}"#
        );

        let with_uuid = mt_config::SavedLineageEdge {
            fork_point_uuid: Some("m1".into()),
            ..edge
        };
        assert_eq!(
            serde_json::to_string(&with_uuid).unwrap(),
            r#"{"agent":"claude","sessionId":"child-1","parentSessionId":"parent-1","forkPointUuid":"m1"}"#
        );

        let parsed: mt_config::SavedLineageEdge =
            serde_json::from_str(r#"{"agent":"codex","sessionId":"c","parentSessionId":"p"}"#)
                .unwrap();
        assert_eq!(parsed.agent, "codex");
        assert_eq!(parsed.session_id, "c");
        assert_eq!(parsed.parent_session_id, "p");
        assert_eq!(parsed.fork_point_uuid, None);
    }

    #[test]
    fn 自记账边转成_mt_ai_形态逐字段直传() {
        let saved = mt_config::SavedLineageEdge {
            agent: "claude".into(),
            session_id: "c".into(),
            parent_session_id: "p".into(),
            fork_point_uuid: Some("m1".into()),
        };
        let bookkept = mt_ai::sessions::BookkeptLineageEdge {
            agent: saved.agent.clone(),
            session_id: saved.session_id.clone(),
            parent_session_id: saved.parent_session_id.clone(),
            fork_point_uuid: saved.fork_point_uuid.clone(),
        };
        assert_eq!(bookkept.agent, "claude");
        assert_eq!(bookkept.session_id, "c");
        assert_eq!(bookkept.parent_session_id, "p");
        assert_eq!(bookkept.fork_point_uuid.as_deref(), Some("m1"));
    }

    #[test]
    fn 最大化开关三态() {
        assert_eq!(next_maximized(None, Some("p1")).as_deref(), Some("p1"));
        assert_eq!(next_maximized(Some("p1"), Some("p1")), None);
        assert_eq!(
            next_maximized(Some("p1"), Some("p2")).as_deref(),
            Some("p2")
        );
        assert_eq!(next_maximized(Some("p1"), None), None);
        assert_eq!(next_maximized(None, None), None);
    }

    #[test]
    fn 被最大化折掉的判据落在叶子上() {
        let left = PaneState::new("pwsh");
        let mut tab = PaneState::new("pwsh");
        let right = PaneState::new("pwsh");
        let (left_id, right_id) = (left.id.clone(), right.id.clone());
        tab.id = "tab".into();
        let left_leaf = SplitNode::Leaf {
            id: "left-leaf".into(),
            active_pane_id: left_id.clone(),
            panes: vec![left, tab],
        };
        let layout = SplitNode::Split {
            id: "split".into(),
            direction: SplitDirection::Horizontal,
            children: vec![left_leaf, SplitNode::leaf(right)],
            sizes: vec![50.0, 50.0],
        };

        assert!(!folded_by_maximize(&layout, None, &right_id));
        assert!(folded_by_maximize(&layout, Some(&left_id), &right_id));
        assert!(!folded_by_maximize(&layout, Some(&left_id), &left_id));
        assert!(!folded_by_maximize(&layout, Some(&left_id), "tab"));
        assert!(!folded_by_maximize(&layout, Some("已关掉的"), &right_id));
        assert!(!folded_by_maximize(&layout, Some(&left_id), "已关掉的"));
    }

    #[test]
    fn osc_标题清洗去控制字符并归一空串() {
        assert_eq!(
            sanitize_osc_title("  ~/repo/mini-term  ").as_deref(),
            Some("~/repo/mini-term")
        );
        assert_eq!(
            sanitize_osc_title("\u{1b}\u{7} ~/repo \u{7}").as_deref(),
            Some("~/repo")
        );
        assert_eq!(sanitize_osc_title("").as_deref(), None);
        assert_eq!(sanitize_osc_title("   \t  ").as_deref(), None);
        assert_eq!(sanitize_osc_title("\u{1b}\u{7}\u{0}").as_deref(), None);
        assert_eq!(sanitize_osc_title("a\nb\tc").as_deref(), Some("abc"));
    }

    #[test]
    fn osc_标题按字素截断() {
        let ascii = "x".repeat(100);
        let cut = sanitize_osc_title(&ascii).unwrap();
        assert_eq!(cut.chars().count(), MAX_OSC_TITLE_GRAPHEMES);
        assert!(cut.ends_with('…'));

        let cjk = "目".repeat(100);
        let cut = sanitize_osc_title(&cjk).unwrap();
        assert_eq!(cut.chars().count(), MAX_OSC_TITLE_GRAPHEMES);
        assert_eq!(cut.len(), MAX_OSC_TITLE_GRAPHEMES * 3);

        let cluster = "\u{1f469}\u{200d}\u{1f4bb}".repeat(60);
        let cut = sanitize_osc_title(&cluster).unwrap();
        assert_eq!(
            UnicodeSegmentation::graphemes(cut.as_str(), true).count(),
            MAX_OSC_TITLE_GRAPHEMES
        );
        assert!(cut.trim_end_matches('…').ends_with('\u{1f4bb}'));

        let combining = "e\u{301}".repeat(60);
        let cut = sanitize_osc_title(&combining).unwrap();
        assert_eq!(
            UnicodeSegmentation::graphemes(cut.as_str(), true).count(),
            MAX_OSC_TITLE_GRAPHEMES
        );
        assert!(cut.trim_end_matches('…').ends_with('\u{301}'));

        let exact = "y".repeat(MAX_OSC_TITLE_GRAPHEMES);
        assert_eq!(sanitize_osc_title(&exact).as_deref(), Some(exact.as_str()));
    }

    #[test]
    fn 默认标题抑制表逐条() {
        assert!(is_default_shell_title("pwsh", "pwsh"));
        assert!(is_default_shell_title("PWSH", "pwsh"));
        assert!(is_default_shell_title("Git Bash", "git bash"));
        assert!(is_default_shell_title("pwsh", "Git Bash"));
        assert!(is_default_shell_title("PowerShell 7.5.3", "pwsh"));
        assert!(is_default_shell_title("powershell 7.5.3", "pwsh"));
        assert!(is_default_shell_title("PowerShell", "pwsh"));
        assert!(is_default_shell_title("Windows PowerShell", "pwsh"));
        assert!(is_default_shell_title("Command Prompt", "cmd"));
        assert!(is_default_shell_title("command prompt", "cmd"));
        assert!(is_default_shell_title("cmd.exe", "cmd"));
        assert!(is_default_shell_title(
            "C:\\WINDOWS\\system32\\cmd.exe",
            "cmd"
        ));
        assert!(is_default_shell_title(
            "c:\\windows\\system32\\CMD.EXE",
            "cmd"
        ));
        for s in ["bash", "zsh", "fish", "nu", "BASH", "Zsh"] {
            assert!(is_default_shell_title(s, "pwsh"), "{s} 该被抑制");
        }
        assert!(is_default_shell_title("Administrator: pwsh", "pwsh"));
        assert!(is_default_shell_title(
            "administrator: C:\\WINDOWS\\system32\\cmd.exe",
            "cmd"
        ));
        assert!(is_default_shell_title(
            "Administrator: Windows PowerShell",
            "pwsh"
        ));
        assert!(is_default_shell_title("", "pwsh"));
        assert!(is_default_shell_title("   ", "pwsh"));

        for s in ["~/repo/mini-term", "D:\\Git\\mini-term", "npm run dev"] {
            assert!(!is_default_shell_title(s, "pwsh"), "{s} 不该被抑制");
        }
        assert!(!is_default_shell_title("Administrator: ~/repo", "pwsh"));
        assert!(!is_default_shell_title("nushell", "pwsh"));
        assert!(is_default_shell_title("PowerShellery", "pwsh"));
    }

    fn titled(shell: &str, osc: Option<&str>, custom: Option<&str>) -> PaneState {
        let mut pane = PaneState::new(shell);
        pane.osc_title = osc.map(str::to_string);
        pane.custom_title = custom.map(str::to_string);
        pane
    }

    #[test]
    fn 副段的四道闸() {
        let p = titled("pwsh", Some("~/repo/mini-term"), None);
        assert_eq!(osc_subtitle(&p, true).as_deref(), Some("~/repo/mini-term"));
        assert_eq!(osc_subtitle(&p, false), None);

        assert_eq!(
            osc_subtitle(&titled("pwsh", Some("~/repo"), Some("构建")), true),
            None
        );
        assert_eq!(
            osc_subtitle(&titled("pwsh", Some("~/repo"), Some("")), true).as_deref(),
            Some("~/repo")
        );
        assert_eq!(osc_subtitle(&titled("pwsh", None, None), true), None);
        assert_eq!(osc_subtitle(&titled("pwsh", Some("   "), None), true), None);
        assert_eq!(
            osc_subtitle(&titled("pwsh", Some("PowerShell 7.5.3"), None), true),
            None
        );
        assert_eq!(
            osc_subtitle(&titled("pwsh", Some("pwsh"), None), true),
            None
        );
    }

    #[test]
    fn ai_会话在场时不显示副段() {
        let config = mt_config::AppConfig::default();
        let mut pane = titled("pwsh", Some("✳ Claude Code"), None);
        assert!(subtitle_enabled(&config, &pane));
        pane.status = PaneStatus::AiWorking;
        assert!(!subtitle_enabled(&config, &pane));
        pane.status = PaneStatus::AiIdle;
        assert!(!subtitle_enabled(&config, &pane));
        pane.status = PaneStatus::Idle;
        assert!(subtitle_enabled(&config, &pane));

        let off = mt_config::AppConfig {
            tab_title_follows_shell: Some(false),
            ..Default::default()
        };
        assert!(!subtitle_enabled(&off, &pane));
    }

    #[test]
    fn 副段剥掉_shell_in_前缀() {
        assert_eq!(
            osc_subtitle(&titled("pwsh", Some("pwsh in mini-term"), None), true).as_deref(),
            Some("mini-term")
        );
        assert_eq!(
            osc_subtitle(&titled("pwsh", Some("PWSH in ~/repo"), None), true).as_deref(),
            Some("~/repo")
        );
        assert_eq!(
            osc_subtitle(&titled("cmd", Some("pwsh in mini-term"), None), true).as_deref(),
            Some("pwsh in mini-term")
        );
        assert_eq!(
            osc_subtitle(&titled("pwsh", Some("pwsh in "), None), true).as_deref(),
            Some("pwsh in")
        );
        assert_eq!(
            osc_subtitle(&titled("pwsh", Some("pwsh in 终端"), None), true).as_deref(),
            Some("终端")
        );
    }

    #[test]
    fn 看不见的标题变化不算副段变化() {
        let pane = titled("pwsh", Some("~/repo/a"), None);
        assert!(visible_subtitle_changes(&pane, Some("~/repo/b"), true));
        assert!(visible_subtitle_changes(&pane, None, true));

        let ai = titled("pwsh", Some("✳ Claude Code"), None);
        assert!(!visible_subtitle_changes(&ai, Some("✶ Claude Code"), false));
        assert!(!visible_subtitle_changes(&ai, None, false));

        let named = titled("pwsh", Some("~/repo/a"), Some("构建"));
        assert!(!visible_subtitle_changes(&named, Some("~/repo/b"), true));

        let default = titled("pwsh", Some("pwsh"), None);
        assert!(!visible_subtitle_changes(
            &default,
            Some("PowerShell 7.5.3"),
            true
        ));
        assert!(visible_subtitle_changes(&default, Some("~/repo"), true));

        let posh = titled("pwsh", Some("pwsh in mini-term"), None);
        assert!(!visible_subtitle_changes(
            &posh,
            Some("PWSH in mini-term"),
            true
        ));
    }

    #[test]
    fn 两段拼接() {
        assert_eq!(join_title_parts("pwsh", Some("~/repo")), "pwsh · ~/repo");
        assert_eq!(join_title_parts("pwsh", None), "pwsh");
        assert_eq!(join_title_parts("pwsh", Some("")), "pwsh");
    }

    fn remote_project(conn_id: &str) -> ProjectConfig {
        let mut p = project("r1", "远程项目");
        p.ssh_connection_id = Some(conn_id.to_string());
        p
    }

    fn connection(id: &str, name: &str) -> mt_config::SshConnection {
        mt_config::SshConnection {
            id: id.to_string(),
            name: name.to_string(),
            host: "example.com".into(),
            port: 22,
            user: "u".into(),
            password: None,
            identity_file: None,
            group: None,
            use_system_ssh: false,
            extra: Default::default(),
        }
    }

    #[test]
    fn 标题两段各档() {
        let local = project("p1", "本地项目");
        let remote = remote_project("c1");
        let conns = vec![connection("c1", "生产机")];

        let pane = titled("pwsh", Some("~/repo/mini-term"), None);
        assert_eq!(
            pane_title_parts_of(Some(&local), &conns, &pane, true),
            ("pwsh".to_string(), Some("~/repo/mini-term".to_string()))
        );
        assert_eq!(
            pane_title_parts_of(Some(&local), &conns, &pane, false),
            ("pwsh".to_string(), None)
        );

        assert_eq!(
            pane_title_parts_of(Some(&remote), &conns, &pane, true),
            ("生产机".to_string(), Some("~/repo/mini-term".to_string()))
        );
        assert_eq!(
            pane_title_parts_of(Some(&remote), &[], &pane, true).0,
            "ssh"
        );

        let named = titled("pwsh", Some("~/repo/mini-term"), Some("构建"));
        assert_eq!(
            pane_title_parts_of(Some(&local), &conns, &named, true),
            ("构建".to_string(), None)
        );
        assert_eq!(
            pane_title_parts_of(Some(&remote), &conns, &named, true),
            ("构建".to_string(), None)
        );

        assert_eq!(pane_title_parts_of(None, &conns, &pane, true).0, "pwsh");

        assert_eq!(
            pane_title_parts_of(Some(&local), &conns, &titled("pwsh", None, None), true),
            ("pwsh".to_string(), None)
        );
        assert_eq!(
            pane_title_parts_of(
                Some(&local),
                &conns,
                &titled("pwsh", Some("PowerShell 7.5.3"), None),
                true
            ),
            ("pwsh".to_string(), None)
        );

        let (primary, sub) = pane_title_parts_of(Some(&local), &conns, &pane, true);
        assert_eq!(
            join_title_parts(&primary, sub.as_deref()),
            "pwsh · ~/repo/mini-term"
        );
    }

    #[test]
    fn 项目最近使用序的维护() {
        let mut recent = vec!["a".to_string()];
        touch_recent_project(&mut recent, "b");
        touch_recent_project(&mut recent, "c");
        assert_eq!(recent, ["c", "b", "a"]);
        touch_recent_project(&mut recent, "a");
        assert_eq!(recent, ["a", "c", "b"]);
        touch_recent_project(&mut recent, "a");
        assert_eq!(recent, ["a", "c", "b"]);

        forget_recent_project(&mut recent, "c");
        assert_eq!(recent, ["a", "b"]);
        forget_recent_project(&mut recent, "不存在");
        assert_eq!(recent, ["a", "b"]);
    }
}
