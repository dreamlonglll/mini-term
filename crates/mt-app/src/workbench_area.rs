//! 主内容工作区：常驻终端页 + 项目级页签（文件页签与 diff 页签）。
//!
//! 页签是纯运行时状态，不进入 `SplitNode`、PTY 映射或布局数据库。切到页签页只是
//! 不渲染 [`TerminalArea`]，终端实体及其全部后台会话仍由 `AppStore` 保活。
//!
//! 页签条由 [`WorkbenchTabBar`] 独立承载并嵌入顶部自绘标题栏中段（见 `title_bar`）：
//! 无论是否打开文件 / diff 页签，[`WorkbenchArea`] 始终只渲染当前活动页内容，
//! 顶部紧贴标题栏下缘，底部的终端 tab 栏位置保持不变、不因开合文件而上下跳动。
//!
//! # 两种页签
//!
//! - **文件页签**([`FileViewer`]):文件树 / 搜索 / 快速打开 / Markdown 链接打开的文件,
//!   身份是 [`DocumentKey`](项目 + 后端连接 + 路径);
//! - **diff 页签**([`DiffTab`]):单文件 diff / 提交 diff / 合并变更 / 单文件历史 / 磁盘对比,
//!   身份是 [`DiffKey`](项目 + 捕获的 Git 后端/授权根 + diff 目标,口径见 `git_diff::tab`)。
//!   只读、没有「未保存」,关闭不确认;单文件 diff 换文件时身份跟着变(见
//!   [`WorkbenchArea::retarget_diff_tab`])。来源在打开入口同步捕获;后台取数期间
//!   切项目或 SSH 连接身份变化,旧结果只留在原项目原后端的页签、不抢当前焦点。
//!
//! 两种页签共用页签条:单击切换、× 与中键关闭、右键「关闭 / 关闭其他 / 关闭右边 / 关闭左边」,
//! 终端页右键「关闭所有」;切项目时各项目各留各的页签,移除项目时随项目一起回收。
//! 「最近打开」与未保存检查只认文件页签。
//!
//! # 停在页签上时的全局快捷键
//!
//! 终端页上那几条键位(`main.rs` 的 `Workspace::hotkey_page` 分流)在页签页上改落到这里:
//! Ctrl+Tab / Ctrl+Shift+Tab 在「终端页 + 各页签」之间循环([`page_after`]),
//! Ctrl+Shift+W 关当前页签,Ctrl+` 在终端页与最近停过的页签之间来回([`return_target`])。
//! 页签页上的编辑器本身是 `Input`,「焦点在输入框里就让路」那道闸对它不适用,改按焦点在不在
//! 当前页签里判([`WorkbenchArea::active_tab_contains_focus`])。
//!
//! # 未保存的关闭
//!
//! 脏的文件页签关闭前三选一:保存并关闭 / 不保存 / 取消(批量关闭同理,一次问完)。
//! 「保存并关闭」等这一批保存全部收口才关([`WorkbenchArea::save_and_close`]):存成功的
//! 关掉,存不了 / 存失败的留在页签条上并切过去 —— 原因在它自己的横幅上。
//!
//! # 页签跟随文件树
//!
//! 文件树里的重命名 / 移动(含拖拽)/ 删除落地后(`file_tree::ops` 的 `on_landed`,本地 /
//! WSL / 远程同一口径,项目中途切走了也照样跟),这里把受影响的文件页签跟上:
//!
//! - **重命名 / 移动**([`follow_moved`]):路径就是旧路径、或在它之下(改名的是目录)的页签
//!   改指新路径 —— 页签顺序、激活态、身份、标题随之换,[`FileViewer::retarget`] 留着编辑器
//!   实体(未保存内容、光标、滚动、撤销栈),换掉语法高亮 / 目录监听 / Git 标记;「最近打开」、
//!   Ctrl+` 记的页签与已关闭栈里的路径一并换。新路径上恰好已开着别的页签(覆盖式移动):
//!   干净的关掉,有未保存修改的留下、另起身份([`DocumentKey::replaced`])让出路径,并标明
//!   「文件已被替换」。
//! - **删除**([`follow_deleted`]):路径在被删路径之下的,干净的直接关掉(不进已关闭栈),
//!   有未保存修改的留下并标明「文件已被删除」(保存 = 按原路径重建,见 `FileViewer` 的保存)。
//! - 改动落地**之前**先打一声招呼([`expect_path_change`]):文件自己的目录监听会抢在改指向
//!   之前收到旧路径的事件,不招呼的话干净的页签会按旧路径重载成错误页(光标全丢)。
//!
//! 路径一律按整段比(`foo` 不配 `foobar`),本地在 Windows 上不分大小写、`\` 与 `/` 等价,
//! 远程按 POSIX 原文(见 [`paths`])。diff 页签不参与。被顶掉留下的页签与顶它的那个同路径,
//! 所以文件页自己报「关我 / 我是不是当前页」一律按实体认([`close_document_viewer`] /
//! [`is_viewer_active`]),不按路径。
//!
//! # 重新打开已关闭的页签
//!
//! 每个项目一份已关闭栈([`closed`],运行时、不落盘、上限 20),记路径 / 来源 / 关闭时的
//! 光标行与在页签条上的位置。单个关闭、批量关闭(关闭其他 / 右边 / 左边 / 所有)、保存并关闭、
//! 不保存都入栈;diff 页签不入栈。页签右键与终端页右键「重新打开已关闭的页签」从栈顶往下
//! 后台探文件还在不在([`closed::pick_reopen`]),不在的跳过,第一条还在的插回原位置、定位到
//! 关闭时那一行;已经开着的直接切过去。全都不在时页签条右端给一行就地提示,几秒后自己收。

use mt_app_core::agent_session::AgentSessionId;
use mt_app_core::workbench::{closed, paths};

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext, Context, Entity, EntityId, Focusable as _, Global,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, Render, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Task,
    Window, div, point, prelude::FluentBuilder, px,
};
use mt_ui::icons::{FileIcon, StatusDot};
use mt_ui::tooltip::TooltipExt as _;

use closed::{ClosedTab, ClosedTabs, ReopenPick};
use paths::PathSemantics;

use crate::agent_session::AgentSessionView;
use crate::file_ops::FileBackendIdentity;
use crate::file_viewer::{DocumentSource, FileViewer, LineTarget, SaveForClose};
use crate::git::diff::{DiffKey, DiffTab, DiffTabEvent};
use crate::git::ui as git_ui;
use crate::i18n::{t, tr};
use crate::menu::{self, MenuEntry, MenuItem};
use crate::prompt::{Confirm, show_alert};
use crate::store::{AppStore, StoreEvent};
use crate::terminal_area::TerminalArea;
use crate::ui;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum DocumentBackendKey {
    Local,
    Remote {
        connection_id: String,
        connection_fingerprint: u64,
    },
}

/// 一个打开文件的稳定身份。项目、后端连接身份和路径共同参与去重。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DocumentKey {
    project_id: String,
    backend: DocumentBackendKey,
    normalized_path: String,
    /// 被移动 / 改名过来的文件顶掉、又因为有未保存修改留下的页签另起的序号(见模块注释
    /// 「页签跟随文件树」):路径让给了顶它的那个,同一身份不能有两个页签(`index_of` 只认
    /// 第一个)。正常页签恒为 0。
    replaced: u64,
}

impl DocumentKey {
    fn from_source(source: &DocumentSource) -> Self {
        let (backend, normalized_path) = match source {
            DocumentSource::Local { path, .. } => (
                DocumentBackendKey::Local,
                normalize_local_document_path(path),
            ),
            DocumentSource::Remote {
                connection, path, ..
            } => (
                DocumentBackendKey::Remote {
                    connection_id: connection.id.clone(),
                    connection_fingerprint: mt_remote::connection_fingerprint(connection),
                },
                normalize_remote_document_path(path),
            ),
        };
        Self {
            project_id: source.project_id().to_string(),
            backend,
            normalized_path,
            replaced: 0,
        }
    }

    fn is_remote(&self) -> bool {
        matches!(self.backend, DocumentBackendKey::Remote { .. })
    }

    /// 同一后端上换了路径的身份(页签跟着改名 / 移动)。
    fn with_path(&self, path: &Path) -> Self {
        let normalized_path = if self.is_remote() {
            normalize_remote_document_path(path)
        } else {
            normalize_local_document_path(path)
        };
        Self {
            normalized_path,
            ..self.clone()
        }
    }
}

/// 文件页签的后端与文件树这次操作的后端是不是同一个(远程还要连接身份一致:换了连接的旧页签
/// 指的是另一台机器上的文件)。
fn backend_matches(key: &DocumentBackendKey, backend: &FileBackendIdentity) -> bool {
    match (key, backend) {
        (DocumentBackendKey::Local, FileBackendIdentity::Local) => true,
        (
            DocumentBackendKey::Remote {
                connection_id,
                connection_fingerprint,
            },
            FileBackendIdentity::Remote {
                connection_id: id,
                connection_fingerprint: fingerprint,
            },
        ) => connection_id == id && connection_fingerprint == fingerprint,
        _ => false,
    }
}

fn normalize_local_document_path(path: &Path) -> String {
    let normalized = path.to_string_lossy().into_owned();
    if cfg!(windows) {
        normalized.replace('\\', "/").to_lowercase()
    } else {
        normalized
    }
}

fn normalize_remote_document_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// 页签的身份:文件页签按文档身份,diff 页签按 diff 目标。同一项目里同一身份只开一个页签,
/// 再次打开就切过去。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TabKey {
    Document(DocumentKey),
    Diff(DiffKey),
    AgentSession(AgentSessionId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum WorkbenchPage {
    Terminal,
    Tab(TabKey),
}

/// 页签里装的东西。
#[derive(Clone)]
enum TabContent {
    File(Entity<FileViewer>),
    Diff(Entity<DiffTab>),
    AgentSession(Entity<AgentSessionView>),
}

impl TabContent {
    /// 有没有未保存的修改(只有文件页签会有)。
    fn is_dirty(&self, cx: &App) -> bool {
        match self {
            TabContent::File(document) => document.read(cx).is_dirty(),
            TabContent::Diff(_) | TabContent::AgentSession(_) => false,
        }
    }

    fn view(&self) -> AnyElement {
        match self {
            TabContent::File(document) => document.clone().into_any_element(),
            TabContent::Diff(diff) => diff.clone().into_any_element(),
            TabContent::AgentSession(session) => session.clone().into_any_element(),
        }
    }

    /// 切到这一页之后(延到这一轮更新收口)交焦点、按需刷新 —— 文件页签见
    /// [`FileViewer::on_activated`],diff 页签见 [`DiffTab::on_activated`]。
    fn activate_later(&self, window: &mut Window, cx: &mut App) {
        match self.clone() {
            TabContent::File(document) => window.defer(cx, move |window, cx| {
                document.update(cx, |document, cx| document.on_activated(window, cx));
            }),
            TabContent::Diff(diff) => window.defer(cx, move |window, cx| {
                diff.update(cx, |diff, cx| diff.on_activated(window, cx));
            }),
            TabContent::AgentSession(session) => window.defer(cx, move |window, cx| {
                session.update(cx, |session, cx| session.on_activated(window, cx));
            }),
        }
    }

    /// 同 [`Self::activate_later`],只是文件页签走「不抢文件树焦点」那条
    /// ([`FileViewer::on_activated_quietly`])。diff / agent 页签没有这一说,照常激活。
    fn activate_later_quietly(&self, window: &mut Window, cx: &mut App) {
        match self.clone() {
            TabContent::File(document) => window.defer(cx, move |window, cx| {
                document.update(cx, |document, cx| document.on_activated_quietly(window, cx));
            }),
            TabContent::Diff(_) | TabContent::AgentSession(_) => self.activate_later(window, cx),
        }
    }
}

struct DocumentTab {
    key: TabKey,
    title: String,
    /// 悬停提示:diff 页签写完整路径 / 提交信息(标题装不下的那部分);文件页签没有。
    tip: Option<String>,
    content: TabContent,
    /// 本地文件的原样路径(`key` 里那份在 Windows 上是小写化的,不能拿来打开)。远程文件与
    /// diff 页签为 `None`。只给「最近打开」([`ProjectDocuments::recent`])记账用。
    local_path: Option<PathBuf>,
}

/// 渲染一帧要的页签快照(不在渲染途中借着 `projects` 建元素)。
struct TabSnapshot {
    key: TabKey,
    title: String,
    tip: Option<String>,
    content: TabContent,
}

type ActiveWorkbenchSnapshot = (String, WorkbenchPage, Vec<TabSnapshot>);

/// 「最近打开」每个项目最多记几条。快速打开的空查询把它们列在最前,一屏放得下的三四倍就够了。
const MAX_RECENT_FILES: usize = 50;

struct ProjectDocuments {
    tabs: Vec<DocumentTab>,
    active: WorkbenchPage,
    /// 最近在文件页里打开 / 切到过的**本地**文件,新的在前、去重。给快速打开
    /// (`quick_open`)排序用:空查询列在最前,有查询时同分靠前。
    ///
    /// 只放内存:关掉页签不删(关掉的文件仍是「最近打开过」),项目被移除时随整个
    /// `ProjectDocuments` 一起回收,重启清空。
    recent: Vec<PathBuf>,
    /// 上一次从页签切回终端页时停着的页签,Ctrl+` 回去用(见 [`return_target`])。
    /// 那个页签后来被关掉的话就不认,不在这里追着删。
    last_tab: Option<TabKey>,
    /// 已关闭的文件页签栈(见模块注释「重新打开已关闭的页签」)。
    closed: ClosedTabs,
}

impl Default for ProjectDocuments {
    fn default() -> Self {
        Self {
            tabs: Vec::new(),
            active: WorkbenchPage::Terminal,
            recent: Vec::new(),
            last_tab: None,
            closed: ClosedTabs::default(),
        }
    }
}

impl ProjectDocuments {
    fn index_of(&self, key: &TabKey) -> Option<usize> {
        self.tabs.iter().position(|tab| &tab.key == key)
    }

    /// 某个文件页签实体在第几个(按实体认,不按身份,理由见模块注释「页签跟随文件树」)。
    fn index_of_viewer(&self, viewer: EntityId) -> Option<usize> {
        self.tabs.iter().position(
            |tab| matches!(&tab.content, TabContent::File(entity) if entity.entity_id() == viewer),
        )
    }

    /// 页签身份换了(跟着改名 / 移动,或被顶掉另起身份):活动页与 Ctrl+` 记着的是它的话
    /// 跟着新身份走,否则回不到这个页签。
    fn rekey(&mut self, index: usize, key: TabKey) {
        let old = std::mem::replace(&mut self.tabs[index].key, key.clone());
        if self.active == WorkbenchPage::Tab(old.clone()) {
            self.active = WorkbenchPage::Tab(key.clone());
        }
        if self.last_tab.as_ref() == Some(&old) {
            self.last_tab = Some(key);
        }
    }

    /// 某个 diff 页签实体在第几个(按实体认,不按身份:换文件时身份会变)。
    fn index_of_diff(&self, diff: &Entity<DiffTab>) -> Option<usize> {
        self.tabs.iter().position(|tab| {
            matches!(&tab.content, TabContent::Diff(entity) if entity.entity_id() == diff.entity_id())
        })
    }

    /// 把一个本地文件记到「最近打开」最前面。
    fn note_recent(&mut self, path: Option<&Path>) {
        if let Some(path) = path {
            push_recent(&mut self.recent, path, MAX_RECENT_FILES);
        }
    }

    fn close(&mut self, key: &TabKey) -> Option<TabContent> {
        let index = self.index_of(key)?;
        let removed = self.tabs.remove(index).content;
        if self.active == WorkbenchPage::Tab(key.clone()) {
            let remaining = self
                .tabs
                .iter()
                .map(|tab| tab.key.clone())
                .collect::<Vec<_>>();
            self.active = next_document_after_close(&remaining, index)
                .map(WorkbenchPage::Tab)
                .unwrap_or(WorkbenchPage::Terminal);
        }
        Some(removed)
    }
}

/// diff 页签换了身份之后页签区怎么收拾(见 [`retarget_plan`])。
#[derive(Clone, Debug, PartialEq, Eq)]
enum Retarget {
    /// 换身份的这个页签改用新身份。`close` 是要顺手关掉的同身份旧页签的下标(没撞上就是
    /// `None`),`active` 是换完之后的活动页
    Take {
        close: Option<usize>,
        active: WorkbenchPage,
    },
    /// 撞上的同身份页签正是活动页:它留着、活动页不动,换身份的这个(后台)页签关掉
    Yield,
}

/// diff 页签换了身份(单文件 diff 里换了文件)之后页签区该怎么收拾。
///
/// 换到的目标恰好已有另一个页签时,页签条上只留一个,留哪个看用户眼前是谁:
///
/// - 撞上的那个**正是活动页** → [`Retarget::Yield`]:留下活动页,关掉换身份的这个。换身份的
///   这时只可能是后台页签(在它里面做了取消暂存 / 丢弃最后一块,操作在途时切走了,列表重载后
///   它被带到了眼前这一页的目标上),不能把用户正在看的页签连同焦点从眼前换掉;
/// - 其余情况 → [`Retarget::Take`]:**换身份的这个接管目标、旧的那个关掉**。用户正在这个
///   页签里按 Alt+←/→ 往下看,它手上的文件序列(连同更改列表的回调)才是要接着用的;旧页签
///   多半是早先点开、内容已经过时的同一份 diff。活动页原本指着换身份的这个页签的,跟着新身份走。
fn retarget_plan(
    keys: &[TabKey],
    active: &WorkbenchPage,
    index: usize,
    new_key: &TabKey,
) -> Retarget {
    let Some(old_key) = keys.get(index) else {
        return Retarget::Take {
            close: None,
            active: active.clone(),
        };
    };
    let duplicate = keys
        .iter()
        .enumerate()
        .find(|(i, key)| *i != index && *key == new_key)
        .map(|(i, _)| i);
    if duplicate.is_some() && matches!(active, WorkbenchPage::Tab(key) if key == new_key) {
        return Retarget::Yield;
    }
    let active = match active {
        WorkbenchPage::Tab(key) if key == old_key => WorkbenchPage::Tab(new_key.clone()),
        _ => active.clone(),
    };
    Retarget::Take {
        close: duplicate,
        active,
    }
}

fn next_document_after_close(remaining: &[TabKey], removed_index: usize) -> Option<TabKey> {
    remaining
        .get(removed_index)
        .or_else(|| {
            removed_index
                .checked_sub(1)
                .and_then(|index| remaining.get(index))
        })
        .cloned()
}

/// 页签页上按 Ctrl+Tab(`delta = 1`)/ Ctrl+Shift+Tab(`-1`)该切到哪一页:终端页排最前,
/// 后面是页签条上的页签,首尾相接循环。活动页已不在页签条上(不该出现)时从终端页算起。
fn page_after(keys: &[TabKey], active: &WorkbenchPage, delta: i32) -> WorkbenchPage {
    let len = keys.len() as i64 + 1;
    let current = match active {
        WorkbenchPage::Terminal => 0,
        WorkbenchPage::Tab(key) => keys
            .iter()
            .position(|k| k == key)
            .map_or(0, |index| index as i64 + 1),
    };
    match (current + i64::from(delta)).rem_euclid(len) {
        0 => WorkbenchPage::Terminal,
        next => WorkbenchPage::Tab(keys[next as usize - 1].clone()),
    }
}

/// 终端页上按 Ctrl+` 回哪个页签:上次离开时停着的那个还开着就回它;它已经关了就回页签条
/// 最右那个(新开的页签排在最右,多半是最近在看的);一个页签都没有就不动。
fn return_target(keys: &[TabKey], last: Option<&TabKey>) -> Option<TabKey> {
    last.filter(|&last| keys.contains(last))
        .or_else(|| keys.last())
        .cloned()
}

/// 「保存并关闭」收口后真要关的页签:这一批里除去没存成的,顺序不变。
fn closable_after_save(targets: &[TabKey], failed: &[TabKey]) -> Vec<TabKey> {
    targets
        .iter()
        .filter(|key| !failed.contains(key))
        .cloned()
        .collect()
}

/// 页签右键菜单里的批量关闭范围，锚点是被右键的那一页。
///
/// 三档都**只覆盖页签区里的页签**(文件页签与 diff 页签一视同仁)：常驻的终端页不在
/// `tabs` 里，也就永远不会被「关闭其他」带走 —— 它是关不掉的（见 [`WorkbenchPage`]）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseScope {
    Others,
    ToRight,
    ToLeft,
}

