//! 会话内逐字查找（R5#4，orca `viewport/find/`）。
//!
//! - 打开：Ctrl/Cmd+F（跟着全局「终端内查找」键位走：`TerminalSearch` action 在聊天根节点先接住，
//!   不会落到终端页的处理里白白吞掉）或右键「在聊天中查找」。
//! - 匹配：大小写不敏感 + Unicode 折叠（`transcript_nav::fold_for_search`），**按出现次数计数**。
//! - 高亮：用户气泡与助手正文是 Markdown `TextView`，查找打开期间这些正文改用视图自管的
//!   `TextViewState`，在渲染后的文字上挂区间高亮（其他匹配黄、当前匹配橙），不改排版；工具行 /
//!   通知等非 Markdown 行仍按整行淡底标出。
//! - 跳转：当前匹配所在行不在视口里先滚过去，再把那一行文字滚进视野；命中折叠的用户消息、
//!   收起的工具组 / 推理时自动展开。
//! - 关闭：Esc / ✕；焦点还给打开前的元素（不在了就回输入框）。查询词保留，下次打开全选。
//! - 整段历史（R5#30，orca `use-native-chat-host-find.ts`）：没画着的回合（库里还没加载的更早历史，
//!   或历史窗口开着时窗口之外的部分）由服务层在库里数（用户消息与最终回复），合成一条序列
//!   `[之前][画着的][之后]`；走到没画着的命中时开只读历史窗口（或回到实时）把它画出来再选中。
//!   库读不出来时状态写「Chat search incomplete」，只在画着的命中里走。

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Context, Entity, FocusHandle, Focusable as _, Hsla, InteractiveElement, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Subscription, Task, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_base::{RangeHighlight, RenderedText, TextViewState};
use gpui_component::Sizable as _;
use gpui_component::input::{Enter, Escape, Input};
use mt_app_core::agent_session::chat_layout::PANE_HEADER_HEIGHT_PX;
use mt_app_core::agent_session::{
    AgentThreadState, FindSlot, FindStatus, HistoryFindEntry, HistoryFindHit, HistoryHits,
    KeyedRow as _, TurnStatus, find_occurrences, find_slot, find_status, first_history_landing,
    fold_query, keep_find_index, landing_drawn_index, split_history_hits, step_find_index,
};
use mt_ui::tooltip::TooltipExt as _;

use crate::i18n::t;
use crate::ui;
use mt_ui::wave::WaveExt as _;

use super::AgentSessionView;
use super::icons::{ICON_CHEVRON_DOWN, ICON_CHEVRON_UP, ICON_CLOSE, icon};
use super::theme::{ChatTokens, ChatTypography};
use super::timeline::{RowSegment, TimelineRow, WorkLogEntry};

/// 查找条宽（`w-85`）。
const FIND_BAR_WIDTH_PX: f32 = 340.0;
/// 正文改动后重搜的合并窗口（流式期间别每个 delta 都扫一遍）。
const FIND_RESCAN_DELAY_MS: u64 = 60;
/// 整史查找：打字停 100ms 再问库，同一查询因回合落定重问等 300ms（orca `QUERY_DELAY_MS` /
/// `REFRESH_DELAY_MS`）。
const HOST_QUERY_DELAY_MS: u64 = 100;
const HOST_REFRESH_DELAY_MS: u64 = 300;

/// 服务层对一个查询的整史答案（orca `agentSession.find` 的结果）。
struct HostAnswer {
    needle: String,
    /// 答案对应的库内落定情况（见 [`settled_signature`]）：变了就重问。
    settled: (u64, u64),
    entries: Vec<HistoryFindEntry>,
    /// 读库失败：状态写「Chat search incomplete」，只在画着的命中里走。
    failed: bool,
}

/// 正在落向的整史命中：所在消息画出来后，按「这条消息里的第几处」选中。
#[derive(Clone, Debug)]
struct FindLanding {
    needle: String,
    hit: HistoryFindHit,
}

/// 重算前的当前项（重算后据此找回它的位置）。
enum CurrentTarget {
    Drawn(FindHit),
    Host(HistoryFindHit),
}

/// 库内落定情况的签名：最新回合序号与最后一个已结束回合的序号（新回合落定、回退截断都会变）。
fn settled_signature(state: &AgentThreadState) -> (u64, u64) {
    let last = state.turns.last().map_or(0, |t| t.seq);
    let settled = state
        .turns
        .iter()
        .rev()
        .find(|t| t.status != TurnStatus::InProgress)
        .map_or(0, |t| t.seq);
    (last, settled)
}