/// 按范围挑出要关的页签（不含锚点自己）。顺序与页签条一致，便于逐个 `close`。
fn documents_in_scope(keys: &[TabKey], anchor_index: usize, scope: CloseScope) -> Vec<TabKey> {
    keys.iter()
        .enumerate()
        .filter(|(index, _)| match scope {
            CloseScope::Others => *index != anchor_index,
            CloseScope::ToRight => *index > anchor_index,
            CloseScope::ToLeft => *index < anchor_index,
        })
        .map(|(_, key)| key.clone())
        .collect()
}

struct GlobalWorkbench(Entity<WorkbenchArea>);
impl Global for GlobalWorkbench {}

/// 安装统一文件打开入口。文件树和全局搜索都只调用这里。
pub fn install(area: Entity<WorkbenchArea>, cx: &mut App) {
    cx.set_global(GlobalWorkbench(area));
}

fn global(cx: &App) -> Option<Entity<WorkbenchArea>> {
    cx.try_global::<GlobalWorkbench>()
        .map(|global| global.0.clone())
}

/// 当前工作区是否停在终端页(而非文件 / diff 页签)。尚未安装工作区(如单测)时按 `true` 兜底。
pub fn is_terminal_page_active(cx: &App) -> bool {
    global(cx).is_none_or(|area| area.read(cx).is_terminal_active(cx))
}

/// 判定给定 `pty_id` 对应的终端 pane 当前是否在屏幕上可见(用于决定后台输出是否驱动
/// 全局重绘节拍器)。尚未安装工作区(如单测)时按 `true` 放行。
pub fn is_pty_visible(pty_id: u32, cx: &App) -> bool {
    let Some(area) = global(cx) else {
        return true;
    };
    area.read(cx).is_pty_visible(pty_id, cx)
}

fn project_documents_are_dirty(project: &ProjectDocuments, cx: &App) -> bool {
    project.tabs.iter().any(|tab| tab.content.is_dirty(cx))
}

/// 项目移除、worktree 清理等生命周期操作的统一防丢失闸。
pub fn project_has_dirty_documents(project_id: &str, cx: &App) -> bool {
    global(cx).is_some_and(|area| {
        area.read(cx)
            .projects
            .get(project_id)
            .is_some_and(|project| project_documents_are_dirty(project, cx))
    })
}

/// 关窗确认使用的未保存文档列表。项目名与页签名一起展示，避免不同项目中的
/// 同名文件让用户无法判断哪些草稿会被丢弃。
pub fn dirty_document_names(cx: &App) -> Vec<String> {
    let Some(area) = global(cx) else {
        return Vec::new();
    };
    let area = area.read(cx);
    let store = area.store.read(cx);
    let mut names = Vec::new();
    for (project_id, documents) in &area.projects {
        let project_name = store
            .project(project_id)
            .map(|project| project.name.as_str())
            .unwrap_or(project_id);
        for tab in &documents.tabs {
            if tab.content.is_dirty(cx) {
                names.push(format!("{project_name}: {}", tab.title));
            }
        }
    }
    names.sort();
    names
}

/// 按当前项目快照打开文件。远程项目会同时快照连接身份，断链时明确报错。
pub fn open_active_file(
    store: Entity<AppStore>,
    path: PathBuf,
    highlight: Option<LineTarget>,
    window: &mut Window,
    cx: &mut App,
) {
    open_active_file_with(store, path, highlight, true, window, cx);
}

/// 文件树**单击**文件:与 [`open_active_file`] 一样开 / 切到它的页签,只是不抢焦点 ——
/// 焦点留在文件树上,↑↓ 与速搜接着用。双击 / 行上按 Enter 仍走 [`open_active_file`]
/// 把焦点交给文件页。
pub fn open_active_file_quietly(
    store: Entity<AppStore>,
    path: PathBuf,
    window: &mut Window,
    cx: &mut App,
) {
    open_active_file_with(store, path, None, false, window, cx);
}

fn open_active_file_with(
    store: Entity<AppStore>,
    path: PathBuf,
    highlight: Option<LineTarget>,
    take_focus: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let snapshot = {
        let store = store.read(cx);
        let Some(project) = store.active_project() else {
            return;
        };
        (
            project.clone(),
            store.is_remote_project(&project.id),
            store.remote_connection_of(&project.id),
        )
    };
    let (project, remote, connection) = snapshot;
    let source = if remote {
        let Some(connection) = connection else {
            show_alert(
                t("terminalArea", "remoteConnectFailedTitle"),
                t("fileTree", "remote.broken"),
                window,
                cx,
            );
            return;
        };
        DocumentSource::Remote {
            project_id: project.id.clone(),
            connection: Box::new(connection),
            project_root: project.path.clone(),
            path,
        }
    } else {
        DocumentSource::Local {
            project_id: project.id.clone(),
            project_root: PathBuf::from(&project.path),
            path,
        }
    };

    let Some(area) = global(cx) else {
        return;
    };
    area.update(cx, |area, cx| {
        area.open_document(source, highlight, take_focus, window, cx)
    });
}

/// 文件页内 Markdown 链接指向的本地文件:来源身份(项目 / 连接)沿用当前页签的,
/// 已开的页签就切过去,没开的新开一个。
pub fn open_document_source(source: DocumentSource, window: &mut Window, cx: &mut App) {
    let Some(area) = global(cx) else {
        return;
    };
    area.update(cx, |area, cx| {
        area.open_document(source, None, true, window, cx)
    });
}

/// 文件页内部的 Ctrl/Cmd+W 入口。延迟执行前先快照是哪个页签实体，避免用户在
/// `window.defer` 落地前切换页签后误关新的活动页。按实体认而不按来源路径:页签可能跟着
/// 改名换过路径,被顶掉留下的页签也与顶它的那个同路径(见模块注释「页签跟随文件树」)。
pub fn close_document_viewer(viewer: EntityId, window: &mut Window, cx: &mut App) {
    let Some(area) = global(cx) else {
        return;
    };
    area.update(cx, |area, cx| {
        let Some((project_id, key)) = area.locate_viewer(viewer) else {
            return;
        };
        area.request_close_document(project_id, key, window, cx)
    });
}

/// 文件树马上要改 `path`(文件或目录)的路径:受影响的文件页签先打一声招呼,那一下的监听
/// 事件当回声(见模块注释「页签跟随文件树」)。
pub fn expect_path_change(
    project_id: &str,
    backend: &FileBackendIdentity,
    path: &Path,
    cx: &mut App,
) {
    let Some(area) = global(cx) else {
        return;
    };
    let viewers = area
        .read(cx)
        .file_tabs_within(project_id, backend, path, cx)
        .into_iter()
        .map(|(_, viewer, _)| viewer)
        .collect::<Vec<_>>();
    for viewer in viewers {
        viewer.update(cx, |viewer, _| viewer.expect_path_change());
    }
}

/// 文件树里把 `from`(文件或目录)改名 / 移动成了 `to`:已开的文件页签跟上(见模块注释
/// 「页签跟随文件树」)。
pub fn follow_moved(
    project_id: &str,
    backend: &FileBackendIdentity,
    from: &Path,
    to: &Path,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(area) = global(cx) else {
        return;
    };
    area.update(cx, |area, cx| {
        area.follow_moved(project_id, backend, from, to, window, cx)
    });
}

/// 文件树里删掉了 `path`(文件或目录):已开的文件页签跟上(见模块注释「页签跟随文件树」)。
pub fn follow_deleted(
    project_id: &str,
    backend: &FileBackendIdentity,
    path: &Path,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(area) = global(cx) else {
        return;
    };
    area.update(cx, |area, cx| {
        area.follow_deleted(project_id, backend, path, window, cx)
    });
}

/// 某个文档的身份(diff 页签的「磁盘对比」按它认是哪个文档)。
pub fn document_key(source: &DocumentSource) -> DocumentKey {
    DocumentKey::from_source(source)
}

// ─── diff 页签 ───────────────────────────────────────────────
//
// diff 页签的打开流程在 `git_diff::tab`(先按身份找、找到就复用,否则建一个),这里只管
// 「放进页签区 / 切过去 / 关掉 / 问现在是不是它」。

/// 身份为 `key` 的 diff 页签(没开就是 `None`)。
pub fn find_diff_tab(key: &DiffKey, cx: &App) -> Option<Entity<DiffTab>> {
    let area = global(cx)?;
    let area = area.read(cx);
    let project = area.projects.get(key.project_id())?;
    let index = project.index_of(&TabKey::Diff(key.clone()))?;
    match &project.tabs[index].content {
        TabContent::Diff(diff) => Some(diff.clone()),
        TabContent::File(_) | TabContent::AgentSession(_) => None,
    }
}

/// 把 diff 页签放进它所属项目的页签区(已经在就不再放一次)并切过去、交焦点。
///
/// 调用方要保证此刻没有借着任何实体(`git_diff::tab` 的打开流程都延到 `window.defer`
/// 里才调这里):这里会回读页签实体的身份与标题。
pub fn show_diff_tab(diff: Entity<DiffTab>, window: &mut Window, cx: &mut App) {
    let Some(area) = global(cx) else {
        return;
    };
    area.update(cx, |area, cx| area.show_diff_tab(diff, window, cx));
}

/// 把 diff 页签放进它所属项目的页签区,**不切过去**:那个项目已经不是活动项目了(提交 /
/// 合并变更在后台取文件列表期间切走了)。活动页、焦点都不动,回到那个项目时它在页签条上。
/// 已经在了就什么都不做。调用方的约束同 [`show_diff_tab`]。
pub fn add_diff_tab(diff: Entity<DiffTab>, cx: &mut App) {
    let Some(area) = global(cx) else {
        return;
    };
    area.update(cx, |area, cx| {
        area.insert_diff_tab(&diff, cx);
    });
}

/// 这个 diff 页签是不是用户眼前那一页(活动项目的活动页)。后台页签的迟到结果只更新
/// 自己,不抢焦点;仓库变了也只有眼前那一页当场重取(其余等切回来再取)。
pub fn is_diff_tab_active(key: &DiffKey, cx: &App) -> bool {
    let Some(area) = global(cx) else {
        return false;
    };
    let area = area.read(cx);
    area.store.read(cx).active_project_id.as_deref() == Some(key.project_id())
        && area
            .projects
            .get(key.project_id())
            .is_some_and(|project| project.active == WorkbenchPage::Tab(TabKey::Diff(key.clone())))
}

/// 全部打开着的 diff 页签(各项目的都算)。仓库变了时逐个问一遍要不要重取。
pub fn diff_tabs(cx: &App) -> Vec<Entity<DiffTab>> {
    let Some(area) = global(cx) else {
        return Vec::new();
    };
    area.read(cx)
        .projects
        .values()
        .flat_map(|project| project.tabs.iter())
        .filter_map(|tab| match &tab.content {
            TabContent::Diff(diff) => Some(diff.clone()),
            TabContent::File(_) | TabContent::AgentSession(_) => None,
        })
        .collect()
}

/// diff 页签里的 Ctrl/Cmd+W。diff 页签没有未保存状态,直接关。
pub fn close_diff_tab(key: DiffKey, window: &mut Window, cx: &mut App) {
    let Some(area) = global(cx) else {
        return;
    };
    let project_id = key.project_id().to_string();
    area.update(cx, |area, cx| {
        area.request_close_document(project_id, TabKey::Diff(key), window, cx)
    });
}

/// 打开或激活一个 GUI Agent Session 页签（如不在目标项目会先切到该项目）。
pub fn open_agent_session_tab(
    project_id: &str,
    id: AgentSessionId,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(area) = global(cx) else {
        return;
    };
    let pid = project_id.to_string();
    area.update(cx, |area, cx| {
        area.open_agent_session_tab(&pid, id, window, cx);
    });
}

/// Unified entry for existing navigation surfaces that explicitly jump to a
/// terminal pane (toast, session list, title bar, tray). Activating a hidden
/// pane without switching the workbench page would leave focus in an invisible
/// PTY while the document page remains on screen.
pub fn activate_terminal_page(window: &mut Window, cx: &mut App) {
    let Some(area) = global(cx) else {
        return;
    };
    area.update(cx, |area, cx| area.activate_terminal(window, cx));
}

/// 把键盘焦点还给工作区当前停着的那一页:终端页给活动 pane,文件 / diff 页签给它自己。
/// 侧栏 / 抽屉里的输入框(如 AI 历史面板的过滤框)按 Esc 退出时用 —— 焦点留在一个没有下文的
/// 输入框上,接着敲的字就进了它。没有活动项目时只把焦点放掉。
pub fn refocus_current_page(window: &mut Window, cx: &mut App) {
    let Some(area) = global(cx) else {
        window.blur(cx);
        return;
    };
    let Some(project_id) = area.read(cx).store.read(cx).active_project_id.clone() else {
        window.blur(cx);
        return;
    };
    area.update(cx, |area, cx| {
        if area.is_terminal_active(cx) {
            area.activate_terminal(window, cx);
        } else {
            area.reactivate_active_document(&project_id, window, cx);
        }
    });
}

/// 文档异步读盘完成时用来判断是否可以接管焦点。后台页签或其它项目的迟到结果
/// 只能更新自身内容，不能把键盘焦点从当前终端/文档页抢走。
///
/// 按页签实体认(理由同 [`close_document_viewer`]),不回读文件页本身 —— 调用方多半正在
/// 文件页的 update 里。
pub fn is_viewer_active(viewer: EntityId, cx: &App) -> bool {
    let Some(area) = global(cx) else {
        return false;
    };
    let area = area.read(cx);
    let Some(active_project_id) = area.store.read(cx).active_project_id.as_deref() else {
        return false;
    };
    let Some(project) = area.projects.get(active_project_id) else {
        return false;
    };
    let WorkbenchPage::Tab(key) = &project.active else {
        return false;
    };
    project
        .index_of(key)
        .is_some_and(|index| project.index_of_viewer(viewer) == Some(index))
}

/// 该项目「最近打开」的本地文件,新的在前(见 [`ProjectDocuments::recent`])。
/// 快速打开(`quick_open`)用它排序。
pub fn recent_files(project_id: &str, cx: &App) -> Vec<PathBuf> {
    global(cx)
        .and_then(|area| {
            area.read(cx)
                .projects
                .get(project_id)
                .map(|project| project.recent.clone())
        })
        .unwrap_or_default()
}

/// 该项目当前停在哪个本地文件页上;停在终端页、或活动页签是远程文件时为 `None`。
///
/// 快速打开用它做两件事:空查询时把它排除出「最近打开」(第一条就是上一个文件,
/// 打开面板直接回车即可切回),以及只输 `:行号` 时在它里面跳行。
pub fn active_document_path(project_id: &str, cx: &App) -> Option<PathBuf> {
    let area = global(cx)?;
    let area = area.read(cx);
    let project = area.projects.get(project_id)?;
    let WorkbenchPage::Tab(key) = &project.active else {
        return None;
    };
    let index = project.index_of(key)?;
    project.tabs[index].local_path.clone()
}

/// 该项目当前停着的**文件页签**是哪个文件(本地 / 远程都算,打开时的原样路径);停在终端页
/// 或 diff 页签上时为 `None`。文件树据此高亮当前文件那一行(见 `file_tree` 模块注释
/// 「当前文件」)。
pub fn active_file_path(project_id: &str, cx: &App) -> Option<PathBuf> {
    let area = global(cx)?;
    let area = area.read(cx);
    let project = area.projects.get(project_id)?;
    let WorkbenchPage::Tab(key) = &project.active else {
        return None;
    };
    let index = project.index_of(key)?;
    match &project.tabs[index].content {
        TabContent::File(document) => Some(document.read(cx).source().path().to_path_buf()),
        TabContent::Diff(_) | TabContent::AgentSession(_) => None,
    }
}

/// 把 `path` 放到 `recent` 最前面(已在表里就挪上来),只留前 `cap` 条。
///
/// 比较按 [`normalize_local_document_path`] 的口径:Windows 上大小写不同的两种写法是同一个
/// 文件,页签去重也是这么认的。
fn push_recent(recent: &mut Vec<PathBuf>, path: &Path, cap: usize) {
    let normalized = normalize_local_document_path(path);
    recent.retain(|existing| normalize_local_document_path(existing) != normalized);
    recent.insert(0, path.to_path_buf());
    recent.truncate(cap);
}

/// Restore focus after a modal overlay closes without capturing the document
/// that happened to be active before the close. The active project and page
/// are resolved at handoff time, and `FileViewer::on_activated` performs the
/// final identity/overlay checks again in the deferred callback.
pub fn reactivate_active_document(expected_project_id: &str, window: &mut Window, cx: &mut App) {
    let Some(area) = global(cx) else {
        return;
    };
    area.update(cx, |area, cx| {
        area.reactivate_active_document(expected_project_id, window, cx)
    });
}

/// 文件页签宿主。
pub struct WorkbenchArea {
    store: Entity<AppStore>,
    terminal_area: Entity<TerminalArea>,
    projects: HashMap<String, ProjectDocuments>,
    last_rendered_project: Option<String>,
    last_rendered_page: Option<WorkbenchPage>,
    /// 文件树单击开 / 切过来的那一页(见 [`open_active_file_quietly`])。render 发现换了页
    /// 会再激活一次新页(见 [`Self::render`] 里 `page_changed` 那段),换到的正是它时那次
    /// 激活也得静默,不然焦点照样被文件页抢走。每次 render 开头取走,不跨帧留着。
    quiet_page: Option<TabKey>,
    /// 页签条的横向滚动位置（由嵌入标题栏的 [`WorkbenchTabBar`] 绑定并驱动）。
    /// **全项目共用一份**：切项目时页签整条重建，上一个项目的偏移留着也无意义，
    /// 切完那一帧的 `scroll_to_item` 会把活动页拉回视野。只跟**文档页签**那段滚动区走，
    /// 常驻终端页在滚动区之外。
    tab_scroll: ScrollHandle,
    /// 被顶掉留下的页签另起身份用的序号(见 [`DocumentKey::replaced`])。
    next_replaced: u64,
    /// 正在重开已关闭的页签(后台在探文件还在不在):这一趟没回来之前再点不另起一趟。
    reopening: bool,
    /// 页签条右端的一行就地提示(哪个项目的, 文案),[`NOTICE_TTL`] 后自己收。
    notice: Option<(String, SharedString)>,
    _notice_task: Option<Task<()>>,
}

impl WorkbenchArea {
    pub fn new(
        store: Entity<AppStore>,
        terminal_area: Entity<TerminalArea>,
        cx: &mut Context<Self>,
    ) -> Self {
        // render 只读活动项目、项目/连接表、外观与语言,按 `touches_workbench_area` 细粒度订阅,
        // 不再被终端 OSC 标题、AI 状态灯、布局与文件树高频事件空唤醒。
        cx.subscribe(&store, |_, _, event: &StoreEvent, cx| {
            if event.touches_workbench_area() {
                cx.notify();
            }
        })
        .detach();
        // 页签的回收与远程来源校验只看「项目还在不在 / 路径 / SSH 连接」
        // (见 `StoreEvent::touches_document_sources`)。此前挂在 notify 上,AI 工作时
        // OSC 标题约 4Hz/pane 就把每个文档页签的校验全跑一遍。
        cx.subscribe(&store, |this, store, event: &StoreEvent, cx| {
            if !event.touches_document_sources() {
                return;
            }
            let project_ids = store
                .read(cx)
                .projects()
                .iter()
                .map(|project| project.id.clone())
                .collect::<std::collections::HashSet<_>>();
            // 正常移除入口会在 AppStore 层拒绝丢弃脏页签；这里再留一道兜底，
            // 防止配置被其它路径直接改写时观察者静默销毁内存草稿。
            this.projects.retain(|project_id, project| {
                if project_ids.contains(project_id) {
                    return true;
                }
                // 项目已被移除:已关闭栈随它清掉(脏页签兜底留下的那份也不再可重开)
                project.closed = ClosedTabs::default();
                project_documents_are_dirty(project, cx)
            });
            for project in this.projects.values() {
                for tab in &project.tabs {
                    if let TabContent::File(document) = &tab.content {
                        document.update(cx, |document, cx| document.validate_remote_source(cx));
                    }
                }
            }
            cx.notify();
        })
        .detach();
        Self {
            store,
            terminal_area,
            projects: HashMap::new(),
            last_rendered_project: None,
            last_rendered_page: None,
            quiet_page: None,
            tab_scroll: ScrollHandle::new(),
            next_replaced: 0,
            reopening: false,
            notice: None,
            _notice_task: None,
        }
    }

    pub fn is_terminal_active(&self, cx: &App) -> bool {
        let Some(project_id) = self.store.read(cx).active_project_id.clone() else {
            return true;
        };
        self.is_terminal_page_for_project(&project_id, cx)
    }

    /// 当前活动项目是否至少打开了一个文件 / diff 页签。
    pub(crate) fn has_active_tabs(&self, cx: &App) -> bool {
        let Some(project_id) = self.store.read(cx).active_project_id.as_deref() else {
            return false;
        };
        self.projects
            .get(project_id)
            .is_some_and(|project| !project.tabs.is_empty())
    }

    /// 判定给定 `pty_id` 当前是否在终端页的可见槽位(或切出动画)中。
    pub fn is_pty_visible(&self, pty_id: u32, cx: &App) -> bool {
        if !self.is_terminal_active(cx) {
            return false;
        }
        let store = self.store.read(cx);
        let Some(project_id) = store.active_project_id.as_deref() else {
            return false;
        };
        let state = store.project_state(project_id);
        let active_layout = state.and_then(|s| s.active_layout());
        let maximized_pane_id = store.maximized_pane_id(project_id);
        let term_area = self.terminal_area.read(cx);
        let exit_panel_layout = term_area.exit_panel_id().and_then(|panel_id| {
            state
                .and_then(|s| s.panels.iter().find(|p| p.id == panel_id))
                .map(|p| &p.layout)
        });
        let tab_swap_old = term_area.tab_swap_old_pane_ids();
        crate::redraw::pty_is_visible_in_layout(
            true,
            active_layout,
            maximized_pane_id,
            exit_panel_layout,
            tab_swap_old,
            pty_id,
        )
    }

    fn is_terminal_page_for_project(&self, project_id: &str, cx: &App) -> bool {
        if self.store.read(cx).active_project_id.as_deref() != Some(project_id) {
            return false;
        }
        self.projects
            .get(project_id)
            .is_none_or(|project| project.active == WorkbenchPage::Terminal)
    }

    fn open_document(
        &mut self,
        source: DocumentSource,
        highlight: Option<LineTarget>,
        take_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_document_at(source, highlight, None, take_focus, window, cx);
    }

    /// [`Self::open_document`] 的完整版:新建的页签插在页签条第 `insert_at` 个(超出就落在
    /// 末尾;`None` = 末尾)。重开已关闭的页签用它插回原位置。
    ///
    /// `take_focus = false` 是文件树单击那一路([`open_active_file_quietly`]):页签照常开 /
    /// 切过去,焦点在文件树上就留在那儿(见 `FileViewer::on_activated_quietly`)。
    fn open_document_at(
        &mut self,
        source: DocumentSource,
        highlight: Option<LineTarget>,
        insert_at: Option<usize>,
        take_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project_id = source.project_id().to_string();
        let key = TabKey::Document(DocumentKey::from_source(&source));
        let local_path = match &source {
            DocumentSource::Local { path, .. } => Some(path.clone()),
            DocumentSource::Remote { .. } => None,
        };
        // 换页后 render 那次激活也要静默(见 `quiet_page`);正常打开清掉上一趟留的
        self.quiet_page = (!take_focus).then(|| key.clone());
        // 明确要看某个文件(快速打开、搜索结果、Git 更改列表的「打开文件」……):Git diff 吸附栏
        // 盖着整个页签区,先收起,否则页签开在它底下(哪怕就是眼下这一页,也是要看它)
        crate::git::diff::close_dock(cx);
        let project = self.projects.entry(project_id).or_default();
        project.note_recent(local_path.as_deref());
        if let Some(index) = project.index_of(&key) {
            project.active = WorkbenchPage::Tab(key);
            if let TabContent::File(document) = project.tabs[index].content.clone() {
                window.defer(cx, move |window, cx| {
                    document.update(cx, |document, cx| {
                        document.reveal_line(highlight, window, cx);
                        if take_focus {
                            document.on_activated(window, cx);
                        } else {
                            document.on_activated_quietly(window, cx);
                        }
                    });
                });
            }
            cx.notify();
            return;
        }

        let title = source.file_name();
        let document = cx.new(|cx| FileViewer::new_document(source, highlight, window, cx));
        cx.observe(&document, |_this, _document, cx| cx.notify())
            .detach();
        if !take_focus {
            document.update(cx, |document, _cx| document.hold_focus_for_tree());
        }
        let quiet_document = (!take_focus).then(|| document.clone());
        let content = TabContent::File(document);
        let index = insert_at.map_or(project.tabs.len(), |index| index.min(project.tabs.len()));
        project.tabs.insert(
            index,
            DocumentTab {
                key: key.clone(),
                title,
                tip: None,
                content: content.clone(),
                local_path,
            },
        );
        project.active = WorkbenchPage::Tab(key);
        match quiet_document {
            Some(document) => window.defer(cx, move |window, cx| {
                document.update(cx, |document, cx| document.on_activated_quietly(window, cx));
            }),
            None => content.activate_later(window, cx),
        }
        cx.notify();
    }

    /// 把 diff 页签放进它所属项目的页签区并切过去(见模块函数 [`show_diff_tab`])。
    ///
    /// 同一个实体已经在页签区里 → 只是切过去;同身份的另一个页签已经开着(两次打开在后台
    /// 取数时撞上了)→ 切到开着的那个,新建的这个丢掉。新放进来的页签订阅它的
    /// [`DiffTabEvent`](换文件时身份 / 标题跟着变)。
    fn show_diff_tab(
        &mut self,
        diff: Entity<DiffTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (project_id, key) = self.insert_diff_tab(&diff, cx);
        self.activate_document(&project_id, &key, window, cx);
    }

    /// 把 diff 页签放进它所属项目的页签区,不切换活动页;同一个实体或同身份的页签已经在了
    /// 就不放。返回所属项目与页签身份。
    fn insert_diff_tab(
        &mut self,
        diff: &Entity<DiffTab>,
        cx: &mut Context<Self>,
    ) -> (String, TabKey) {
        let (key, title, tip) = {
            let tab = diff.read(cx);
            (
                tab.key().clone(),
                tab.title().to_string(),
                tab.tip().to_string(),
            )
        };
        let project_id = key.project_id().to_string();
        let key = TabKey::Diff(key);
        let project = self.projects.entry(project_id.clone()).or_default();
        if project.index_of_diff(diff).is_none() && project.index_of(&key).is_none() {
            cx.subscribe(diff, Self::on_diff_tab_event).detach();
            project.tabs.push(DocumentTab {
                key: key.clone(),
                title,
                tip: Some(tip),
                content: TabContent::Diff(diff.clone()),
                local_path: None,
            });
            cx.notify();
        }
        (project_id, key)
    }