/// 行对应的消息 id（`{回合}-{条目}`，与库里一致）；不是消息的行为空。
fn row_message_id(row: &TimelineRow) -> Option<&str> {
    match row {
        TimelineRow::UserBubble { message_id, .. }
        | TimelineRow::AssistantMessage { message_id, .. } => Some(message_id.as_str()),
        _ => None,
    }
}

/// 一处命中落在哪。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum FindTarget {
    /// Markdown 正文（`seg` 是那段 `TextView` 的 id）里的第 `nth` 处。
    Prose { seg: SharedString, nth: usize },
    /// 非 Markdown 行（工具行、通知）里的第 `nth` 处；跳到它时要展开的折叠键。
    Row { nth: usize, expand: Vec<String> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FindHit {
    pub row_ix: usize,
    pub row_key: String,
    pub target: FindTarget,
    /// 所在消息（`{回合}-{条目}`）与它在这条消息里是第几处：与整史命中对位用。
    pub message_id: Option<String>,
    pub occurrence: usize,
}

/// 一段查找期间自管的正文：自己的 `TextViewState`（挂区间高亮用）与上次搜过的结果。
struct FindProse {
    state: Entity<TextViewState>,
    source: SharedString,
    /// 上次搜的渲染文字快照与查询；两者都没变就不重搜（设高亮会通知视图，别因此又搜一遍）。
    searched: Option<(RenderedText, String)>,
    ranges: Vec<Range<usize>>,
    /// 上次挂上去的高亮（查询、当前项在本段的序号、处数）：没变就不重设。
    applied: Option<(String, Option<usize>, usize)>,
    _observe: Subscription,
}

#[derive(Default)]
pub(super) struct FindState {
    /// 画着的命中（时间线里逐字搜出来的）。
    pub hits: Vec<FindHit>,
    /// 合并序列 `[之前][画着的][之后]` 里的当前项。没有整史命中时就是 `hits` 的下标。
    pub current: usize,
    prose: HashMap<SharedString, FindProse>,
    /// 打开前焦点在哪（关闭时还回去）。
    return_focus: Option<FocusHandle>,
    rescan_task: Option<Task<()>>,
    /// 整史查找：服务层答案、在问的那一次、切出来的前后两段、正在落向的命中。
    host: Option<HostAnswer>,
    host_asking: Option<(String, (u64, u64))>,
    host_task: Option<Task<()>>,
    pub before: HistoryHits,
    pub after: HistoryHits,
    landing: Option<FindLanding>,
    /// 查询刚变、画着的一处都没有：整史答案到了先落到之后的第一处（orca `firstOnly`）。
    awaiting_first: bool,
}

impl FindState {
    /// 合并序列的总处数。
    pub fn total(&self) -> usize {
        self.before.total() + self.hits.len() + self.after.total()
    }

    /// 当前项若是画着的命中，它在 `hits` 里的下标。
    pub fn current_drawn(&self) -> Option<usize> {
        match find_slot(
            self.current,
            self.before.total(),
            self.hits.len(),
            self.after.total(),
        )? {
            FindSlot::Drawn(ix) => Some(ix),
            _ => None,
        }
    }

    fn current_target(&self) -> Option<CurrentTarget> {
        match find_slot(
            self.current,
            self.before.total(),
            self.hits.len(),
            self.after.total(),
        )? {
            FindSlot::Before(ix) => self.before.hit(ix).map(CurrentTarget::Host),
            FindSlot::Drawn(ix) => self.hits.get(ix).cloned().map(CurrentTarget::Drawn),
            FindSlot::After(ix) => self.after.hit(ix).map(CurrentTarget::Host),
        }
    }

    /// 整段历史读不出来（状态写「Chat search incomplete」）。
    pub fn incomplete(&self, needle: &str) -> bool {
        self.host
            .as_ref()
            .is_some_and(|h| h.failed && h.needle == needle)
    }
    /// 测试：某段正文自管 state 上搜到的区间（渲染文字的字节区间）。
    #[cfg(test)]
    pub fn prose_ranges(&self, seg: &str) -> Option<Vec<Range<usize>>> {
        self.prose.get(seg).map(|p| p.ranges.clone())
    }

    /// 当前匹配所在行，以及它是不是整行标出（非 Markdown 行）。
    pub fn row_marks(&self) -> HashMap<usize, bool> {
        let mut marks = HashMap::new();
        let current_drawn = self.current_drawn();
        for (ix, hit) in self.hits.iter().enumerate() {
            if matches!(hit.target, FindTarget::Row { .. }) {
                let current = Some(ix) == current_drawn;
                marks
                    .entry(hit.row_ix)
                    .and_modify(|c: &mut bool| *c |= current)
                    .or_insert(current);
            }
        }
        marks
    }
}

/// 这一行里的 Markdown 正文段：(TextView id, 源 Markdown)。与 `message_rows` 里建 `TextView`
/// 用的 id 一致（用户气泡 `user-md-{key}`；助手正文整段用 `key`，切了图片 / Mermaid 段的用
/// `{key}-seg{i}`）。
pub(super) fn prose_segments(row: &TimelineRow) -> Vec<(SharedString, SharedString)> {
    match row {
        TimelineRow::UserBubble {
            key, text, content, ..
        } if !text.is_empty() => vec![(
            SharedString::from(format!("user-md-{key}")),
            content.clone(),
        )],
        TimelineRow::AssistantMessage {
            key,
            content,
            segments,
            ..
        } => match segments {
            Some(segments) => segments
                .iter()
                .enumerate()
                .filter_map(|(i, seg)| match seg {
                    RowSegment::Markdown(text) => {
                        Some((SharedString::from(format!("{key}-seg{i}")), text.clone()))
                    }
                    _ => None,
                })
                .collect(),
            None => vec![(SharedString::from(key.clone()), content.clone())],
        },
        _ => Vec::new(),
    }
}

/// 非 Markdown 行里可搜的文字，每段带上「命中这段时要展开的折叠键」。
fn row_plain_texts(row: &TimelineRow) -> Vec<(String, Vec<String>)> {
    match row {
        TimelineRow::WorkLog {
            key,
            summary_sentence,
            entries,
            ..
        } => {
            let mut out = vec![(summary_sentence.clone(), Vec::new())];
            for entry in entries {
                match entry {
                    WorkLogEntry::Thinking { id, text, .. } => {
                        out.push((text.clone(), vec![key.clone(), id.clone()]));
                    }
                    WorkLogEntry::Tool {
                        id,
                        label,
                        output_text,
                        ..
                    } => {
                        out.push((label.title.clone(), vec![key.clone()]));
                        out.push((output_text.clone(), vec![key.clone(), id.clone()]));
                    }
                    WorkLogEntry::EditDiff { diff, .. } => {
                        out.push((diff.file_path.clone(), vec![key.clone()]));
                    }
                    WorkLogEntry::TaskList { steps, .. } => {
                        for step in steps {
                            out.push((step.label.clone(), vec![key.clone()]));
                        }
                    }
                }
            }
            out
        }
        TimelineRow::SystemNotice {
            id, text, details, ..
        } => {
            let mut out = vec![(text.clone(), Vec::new())];
            if let Some(details) = details {
                out.push((details.clone(), vec![format!("notice-details:{id}")]));
            }
            out
        }
        _ => Vec::new(),
    }
}

/// 聊天区右上角那一列：会话内查找条（开着时）在上，SSH 交互悬浮框在下 —— 与终端 pane 右上角
/// 「查找条 → SSH 悬浮框」同一摆法（见 `crate::ssh_activity` 模块注释）。两样都没有时不画。
///
/// 浮层实体一旦存在就恒挂（关着时它自己画空 div）：它的 notify 要沿这条视图路径传到标题栏。
pub(super) fn top_right_column(
    find_bar: Option<gpui::Stateful<gpui::Div>>,
    ssh_activity: Option<Entity<crate::ssh_activity::SshActivityView>>,
    typo: ChatTypography,
) -> Option<gpui::Div> {
    if find_bar.is_none() && ssh_activity.is_none() {
        return None;
    }
    Some(
        div()
            .absolute()
            .top(px(PANE_HEADER_HEIGHT_PX) + typo.sp(2.0))
            .right(typo.sp(4.0))
            .flex()
            .flex_col()
            .items_end()
            .gap(px(6.0))
            .children(find_bar)
            .children(ssh_activity),
    )
}

impl AgentSessionView {
    /// 打开查找条（Ctrl/Cmd+F 或右键菜单）。已经开着就把焦点拉回输入框、保留当前匹配。
    pub(super) fn open_chat_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 子代理 sheet 盖着聊天时不开（查找搜的是主时间线，命中都在 sheet 底下）
        if self.subagent_sheet.is_open() {
            return;
        }
        let input_focus = self.find_input.read(cx).focus_handle(cx);
        if !self.find_bar_open {
            self.find.return_focus = window.focused(cx).filter(|f| *f != input_focus);
            self.find_bar_open = true;
            self.recompute_find_matches(true, cx);
        }
        self.find_input.update(cx, |inp, cx| {
            inp.focus_handle(cx).focus(window, cx);
            inp.select_all(window, cx);
        });
        cx.notify();
    }

    /// 关闭查找条：高亮撤掉、正文换回普通渲染；焦点还在查找条里时还给打开前的元素。
    pub(super) fn close_chat_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find_bar_open {
            return;
        }
        self.find_bar_open = false;
        self.find.hits.clear();
        self.find.current = 0;
        for prose in self.find.prose.values() {
            prose.state.update(cx, |s, cx| s.clear_range_highlights(cx));
        }
        self.find.prose.clear();
        self.find.rescan_task = None;
        // 整史答案留着（下次打开同一查询、库没变就不用再问），在问的与落点作废
        self.find.host_task = None;
        self.find.host_asking = None;
        self.find.landing = None;
        self.find.awaiting_first = false;
        self.find.before = HistoryHits::default();
        self.find.after = HistoryHits::default();
        let focus_in_bar = self.find_input.read(cx).focus_handle(cx).is_focused(window)
            || window.focused(cx).is_none();
        let back = self.find.return_focus.take();
        if focus_in_bar {
            match back {
                Some(handle) => handle.focus(window, cx),
                None => self.focus_composer(window, cx),
            }
        }
        cx.notify();
    }

    /// 正文改了 / 异步解析落地：合并一下再重搜（不跳）。
    fn schedule_find_rescan(&mut self, cx: &mut Context<Self>) {
        if !self.find_bar_open || self.find.rescan_task.is_some() {
            return;
        }
        self.find.rescan_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(FIND_RESCAN_DELAY_MS))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.find.rescan_task = None;
                this.recompute_find_matches(false, cx);
                cx.notify();
            });
        }));
    }

    /// 重算全部命中。`jump` = 查询刚变（或刚打开）：当前项从视口顶那一行起的第一处，并滚过去。
    pub(super) fn recompute_find_matches(&mut self, jump: bool, cx: &mut Context<Self>) {
        if !self.find_bar_open {
            return;
        }
        let query = self.find_input.read(cx).value().to_string();
        let Some(needle) = fold_query(&query) else {
            self.find.hits.clear();
            self.find.current = 0;
            self.find.before = HistoryHits::default();
            self.find.after = HistoryHits::default();
            self.find.landing = None;
            self.find.awaiting_first = false;
            self.find.host_task = None;
            self.find.host_asking = None;
            for prose in self.find.prose.values_mut() {
                prose.state.update(cx, |s, cx| s.clear_range_highlights(cx));
                prose.applied = None;
                prose.searched = None;
                prose.ranges.clear();
            }
            return;
        };
        let previous = if jump {
            None
        } else {
            self.find.current_target()
        };
        if jump {
            self.find.landing = None;
        }

        let rows = std::rc::Rc::clone(&self.cached_rows);
        let mut hits: Vec<FindHit> = Vec::new();
        let mut alive: Vec<SharedString> = Vec::new();
        for (row_ix, row) in rows.iter().enumerate() {
            let message_id = row_message_id(row).map(str::to_string);
            let mut occurrence = 0usize;
            let segments = prose_segments(row);
            if !segments.is_empty() {
                for (seg, source) in segments {
                    let count = self.search_prose(&seg, &source, &needle, cx);
                    alive.push(seg.clone());
                    for nth in 0..count {
                        hits.push(FindHit {
                            row_ix,
                            row_key: row.row_key().to_string(),
                            target: FindTarget::Prose {
                                seg: seg.clone(),
                                nth,
                            },
                            message_id: message_id.clone(),
                            occurrence,
                        });
                        occurrence += 1;
                    }
                }
                continue;
            }
            let mut nth = 0;
            for (text, expand) in row_plain_texts(row) {
                for _ in find_occurrences(&text, &needle) {
                    hits.push(FindHit {
                        row_ix,
                        row_key: row.row_key().to_string(),
                        target: FindTarget::Row {
                            nth,
                            expand: expand.clone(),
                        },
                        message_id: None,
                        occurrence: 0,
                    });
                    nth += 1;
                }
            }
        }
        self.find.prose.retain(|seg, prose| {
            let keep = alive.contains(seg);
            if !keep {
                prose.state.update(cx, |s, cx| s.clear_range_highlights(cx));
            }
            keep
        });

        // 整段历史：答案过期就（延后）再问；手上的答案对得上这个查询就按画着的范围切前后两段
        let state = self.snapshot(cx);
        if let Some(st) = state.as_ref() {
            self.ensure_host_find(&needle, st, cx);
        }
        let drawn_range = state.as_ref().and_then(|st| self.find_drawn_range(st));
        let (before, after) = match self.find.host.as_ref() {
            Some(h) if h.needle == needle && !h.failed && self.host_find_needed(state.as_ref()) => {
                split_history_hits(&h.entries, drawn_range)
            }
            _ => (HistoryHits::default(), HistoryHits::default()),
        };
        let (n_before, n_drawn) = (before.total(), hits.len());
        let drawn_messages: Vec<&str> = hits
            .iter()
            .map(|h| h.message_id.as_deref().unwrap_or(""))
            .collect();

        // 当前项：正在落向的命中画出来了就选它；否则原来那一处还在就留着（画着的按行 + 第几处认，
        // 整史的按消息 + 第几处认）；刚打开 / 改了查询从视口顶那一行起
        let mut reveal = jump && !hits.is_empty();
        let landed = self
            .find
            .landing
            .as_ref()
            .filter(|l| l.needle == needle)
            .and_then(|l| {
                landing_drawn_index(&drawn_messages, &l.hit.message_id, l.hit.occurrence)
            });
        let current = if let Some(ix) = landed {
            self.find.landing = None;
            reveal = true;
            n_before + ix
        } else {
            let top_row = self.scroller_state.read(cx).logical_scroll_top().item_ix;
            let keep_drawn = |prev_row: Option<usize>| {
                let keyed: Vec<(usize, ())> = hits.iter().map(|h| (h.row_ix, ())).collect();
                let prev = prev_row.map(|r| (r, ()));
                n_before + keep_find_index(&keyed, prev.as_ref(), if jump { top_row } else { 0 })
            };
            match previous {
                Some(CurrentTarget::Drawn(p)) => {
                    if let Some(ix) = hits
                        .iter()
                        .position(|h| h.row_key == p.row_key && h.target == p.target)
                    {
                        n_before + ix
                    } else if let Some(ix) = p
                        .message_id
                        .as_deref()
                        .and_then(|m| before.index_of(m, p.occurrence))
                    {
                        ix
                    } else if let Some(ix) = p
                        .message_id
                        .as_deref()
                        .and_then(|m| after.index_of(m, p.occurrence))
                    {
                        n_before + n_drawn + ix
                    } else if !hits.is_empty() {
                        keep_drawn(Some(p.row_ix))
                    } else {
                        0
                    }
                }
                Some(CurrentTarget::Host(h)) => {
                    if let Some(ix) =
                        landing_drawn_index(&drawn_messages, &h.message_id, h.occurrence)
                    {
                        n_before + ix
                    } else if let Some(ix) = before.index_of(&h.message_id, h.occurrence) {
                        ix
                    } else if let Some(ix) = after.index_of(&h.message_id, h.occurrence) {
                        n_before + n_drawn + ix
                    } else if !hits.is_empty() {
                        keep_drawn(None)
                    } else {
                        0
                    }
                }
                None if !hits.is_empty() => keep_drawn(None),
                None => 0,
            }
        };
        drop(drawn_messages);
        self.find.hits = hits;
        self.find.before = before;
        self.find.after = after;
        self.find.current = current.min(self.find.total().saturating_sub(1));
        // 查询刚改、画着的一处都没有、整史答案已在手：直接落到之后的第一处（否则等答案到了再落）
        let answered = self.find.host.as_ref().is_some_and(|h| h.needle == needle)
            && self.find.host_asking.is_none();
        if jump && self.find.awaiting_first && (answered || !self.find.hits.is_empty()) {
            self.find.awaiting_first = false;
            if let Some(place) = first_history_landing(
                self.find.before.total(),
                self.find.hits.len(),
                self.find.after.total(),
            ) {
                self.find.current = place;
                self.land_on_current_find(cx);
                return;
            }
        }
        self.apply_find_highlights(&needle, cx);
        if reveal && self.find.current_drawn().is_some() {
            self.reveal_current_find_hit(cx);
        }
    }

    /// 查询改了（输入框 Change）：从视口顶起重新找；画着的没有命中时整史答案到了先落到那里。
    pub(super) fn on_find_query_changed(&mut self, cx: &mut Context<Self>) {
        self.find.awaiting_first = true;
        self.recompute_find_matches(true, cx);
    }

    /// 画着的回合范围：历史窗口开着时是窗口；否则是实时尾部（第一个已加载的回合起到最新）。
    fn find_drawn_range(&self, live: &AgentThreadState) -> Option<(u64, u64)> {
        if self.history_window_shown() {
            return self.history_window_range();
        }
        live.turns.first().map(|t| (t.seq, u64::MAX))
    }

    /// 有没有没画着的历史要问库（实时尾部之前还有更早的回合，或开着历史窗口）。
    fn host_find_needed(&self, live: Option<&AgentThreadState>) -> bool {
        self.history_window_shown() || live.is_some_and(|st| st.has_older_turns)
    }

    /// 整史答案过期（查询变了、库里有新回合落定）就延后问一次服务层；同一次不重复问。
    fn ensure_host_find(&mut self, needle: &str, live: &AgentThreadState, cx: &mut Context<Self>) {
        if !self.host_find_needed(Some(live)) {
            self.find.host_task = None;
            self.find.host_asking = None;
            self.find.awaiting_first = false;
            return;
        }
        let settled = settled_signature(live);
        let fresh = self
            .find
            .host
            .as_ref()
            .is_some_and(|h| h.needle == needle && h.settled == settled);
        if fresh {
            return;
        }
        let key = (needle.to_string(), settled);
        if self.find.host_asking.as_ref() == Some(&key) {
            return;
        }
        let refresh = self.find.host.as_ref().is_some_and(|h| h.needle == needle);
        let delay = if refresh {
            HOST_REFRESH_DELAY_MS
        } else {
            HOST_QUERY_DELAY_MS
        };
        self.find.host_asking = Some(key);
        let mgr = Arc::clone(&self.manager);
        let sid = self.id.clone();
        let needle = needle.to_string();
        self.find.host_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(delay))
                .await;
            let ask = needle.clone();
            let res = cx
                .background_executor()
                .spawn(async move { mgr.find_history(&sid, &ask) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.find.host_task = None;
                this.find.host_asking = None;
                if !this.find_bar_open {
                    return;
                }
                let failed = res.is_err();
                if let Err(err) = &res {
                    tracing::warn!(error = %format!("{err:#}"), "整段历史查找失败");
                }
                this.find.host = Some(HostAnswer {
                    needle: needle.clone(),
                    settled,
                    entries: res.unwrap_or_default(),
                    failed,
                });
                let current_query = this.find_input.read(cx).value().to_string();
                if fold_query(&current_query).as_deref() != Some(needle.as_str()) {
                    return;
                }
                let land_first =
                    std::mem::take(&mut this.find.awaiting_first) && this.find.hits.is_empty();
                this.recompute_find_matches(false, cx);
                if land_first
                    && let Some(place) = first_history_landing(
                        this.find.before.total(),
                        this.find.hits.len(),
                        this.find.after.total(),
                    )
                {
                    this.find.current = place;
                    this.land_on_current_find(cx);
                }
                cx.notify();
            });
        }));
    }

    /// 把当前项带进视野：画着的直接滚过去；没画着的（整史命中）先把它画出来——所在回合在实时
    /// 尾部里就回到实时，否则开一个以它结尾的只读历史窗口；画出来后重算命中时选中它。
    fn land_on_current_find(&mut self, cx: &mut Context<Self>) {
        let hit = match find_slot(
            self.find.current,
            self.find.before.total(),
            self.find.hits.len(),
            self.find.after.total(),
        ) {
            Some(FindSlot::Drawn(_)) => {
                self.find.landing = None;
                let query = self.find_input.read(cx).value().to_string();
                if let Some(needle) = fold_query(&query) {
                    self.apply_find_highlights(&needle, cx);
                }
                self.reveal_current_find_hit(cx);
                return;
            }
            Some(FindSlot::Before(ix)) => self.find.before.hit(ix),
            Some(FindSlot::After(ix)) => self.find.after.hit(ix),
            None => None,
        };
        let Some(hit) = hit else {
            return;
        };
        let query = self.find_input.read(cx).value().to_string();
        let Some(needle) = fold_query(&query) else {
            return;
        };
        self.find.landing = Some(FindLanding {
            needle: needle.clone(),
            hit: hit.clone(),
        });
        // 画着的那一处不再是当前项：撤掉它的橙色
        self.apply_find_highlights(&needle, cx);
        self.note_reader_acted();
        let in_live = self
            .snapshot(cx)
            .is_some_and(|st| st.turns.iter().any(|t| t.seq == hit.turn_seq));
        if in_live {
            if self.history_window_shown() {
                self.return_to_live(cx);
            } else {
                self.recompute_find_matches(false, cx);
            }
        } else {
            self.open_history_window(
                hit.turn_seq,
                |this, cx| {
                    this.find.landing = None;
                    cx.notify();
                },
                cx,
            );
        }
    }

    /// 搜一段正文：确保有自管 state、文字跟上，渲染文字或查询变了才重搜。返回处数。
    fn search_prose(
        &mut self,
        seg: &SharedString,
        source: &SharedString,
        needle: &str,
        cx: &mut Context<Self>,
    ) -> usize {
        if !self.find.prose.contains_key(seg) {
            // 复用视图级共享 TextViewState：查找开关零重建、大段正文秒搜
            let (state, _) = self.markdown_cache.ensure(seg, source, cx);
            // 大段正文在后台解析：解析落地（渲染文字变了）时重搜；设高亮也会通知，那次不算
            let seg_key = seg.clone();
            let observe = cx.observe(&state, move |this, state, cx| {
                let changed = this
                    .find
                    .prose
                    .get(&seg_key)
                    .and_then(|p| p.searched.as_ref())
                    .is_none_or(|(snap, _)| *snap != state.read(cx).rendered_text());
                if changed {
                    this.schedule_find_rescan(cx);
                }
            });
            self.find.prose.insert(
                seg.clone(),
                FindProse {
                    state,
                    source: source.clone(),
                    searched: None,
                    ranges: Vec::new(),
                    applied: None,
                    _observe: observe,
                },
            );
        }
        let prose = self.find.prose.get_mut(seg).expect("刚插入");
        if prose.source != *source {
            prose.source = source.clone();
            let (state, _) = self.markdown_cache.ensure(seg, source, cx);
            prose.state = state;
        }
        let rendered = prose.state.read(cx).rendered_text();
        let fresh = prose
            .searched
            .as_ref()
            .is_some_and(|(snap, q)| *snap == rendered && q == needle);
        if !fresh {
            prose.ranges = find_occurrences(rendered.as_str(), needle);
            prose.searched = Some((rendered, needle.to_string()));
        }
        prose.ranges.len()
    }

    /// 把高亮挂到各段正文上（其他匹配黄 50%、当前匹配橙 60%）；和上次一样的段不重设。
    fn apply_find_highlights(&mut self, needle: &str, cx: &mut Context<Self>) {
        let (other, current_color) = self.find_colors(cx);
        let current = self
            .find
            .current_drawn()
            .and_then(|ix| self.find.hits.get(ix).cloned());
        for (seg, prose) in self.find.prose.iter_mut() {
            let current_nth = match &current {
                Some(FindHit {
                    target: FindTarget::Prose { seg: s, nth },
                    ..
                }) if s == seg => Some(*nth),
                _ => None,
            };
            let signature = (needle.to_string(), current_nth, prose.ranges.len());
            if prose.applied.as_ref() == Some(&signature) {
                continue;
            }
            let highlights: Vec<RangeHighlight> = prose
                .ranges
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    RangeHighlight::new(
                        r.clone(),
                        if Some(i) == current_nth {
                            current_color
                        } else {
                            other
                        },
                    )
                })
                .collect();
            prose.state.update(cx, |s, cx| {
                if s.set_range_highlights(highlights, cx).is_err() {
                    s.clear_range_highlights(cx);
                }
            });
            prose.applied = Some(signature);
        }
    }

    /// 查找高亮的两种底色（跟当前配色走）。
    fn find_colors(&self, cx: &Context<Self>) -> (Hsla, Hsla) {
        let store = self.store.read(cx);
        let tokens =
            ChatTokens::resolve_with(store.background_art().is_some(), store.chat_contrast());
        (tokens.search_match_bg, tokens.search_current_bg)
    }

    /// 上 / 下一处（首尾相接，整段历史的命中也在序列里：走到没画着的先把它画出来）。
    pub(super) fn step_find_match(&mut self, delta: isize, cx: &mut Context<Self>) {
        let total = self.find.total();
        if total == 0 {
            return;
        }
        self.find.awaiting_first = false;
        self.find.current = step_find_index(self.find.current, total, delta);
        self.land_on_current_find(cx);
        cx.notify();
    }

    /// 把当前匹配带进视野：先展开它所在的折叠内容，行不在视口里先滚过去，再把那一行文字滚进来。
    fn reveal_current_find_hit(&mut self, cx: &mut Context<Self>) {
        let Some(hit) = self
            .find
            .current_drawn()
            .and_then(|ix| self.find.hits.get(ix).cloned())
        else {
            return;
        };
        // 命中折叠的用户消息 / 收起的工具组与推理：先展开
        let mut expand: Vec<String> = match &hit.target {
            FindTarget::Row { expand, .. } => expand.clone(),
            FindTarget::Prose { .. } => Vec::new(),
        };
        if let Some(TimelineRow::UserBubble { id, .. }) = self.cached_rows.get(hit.row_ix) {
            expand.push(format!("user-full:{id}"));
        }
        let mut grew = false;
        for key in expand {
            grew |= self.expanded_items.insert(key);
        }
        if grew {
            let ix = hit.row_ix;
            self.scroller_state.update(cx, |sc, cx| {
                sc.remeasure_items(ix..ix + 1, cx);
            });
        }
        let visible = {
            let sc = self.scroller_state.read(cx);
            let list = sc.list_state();
            let viewport = list.viewport_bounds();
            list.bounds_for_item(hit.row_ix)
                .is_some_and(|b| b.bottom() > viewport.top() && b.top() < viewport.bottom())
        };
        if !visible {
            self.note_reader_acted();
            self.scroller_state.update(cx, |sc, cx| {
                sc.scroll_to_item(hit.row_ix, cx);
            });
        }
        if let FindTarget::Prose { seg, nth } = &hit.target
            && let Some(prose) = self.find.prose.get(seg)
            && let Some(range) = prose.ranges.get(*nth).cloned()
        {
            prose.state.update(cx, |s, cx| {
                let _ = s.reveal_range(range, cx);
            });
        }
    }

    /// 查找条（orca `NativeChatFindBar`）：顶栏下 8px、距右 16px、宽 340（最宽占满减 2rem），
    /// 无边框输入框 + 状态（n/m · No results）+ 竖线 + ↑↓ + 竖线 + ✕。
    ///
    /// 定位不在这里：由聊天根节点右上角那一列（[`top_right_column`]）摆，SSH 交互悬浮框排在它下方。
    pub(super) fn render_find_bar(
        &self,
        tokens: ChatTokens,
        typo: ChatTypography,
        panel_width: f32,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        if !self.find_bar_open {
            return None;
        }
        let query = self.find_input.read(cx).value().to_string();
        let total = self.find.total();
        // 整段历史读不出来：orca 状态写「Chat search incomplete」（只在画着的命中里走）
        let incomplete = fold_query(&query).is_some_and(|needle| self.find.incomplete(&needle));
        let status = match find_status(&query, total, self.find.current) {
            FindStatus::Empty => None,
            _ if incomplete => Some(t("agentSession", "findIncomplete").to_string()),
            FindStatus::NoResults => Some(t("agentSession", "findNoMatches").to_string()),
            FindStatus::Position { current, total } => Some(format!("{current}/{total}")),
        };
        let has_matches = total > 0;
        let width = FIND_BAR_WIDTH_PX.min((panel_width - 32.0).max(120.0));
        let separator = || {
            div()
                .flex_none()
                .mx(px(2.0))
                .h(px(16.0))
                .w(px(1.0))
                .bg(tokens.border_card)
        };
        let button = |id: &'static str, shape, tip: SharedString, enabled: bool| {
            div()
                .id(id)
                .flex_none()
                .size(px(24.0))
                .rounded(px(6.0))
                .flex()
                .items_center()
                .justify_center()
                .tip(tip)
                .child(icon(
                    shape,
                    14.0,
                    if enabled {
                        tokens.text_body
                    } else {
                        tokens.text_subtle
                    },
                ))
                .when(enabled, |btn| {
                    btn.cursor_pointer()
                        .hover(move |s| s.bg(tokens.hover_bg))
                        .wave_rounded(px(6.0))
                })
        };
        let input_focus = self.find_input.read(cx).focus_handle(cx);
        Some(
            div()
                .id("agent-chat-find-bar")
                .w(px(width))
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(8.0))
                .bg(ui::with_alpha(tokens.popover_bg, 0.95))
                .border_1()
                .border_color(tokens.border_card)
                .shadow_md()
                .occlude()
                .flex()
                .items_center()
                .gap(px(4.0))
                // 按在计数 / 空白处：焦点留在输入框里（orca `onMouseDown` 拉回输入框）
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    window.prevent_default();
                    input_focus.focus(window, cx);
                    cx.stop_propagation();
                })
                // 输入框里 Enter / Shift+Enter 跳下 / 上一处，Esc 关闭（单行输入框自己吞这几个 action，
                // 捕获阶段先拿）
                .capture_action(cx.listener(|this, action: &Enter, _window, cx| {
                    this.step_find_match(if action.shift { -1 } else { 1 }, cx);
                    cx.stop_propagation();
                }))
                .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                    this.close_chat_find_bar(window, cx);
                    cx.stop_propagation();
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.find_input).small().appearance(false)),
                )
                .when_some(status, |el, status| {
                    el.child(
                        div()
                            .flex_none()
                            .max_w(gpui::relative(0.55))
                            .px(px(4.0))
                            .truncate()
                            .text_size(typo.xs_size())
                            .text_color(tokens.text_muted)
                            .child(status),
                    )
                })
                .child(separator())
                .child(
                    button(
                        "agent-find-prev",
                        ICON_CHEVRON_UP,
                        t("agentSession", "findPrevTip").into(),
                        has_matches,
                    )
                    .when(has_matches, |btn| {
                        btn.on_click(cx.listener(|this, _, _window, cx| {
                            this.step_find_match(-1, cx);
                        }))
                    }),
                )
                .child(
                    button(
                        "agent-find-next",
                        ICON_CHEVRON_DOWN,
                        t("agentSession", "findNextTip").into(),
                        has_matches,
                    )
                    .when(has_matches, |btn| {
                        btn.on_click(cx.listener(|this, _, _window, cx| {
                            this.step_find_match(1, cx);
                        }))
                    }),
                )
                .child(separator())
                .child(
                    button(
                        "agent-find-close",
                        ICON_CLOSE,
                        t("agentSession", "findCloseTip").into(),
                        true,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_chat_find_bar(window, cx);
                    })),
                ),
        )
    }
}