    fn on_diff_tab_event(
        &mut self,
        diff: Entity<DiffTab>,
        event: &DiffTabEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            DiffTabEvent::Retarget => self.retarget_diff_tab(&diff, cx),
        }
    }

    /// diff 页签换了身份 / 标题(单文件 diff 里 Alt+←/→ 换了文件,或块操作后换到了组里的
    /// 下一个):页签区跟着改,撞上同身份的页签时按 [`retarget_plan`] 关掉其中一个。页签
    /// 已经被关掉(后台任务晚到)就什么都不做。
    fn retarget_diff_tab(&mut self, diff: &Entity<DiffTab>, cx: &mut Context<Self>) {
        let (key, title, tip) = {
            let tab = diff.read(cx);
            (
                tab.key().clone(),
                tab.title().to_string(),
                tab.tip().to_string(),
            )
        };
        let new_key = TabKey::Diff(key);
        for (project_id, project) in self.projects.iter_mut() {
            let Some(index) = project.index_of_diff(diff) else {
                continue;
            };
            let keys = project
                .tabs
                .iter()
                .map(|tab| tab.key.clone())
                .collect::<Vec<_>>();
            // 上一帧画的是这个项目的哪一页(画的不是这个项目就是 `None`);下面两处都按换身份
            // 之前的样子比
            let rendered = if self.last_rendered_project.as_deref() == Some(project_id.as_str()) {
                self.last_rendered_page.clone()
            } else {
                None
            };
            let closed = match retarget_plan(&keys, &project.active, index, &new_key) {
                Retarget::Yield => {
                    // 活动页不动;换身份的这个后台页签连同它的实体一起回收
                    project.tabs.remove(index);
                    Some(keys[index].clone())
                }
                Retarget::Take { close, active } => {
                    project.tabs[index].key = new_key.clone();
                    project.tabs[index].title = title;
                    project.tabs[index].tip = Some(tip);
                    // Ctrl+` 记着的是它的话跟着新身份走,否则回不到这个页签
                    if project.last_tab.as_ref() == Some(&keys[index]) {
                        project.last_tab = Some(new_key.clone());
                    }
                    if let Some(close) = close {
                        project.tabs.remove(close);
                    }
                    // 还是同一页,别让 render 把它当成「切过来了」再交一次焦点、再刷一次
                    if rendered == Some(WorkbenchPage::Tab(keys[index].clone())) {
                        self.last_rendered_page = Some(active.clone());
                    }
                    project.active = active;
                    close.map(|close| keys[close].clone())
                }
            };
            // 兜底:关掉的正是上一帧画着的那一页(它的实体随之释放,焦点还挂在上面)→ 让
            // render 当成「切过来了」,给眼下的活动页重新交一次焦点
            if let Some(closed) = closed
                && rendered == Some(WorkbenchPage::Tab(closed))
            {
                self.last_rendered_page = None;
            }
            cx.notify();
            return;
        }
    }

    pub fn activate_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project_id) = self.store.read(cx).active_project_id.clone() else {
            return;
        };
        let project = self.projects.entry(project_id.clone()).or_default();
        // 从哪个页签离开的记下来,Ctrl+` 回得去(见 [`return_target`])
        let leaving_tab = if let WorkbenchPage::Tab(key) = &project.active {
            project.last_tab = Some(key.clone());
            true
        } else {
            false
        };
        project.active = WorkbenchPage::Terminal;
        self.store.update(cx, |store, cx| {
            store.set_active_agent_tab(None, cx);
        });
        // 真从页签换到终端页时收起 Git diff 吸附栏(它盖着整个页签区);本来就在终端页只是
        // 还焦点(`refocus_current_page`,抽屉里的输入框按 Esc、吸附栏关栏后都走它)不收
        if leaving_tab {
            crate::git::diff::close_dock(cx);
        }
        crate::redraw::flush_visible_hidden_panes(&self.store, cx);
        let pane_id = self.store.read(cx).active_pane_id(&project_id);
        if let Some(pane_id) = pane_id {
            self.store.update(cx, |store, cx| {
                store.focus_pane(&project_id, &pane_id, window, cx)
            });
        }
        cx.notify();
    }

    fn activate_document(
        &mut self,
        project_id: &str,
        key: &TabKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.projects.get_mut(project_id) else {
            return;
        };
        let Some(index) = project.index_of(key) else {
            return;
        };
        let content = project.tabs[index].content.clone();
        // 点页签切过去也算「最近打开」(与 VS Code 的快速打开同口径;diff 页签不记)
        let local_path = project.tabs[index].local_path.clone();
        project.note_recent(local_path.as_deref());
        let next = WorkbenchPage::Tab(key.clone());
        // 前台真换了一页(Ctrl+Tab、Ctrl+`、关页签后落到邻居……)才收起 Git diff 吸附栏
        let switched = project.active != next;
        project.active = next;
        if switched {
            crate::git::diff::close_dock(cx);
        }
        let active_agent = match key {
            TabKey::AgentSession(sid) => Some(sid.clone()),
            _ => None,
        };
        self.store.update(cx, |store, cx| {
            store.set_active_agent_tab(active_agent, cx);
        });
        content.activate_later(window, cx);
        cx.notify();
    }

    /// 打开或激活一个 GUI Agent Session 页签。
    pub fn open_agent_session_tab(
        &mut self,
        project_id: &str,
        id: AgentSessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.store.update(cx, |store, cx| {
            if store.active_project_id.as_deref() != Some(project_id) {
                store.set_active_project(project_id, cx);
            }
        });
        self.sync_agent_tabs_for_project(project_id, window, cx);
        let key = TabKey::AgentSession(id);
        self.activate_document(project_id, &key, window, cx);
    }

    /// 将 `AgentSessionManager` 里该项目的已开页签惰性物化成 `DocumentTab` 并同步最新标题。
    fn sync_agent_tabs_for_project(
        &mut self,
        project_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sessions = self.store.read(cx).project_agent_sessions(project_id);
        let live_ids: HashSet<AgentSessionId> = sessions.iter().map(|s| s.id.clone()).collect();
        let store = self.store.clone();
        let project = self.projects.entry(project_id.to_string()).or_default();

        // 摘掉已在 manager 关闭的会话页签
        project.tabs.retain(|tab| match &tab.key {
            TabKey::AgentSession(sid) => live_ids.contains(sid),
            _ => true,
        });

        for st in sessions {
            let key = TabKey::AgentSession(st.id.clone());
            let tip = Some(match &st.worktree_branch {
                Some(b) => format!("{} · 🌿 {} · {}", st.driver.label(), b, st.cwd.display()),
                None => format!("{} · {}", st.driver.label(), st.cwd.display()),
            });
            if let Some(idx) = project.index_of(&key) {
                project.tabs[idx].title = st.title;
                project.tabs[idx].tip = tip;
            } else {
                let sid = st.id.clone();
                let store_c = store.clone();
                let view = cx.new(|cx| AgentSessionView::new(sid, store_c, window, cx));
                project.tabs.push(DocumentTab {
                    key,
                    title: st.title,
                    tip,
                    content: TabContent::AgentSession(view),
                    local_path: None,
                });
            }
        }
    }

    /// 当前项目停在哪一页、页签条上有哪些页签。没有活动项目时是 `None`。
    fn active_pages(&self, cx: &App) -> Option<(String, WorkbenchPage, Vec<TabKey>)> {
        let project_id = self.store.read(cx).active_project_id.clone()?;
        let (active, keys) = self
            .projects
            .get(&project_id)
            .map(|project| {
                let keys = project.tabs.iter().map(|tab| tab.key.clone()).collect();
                (project.active.clone(), keys)
            })
            .unwrap_or((WorkbenchPage::Terminal, Vec::new()));
        Some((project_id, active, keys))
    }

    /// 页签页上的 Ctrl+Tab / Ctrl+Shift+Tab:按 [`page_after`] 换页,切到谁焦点就给谁
    /// (终端页交给活动 pane,页签交给它自己的 `on_activated`)。
    pub fn cycle_page(&mut self, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        let Some((project_id, active, keys)) = self.active_pages(cx) else {
            return;
        };
        match page_after(&keys, &active, delta) {
            WorkbenchPage::Terminal => self.activate_terminal(window, cx),
            WorkbenchPage::Tab(key) => self.activate_document(&project_id, &key, window, cx),
        }
    }

    /// 终端页上的 Ctrl+`:回到最近停过的页签(见 [`return_target`]),一个页签都没有就不动。
    pub fn return_to_last_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((project_id, _, keys)) = self.active_pages(cx) else {
            return;
        };
        let last = self
            .projects
            .get(&project_id)
            .and_then(|project| project.last_tab.as_ref());
        if let Some(key) = return_target(&keys, last) {
            self.activate_document(&project_id, &key, window, cx);
        }
    }

    /// 页签页上的 Ctrl+Shift+W:关当前页签,与 × 同一条路(脏的文件页签照常先问)。
    pub fn close_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((project_id, WorkbenchPage::Tab(key), _)) = self.active_pages(cx) else {
            return;
        };
        self.request_close_document(project_id, key, window, cx);
    }

    /// 页签页上的 Ctrl+Shift+Z:重新打开当前项目最近关掉的页签,与页签右键那一项同一条路。
    /// 终端页上同一个键是「重新打开已关闭的终端」,分流在 `main.rs`。
    pub fn reopen_closed_tab_of_active_project(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project_id) = self.store.read(cx).active_project_id.clone() else {
            return;
        };
        self.reopen_closed_tab(project_id, window, cx);
    }

    /// 键盘焦点在不在当前页签里。文件页的编辑器也是 `Input`,全局快捷键靠它区分「在编辑器
    /// 里按的」(照常生效)与「在别处的输入框里按的」(让路给输入)。diff 页签里没有输入框,
    /// 焦点在输入框里就一定不在它里面,一律 `false`。
    pub fn active_tab_contains_focus(&self, window: &Window, cx: &App) -> bool {
        let Some(project_id) = self.store.read(cx).active_project_id.as_deref() else {
            return false;
        };
        let Some(project) = self.projects.get(project_id) else {
            return false;
        };
        let WorkbenchPage::Tab(key) = &project.active else {
            return false;
        };
        let Some(index) = project.index_of(key) else {
            return false;
        };
        match &project.tabs[index].content {
            TabContent::File(document) => document
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx),
            TabContent::Diff(_) => false,
            TabContent::AgentSession(session) => session.read(cx).contains_focus(window, cx),
        }
    }

    fn reactivate_active_document(
        &mut self,
        expected_project_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.store.read(cx).active_project_id.as_deref() != Some(expected_project_id) {
            return;
        }
        let Some(WorkbenchPage::Tab(key)) = self
            .projects
            .get(expected_project_id)
            .map(|project| project.active.clone())
        else {
            return;
        };
        self.activate_document(expected_project_id, &key, window, cx);
    }

    /// Ctrl/Cmd+F 落到文件页:交给当前文档的编辑器查找。diff 页签没有查找,什么都不做。
    pub fn search_active_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project_id) = self.store.read(cx).active_project_id.clone() else {
            return;
        };
        let Some(WorkbenchPage::Tab(key)) = self
            .projects
            .get(&project_id)
            .map(|project| project.active.clone())
        else {
            return;
        };
        let Some(TabContent::File(document)) = self.projects.get(&project_id).and_then(|project| {
            project
                .index_of(&key)
                .map(|index| project.tabs[index].content.clone())
        }) else {
            return;
        };
        document.update(cx, |document, cx| document.open_search(window, cx));
    }

    fn request_close_document(
        &mut self,
        project_id: String,
        key: TabKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // GUI Agent Session 运行中或有挂起审批时，关闭前弹出二次确认防误杀任务
        if let TabKey::AgentSession(ref sid) = key {
            let needs_confirm = self
                .store
                .read(cx)
                .agent_manager()
                .snapshot(sid)
                .is_some_and(|st| st.requires_close_confirm());
            if needs_confirm {
                let this = cx.entity();
                let pid = project_id.clone();
                let k = key.clone();
                Confirm::new(
                    t("agentSession", "closeRunningTitle"),
                    t("agentSession", "closeRunningMessage"),
                )
                .ok_text(t("agentSession", "closeRunningOk"))
                .danger()
                .open(
                    move |window, cx| {
                        let this = this.clone();
                        let pid = pid.clone();
                        let k = k.clone();
                        window.defer(cx, move |window, cx| {
                            this.update(cx, |area, cx| area.close_document(&pid, &k, window, cx));
                        });
                    },
                    window,
                    cx,
                );
                return;
            }
            self.close_document(&project_id, &key, window, cx);
            return;
        }

        let dirty = self
            .projects
            .get(&project_id)
            .and_then(|project| project.index_of(&key).map(|index| &project.tabs[index]))
            .is_some_and(|tab| tab.content.is_dirty(cx));
        if !dirty {
            self.close_document(&project_id, &key, window, cx);
            return;
        }

        let this = cx.entity();
        let discard = {
            let (this, project_id, key) = (this.clone(), project_id.clone(), key.clone());
            move |window: &mut Window, cx: &mut App| {
                let (this, project_id, key) = (this.clone(), project_id.clone(), key.clone());
                window.defer(cx, move |window, cx| {
                    this.update(cx, |area, cx| {
                        area.close_document(&project_id, &key, window, cx)
                    });
                });
            }
        };
        Confirm::new(
            t("fileViewer", "unsavedTitle"),
            t("fileViewer", "unsavedMessage"),
        )
        .ok_text(t("fileViewer", "saveAndClose"))
        .alt_action(t("fileViewer", "dontSave"), discard)
        .open(
            move |window, cx| {
                let this = this.clone();
                let project_id = project_id.clone();
                let key = key.clone();
                window.defer(cx, move |window, cx| {
                    this.update(cx, |area, cx| {
                        area.save_and_close(project_id, vec![key], None, window, cx)
                    });
                });
            },
            window,
            cx,
        );
    }

    /// 页签页里某一页的内容(没有这一页就是 `None`)。
    fn tab_content(&self, project_id: &str, key: &TabKey) -> Option<TabContent> {
        let project = self.projects.get(project_id)?;
        let index = project.index_of(key)?;
        Some(project.tabs[index].content.clone())
    }

    /// 「保存并关闭」/「全部保存并关闭」:这一批里有改动的文件页签先存,全部收口后一次关掉
    /// 存成功的与本来就干净的;存不了 / 存失败的留在页签条上,并切到第一个 —— 原因写在它
    /// 自己的横幅上(保存错误 / 远程冲突 / 连接身份失效)。`fallback` 同
    /// [`Self::close_documents`]。
    ///
    /// 等保存期间页签可能已被别处关掉、项目也可能已经切走:关的时候按身份找,找不到的跳过;
    /// 项目不在眼前就不抢活动页。
    fn save_and_close(
        &mut self,
        project_id: String,
        targets: Vec<TabKey>,
        fallback: Option<TabKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut failed = Vec::new();
        let mut pending = Vec::new();
        for key in &targets {
            let Some(TabContent::File(document)) = self.tab_content(&project_id, key) else {
                continue;
            };
            match document.update(cx, |document, cx| document.save_for_close(cx)) {
                SaveForClose::Clean => {}
                SaveForClose::Blocked => failed.push(key.clone()),
                SaveForClose::Pending(done) => pending.push((key.clone(), done)),
            }
        }
        if pending.is_empty() {
            self.finish_save_and_close(
                &project_id,
                &targets,
                fallback.as_ref(),
                &failed,
                window,
                cx,
            );
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            for (key, done) in pending {
                // 发送端被丢(页签连同文档实体一起没了)按没存成算:不替用户关任何东西
                if !done.await.unwrap_or(false) {
                    failed.push(key);
                }
            }
            let _ = this.update_in(cx, |area: &mut WorkbenchArea, window, cx| {
                area.finish_save_and_close(
                    &project_id,
                    &targets,
                    fallback.as_ref(),
                    &failed,
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    fn finish_save_and_close(
        &mut self,
        project_id: &str,
        targets: &[TabKey],
        fallback: Option<&TabKey>,
        failed: &[TabKey],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let closing = closable_after_save(targets, failed);
        self.close_documents(project_id, &closing, fallback, window, cx);
        let visible = self.store.read(cx).active_project_id.as_deref() == Some(project_id);
        if visible && let Some(first) = failed.first() {
            self.activate_document(project_id, first, window, cx);
        }
    }

    fn close_document(
        &mut self,
        project_id: &str,
        key: &TabKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_documents(project_id, std::slice::from_ref(key), None, window, cx);
    }

    /// 一次关掉一批页签。`fallback` 是右键的那一页（批量关闭时必然留下），
    /// 活动页被这一批带走时直接落到它上面 —— 逐个 `close` 的左右邻居收敛
    /// 在批量语境下会把活动页停在一个马上又要被关掉的页签上。
    ///
    /// 「关闭所有」没有锚点、传 `None`：页签全部关完，`close` 的收敛终点就是终端页。
    ///
    /// 关掉的文件页签记进已关闭栈(见模块注释「重新打开已关闭的页签」)。
    fn close_documents(
        &mut self,
        project_id: &str,
        keys: &[TabKey],
        fallback: Option<&TabKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_documents_inner(project_id, keys, fallback, true, window, cx);
    }

    /// [`Self::close_documents`] 的完整版。`record = false` 的是「文件已经不在原处」的那几种
    /// 关法(删掉了 / 被顶掉了),它们不进已关闭栈 —— 重开也开不回原来那个文件。
    fn close_documents_inner(
        &mut self,
        project_id: &str,
        keys: &[TabKey],
        fallback: Option<&TabKey>,
        record: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.projects.get_mut(project_id) else {
            return;
        };
        if record {
            project
                .closed
                .push_batch(closed_tabs_of(&project.tabs, keys, cx));
        }
        let mut closed_active = false;
        let mut closed_agent_ids = Vec::new();
        for key in keys {
            closed_active |= project.active == WorkbenchPage::Tab(key.clone());
            if let TabKey::AgentSession(sid) = key {
                closed_agent_ids.push(sid.clone());
            }
            let _ = project.close(key);
        }
        if !closed_agent_ids.is_empty() {
            let mgr = self.store.read(cx).agent_manager();
            for sid in closed_agent_ids {
                mgr.close_tab(&sid);
            }
        }
        if closed_active
            && let Some(anchor) = fallback
            && project.index_of(anchor).is_some()
        {
            project.active = WorkbenchPage::Tab(anchor.clone());
        }
        // 批量关闭后剩下的页签会左移，滚动偏移原地不动就会停在一段空白上；
        // 把留下的锚点重新拉进视野（活动页没被动过时也一样成立）。
        // 滚动区里**只有页签区的页签**，序号即 tabs 下标（终端页固定在滚动区外）
        if let Some(anchor) = fallback
            && let Some(index) = project.index_of(anchor)
        {
            self.tab_scroll.scroll_to_item(index);
        }
        let project_is_visible =
            self.store.read(cx).active_project_id.as_deref() == Some(project_id);
        if !closed_active || !project_is_visible {
            cx.notify();
            return;
        }
        match project.active.clone() {
            WorkbenchPage::Terminal => self.activate_terminal(window, cx),
            WorkbenchPage::Tab(next) => self.activate_document(project_id, &next, window, cx),
        }
        cx.notify();
    }

    // ─── 页签跟随文件树(见模块注释) ────────────────────────────

    /// 文件页签实体在哪个项目、眼下是什么身份。
    fn locate_viewer(&self, viewer: EntityId) -> Option<(String, TabKey)> {
        self.projects.iter().find_map(|(project_id, project)| {
            let index = project.index_of_viewer(viewer)?;
            Some((project_id.clone(), project.tabs[index].key.clone()))
        })
    }

    /// 这个项目里、文件树这次操作的后端上、路径就是 `base` 或在它之下的文件页签:
    /// (身份, 实体, 打开时的原样路径),按页签条顺序。
    fn file_tabs_within(
        &self,
        project_id: &str,
        backend: &FileBackendIdentity,
        base: &Path,
        cx: &App,
    ) -> Vec<(TabKey, Entity<FileViewer>, PathBuf)> {
        let Some(project) = self.projects.get(project_id) else {
            return Vec::new();
        };
        let remote = matches!(backend, FileBackendIdentity::Remote { .. });
        let sem = PathSemantics::for_document(remote);
        project
            .tabs
            .iter()
            .filter_map(|tab| {
                let (TabKey::Document(key), TabContent::File(viewer)) = (&tab.key, &tab.content)
                else {
                    return None;
                };
                if !backend_matches(&key.backend, backend) {
                    return None;
                }
                let path = viewer.read(cx).source().path().to_path_buf();
                paths::is_within(&path, base, sem).then(|| (tab.key.clone(), viewer.clone(), path))
            })
            .collect()
    }

    /// 文件树里把 `from` 改名 / 移动成了 `to`(见模块注释「页签跟随文件树」)。
    fn follow_moved(
        &mut self,
        project_id: &str,
        backend: &FileBackendIdentity,
        from: &Path,
        to: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let remote = matches!(backend, FileBackendIdentity::Remote { .. });
        let sem = PathSemantics::for_document(remote);
        let moving = self
            .file_tabs_within(project_id, backend, from, cx)
            .into_iter()
            .filter_map(|(key, viewer, path)| {
                let path = paths::rebase(&path, from, to, sem)?;
                Some((key, viewer, path))
            })
            .collect::<Vec<_>>();
        // 上一帧画的是这个项目的哪一页(画的不是这个项目就是 `None`),按换身份之前的样子比
        let rendered = if self.last_rendered_project.as_deref() == Some(project_id) {
            self.last_rendered_page.clone()
        } else {
            None
        };
        let Some(project) = self.projects.get_mut(project_id) else {
            return;
        };
        // 没有页签开着的路径也要换:「最近打开」与已关闭栈
        project.closed.rebase(from, to, remote);
        if !remote {
            rebase_recent(&mut project.recent, from, to, sem);
        }
        let moving_keys = moving
            .iter()
            .map(|(key, ..)| key.clone())
            .collect::<HashSet<_>>();
        let mut retargets = Vec::new();
        let mut displaced = Vec::new();
        let mut closed_rendered = false;
        for (old_key, viewer, new_path) in moving {
            let TabKey::Document(old_document) = &old_key else {
                continue;
            };
            let new_key = TabKey::Document(old_document.with_path(&new_path));
            // 覆盖式移动:新路径上已经开着别的页签(不在这一批里)。干净的关掉(不进已关闭栈:
            // 那个文件已经被顶掉了);有未保存修改的留下、另起身份让出路径
            if new_key != old_key
                && !moving_keys.contains(&new_key)
                && let Some(other) = project.index_of(&new_key)
            {
                if project.tabs[other].content.is_dirty(cx) {
                    self.next_replaced += 1;
                    let replaced_key = TabKey::Document(DocumentKey {
                        replaced: self.next_replaced,
                        ..old_document.with_path(&new_path)
                    });
                    if rendered == Some(WorkbenchPage::Tab(new_key.clone())) {
                        self.last_rendered_page = Some(WorkbenchPage::Tab(replaced_key.clone()));
                    }
                    project.rekey(other, replaced_key);
                    if let TabContent::File(viewer) = &project.tabs[other].content {
                        displaced.push(viewer.clone());
                    }
                } else {
                    closed_rendered |= rendered == Some(WorkbenchPage::Tab(new_key.clone()));
                    let _ = project.close(&new_key);
                }
            }
            let Some(index) = project.index_of(&old_key) else {
                continue;
            };
            // 还是同一页,别让 render 把它当成「切过来了」再交一次焦点、再刷一次
            if rendered == Some(WorkbenchPage::Tab(old_key.clone())) {
                self.last_rendered_page = Some(WorkbenchPage::Tab(new_key.clone()));
            }
            project.rekey(index, new_key);
            let tab = &mut project.tabs[index];
            tab.title = paths::leaf_name(&new_path, sem);
            if !remote {
                tab.local_path = Some(new_path.clone());
            }
            retargets.push((viewer, new_path));
        }
        // 关掉的正是上一帧画着的那一页:让 render 当成「切过来了」,给眼下的活动页交焦点
        if closed_rendered {
            self.last_rendered_page = None;
        }
        if !retargets.is_empty() || !displaced.is_empty() {
            // 实体的改动延到这一轮更新收口:改指向要重读 / 换监听,文件页可能回读工作区
            window.defer(cx, move |window, cx| {
                for (viewer, path) in retargets {
                    viewer.update(cx, |viewer, cx| viewer.retarget(path, window, cx));
                }
                for viewer in displaced {
                    viewer.update(cx, |viewer, cx| viewer.mark_replaced(cx));
                }
            });
        }
        cx.notify();
    }

    /// 文件树里删掉了 `path`(见模块注释「页签跟随文件树」):干净的页签关掉(不进已关闭栈),
    /// 有未保存修改的留着、标明「文件已被删除」。「最近打开」与已关闭栈里在其下的一并摘掉。
    fn follow_deleted(
        &mut self,
        project_id: &str,
        backend: &FileBackendIdentity,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let remote = matches!(backend, FileBackendIdentity::Remote { .. });
        let sem = PathSemantics::for_document(remote);
        let mut close = Vec::new();
        let mut keep = Vec::new();
        for (key, viewer, _) in self.file_tabs_within(project_id, backend, path, cx) {
            if viewer.read(cx).is_dirty() {
                keep.push(viewer);
            } else {
                close.push(key);
            }
        }
        if let Some(project) = self.projects.get_mut(project_id) {
            project.closed.forget_within(path, remote);
            if !remote {
                project
                    .recent
                    .retain(|recent| !paths::is_within(recent, path, sem));
            }
        }
        if !keep.is_empty() {
            window.defer(cx, move |_window, cx| {
                for viewer in keep {
                    viewer.update(cx, |viewer, cx| viewer.mark_deleted(cx));
                }
            });
        }
        if close.is_empty() {
            cx.notify();
            return;
        }
        self.close_documents_inner(project_id, &close, None, false, window, cx);
    }

    // ─── 重新打开已关闭的页签(见模块注释) ──────────────────────

    /// 页签右键「重新打开已关闭的页签」。文件还在不在要碰盘 / 走 SFTP,丢后台探
    /// ([`closed::pick_reopen`]),回来再开。
    fn reopen_closed_tab(
        &mut self,
        project_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.reopening {
            return;
        }
        let Some(candidates) = self
            .projects
            .get(&project_id)
            .map(|project| project.closed.candidates())
            .filter(|candidates| !candidates.is_empty())
        else {
            return;
        };
        // 来源按项目**眼下**的形态建:本地 / 远程变了的条目跳过,远程用当前的连接
        let (root, remote, connection) = {
            let store = self.store.read(cx);
            let Some(project) = store.project(&project_id) else {
                return;
            };
            (
                project.path.clone(),
                store.is_remote_project(&project_id),
                store.remote_connection_of(&project_id),
            )
        };
        if remote && connection.is_none() {
            self.show_notice(&project_id, t("fileTree", "remote.broken"), cx);
            return;
        }
        self.reopening = true;
        let (probe_root, probe_connection) = (root.clone(), connection.clone());
        let task = cx.background_executor().spawn(async move {
            closed::pick_reopen(candidates, remote, |path| match &probe_connection {
                Some(connection) => mt_remote::document_file_exists(
                    connection,
                    &probe_root,
                    &path.to_string_lossy(),
                ),
                None => Ok(mt_project::fs::is_viewable_file(
                    Path::new(&probe_root),
                    path,
                )),
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let pick = task.await;
            let _ = this.update_in(cx, |area: &mut WorkbenchArea, window, cx| {
                area.reopening = false;
                area.finish_reopen(&project_id, root, connection, pick, window, cx);
            });
        })
        .detach();
    }

    /// 探完了:用过的条目从栈里摘掉,开第一条还在的那个(插回原位置、定位到关闭时那一行;
    /// 已经开着的直接切过去,不挪它的光标);一条都开不出来就在页签条右端就地提示。
    fn finish_reopen(
        &mut self,
        project_id: &str,
        root: String,
        connection: Option<mt_config::SshConnection>,
        pick: ReopenPick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ReopenPick {
            mut tried,
            found,
            error,
        } = pick;
        let Some(project) = self.projects.get_mut(project_id) else {
            return;
        };
        tried.extend(found.clone());
        project.closed.remove(&tried);
        if let Some(error) = error {
            self.show_notice(project_id, error, cx);
            return;
        }
        let Some(found) = found else {
            self.show_notice(project_id, t("fileViewer", "reopenAllMissing"), cx);
            return;
        };
        let source = match connection {
            Some(connection) => DocumentSource::Remote {
                project_id: project_id.to_string(),
                connection: Box::new(connection),
                project_root: root,
                path: found.path,
            },
            None => DocumentSource::Local {
                project_id: project_id.to_string(),
                project_root: PathBuf::from(root),
                path: found.path,
            },
        };
        let key = TabKey::Document(DocumentKey::from_source(&source));
        let already_open = self
            .projects
            .get(project_id)
            .is_some_and(|project| project.index_of(&key).is_some());
        let highlight = if already_open {
            None
        } else {
            found.line.map(LineTarget::line)
        };
        self.open_document_at(source, highlight, Some(found.index), true, window, cx);
    }

    /// 页签条右端的一行就地提示,[`NOTICE_TTL`] 后自己收(不弹框、不推 toast:重开是在
    /// 页签条上发生的事)。
    fn show_notice(
        &mut self,
        project_id: &str,
        text: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.notice = Some((project_id.to_string(), text.into()));
        // 换掉旧的计时(丢掉句柄即取消),新提示从头计
        self._notice_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_TTL).await;
            let _ = this.update(cx, |area: &mut WorkbenchArea, cx| {
                area.notice = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// 「重新打开已关闭的页签」那一项。栈空(或这一趟还在探)时置灰,不抽掉:菜单条目固定。
    fn reopen_menu_item(&self, project_id: &str, cx: &Context<Self>) -> MenuEntry {
        let empty = self
            .projects
            .get(project_id)
            .is_none_or(|project| project.closed.is_empty());
        let (area, project_id) = (cx.entity(), project_id.to_string());
        MenuItem::new(t("fileViewer", "reopenClosedTab"))
            .disabled(empty || self.reopening)
            .on_click(move |window, cx| {
                let project_id = project_id.clone();
                area.update(cx, |area, cx| {
                    area.reopen_closed_tab(project_id, window, cx)
                });
            })
            .into()
    }

    /// 右键菜单的三档批量关闭要关掉哪些页签。菜单同时用它判断该不该置灰。
    fn scope_targets(&self, project_id: &str, anchor: &TabKey, scope: CloseScope) -> Vec<TabKey> {
        let Some(project) = self.projects.get(project_id) else {
            return Vec::new();
        };
        let Some(anchor_index) = project.index_of(anchor) else {
            return Vec::new();
        };
        let keys = project
            .tabs
            .iter()
            .map(|tab| tab.key.clone())
            .collect::<Vec<_>>();
        documents_in_scope(&keys, anchor_index, scope)
    }

    /// 页签右键的三档批量关闭。
    fn request_close_scope(
        &mut self,
        project_id: String,
        anchor: TabKey,
        scope: CloseScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets = self.scope_targets(&project_id, &anchor, scope);
        self.request_close_batch(project_id, targets, Some(anchor), window, cx);
    }

    /// 终端页右键的「关闭所有」：关掉该项目全部页签(文件与 diff)。
    fn request_close_all(
        &mut self,
        project_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets = self
            .projects
            .get(&project_id)
            .map(|project| {
                project
                    .tabs
                    .iter()
                    .map(|tab| tab.key.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        self.request_close_batch(project_id, targets, None, window, cx);
    }

    /// 批量关闭入口。脏页签只弹**一次**确认（列出文件名）:全部保存并关闭 / 不保存 / 取消,
    /// 取消则一个都不关。
    fn request_close_batch(
        &mut self,
        project_id: String,
        targets: Vec<TabKey>,
        fallback: Option<TabKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if targets.is_empty() {
            return;
        }
        let dirty = self
            .projects
            .get(&project_id)
            .map(|project| {
                project
                    .tabs
                    .iter()
                    .filter(|tab| targets.contains(&tab.key) && tab.content.is_dirty(cx))
                    .map(|tab| tab.title.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if dirty.is_empty() {
            self.close_documents(&project_id, &targets, fallback.as_ref(), window, cx);
            return;
        }

        let this = cx.entity();
        let discard = {
            let this = this.clone();
            let project_id = project_id.clone();
            let fallback = fallback.clone();
            let targets = targets.clone();
            move |window: &mut Window, cx: &mut App| {
                let this = this.clone();
                let project_id = project_id.clone();
                let fallback = fallback.clone();
                let targets = targets.clone();
                window.defer(cx, move |window, cx| {
                    this.update(cx, |area, cx| {
                        area.close_documents(&project_id, &targets, fallback.as_ref(), window, cx)
                    });
                });
            }
        };
        Confirm::new(
            t("fileViewer", "unsavedTitle"),
            tr!("fileViewer", "unsavedBatchMessage", count = dirty.len()),
        )
        .detail(dirty_preview(&dirty))
        .ok_text(t("fileViewer", "saveAllAndClose"))
        .alt_action(t("fileViewer", "dontSave"), discard)
        .open(
            move |window, cx| {
                let this = this.clone();
                let project_id = project_id.clone();
                let fallback = fallback.clone();
                let targets = targets.clone();
                window.defer(cx, move |window, cx| {
                    this.update(cx, |area, cx| {
                        area.save_and_close(project_id, targets, fallback, window, cx)
                    });
                });
            },
            window,
            cx,
        );
    }

    /// 常驻终端页的右键菜单。终端页自己关不掉，这里只管清空页签区；
    /// 页签条只在有页签时才画，所以这一项不会没得可关。另起一组「重新打开已关闭的页签」
    /// (页签栏空白处没有右键菜单,终端页这一颗就是页签栏上除页签之外唯一的菜单)。
    fn terminal_tab_menu(&self, project_id: &str, cx: &Context<Self>) -> Vec<MenuEntry> {
        let area = cx.entity();
        let reopen = self.reopen_menu_item(project_id, cx);
        let project_id = project_id.to_string();
        vec![
            menu::item(t("fileViewer", "closeAll"), move |window, cx| {
                let project_id = project_id.clone();
                area.update(cx, |area, cx| {
                    area.request_close_all(project_id, window, cx)
                });
            }),
            menu::separator(),
            reopen,
        ]
    }

    /// 页签区页签(文件 / diff)的右键菜单。
    ///
    /// 终端页有自己那份（[`Self::terminal_tab_menu`]），也不出现在这里任何一档的
    /// 关闭范围里 —— 它是常驻页，关不掉（[`CloseScope`]）。
    fn document_tab_menu(
        &self,
        project_id: &str,
        key: &TabKey,
        cx: &Context<Self>,
    ) -> Vec<MenuEntry> {
        let area = cx.entity();
        let close = {
            let (area, project_id, key) = (area.clone(), project_id.to_string(), key.clone());
            MenuItem::new(t("fileViewer", "closeTab"))
                // 键位见 file_viewer/mod.rs 与 git_diff/tab.rs 的 on_key_down(Ctrl/Cmd+W)
                .shortcut(menu::hotkey_label(true, false, false, "W"))
                .on_click(move |window, cx| {
                    let (project_id, key) = (project_id.clone(), key.clone());
                    area.update(cx, |area, cx| {
                        area.request_close_document(project_id, key, window, cx)
                    });
                })
        };
        let mut entries = vec![close.into(), menu::separator()];
        for (scope, label) in [
            (CloseScope::Others, t("fileViewer", "closeOthers")),
            (CloseScope::ToRight, t("fileViewer", "closeToRight")),
            (CloseScope::ToLeft, t("fileViewer", "closeToLeft")),
        ] {
            // 没得可关就置灰(而不是抽掉那一项):菜单条目固定,肌肉记忆才稳
            let empty = self.scope_targets(project_id, key, scope).is_empty();
            let (area, project_id, key) = (area.clone(), project_id.to_string(), key.clone());
            entries.push(
                MenuItem::new(label)
                    .disabled(empty)
                    .on_click(move |window, cx| {
                        let (project_id, key) = (project_id.clone(), key.clone());
                        area.update(cx, |area, cx| {
                            area.request_close_scope(project_id, key, scope, window, cx)
                        });
                    })
                    .into(),
            );
        }
        // 「重新打开已关闭的页签」另起一组(VS Code 页签菜单里它也挨着关闭那几项);
        // 已关闭栈按项目记,diff 页签上右键同样能用
        entries.push(menu::separator());
        entries.push(self.reopen_menu_item(project_id, cx));
        // 文件页签多一组「在文件树中定位」(VS Code 页签菜单的 Reveal in Explorer View 同位:
        // 关闭那几项之后另起一组)。diff 页签对的是提交 / 改动,不是树上的一个文件,不给
        if let Some(TabContent::File(document)) = self.tab_content(project_id, key) {
            let (path, local, line) = {
                let document = document.read(cx);
                (
                    document.source().path().to_path_buf(),
                    matches!(document.source(), DocumentSource::Local { .. }),
                    document.cursor_line(cx),
                )
            };
            entries.push(menu::separator());
            {
                let (project_id, path) = (project_id.to_string(), path.clone());
                entries.push(menu::item(
                    t("fileViewer", "revealInFileTree"),
                    move |_window, cx| {
                        crate::file_tree::reveal_in_tree(&project_id, path.clone(), cx);
                    },
                ));
            }
            // 「用 {编辑器} 打开」:与文件树行菜单同一项,多带上光标所在行。只给本地 / WSL
            // (SSH 远程的文件不在本机上),设置里没配外部编辑器时不画
            let editor = crate::fs_ops::configured_editor(self.store.read(cx).config());
            if local && let Some(editor) = editor {
                let label = tr!(
                    "fileTree",
                    "header.openWithEditor",
                    editor = editor.name.clone()
                );
                entries.push(menu::item(label, move |_window, cx| {
                    let editor = Some(editor.clone());
                    let how = match line {
                        Some(line) => crate::fs_ops::ExternalOpen::EditorAt(
                            editor,
                            mt_project::editor::EditorPosition::line(line),
                        ),
                        None => crate::fs_ops::ExternalOpen::Editor(editor),
                    };
                    crate::fs_ops::open_external(how, path.clone(), cx);
                }));
            }
        }
        entries
    }

    fn active_snapshot(&self, cx: &App) -> Option<ActiveWorkbenchSnapshot> {
        let project_id = self.store.read(cx).active_project_id.clone()?;
        let project = self.projects.get(&project_id);
        let active = project
            .map(|project| project.active.clone())
            .unwrap_or(WorkbenchPage::Terminal);
        let tabs = project
            .map(|project| {
                project
                    .tabs
                    .iter()
                    .map(|tab| TabSnapshot {
                        key: tab.key.clone(),
                        title: tab.title.clone(),
                        tip: tab.tip.clone(),
                        content: tab.content.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some((project_id, active, tabs))
    }
}

impl Render for WorkbenchArea {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(pid) = self.store.read(cx).active_project_id.clone() {
            self.sync_agent_tabs_for_project(&pid, window, cx);
        }
        let Some((project_id, active, tabs)) = self.active_snapshot(cx) else {
            self.last_rendered_project = None;
            self.last_rendered_page = None;
            return div().size_full().child(self.terminal_area.clone());
        };

        // 文件树单击带来的换页(见 `quiet_page`):只认这一帧,取走即作废
        let quiet_page = self.quiet_page.take();
        let page_changed = self.last_rendered_project.as_deref() != Some(project_id.as_str())
            || self.last_rendered_page.as_ref() != Some(&active);
        if page_changed {
            self.last_rendered_project = Some(project_id.clone());
            self.last_rendered_page = Some(active.clone());
            match &active {
                WorkbenchPage::Terminal => {
                    let area = cx.entity();
                    let store = self.store.clone();
                    let project_id = project_id.clone();
                    window.defer(cx, move |window, cx| {
                        if !area.read(cx).is_terminal_page_for_project(&project_id, cx) {
                            return;
                        }
                        crate::redraw::flush_visible_hidden_panes(&store, cx);
                        if crate::dialog_host::has_open(window, cx)
                            || !crate::overlay::allows(crate::overlay::Yield::ToOverlay)
                        {
                            return;
                        }
                        let pane_id = store.read(cx).active_pane_id(&project_id);
                        if let Some(pane_id) = pane_id {
                            store.update(cx, |store, cx| {
                                store.focus_pane(&project_id, &pane_id, window, cx)
                            });
                        }
                    });
                }
                WorkbenchPage::Tab(key) => {
                    if let Some(tab) = tabs.iter().find(|tab| &tab.key == key) {
                        if quiet_page.as_ref() == Some(key) {
                            tab.content.activate_later_quietly(window, cx);
                        } else {
                            tab.content.activate_later(window, cx);
                        }
                    }
                }
            }
            // 页签多到溢出时，刚激活的那一页可能整个在视野之外(尤其是新打开的
            // 文件排在最右)。滚动区里只有页签区的页签，序号即 tabs 下标；切回终端页
            // 不必动偏移 —— 那一颗常驻在滚动区左侧、任何偏移下都在视野里。
            if let WorkbenchPage::Tab(key) = &active
                && let Some(index) = tabs.iter().position(|tab| &tab.key == key)
            {
                self.tab_scroll.scroll_to_item(index);
            }
        }

        // 页签条已上移至顶部自绘标题栏([`WorkbenchTabBar`])，主工作区只渲染正文，
        // 打开 / 关闭文件页签不会把底部的终端 tab 栏往下推。
        let body = match &active {
            WorkbenchPage::Terminal => self.terminal_area.clone().into_any_element(),
            WorkbenchPage::Tab(key) => tabs
                .iter()
                .find(|tab| &tab.key == key)
                .map(|tab| tab.content.view())
                .unwrap_or_else(|| self.terminal_area.clone().into_any_element()),
        };

        div().size_full().overflow_hidden().child(body)
    }
}

/// 嵌入顶部自绘标题栏中段的工作区页签条（「终端」常驻页签 + 文件/diff 页签 + 剩余拖拽区）。
///
/// 拆成独立子视图：
/// - 打开 / 关闭 / 切换页签、脏标变化、悬停显示滚动条或拖动 thumb 都只重绘本条，
///   不唤醒 `TitleBar` 重跑全 pane 快照，也不重跑 `WorkbenchArea` 主体渲染；
/// - 尚无任何文件 / diff 页签时退化为整段标题栏拖拽区，与原标题栏完全一致；
/// - 有页签时：左侧竖分隔线与右侧弹性留白都走 [`crate::title_bar::drag_area`]（正列声明，
///   不包住任何可点页签），页签溢出时仍为窗口拖拽保底留出 [`TITLEBAR_DRAG_MIN_W`]。
pub struct WorkbenchTabBar {
    area: Entity<WorkbenchArea>,
    /// 鼠标是否落在文档页签那段滚动区里。横向滚动条只在「溢出 + 悬停」时现身。
    tabs_hovered: bool,
    /// 正在拖页签滚动条：按下那一刻的 (鼠标 x, 滚动偏移 x)。换算见
    /// [`tab_drag_offset`]；拖动期间即使鼠标滑出标题栏也保持滚动条可见。
    tab_drag: Option<(gpui::Pixels, gpui::Pixels)>,
    #[cfg(test)]
    test_terminal_tab_left: std::rc::Rc<std::cell::Cell<Option<f32>>>,
}

impl WorkbenchTabBar {
    pub fn new(area: Entity<WorkbenchArea>, cx: &mut Context<Self>) -> Self {
        cx.observe(&area, |_, _, cx| cx.notify()).detach();
        Self {
            area,
            tabs_hovered: false,
            tab_drag: None,
            #[cfg(test)]
            test_terminal_tab_left: std::rc::Rc::new(std::cell::Cell::new(None)),
        }
    }

    pub(crate) fn area(&self) -> &Entity<WorkbenchArea> {
        &self.area
    }

    pub(crate) fn has_active_tabs(&self, cx: &App) -> bool {
        self.area.read(cx).has_active_tabs(cx)
    }

    #[cfg(test)]
    pub(crate) fn test_terminal_tab_left(&self) -> Option<f32> {
        self.test_terminal_tab_left.get()
    }

    /// 拖页签滚动条时把鼠标位移换成新的滚动偏移（由窗口级 [`tab_scroll_drag_listener`] 回调）。
    fn on_tab_scroll_drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some((anchor_x, anchor_offset)) = self.tab_drag else {
            return;
        };
        // 在窗口外松开的左键收不到 mouse_up,靠这一步收尾
        if event.pressed_button != Some(MouseButton::Left) {
            self.tab_drag = None;
            cx.notify();
            return;
        }
        let tab_scroll = self.area.read(cx).tab_scroll.clone();
        let offset = tab_drag_offset(
            f32::from(tab_scroll.bounds().size.width),
            f32::from(tab_scroll.max_offset().x),
            f32::from(anchor_offset),
            f32::from(event.position.x - anchor_x),
        );
        tab_scroll.set_offset(point(px(offset), tab_scroll.offset().y));
        cx.notify();
    }

    fn end_tab_scroll_drag(&mut self, cx: &mut Context<Self>) {
        if self.tab_drag.take().is_some() {
            cx.notify();
        }
    }
}

/// 页签滚动条拖拽期间的窗口级鼠标监听（只在拖拽中挂）。
///
/// 标题栏只有 32px 高，thumb 贴在最底缘，只挂元素级 `on_mouse_move` 鼠标稍微向下滑出
/// 标题栏拖动就断了；走捕获相 `window.on_mouse_event`（同 `workspace::edge_drag_listener`），
/// 跨过正文 / 终端 / 编辑器照样跟手不中断。
fn tab_scroll_drag_listener(this: gpui::WeakEntity<WorkbenchTabBar>) -> impl IntoElement {
    gpui::canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            let moved = this.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _window, cx| {
                if phase.capture() {
                    let _ = moved.update(cx, |this, cx| this.on_tab_scroll_drag(event, cx));
                }
            });
            let released = this.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
                if phase.capture() && event.button == MouseButton::Left {
                    let _ = released.update(cx, |this, cx| this.end_tab_scroll_drag(cx));
                }
            });
        },
    )
    .absolute()
    .size_0()
}

impl Render for WorkbenchTabBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (snapshot, tab_scroll, notice) = {
            let area = self.area.read(cx);
            (
                area.active_snapshot(cx),
                area.tab_scroll.clone(),
                area.notice.clone(),
            )
        };

        // 尚未打开文件 / diff 页签时，标题栏中段保持整段纯拖拽区。
        let Some((project_id, active, tabs)) = snapshot.filter(|(_, _, tabs)| !tabs.is_empty())
        else {
            self.tabs_hovered = false;
            self.tab_drag = None;
            return crate::title_bar::drag_area()
                .flex_1()
                .min_w(px(0.0))
                .h_full();
        };

        // 与正文区中栏/终端区垂直分隔线同色同宽(1px 通高)的竖线：
        // 中栏展开时精确落在 divider_x 上，与下方竖线上下贯通；中栏收起时紧贴左段拖拽留白。
        let leading_sep = crate::title_bar::drag_area()
            .w(px(1.0))
            .h_full()
            .flex_none()
            .bg(ui::border_default());

        let terminal_active = active == WorkbenchPage::Terminal;
        let terminal_menu_project = project_id.clone();
        // 常驻终端页**钉在最左**,不进滚动区 —— 它是回终端的唯一入口,被文件 / diff 页签
        // 挤出视野后要先横向滚回去才点得到。
        let terminal_tab = div()
            .id("workbench-tab-terminal")
            .relative()
            .h_full()
            .flex_none()
            .min_w(px(TERMINAL_TAB_MIN_W))
            .px(px(12.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .text_size(ui::font_px(TAB_FONT))
            .when(terminal_active, |el| {
                el.bg(ui::bg_terminal())
                    .text_color(ui::text_primary())
                    .border_t_2()
                    .border_color(ui::accent())
            })
            .when(!terminal_active, |el| {
                el.text_color(ui::text_muted())
                    .border_t_2()
                    .border_color(gpui::Hsla {
                        a: 0.0,
                        ..ui::accent()
                    })
                    .hover(|el| {
                        el.bg(ui::with_alpha(ui::text_muted(), 0.08))
                            .text_color(ui::text_secondary())
                    })
            })
            .child(t("terminalArea", "terminal"));
        #[cfg(test)]
        let terminal_tab = {
            let slot = self.test_terminal_tab_left.clone();
            terminal_tab.child(
                gpui::canvas(
                    move |bounds, _, _| slot.set(Some(f32::from(bounds.origin.x))),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
        };
        let terminal_tab = terminal_tab
            .on_click(cx.listener(|this, _event, window, cx| {
                this.area
                    .update(cx, |area, cx| area.activate_terminal(window, cx));
            }))
            // 右键菜单:关闭所有页签(文件与 diff)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    let entries = this.area.update(cx, |area, cx| {
                        area.terminal_tab_menu(&terminal_menu_project, cx)
                    });
                    menu::show(event.position, entries, window, cx);
                }),
            );

        // 页签横向滚动区(与终端 tab 栏同一套):不设 w_full / flex_1,页签少时按内容宽紧缩,
        // 把多出来的宽度让给右侧拖拽区;溢出时靠 min_w(0) 收缩并横向滚动。
        // 垂直滚轮由 gpui 自动映射到横向滚动。
        let mut doc_tabs = div()
            .id("workbench-tabs")
            .h_full()
            .min_w(px(0.0))
            .flex()
            .items_center()
            .overflow_x_scroll()
            .track_scroll(&tab_scroll);

        for tab in &tabs {
            let TabSnapshot {
                key,
                title,
                tip,
                content,
            } = tab;
            let selected = active == WorkbenchPage::Tab(key.clone());
            let dirty = content.is_dirty(cx);
            // 文件页签按文件类型上色的图标;diff 页签一律 accent 色的 Git 图标(diff / 提交 /
            // 合并 / 历史四种形状),一眼分得开
            let icon: AnyElement = match key {
                TabKey::Document(_) => FileIcon::new(title, false, false)
                    .size(px(14.0))
                    .into_any_element(),
                TabKey::Diff(diff) => {
                    git_ui::icon(diff.icon(), 14.0, ui::accent()).into_any_element()
                }
                TabKey::AgentSession(sid) => {
                    let store_ref = self.area.read(cx).store.read(cx);
                    let light = store_ref
                        .agent_summary(sid)
                        .map(|s| s.light)
                        .unwrap_or_default();
                    let unseen = store_ref.is_agent_unseen_done(sid);
                    if light != crate::tree::StatusLight::Idle {
                        StatusDot::new(crate::agent_session::status_light_to_dot(light))
                            .size(px(8.0))
                            .into_any_element()
                    } else if unseen {
                        div()
                            .w(px(7.0))
                            .h(px(7.0))
                            .rounded_full()
                            .bg(ui::color_success())
                            .into_any_element()
                    } else {
                        div()
                            .text_size(ui::font_px(12.0))
                            .text_color(ui::accent())
                            .child("✦")
                            .into_any_element()
                    }
                }
            };
            let tab_key = key.clone();
            let close_key = key.clone();
            let middle_key = key.clone();
            let menu_key = key.clone();
            let click_project = project_id.clone();
            let close_project = project_id.clone();
            let middle_project = project_id.clone();
            let menu_project = project_id.clone();
            doc_tabs = doc_tabs.child(
                div()
                    .id(SharedString::from(format!(
                        "workbench-tab-{:016x}",
                        stable_hash(key)
                    )))
                    .h_full()
                    .flex_none()
                    .min_w(px(DOC_TAB_MIN_W))
                    .max_w(px(DOC_TAB_MAX_W))
                    .px(px(10.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .cursor_pointer()
                    .text_size(ui::font_px(TAB_FONT))
                    .when(selected, |el| {
                        // 与文档页容器同色:背景图皮肤下随内容区一起半透明,
                        // 不透明的 bg_base 会在半透明标题栏上凸成一块实色
                        el.bg(ui::bg_document())
                            .text_color(ui::text_primary())
                            .border_t_2()
                            .border_color(ui::accent())
                    })
                    .when(!selected, |el| {
                        el.text_color(ui::text_muted())
                            .border_t_2()
                            .border_color(gpui::Hsla {
                                a: 0.0,
                                ..ui::accent()
                            })
                            .hover(|el| {
                                el.bg(ui::with_alpha(ui::text_muted(), 0.08))
                                    .text_color(ui::text_secondary())
                            })
                    })
                    .child(icon)
                    .child(
                        div()
                            .min_w(px(0.0))
                            .flex_1()
                            .truncate()
                            .child(title.clone()),
                    )
                    // diff 页签悬停给完整路径 / 提交信息(标题只放得下文件名与短哈希)
                    .when_some(tip.clone(), |el, tip| el.tip(tip))
                    .when(dirty, |el| {
                        el.child(
                            div()
                                .id(SharedString::from(format!(
                                    "workbench-tab-dirty-{:016x}",
                                    stable_hash(key)
                                )))
                                .w(px(6.0))
                                .h(px(6.0))
                                .flex_none()
                                .rounded_full()
                                .bg(ui::accent())
                                .tip(t("fileViewer", "unsaved")),
                        )
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "workbench-tab-close-{:016x}",
                                stable_hash(key)
                            )))
                            .w(px(18.0))
                            .h(px(18.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(3.0))
                            .text_color(ui::text_muted())
                            .hover(|el| el.bg(ui::border_subtle()).text_color(ui::text_primary()))
                            .child("×")
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                cx.stop_propagation();
                                this.area.update(cx, |area, cx| {
                                    area.request_close_document(
                                        close_project.clone(),
                                        close_key.clone(),
                                        window,
                                        cx,
                                    );
                                });
                            })),
                    )
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.area.update(cx, |area, cx| {
                            area.activate_document(&click_project, &tab_key, window, cx)
                        });
                    }))
                    // 中键关闭(浏览器 / IDE 的惯例,松开时关;与 × 同一条路,脏页签照样确认)
                    .on_mouse_up(
                        MouseButton::Middle,
                        cx.listener(move |this, _event: &MouseUpEvent, window, cx| {
                            cx.stop_propagation();
                            this.area.update(cx, |area, cx| {
                                area.request_close_document(
                                    middle_project.clone(),
                                    middle_key.clone(),
                                    window,
                                    cx,
                                );
                            });
                        }),
                    )
                    // 页签右键菜单:关闭 / 关闭其他 / 关闭右边 / 关闭左边。
                    // 常驻的终端页有自己那份(terminal_tab_menu) —— 它关不掉
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            let entries = this.area.update(cx, |area, cx| {
                                area.document_tab_menu(&menu_project, &menu_key, cx)
                            });
                            menu::show(event.position, entries, window, cx);
                        }),
                    ),
            );
        }

        // 横向滚动条:悬停(或正在拖)且**真溢出**时才画。几何全部来自上一帧量的
        // `bounds`/`max_offset`(首帧为零 → 不画,下一帧补上)。
        let dragging = self.tab_drag.is_some();
        let thumb = (self.tabs_hovered || dragging)
            .then(|| {
                tab_thumb_geometry(
                    f32::from(tab_scroll.bounds().size.width),
                    f32::from(tab_scroll.max_offset().x),
                    f32::from(tab_scroll.offset().x),
                )
            })
            .flatten();

        let notice_el = notice
            .filter(|(notice_project, _)| *notice_project == project_id)
            .map(|(_, text)| {
                div()
                    .flex_none()
                    .max_w(px(280.0))
                    .px(px(10.0))
                    .truncate()
                    .text_size(ui::font_px(12.0))
                    .text_color(ui::text_muted())
                    .child(text)
            });

        // 悬停判定挂在外壳 `workbench-tabs-wrap` 上：鼠标移到 thumb 上时依然保持悬停，不闪烁。
        let doc_tabs_wrap = div()
            .id("workbench-tabs-wrap")
            .relative()
            .min_w(px(0.0))
            .h_full()
            .flex()
            .items_center()
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                if this.tabs_hovered != *hovered {
                    this.tabs_hovered = *hovered;
                    cx.notify();
                }
            }))
            .child(doc_tabs)
            .children(thumb.map(|(width, left)| {
                // 外层是拖拽热区(10px),可见的那根只有 3px —— 直接给
                // thumb 3px 高会难以按中。热区透明,不挡页签的点击:
                // 它只贴在底缘,页签的文字与关闭按钮都在其上方。
                div()
                    .id("workbench-tabs-thumb")
                    .absolute()
                    .bottom_0()
                    .left(px(left))
                    .w(px(width))
                    .h(px(TAB_THUMB_HIT_HEIGHT))
                    .flex()
                    .items_end()
                    .pb(px(1.5))
                    .cursor_pointer()
                    .child(
                        div()
                            .w_full()
                            .h(px(TAB_THUMB_HEIGHT))
                            .rounded(px(TAB_THUMB_HEIGHT / 2.0))
                            .bg(ui::with_alpha(
                                ui::text_muted(),
                                if dragging {
                                    TAB_THUMB_ALPHA_DRAG
                                } else {
                                    TAB_THUMB_ALPHA
                                },
                            )),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                            cx.stop_propagation();
                            let offset_x = this.area.read(cx).tab_scroll.offset().x;
                            this.tab_drag = Some((event.position.x, offset_x));
                            cx.notify();
                        }),
                    )
            }));

        let new_agent_btn = div()
            .id("workbench-tab-new-agent")
            .h_full()
            .px(px(8.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .text_size(ui::font_px(12.0))
            .text_color(ui::text_muted())
            .hover(|el| {
                el.bg(ui::with_alpha(ui::text_muted(), 0.08))
                    .text_color(ui::accent())
            })
            .tip(t("agentSession", "newSessionTip"))
            .child("+✦")
            .on_click(|_event, window, cx| {
                crate::agent_session::open_new_session_dialog(None, window, cx);
            });

        div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .overflow_hidden()
            .flex()
            .items_center()
            .when(dragging, |el| {
                el.child(tab_scroll_drag_listener(cx.weak_entity()))
            })
            .child(leading_sep)
            .child(terminal_tab)
            .child(doc_tabs_wrap)
            .child(new_agent_btn)
            .children(notice_el)
            // 右侧剩余留白继续作为标题栏拖拽区（页签溢出时保底留出最小抓手宽）
            .child(
                crate::title_bar::drag_area()
                    .flex_1()
                    .min_w(px(TITLEBAR_DRAG_MIN_W))
                    .h_full(),
            )
    }
}

/// 「页签横向溢出了没有」的判据阈值。取 0.5px 而不是 0：taffy 的宽度是浮点，
/// 内容刚好填满时 `max_offset` 常残一丝亚像素，按 0 判会让滚动条无谓地闪出来。
const SCROLLBAR_EPSILON: f32 = 0.5;

/// 标题栏中段工作区页签的字号：与标题栏品牌文字、项目切换胶囊同档（12px）。
const TAB_FONT: f32 = 12.0;
/// 常驻「终端」页签最小宽度（中英文都舒展，又为标题栏里的文档页签与拖拽区留空间）。
const TERMINAL_TAB_MIN_W: f32 = 80.0;
/// 文档 / diff 页签宽度范围。
const DOC_TAB_MIN_W: f32 = 110.0;
const DOC_TAB_MAX_W: f32 = 210.0;
/// 页签溢出时标题栏右侧至少保留的窗口拖拽抓手宽度。
const TITLEBAR_DRAG_MIN_W: f32 = 36.0;

/// 可见 thumb 的粗细。标题栏统共 32px 高，细条不压页签文字。
const TAB_THUMB_HEIGHT: f32 = 3.0;
/// thumb 的拖拽热区高度（外层透明壳）。4px 的可见条太难按中。
const TAB_THUMB_HIT_HEIGHT: f32 = 10.0;
/// thumb 再短也要够得着。
const TAB_THUMB_MIN_WIDTH: f32 = 24.0;
/// thumb 平时/拖动中的不透明度。它压在页签文字底下，安静一点。
const TAB_THUMB_ALPHA: f32 = 0.28;
const TAB_THUMB_ALPHA_DRAG: f32 = 0.5;

/// 页签滚动条 thumb 的 **(长度, 左偏)**，单位 px。
///
/// `container` 是滚动区可视宽度，`max_offset` 是还能往左滚多少，`offset` 是 gpui
/// 记的当前偏移（**向左滚为负**）。不溢出（或首帧还没量到尺寸）时返回 `None`，
/// 调用方据此整条不画。
fn tab_thumb_geometry(container: f32, max_offset: f32, offset: f32) -> Option<(f32, f32)> {
    if container <= 0.0 || max_offset <= SCROLLBAR_EPSILON {
        return None;
    }
    let content = container + max_offset;
    let thumb =
        (container * container / content).clamp(TAB_THUMB_MIN_WIDTH.min(container), container);
    let track = container - thumb;
    let progress = ((-offset) / max_offset).clamp(0.0, 1.0);
    Some((thumb, track * progress))
}

/// 拖 thumb 时把鼠标位移 `delta` 换算成新的滚动偏移（向左为负，已夹在可滚范围内）。
///
/// 换算比例是**轨道剩余长度**对 `max_offset`，不是容器宽对内容宽 —— thumb 走完
/// 轨道正好等于内容滚到底，用后者会让指针跑在 thumb 前面。
fn tab_drag_offset(container: f32, max_offset: f32, anchor_offset: f32, delta: f32) -> f32 {
    let Some((thumb, _)) = tab_thumb_geometry(container, max_offset, anchor_offset) else {
        return anchor_offset;
    };
    let track = container - thumb;
    if track <= 0.0 {
        return anchor_offset;
    }
    (anchor_offset - delta * max_offset / track).clamp(-max_offset, 0.0)
}

/// 批量关闭确认框里列出的未保存文件名。与关窗确认同一套口径：只列前几条，
/// 其余折成一行「另有 N 项」，免得一次关几十个页签时确认框长到出屏。
const DIRTY_PREVIEW_LIMIT: usize = 5;

fn dirty_preview(names: &[String]) -> Vec<String> {
    let mut lines = names
        .iter()
        .take(DIRTY_PREVIEW_LIMIT)
        .cloned()
        .collect::<Vec<_>>();
    let remaining = names.len().saturating_sub(lines.len());
    if remaining > 0 {
        lines.push(tr!("app", "closeConfirm.remaining", count = remaining));
    }
    lines
}

fn stable_hash(key: &TabKey) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    hasher.finish()
}

/// 页签条就地提示挂多久(与文件树定位失败那行提示同一口径)。
const NOTICE_TTL: Duration = Duration::from_secs(5);

/// 这一批要关的页签里的文件页签 → 已关闭栈的条目,按页签条从左到右(入栈的次序见
/// [`ClosedTabs::push_batch`])。diff 页签不记;被顶掉留下的那份也不记 —— 它的路径上已经是
/// 另一个文件,重开开不回它。
fn closed_tabs_of(tabs: &[DocumentTab], keys: &[TabKey], cx: &App) -> Vec<ClosedTab> {
    tabs.iter()
        .enumerate()
        .filter(|(_, tab)| keys.contains(&tab.key))
        .filter_map(|(index, tab)| {
            let (TabKey::Document(key), TabContent::File(viewer)) = (&tab.key, &tab.content) else {
                return None;
            };
            if key.replaced != 0 {
                return None;
            }
            let viewer = viewer.read(cx);
            Some(ClosedTab {
                path: viewer.source().path().to_path_buf(),
                remote: key.is_remote(),
                // 停在渲染稿上关的不记行:带行号打开会直接进源码
                line: if viewer.shows_preview() {
                    None
                } else {
                    viewer.cursor_line(cx)
                },
                index,
            })
        })
        .collect()
}

/// 「最近打开」跟着文件树改名 / 移动:在 `from` 之下的换成 `to` 之下,换完去重(新旧两个
/// 路径都在表里时留靠前的那条),口径同 [`push_recent`]。
fn rebase_recent(recent: &mut Vec<PathBuf>, from: &Path, to: &Path, sem: PathSemantics) {
    for path in recent.iter_mut() {
        if let Some(rebased) = paths::rebase(path, from, to, sem) {
            *path = rebased;
        }
    }
    let mut seen = HashSet::new();
    recent.retain(|path| seen.insert(normalize_local_document_path(path)));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(path: &str) -> TabKey {
        TabKey::Document(DocumentKey {
            project_id: "p".into(),
            backend: DocumentBackendKey::Local,
            normalized_path: path.into(),
            replaced: 0,
        })
    }

    fn page(path: &str) -> WorkbenchPage {
        WorkbenchPage::Tab(key(path))
    }

    fn take(close: Option<usize>, active: WorkbenchPage) -> Retarget {
        Retarget::Take { close, active }
    }

    /// diff 页签换了身份:没有撞上别的页签时只是活动页跟着新身份走(原本停在它上面的话)。
    #[test]
    fn 换身份时活动页跟着走() {
        let keys = [key("a"), key("b"), key("c")];
        assert_eq!(
            retarget_plan(&keys, &page("b"), 1, &key("x")),
            take(None, page("x"))
        );
        // 活动页是别的页签 / 终端页:不动
        assert_eq!(
            retarget_plan(&keys, &page("a"), 1, &key("x")),
            take(None, page("a"))
        );
        assert_eq!(
            retarget_plan(&keys, &WorkbenchPage::Terminal, 1, &key("x")),
            take(None, WorkbenchPage::Terminal)
        );
        // 身份没变(只是标题刷新):什么都不关
        assert_eq!(
            retarget_plan(&keys, &page("b"), 1, &key("b")),
            take(None, page("b"))
        );
    }

    /// 换到的目标已经有另一个页签、那个页签不是活动页:换身份的这个接管,旧的那个要关掉。
    /// 活动页是换身份的这个时跟着新身份走;是别的页签 / 终端页时不动。
    #[test]
    fn 换到已开着的目标时关掉旧页签() {
        let keys = [key("a"), key("b"), key("c")];
        assert_eq!(
            retarget_plan(&keys, &page("b"), 1, &key("c")),
            take(Some(2), page("c"))
        );
        assert_eq!(
            retarget_plan(&keys, &page("b"), 1, &key("a")),
            take(Some(0), page("a"))
        );
        // 换身份的是后台页签、撞上的也不在眼前:照样接管,活动页不动
        assert_eq!(
            retarget_plan(&keys, &page("a"), 1, &key("c")),
            take(Some(2), page("a"))
        );
        assert_eq!(
            retarget_plan(&keys, &WorkbenchPage::Terminal, 1, &key("c")),
            take(Some(2), WorkbenchPage::Terminal)
        );
        // 下标越界(不该出现,防御):什么都不动
        assert_eq!(
            retarget_plan(&keys, &page("b"), 9, &key("a")),
            take(None, page("b"))
        );
    }

    /// 后台页签被换到了眼前这一页的目标上(在 b 里做块操作、在途时切到 c,列表重载后 b 被带到
    /// c 的文件上):留下眼前的 c,关掉换身份的 b —— 不把用户正在看的页签连同焦点换掉。
    #[test]
    fn 撞上的同身份页签是活动页时关掉换身份的后台页签() {
        let keys = [key("a"), key("b"), key("c")];
        assert_eq!(
            retarget_plan(&keys, &page("c"), 1, &key("c")),
            Retarget::Yield
        );
        assert_eq!(
            retarget_plan(&keys, &page("a"), 2, &key("a")),
            Retarget::Yield
        );
        // 没撞上任何页签时,活动页的身份恰好等于新身份也谈不上让(不会出现,防御)
        assert_eq!(
            retarget_plan(&[key("a"), key("b")], &page("x"), 1, &key("x")),
            take(None, page("x"))
        );
    }

    #[test]
    fn document_key_separates_remote_connection_identity() {
        let a = DocumentKey {
            project_id: "p".into(),
            backend: DocumentBackendKey::Remote {
                connection_id: "ssh".into(),
                connection_fingerprint: 1,
            },
            normalized_path: "/work/a.rs".into(),
            replaced: 0,
        };
        let mut b = a.clone();
        b.backend = DocumentBackendKey::Remote {
            connection_id: "ssh".into(),
            connection_fingerprint: 2,
        };
        assert_ne!(a, b);
    }

    /// 文件树操作只认同一后端上的页签:本地对本地;远程还要连接 id 与指纹都一致。
    #[test]
    fn 页签跟随文件树只认同一后端() {
        let remote = |id: &str, fingerprint: u64| DocumentBackendKey::Remote {
            connection_id: id.into(),
            connection_fingerprint: fingerprint,
        };
        let tree_remote = FileBackendIdentity::Remote {
            connection_id: "ssh".into(),
            connection_fingerprint: 7,
        };
        assert!(backend_matches(
            &DocumentBackendKey::Local,
            &FileBackendIdentity::Local
        ));
        assert!(!backend_matches(&DocumentBackendKey::Local, &tree_remote));
        assert!(backend_matches(&remote("ssh", 7), &tree_remote));
        assert!(
            !backend_matches(&remote("ssh", 8), &tree_remote),
            "连接换过的旧页签不跟"
        );
        assert!(!backend_matches(&remote("other", 7), &tree_remote));
        assert!(!backend_matches(
            &remote("ssh", 7),
            &FileBackendIdentity::Local
        ));
        assert!(!backend_matches(
            &DocumentBackendKey::Local,
            &FileBackendIdentity::BrokenRemote
        ));
    }

    /// 换路径的身份:同一后端、同一序号,路径按后端的口径规范化。
    #[test]
    fn 换路径的身份沿用后端与序号() {
        let key = DocumentKey {
            project_id: "p".into(),
            backend: DocumentBackendKey::Remote {
                connection_id: "ssh".into(),
                connection_fingerprint: 1,
            },
            normalized_path: "/work/a.rs".into(),
            replaced: 3,
        };
        let moved = key.with_path(Path::new("/work/B.rs"));
        assert_eq!(moved.normalized_path, "/work/B.rs", "远程路径大小写有意义");
        assert_eq!(moved.backend, key.backend);
        assert_eq!(moved.replaced, 3);
    }

    /// 「最近打开」跟着改名:前缀换掉,换完撞上的去重(留靠前的那条)。
    #[test]
    fn 最近打开跟着改名换路径并去重() {
        let mut recent = vec![
            PathBuf::from("/p/src/a.rs"),
            PathBuf::from("/p/lib/a.rs"),
            PathBuf::from("/p/srcx/b.rs"),
        ];
        rebase_recent(
            &mut recent,
            Path::new("/p/src"),
            Path::new("/p/lib"),
            PathSemantics::Posix,
        );
        assert_eq!(
            recent,
            [PathBuf::from("/p/lib/a.rs"), PathBuf::from("/p/srcx/b.rs")]
        );
    }

    #[cfg(windows)]
    #[test]
    fn normalized_paths_deduplicate_separator_variants_on_windows() {
        let normalized = normalize_local_document_path(Path::new("C:\\Work\\src\\main.rs"));
        assert!(!normalized.contains('\\'));
    }

    #[cfg(not(windows))]
    #[test]
    fn local_posix_paths_preserve_backslash_file_names() {
        assert_ne!(
            normalize_local_document_path(Path::new("/work/a\\b.rs")),
            normalize_local_document_path(Path::new("/work/a/b.rs"))
        );
    }

    #[test]
    fn remote_paths_remain_case_sensitive_on_windows_hosts() {
        assert_ne!(
            normalize_remote_document_path(Path::new("/work/A.rs")),
            normalize_remote_document_path(Path::new("/work/a.rs"))
        );
        assert_ne!(
            normalize_remote_document_path(Path::new("/work/a\\b.rs")),
            normalize_remote_document_path(Path::new("/work/a/b.rs"))
        );
    }

    #[test]
    fn close_scope_never_includes_the_anchor_itself() {
        let keys = [key("a"), key("b"), key("c")];
        for scope in [CloseScope::Others, CloseScope::ToRight, CloseScope::ToLeft] {
            assert!(
                !documents_in_scope(&keys, 1, scope).contains(&key("b")),
                "{scope:?} 不该关掉被右键的那一页"
            );
        }
    }

    #[test]
    fn close_scope_splits_by_position() {
        let keys = [key("a"), key("b"), key("c")];
        assert_eq!(
            documents_in_scope(&keys, 1, CloseScope::Others),
            vec![key("a"), key("c")]
        );
        assert_eq!(
            documents_in_scope(&keys, 1, CloseScope::ToRight),
            vec![key("c")]
        );
        assert_eq!(
            documents_in_scope(&keys, 1, CloseScope::ToLeft),
            vec![key("a")]
        );
    }

    /// 两端的页签各有一档「没得可关」——菜单据此置灰，而不是抽掉那一项。
    #[test]
    fn close_scope_is_empty_at_the_edges() {
        let keys = [key("a"), key("b")];
        assert!(documents_in_scope(&keys, 0, CloseScope::ToLeft).is_empty());
        assert!(documents_in_scope(&keys, 1, CloseScope::ToRight).is_empty());
        assert!(documents_in_scope(&[key("a")], 0, CloseScope::Others).is_empty());
    }

    /// 不溢出（含首帧还没量到尺寸）就整条不画 —— 空轨道比没有更碍眼。
    #[test]
    fn 页签滚动条只在真溢出时出现() {
        assert_eq!(tab_thumb_geometry(0.0, 0.0, 0.0), None, "首帧没尺寸");
        assert_eq!(tab_thumb_geometry(400.0, 0.0, 0.0), None, "没溢出");
        assert_eq!(
            tab_thumb_geometry(400.0, SCROLLBAR_EPSILON, 0.0),
            None,
            "亚像素残差不算溢出"
        );
        assert!(tab_thumb_geometry(400.0, 200.0, 0.0).is_some());
    }

    /// thumb 长度 = 可视占内容的比例，两端分别贴住轨道两头。
    #[test]
    fn 页签滚动条按比例取长并走满轨道() {
        // 可视 400 / 内容 600 → thumb 占 2/3
        let (width, left) = tab_thumb_geometry(400.0, 200.0, 0.0).expect("该有 thumb");
        assert!((width - 400.0 * 400.0 / 600.0).abs() < 1e-3);
        assert_eq!(left, 0.0, "没滚时贴左");

        // 滚到底（偏移为负的 max）时 thumb 右缘正好压住轨道右端
        let (width_end, left_end) = tab_thumb_geometry(400.0, 200.0, -200.0).expect("该有 thumb");
        assert!((width_end - width).abs() < 1e-3, "长度不随偏移变");
        assert!((left_end + width_end - 400.0).abs() < 1e-3);

        // 内容长到 thumb 会缩成一条线时，用最短长度兜底
        let (tiny, _) = tab_thumb_geometry(400.0, 40_000.0, 0.0).expect("该有 thumb");
        assert!((tiny - TAB_THUMB_MIN_WIDTH).abs() < 1e-3);
    }

    /// 拖动换算的比例基准是**轨道剩余长度**：thumb 拖到轨道尽头 = 内容滚到底。
    /// 按「容器宽 : 内容宽」换算的话指针会跑在 thumb 前面。
    #[test]
    fn 页签滚动条拖动与轨道等长并夹在可滚范围内() {
        let (width, _) = tab_thumb_geometry(400.0, 200.0, 0.0).expect("该有 thumb");
        let track = 400.0 - width;
        // 从最左把 thumb 拖满整条轨道
        assert!((tab_drag_offset(400.0, 200.0, 0.0, track) + 200.0).abs() < 1e-3);
        // 半程即一半偏移
        assert!((tab_drag_offset(400.0, 200.0, 0.0, track / 2.0) + 100.0).abs() < 1e-3);
        // 两端都夹住：往左拖过头停在 0，往右拖过头停在 -max
        assert_eq!(tab_drag_offset(400.0, 200.0, 0.0, -999.0), 0.0);
        assert_eq!(tab_drag_offset(400.0, 200.0, -200.0, 999.0), -200.0);
        // 没溢出时拖不动
        assert_eq!(tab_drag_offset(400.0, 0.0, 0.0, 50.0), 0.0);
    }

    #[test]
    fn dirty_preview_folds_the_long_tail() {
        let names = (0..8).map(|i| format!("f{i}.rs")).collect::<Vec<_>>();
        let lines = dirty_preview(&names);
        assert_eq!(lines.len(), DIRTY_PREVIEW_LIMIT + 1);
        assert_eq!(lines[..DIRTY_PREVIEW_LIMIT], names[..DIRTY_PREVIEW_LIMIT]);
        assert!(lines[DIRTY_PREVIEW_LIMIT].contains('3'), "剩余 3 项要算准");
        assert_eq!(dirty_preview(&names[..2]), names[..2].to_vec());
    }

    /// Ctrl+Tab / Ctrl+Shift+Tab:终端页排最前,页签依次在后,首尾相接。
    #[test]
    fn 页签页上按页签条顺序循环且终端页排最前() {
        let keys = [key("a"), key("b")];
        assert_eq!(page_after(&keys, &page("a"), 1), page("b"));
        assert_eq!(
            page_after(&keys, &page("b"), 1),
            WorkbenchPage::Terminal,
            "最后一个页签往后是终端页"
        );
        assert_eq!(page_after(&keys, &WorkbenchPage::Terminal, 1), page("a"));
        assert_eq!(page_after(&keys, &page("a"), -1), WorkbenchPage::Terminal);
        assert_eq!(page_after(&keys, &WorkbenchPage::Terminal, -1), page("b"));
        // 活动页已不在页签条上(防御):从终端页算起
        assert_eq!(page_after(&keys, &page("x"), 1), page("a"));
        // 没有页签:只剩终端页
        assert_eq!(
            page_after(&[], &WorkbenchPage::Terminal, 1),
            WorkbenchPage::Terminal
        );
    }

    /// Ctrl+`:回上次离开的页签;它已经关了就回最右那个;一个页签都没有就不动。
    #[test]
    fn 回到最近停过的页签() {
        let keys = [key("a"), key("b"), key("c")];
        assert_eq!(return_target(&keys, Some(&key("a"))), Some(key("a")));
        assert_eq!(return_target(&keys, Some(&key("x"))), Some(key("c")));
        assert_eq!(return_target(&keys, None), Some(key("c")));
        assert_eq!(return_target(&[], Some(&key("a"))), None);
    }

    /// 保存并关闭:只关存成功的(连同本来就干净的),顺序不变。
    #[test]
    fn 保存并关闭只关存成功的() {
        let targets = [key("a"), key("b"), key("c")];
        assert_eq!(
            closable_after_save(&targets, &[key("b")]),
            vec![key("a"), key("c")]
        );
        assert_eq!(closable_after_save(&targets, &[]), targets.to_vec());
        assert!(closable_after_save(&targets, &targets).is_empty());
    }

    #[test]
    fn closing_active_document_prefers_right_neighbor_then_left() {
        assert_eq!(
            next_document_after_close(&[key("a"), key("c")], 1),
            Some(key("c"))
        );
        assert_eq!(
            next_document_after_close(&[key("a"), key("b")], 2),
            Some(key("b"))
        );
        assert_eq!(next_document_after_close(&[], 0), None);
    }

    /// 最近打开:新的在前、重复的挪到最前而不是再记一条、封顶;Windows 上只差大小写算同一个。
    #[test]
    fn 最近打开去重挪前并封顶() {
        let mut recent = Vec::new();
        push_recent(&mut recent, Path::new("/p/a.rs"), 3);
        push_recent(&mut recent, Path::new("/p/b.rs"), 3);
        push_recent(&mut recent, Path::new("/p/a.rs"), 3);
        assert_eq!(recent, [PathBuf::from("/p/a.rs"), PathBuf::from("/p/b.rs")]);
        push_recent(&mut recent, Path::new("/p/c.rs"), 3);
        push_recent(&mut recent, Path::new("/p/d.rs"), 3);
        assert_eq!(
            recent,
            [
                PathBuf::from("/p/d.rs"),
                PathBuf::from("/p/c.rs"),
                PathBuf::from("/p/a.rs")
            ]
        );
        if cfg!(windows) {
            push_recent(&mut recent, Path::new(r"\P\A.RS"), 3);
            assert_eq!(recent.len(), 3, "只差大小写与分隔符的是同一个文件");
            assert_eq!(recent[0], PathBuf::from(r"\P\A.RS"));
        }
    }

    /// 页签条上移进标题栏后的端到端布局验证：
    /// 1. 打开文件页签再切回终端页，底部终端区与终端 tab chip 的窗口坐标一像素不变；
    /// 2. 文档页签渲染在标题栏高度范围（0..title_bar::HEIGHT）内；
    /// 3. 单个页签时不溢出；大量页签时滚动区自动收缩并横向溢出，右侧仍保留拖拽抓手与窗口控制键空间。
    #[gpui::test]
    fn 页签条移入标题栏后底部终端tab位置不变且溢出可滚(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);

        let root_dir = std::env::temp_dir().join(format!(
            "mini-term-titlebar-tabs-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&root_dir);
        let root_str = root_dir.to_string_lossy().into_owned();

        let config = mt_config::AppConfig {
            projects: vec![mt_config::ProjectConfig::new("p1", "mini-term", &root_str)],
            last_active_project_id: Some("p1".into()),
            ..Default::default()
        };
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));

        let pane = crate::tree::PaneState::new("pwsh");
        let pane_id = pane.id.clone();
        store.update(cx, |store, cx| {
            store.set_test_layout("p1", crate::tree::SplitNode::leaf(pane), cx);
        });

        let terminal_area = cx.new(|cx| TerminalArea::new(store.clone(), cx));
        let workbench_area =
            cx.new(|cx| WorkbenchArea::new(store.clone(), terminal_area.clone(), cx));
        cx.update(|cx| install(workbench_area.clone(), cx));
        let workbench_tab_bar = cx.new(|cx| WorkbenchTabBar::new(workbench_area.clone(), cx));
        let title_bar = cx.new(|cx| {
            crate::title_bar::TitleBar::new(store.clone(), workbench_tab_bar.clone(), cx)
        });

        struct Shell {
            title_bar: Entity<crate::title_bar::TitleBar>,
            workbench_area: Entity<WorkbenchArea>,
        }
        impl Render for Shell {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(self.title_bar.clone())
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.0))
                            .overflow_hidden()
                            .child(self.workbench_area.clone()),
                    )
            }
        }

        let (shell_view, visual_cx) = cx.add_window_view(|_, _| Shell {
            title_bar: title_bar.clone(),
            workbench_area: workbench_area.clone(),
        });
        let _ = &shell_view;
        // 首帧量出 TerminalArea 尺寸，下一帧铺开叶子与终端 tab 栏
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| {
            window.refresh();
            let _ = cx;
        });
        visual_cx.run_until_parked();

        let (before_origin, before_size) =
            terminal_area.read_with(&*visual_cx, |area, _| area.test_area_bounds());
        let before_tab = terminal_area
            .read_with(&*visual_cx, |area, _| area.test_tab_rect(&pane_id))
            .expect("打开文件前应已量到终端 tab 矩形");
        assert_eq!(
            before_origin.y,
            px(crate::title_bar::HEIGHT),
            "终端区顶边应紧贴标题栏下缘"
        );
        assert!(
            before_tab.origin.y >= px(crate::title_bar::HEIGHT),
            "终端 tab 应位于标题栏下方"
        );

        let open_file = |name: &str, visual_cx: &mut gpui::VisualTestContext| {
            let path = root_dir.join(name);
            let _ = std::fs::write(&path, "hello\n");
            let source = DocumentSource::Local {
                project_id: "p1".into(),
                project_root: root_dir.clone(),
                path,
            };
            visual_cx.update(|window, cx| {
                workbench_area.update(cx, |area, cx| {
                    area.open_document(source, None, false, window, cx)
                });
            });
            visual_cx.run_until_parked();
        };

        // 1. 打开单个文件页签，再切回终端页：底部终端区与终端 tab 位置不变
        open_file("scheduled_tasks.log", visual_cx);
        visual_cx.update(|window, cx| {
            workbench_area.update(cx, |area, cx| area.activate_terminal(window, cx));
        });
        visual_cx.run_until_parked();
        visual_cx.update(|window, _| window.refresh());
        visual_cx.run_until_parked();

        let (after_origin, after_size) =
            terminal_area.read_with(&*visual_cx, |area, _| area.test_area_bounds());
        let after_tab = terminal_area
            .read_with(&*visual_cx, |area, _| area.test_tab_rect(&pane_id))
            .expect("打开文件并切回终端后应仍量到终端 tab 矩形");
        assert_eq!(after_origin, before_origin, "终端区原点不能被文件页签下推");
        assert_eq!(after_size, before_size, "终端区尺寸不能因文件页签改变");
        assert_eq!(after_tab, before_tab, "底部终端 tab 位置必须保持不变");

        // 2. 文档页签确实画在标题栏高度内，单个页签时不溢出
        let (scroll_bounds, max_offset) = workbench_area.read_with(&*visual_cx, |area, _| {
            (area.tab_scroll.bounds(), area.tab_scroll.max_offset())
        });
        assert!(
            scroll_bounds.origin.y < px(crate::title_bar::HEIGHT)
                && scroll_bounds.bottom() <= px(crate::title_bar::HEIGHT),
            "文档页签应位于标题栏内: {scroll_bounds:?}"
        );
        assert!(scroll_bounds.size.width > px(0.0), "文档页签区应有非零宽度");
        assert!(
            f32::from(max_offset.x) <= SCROLLBAR_EPSILON,
            "单个文件页签不应触发横向溢出: max_offset={max_offset:?}"
        );

        // 3. 打开大量文件页签：文档滚动区收缩并溢出，右侧仍保留拖拽抓手与窗口控制键空间
        for i in 0..16 {
            open_file(&format!("long_document_name_{i:02}.rs"), visual_cx);
        }
        visual_cx.update(|window, _| window.refresh());
        visual_cx.run_until_parked();

        let viewport_w = visual_cx.update(|window, _| window.viewport_size().width);
        let (overflow_bounds, overflow_max) = workbench_area.read_with(&*visual_cx, |area, _| {
            (area.tab_scroll.bounds(), area.tab_scroll.max_offset())
        });
        assert!(
            overflow_bounds.size.width > px(0.0),
            "溢出时文档页签区仍保持正宽度"
        );
        assert!(
            f32::from(overflow_max.x) > SCROLLBAR_EPSILON,
            "大量文件页签应触发横向滚动溢出: max_offset={overflow_max:?}, bounds={overflow_bounds:?}"
        );
        // 右侧窗口三键（非 macOS：3 × 46px）+ 最小拖拽抓手必须留在视口内
        let right_reserve = if cfg!(target_os = "macos") {
            TITLEBAR_DRAG_MIN_W
        } else {
            TITLEBAR_DRAG_MIN_W + 3.0 * 46.0
        };
        assert!(
            overflow_bounds.right() + px(right_reserve) <= viewport_w + px(1.0),
            "页签溢出不应挤占右侧拖拽区与窗口三键: right={:?}, reserve={right_reserve}, viewport_w={viewport_w:?}",
            overflow_bounds.right()
        );

        // 4. 关光所有文件页签后清理悬停态且终端位置仍不变
        workbench_tab_bar.update(visual_cx, |bar, _| {
            bar.tabs_hovered = true;
        });
        visual_cx.update(|window, cx| {
            workbench_area.update(cx, |area, cx| {
                area.request_close_all("p1".into(), window, cx)
            });
        });
        visual_cx.run_until_parked();
        let (hovered, dragging) = workbench_tab_bar.read_with(&*visual_cx, |bar, _| {
            (bar.tabs_hovered, bar.tab_drag.is_some())
        });
        assert!(!hovered && !dragging, "无页签时应清理悬停与滚动拖拽残留态");

        let _ = std::fs::remove_dir_all(&root_dir);
    }

    /// 回归测试：标题栏里的「终端」页签左缘与正文区中栏/终端区垂直分隔线精确对齐，
    /// 拖拽改宽即时跟随、长项目名自动收缩胶囊不顶偏、中栏收起时自然贴在胶囊右侧。
    #[gpui::test]
    fn 标题栏终端页签左缘与中栏分隔线精确对齐(cx: &mut gpui::TestAppContext) {
        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);

        let root_dir = std::env::temp_dir().join(format!(
            "mini-term-titlebar-align-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&root_dir);
        let root_str = root_dir.to_string_lossy().into_owned();

        // 故意用超长项目名，验证胶囊会在中栏较窄时收缩截断而不顶偏「终端」页签
        let config = mt_config::AppConfig {
            projects: vec![mt_config::ProjectConfig::new(
                "p1",
                "very-long-workspace-project-name-for-alignment-check",
                &root_str,
            )],
            last_active_project_id: Some("p1".into()),
            ..Default::default()
        };
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));

        let terminal_area = cx.new(|cx| TerminalArea::new(store.clone(), cx));
        let workbench_area =
            cx.new(|cx| WorkbenchArea::new(store.clone(), terminal_area.clone(), cx));
        cx.update(|cx| install(workbench_area.clone(), cx));
        let workbench_tab_bar = cx.new(|cx| WorkbenchTabBar::new(workbench_area.clone(), cx));
        let title_bar = cx.new(|cx| {
            crate::title_bar::TitleBar::new(store.clone(), workbench_tab_bar.clone(), cx)
        });

        struct AlignShell {
            title_bar: Entity<crate::title_bar::TitleBar>,
            workbench_area: Entity<WorkbenchArea>,
        }
        impl Render for AlignShell {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(self.title_bar.clone())
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.0))
                            .overflow_hidden()
                            .child(self.workbench_area.clone()),
                    )
            }
        }

        let (_shell_view, visual_cx) = cx.add_window_view(|_, _| AlignShell {
            title_bar: title_bar.clone(),
            workbench_area: workbench_area.clone(),
        });
        visual_cx.run_until_parked();

        // 打开一个文件页签使标题栏页签条展开
        let path = root_dir.join("main.rs");
        let _ = std::fs::write(&path, "fn main() {}\n");
        let source = DocumentSource::Local {
            project_id: "p1".into(),
            project_root: root_dir.clone(),
            path,
        };
        visual_cx.update(|window, cx| {
            workbench_area.update(cx, |area, cx| {
                area.open_document(source, None, false, window, cx)
            });
        });
        visual_cx.run_until_parked();

        // 1. 常规宽中栏：divider_x = 380 → 1px 竖线占 x=380，「终端」左缘落在 x=381
        title_bar.update(visual_cx, |bar, cx| {
            bar.set_workbench_divider_x(Some(380.0), cx);
        });
        visual_cx.run_until_parked();
        visual_cx.update(|window, _| window.refresh());
        visual_cx.run_until_parked();
        let left_380 = workbench_tab_bar
            .read_with(&*visual_cx, |bar, _| bar.test_terminal_tab_left())
            .expect("应量到终端页签左缘");
        assert!(
            (left_380 - 381.0).abs() <= 0.5,
            "divider_x=380 时终端页签左缘应为 381.0，实际 {left_380}"
        );

        // 2. 拖拽拉宽中栏：divider_x = 460 → 「终端」即时跟到 x=461
        title_bar.update(visual_cx, |bar, cx| {
            bar.set_workbench_divider_x(Some(460.0), cx);
        });
        visual_cx.run_until_parked();
        visual_cx.update(|window, _| window.refresh());
        visual_cx.run_until_parked();
        let left_460 = workbench_tab_bar
            .read_with(&*visual_cx, |bar, _| bar.test_terminal_tab_left())
            .expect("应量到终端页签左缘");
        assert!(
            (left_460 - 461.0).abs() <= 0.5,
            "divider_x=460 时终端页签左缘应为 461.0，实际 {left_460}"
        );

        // 3. 长项目名 + 较窄中栏：divider_x = 304（小于品牌 + 220px 满宽胶囊），胶囊应自动收缩，
        //    「终端」仍精确对齐到 x=305
        title_bar.update(visual_cx, |bar, cx| {
            bar.set_workbench_divider_x(Some(304.0), cx);
        });
        visual_cx.run_until_parked();
        visual_cx.update(|window, _| window.refresh());
        visual_cx.run_until_parked();
        let left_304 = workbench_tab_bar
            .read_with(&*visual_cx, |bar, _| bar.test_terminal_tab_left())
            .expect("应量到终端页签左缘");
        assert!(
            (left_304 - 305.0).abs() <= 0.5,
            "长项目名下 divider_x=304 时终端页签左缘应仍为 305.0，实际 {left_304}"
        );

        // 4. 中栏收起：divider_x = None → 胶囊恢复自然宽度，「终端」自然排在胶囊右侧
        title_bar.update(visual_cx, |bar, cx| {
            bar.set_workbench_divider_x(None, cx);
        });
        visual_cx.run_until_parked();
        visual_cx.update(|window, _| window.refresh());
        visual_cx.run_until_parked();
        let left_collapsed = workbench_tab_bar
            .read_with(&*visual_cx, |bar, _| bar.test_terminal_tab_left())
            .expect("应量到终端页签左缘");
        assert!(
            left_collapsed > left_304,
            "中栏收起后超长项目名胶囊应恢复自然宽（不再被 304 挤压）: collapsed={left_collapsed}, narrow={left_304}"
        );

        let _ = std::fs::remove_dir_all(&root_dir);
    }

    /// 方案 A 核心契约：GUI Agent Session 挂载为 WorkbenchArea 页签，不影响终端页生命周期，
    /// 打开时自动切到该页签、状态灯同步进 AppStore、关闭后回到终端页且从 manager 摘除。
    #[gpui::test]
    fn gui_agent_session_页签挂载与关闭回归(cx: &mut gpui::TestAppContext) {
        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);

        let root_dir = std::env::temp_dir().join(format!(
            "mini-term-agent-tab-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&root_dir);
        let root_str = root_dir.to_string_lossy().into_owned();

        let config = mt_config::AppConfig {
            projects: vec![mt_config::ProjectConfig::new("p1", "agent-proj", &root_str)],
            last_active_project_id: Some("p1".into()),
            ..Default::default()
        };
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));

        let terminal_area = cx.new(|cx| TerminalArea::new(store.clone(), cx));
        let workbench_area =
            cx.new(|cx| WorkbenchArea::new(store.clone(), terminal_area.clone(), cx));
        cx.update(|cx| install(workbench_area.clone(), cx));

        struct AgentShell(Entity<WorkbenchArea>);
        impl Render for AgentShell {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div().size_full().child(self.0.clone())
            }
        }
        let (_view, visual_cx) = cx.add_window_view(|_, _| AgentShell(workbench_area.clone()));
        visual_cx.run_until_parked();

        // 1. 初始无页签、停在终端页
        let (has_tabs_before, is_term_before) =
            workbench_area.read_with(&*visual_cx, |area, cx| {
                (area.has_active_tabs(cx), area.is_terminal_active(cx))
            });
        assert!(!has_tabs_before && is_term_before);

        // 2. 创建冷态 GUI Session（不启动真实 CLI 进程）并打开页签
        let created = store.read_with(&*visual_cx, |s, _| {
            s.agent_manager()
                .create_session(mt_service::agent_session::CreateSessionRequest {
                    project_id: "p1".into(),
                    driver: mt_app_core::agent_session::AgentDriverKind::ClaudeStream,
                    cwd: root_dir.clone(),
                    worktree_branch: None,
                    model: None,
                    permission_mode: mt_app_core::agent_session::PermissionMode::Manual,
                    warm_connect: false,
                    ephemeral: true,
                })
        });
        visual_cx.update(|window, cx| {
            store.update(cx, |s, _| s.sync_agent_summaries());
            open_agent_session_tab("p1", created.id.clone(), window, cx);
        });
        visual_cx.run_until_parked();

        let (has_tabs_after, is_term_after) =
            workbench_area.read_with(&*visual_cx, |area, cx| {
                (area.has_active_tabs(cx), area.is_terminal_active(cx))
            });
        assert!(has_tabs_after, "打开 GUI 会话后工作区应有页签");
        assert!(!is_term_after, "应激活新建的 GUI 会话页签");

        // 3. 关闭当前页签后应回到终端页，且 manager 中不再保留该已开页签
        visual_cx.update(|window, cx| {
            workbench_area.update(cx, |area, cx| area.close_active_tab(window, cx));
        });
        visual_cx.run_until_parked();

        let (has_tabs_closed, is_term_closed) =
            workbench_area.read_with(&*visual_cx, |area, cx| {
                (area.has_active_tabs(cx), area.is_terminal_active(cx))
            });
        assert!(!has_tabs_closed && is_term_closed, "关掉唯一 GUI 页签后应回到终端页");
        let remaining = store.read_with(&*visual_cx, |s, _| s.project_agent_sessions("p1"));
        assert!(remaining.is_empty(), "关闭页签应同步从 AgentSessionManager 摘除");

        let _ = std::fs::remove_dir_all(&root_dir);
    }
}
