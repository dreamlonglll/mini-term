//! 消息导航 rail（R5#3，orca `NativeChatMessageRail` / `NativeChatRailMessagePanel`）。
//!
//! 右侧 10px、竖直居中、24px 宽的一列横刻度，每条用户消息一根（2px 高、间距 11px）。静止时
//! 8px / 前景 18%，当前项 10px / 30%；悬停、键盘焦点、预览或列表打开时整列展开（12px / 50%，
//! 当前项 20px / 100%），150ms 过渡。悬停刻度无延迟弹出 288px 预览卡（用户消息 2 行 + 回复 3 行），
//! 关闭延迟 100ms。刻度数按列表区高度的 70% 自适应（3–20），消息更多时均匀抽样并改成列表模式：
//! 悬停 200ms 打开消息列表面板（筛选框、计数、序号与时间），移开 150ms 关闭。键盘：↑↓ / Home /
//! End 在全部消息间移动，Enter / 空格跳转，Alt+↓ 打开列表。rail 覆盖整个会话：库里还没加载的
//! 更早消息（服务层大纲）也有刻度，点到它会一页页往前翻直到加载进来，期间刻度脉冲闪烁。
//!
//! 刻度上的滚轮不拦：rail 不遮挡下面的列表，滚轮直接落到时间线（orca 是手动转发）。

use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, HighlightStyle,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement, ScrollHandle,
    SharedString, StatefulInteractiveElement, Styled, StyledText, Task, Window, div,
    prelude::FluentBuilder as _, px, relative,
};
use gpui_component::Sizable as _;
use gpui_component::input::{Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveUp};
use mt_app_core::agent_session::{
    RAIL_LIST_CLOSE_MS, RAIL_LIST_OPEN_MS, RAIL_LIST_PAD_PX, RAIL_LIST_ROW_PX, RAIL_PANEL_RIGHT_PX,
    RAIL_PANEL_WIDTH_PX, RAIL_PREVIEW_CLOSE_MS, RAIL_PREVIEW_GAP_PX, RAIL_PREVIEW_WIDTH_PX,
    RAIL_RIGHT_PX, RAIL_TICK_PITCH_PX, RAIL_WIDTH_PX, RailLandingHold, RailOutlineEntry,
    active_rail_item, assistant_reply_prose, filter_rail_items, rail_key_step, rail_list_highlight,
    rail_panel_height_px, rail_preview_top_px, rail_row_display, rail_tick_capacity, rail_top_px,
    select_rail_ticks,
};

use crate::i18n::{t, tr};
use crate::ui;

use super::AgentSessionView;
use super::icons::{ICON_SEARCH, icon};
use super::theme::{ChatTokens, ChatTypography};
use super::timeline::TimelineRow;

/// 列表面板顶上筛选栏占的高（`m-2` 上边距 + 输入框）。
const FILTER_BAR_PX: f32 = 38.0;

/// rail 上的一条用户消息（已加载的来自时间线行，更早的来自服务层大纲）。
#[derive(Clone, Debug)]
pub(super) struct RailItem {
    pub message_id: String,
    /// 时间线行下标；还没加载的更早消息为 `None`。
    pub row_ix: Option<usize>,
    pub turn_seq: u64,
    pub text: String,
    pub has_images: bool,
    pub timestamp_ms: i64,
    /// 大纲条目自带的回复预览（已加载的从时间线行现算）。
    pub outline_reply: Option<String>,
}

impl RailItem {
    /// 刻度 / 列表上的文字：消息原文；只有图片写「Image attachment」，空消息写「Message」。
    fn label(&self) -> String {
        if !self.text.is_empty() {
            self.text.clone()
        } else if self.has_images {
            t("agentSession", "railImageMessage").to_string()
        } else {
            t("agentSession", "railEmptyMessage").to_string()
        }
    }
}

/// 列表面板的两种打开方式（orca `NativeChatRailListMode`）：悬停打开的不拿焦点、不收键；
/// 键盘打开（或点进筛选框）的是一个对话框，焦点在筛选框里。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RailListMode {
    Hover,
    Focus,
}

/// 点过的刻度：落地后在视口不动之前一直算当前项（被夹在底部的跳转落不到顶，按滚动位置会亮错）。
#[derive(Clone, Debug)]
struct RailClicked {
    id: String,
    /// 落地保持：停稳前视口还在挪也不放手，停稳后一动就作废。
    hold: RailLandingHold,
    at: std::time::Instant,
}

pub(super) struct RailState {
    pub focus: FocusHandle,
    pub filter: Entity<InputState>,
    /// 已加载窗口之前的消息大纲（`None` = 还没读）。
    outline: Option<Vec<RailOutlineEntry>>,
    outline_loading: bool,
    /// 鼠标在刻度栏上。
    hovered: bool,
    hovered_tick: Option<String>,
    /// 正在预览的消息（悬停刻度或键盘焦点）。
    preview: Option<String>,
    preview_hovered: bool,
    preview_close: Option<Task<()>>,
    /// 键盘焦点所在的消息（不一定画着刻度；画的时候必留）。
    focus_id: Option<String>,
    list: Option<RailListMode>,
    /// 键盘打开列表时焦点要还给的那根刻度。
    list_opener: Option<String>,
    list_open_task: Option<Task<()>>,
    list_close_task: Option<Task<()>>,
    /// Esc 关掉列表后，鼠标离开 rail 与面板之前悬停不再打开。
    list_latched: bool,
    /// 列表里用户移过 / 键盘选中的消息（items 下标）。
    list_chosen: Option<usize>,
    panel_hovered: bool,
    list_scroll: ScrollHandle,
    clicked: Option<RailClicked>,
    /// 上一帧算出的当前项（按键处理用，不再推进「点过的刻度」的落地判定）。
    last_active: Option<String>,
    /// 点了还没加载的消息：一页页往前翻，直到它进来再跳。
    pending_jump: Option<String>,
}

impl RailState {
    pub fn new(window: &mut Window, cx: &mut Context<AgentSessionView>) -> Self {
        let filter = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t("agentSession", "railFilterPlaceholder"))
        });
        Self {
            focus: cx.focus_handle().tab_stop(true),
            filter,
            outline: None,
            outline_loading: false,
            hovered: false,
            hovered_tick: None,
            preview: None,
            preview_hovered: false,
            preview_close: None,
            focus_id: None,
            list: None,
            list_opener: None,
            list_open_task: None,
            list_close_task: None,
            list_latched: false,
            list_chosen: None,
            panel_hovered: false,
            list_scroll: ScrollHandle::new(),
            clicked: None,
            last_active: None,
            pending_jump: None,
        }
    }

    /// 测试 / 调试：当前打开的列表方式。
    #[cfg(test)]
    pub fn list_mode(&self) -> Option<RailListMode> {
        self.list
    }

    #[cfg(test)]
    pub fn focus_id(&self) -> Option<&str> {
        self.focus_id.as_deref()
    }

    #[cfg(test)]
    pub fn preview_id(&self) -> Option<&str> {
        self.preview.as_deref()
    }

    #[cfg(test)]
    pub fn clicked_id(&self) -> Option<&str> {
        self.clicked.as_ref().map(|c| c.id.as_str())
    }
}

impl AgentSessionView {
    /// 订阅筛选框：改字回到默认高亮；点进去把悬停打开的列表升成对话框；失焦关掉对话框。
    pub(super) fn subscribe_rail_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let filter = self.rail.filter.clone();
        let sub = cx.subscribe_in(
            &filter,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.rail.list_chosen = None;
                    cx.notify();
                }
                InputEvent::Focus => {
                    if this.rail.list == Some(RailListMode::Hover) {
                        this.rail.list = Some(RailListMode::Focus);
                        this.rail.list_opener = this.rail_resting_tick();
                        this.rail.list_open_task = None;
                        this.rail.list_close_task = None;
                        cx.notify();
                    }
                }
                InputEvent::Blur => {
                    if this.rail.list == Some(RailListMode::Focus)
                        && !this.rail.focus.is_focused(window)
                    {
                        this.close_rail_list(false, cx);
                    }
                }
                InputEvent::PressEnter { .. } => {}
            },
        );
        self._subs.push(sub);
    }

    /// rail 上的全部消息：库里更早的（大纲，去掉已加载的）在前，已加载的用户消息在后。
    /// 没发出去的消息（投递失败）不算（orca 排除撤回的发送）。
    pub(super) fn rail_items(&self) -> Vec<RailItem> {
        let loaded: Vec<RailItem> = self
            .cached_rows
            .iter()
            .enumerate()
            .filter_map(|(ix, row)| match row {
                TimelineRow::UserBubble {
                    message_id,
                    turn_seq,
                    text,
                    attachments,
                    timestamp_ms,
                    send_failed: None,
                    ..
                } => Some(RailItem {
                    message_id: message_id.clone(),
                    row_ix: Some(ix),
                    turn_seq: *turn_seq,
                    text: mt_app_core::agent_session::rail_message_preview(text),
                    has_images: attachments.iter().any(|a| {
                        matches!(
                            a,
                            mt_app_core::agent_session::MessageAttachment::LocalImage { .. }
                        )
                    }),
                    timestamp_ms: *timestamp_ms,
                    outline_reply: None,
                }),
                _ => None,
            })
            .collect();
        // R5#30：历史窗口开着时，画着的是窗口；大纲里窗口前后的消息与实时尾部的消息照样列出
        // （点了先回到实时再跳，orca `selectRailItem` → `returnToLive`）
        if let Some(window) = self.history_window.as_ref() {
            let mut items: Vec<RailItem> = self
                .rail
                .outline
                .iter()
                .flatten()
                .filter(|e| !loaded.iter().any(|l| l.message_id == e.message_id))
                .map(|e| RailItem {
                    message_id: e.message_id.clone(),
                    row_ix: None,
                    turn_seq: e.turn_seq,
                    text: e.text.clone(),
                    has_images: e.has_images,
                    timestamp_ms: e.timestamp_ms,
                    outline_reply: Some(e.reply.clone()),
                })
                .collect();
            items.extend(loaded);
            items.extend(window.live_rail.iter().cloned());
            items.sort_by_key(|i| i.turn_seq);
            return items;
        }
        let Some(outline) = self.rail.outline.as_ref().filter(|o| !o.is_empty()) else {
            return loaded;
        };
        let first_loaded_seq = loaded.first().map(|i| i.turn_seq).unwrap_or(u64::MAX);
        let mut items: Vec<RailItem> = outline
            .iter()
            .filter(|e| e.turn_seq < first_loaded_seq)
            .filter(|e| !loaded.iter().any(|l| l.message_id == e.message_id))
            .map(|e| RailItem {
                message_id: e.message_id.clone(),
                row_ix: None,
                turn_seq: e.turn_seq,
                text: e.text.clone(),
                has_images: e.has_images,
                timestamp_ms: e.timestamp_ms,
                outline_reply: Some(e.reply.clone()),
            })
            .collect();
        items.extend(loaded);
        items
    }

    /// 被预览那条消息所在回合的回复预览（最后一条主线助手正文）。
    fn rail_reply_preview(&self, item: &RailItem) -> String {
        if let Some(reply) = &item.outline_reply {
            return reply.clone();
        }
        let prefix = format!("{}-", item.turn_seq);
        self.cached_rows
            .iter()
            .rev()
            .find_map(|row| match row {
                TimelineRow::AssistantMessage {
                    message_id,
                    raw_markdown,
                    ..
                } if message_id.starts_with(&prefix) => {
                    let prose = assistant_reply_prose(raw_markdown);
                    (!prose.is_empty()).then_some(prose)
                }
                _ => None,
            })
            .unwrap_or_default()
    }

    /// 有更早历史时在后台读一次大纲（之后翻进来的消息按 id 去重，不用重读）。
    pub(super) fn ensure_rail_outline(&mut self, has_older_turns: bool, cx: &mut Context<Self>) {
        if !has_older_turns || self.rail.outline.is_some() || self.rail.outline_loading {
            return;
        }
        self.rail.outline_loading = true;
        let mgr = std::sync::Arc::clone(&self.manager);
        let sid = self.id.clone();
        let bg = cx
            .background_executor()
            .spawn(async move { mgr.rail_outline(&sid) });
        cx.spawn(async move |this, cx| {
            let res = bg.await;
            let _ = this.update(cx, |this, cx| {
                this.rail.outline_loading = false;
                this.rail.outline = Some(res.unwrap_or_default());
                cx.notify();
            });
        })
        .detach();
    }

    /// 当前读到哪条（items 下标）。点过的刻度落地后、视口没动之前一直算它。
    fn rail_active_index(&mut self, items: &[RailItem], cx: &App) -> Option<usize> {
        let sc = self.scroller_state.read(cx);
        let top = sc.logical_scroll_top();
        let top_key = (top.item_ix, top.offset_in_item.as_f32());
        let at_bottom = sc.is_following_tail() || sc.distance_from_bottom() <= 4.0;
        if let Some(clicked) = self.rail.clicked.as_mut() {
            let pos = items.iter().position(|i| i.message_id == clicked.id);
            let now_ms = u64::try_from(clicked.at.elapsed().as_millis()).unwrap_or(u64::MAX);
            if clicked.hold.observe(top_key, now_ms) && pos.is_some() {
                return pos;
            }
            self.rail.clicked = None;
        }
        let first_loaded = items.iter().position(|i| i.row_ix.is_some())?;
        let user_rows: Vec<usize> = items.iter().filter_map(|i| i.row_ix).collect();
        let last_row = self.cached_rows.len().saturating_sub(1);
        active_rail_item(&user_rows, top.item_ix, last_row, at_bottom).map(|i| i + first_loaded)
    }

    /// rail 的 Tab 落点：键盘焦点项，否则当前项（orca `restingTabId`）。
    fn rail_resting_tick(&self) -> Option<String> {
        self.rail
            .focus_id
            .clone()
            .or_else(|| self.rail.last_active.clone())
    }

    /// 上一帧的当前项在 items 里的下标。
    fn rail_last_active_index(&self, items: &[RailItem]) -> Option<usize> {
        let id = self.rail.last_active.as_deref()?;
        items.iter().position(|i| i.message_id == id)
    }

    /// 跳到一条消息：已加载的滚到视口顶；还没加载的一页页往前翻直到它进来。
    pub(super) fn rail_select(&mut self, message_id: &str, cx: &mut Context<Self>) {
        self.rail.preview = None;
        self.rail.preview_close = None;
        self.note_reader_acted();
        let row_ix = self.cached_rows.iter().position(
            |r| matches!(r, TimelineRow::UserBubble { message_id: m, .. } if m == message_id),
        );
        if let Some(ix) = row_ix {
            self.rail.pending_jump = None;
            self.rail.clicked = Some(RailClicked {
                id: message_id.to_string(),
                hold: RailLandingHold::default(),
                at: std::time::Instant::now(),
            });
            self.scroller_state.update(cx, |sc, cx| {
                sc.scroll_to_item(ix, cx);
            });
            cx.notify();
            return;
        }
        // 历史窗口开着、点的是窗口外的消息：先回到实时，再按实时尾部跳（已加载就滚过去，否则往前翻）
        if self.history_window_shown() {
            self.return_to_live(cx);
            self.rail_select(message_id, cx);
            return;
        }
        self.rail.pending_jump = Some(message_id.to_string());
        self.trigger_load_older_turns(cx);
        cx.notify();
    }

    /// 更早一页到了：等着的跳转目标进来了就跳，否则接着翻；翻到头还没有（被回退掉了）就作罢。
    pub(super) fn continue_rail_jump(&mut self, has_older_turns: bool, cx: &mut Context<Self>) {
        let Some(id) = self.rail.pending_jump.clone() else {
            return;
        };
        let loaded = self
            .cached_rows
            .iter()
            .any(|r| matches!(r, TimelineRow::UserBubble { message_id: m, .. } if *m == id));
        if loaded {
            self.rail_select(&id, cx);
        } else if has_older_turns && self.older_load_error.is_none() {
            self.trigger_load_older_turns(cx);
        } else {
            self.rail.pending_jump = None;
            cx.notify();
        }
    }

    /// 加载失败：等着的跳转作罢（刻度不再闪）。
    pub(super) fn cancel_rail_jump(&mut self) {
        self.rail.pending_jump = None;
    }

    fn on_rail_hover(&mut self, hovered: bool, list_mode: bool, cx: &mut Context<Self>) {
        self.rail.hovered = hovered;
        if hovered {
            self.rail.list_close_task = None;
            if list_mode
                && self.rail.list.is_none()
                && !self.rail.list_latched
                && self.rail.list_open_task.is_none()
            {
                self.rail.list_open_task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(RAIL_LIST_OPEN_MS))
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        this.rail.list_open_task = None;
                        if this.rail.hovered && this.rail.list.is_none() {
                            this.rail.list = Some(RailListMode::Hover);
                            this.rail.list_chosen = None;
                            cx.notify();
                        }
                    });
                }));
            }
        } else {
            self.rail.list_open_task = None;
            self.schedule_rail_list_close(cx);
            if !self.rail.panel_hovered {
                self.rail.list_latched = false;
            }
        }
        cx.notify();
    }

    fn schedule_rail_list_close(&mut self, cx: &mut Context<Self>) {
        if self.rail.list != Some(RailListMode::Hover) || self.rail.list_close_task.is_some() {
            return;
        }
        self.rail.list_close_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(RAIL_LIST_CLOSE_MS))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.rail.list_close_task = None;
                if this.rail.list == Some(RailListMode::Hover)
                    && !this.rail.hovered
                    && !this.rail.panel_hovered
                {
                    this.rail.list = None;
                    cx.notify();
                }
            });
        }));
    }

    fn on_rail_panel_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.rail.panel_hovered = hovered;
        if hovered {
            self.rail.list_close_task = None;
        } else {
            self.schedule_rail_list_close(cx);
            if !self.rail.hovered {
                self.rail.list_latched = false;
            }
        }
    }

    fn on_rail_tick_hover(
        &mut self,
        id: &str,
        hovered: bool,
        list_mode: bool,
        cx: &mut Context<Self>,
    ) {
        if hovered {
            self.rail.hovered_tick = Some(id.to_string());
            if !list_mode {
                self.rail.preview_close = None;
                if self.rail.preview.as_deref() != Some(id) {
                    self.rail.preview = Some(id.to_string());
                    cx.notify();
                }
            }
        } else if self.rail.hovered_tick.as_deref() == Some(id) {
            self.rail.hovered_tick = None;
            self.schedule_rail_preview_close(cx);
        }
    }

    fn on_rail_preview_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.rail.preview_hovered = hovered;
        if hovered {
            self.rail.preview_close = None;
        } else {
            self.schedule_rail_preview_close(cx);
        }
    }

    /// 预览卡关闭延迟 100ms：期间移到别的刻度或卡上就不关。
    fn schedule_rail_preview_close(&mut self, cx: &mut Context<Self>) {
        self.rail.preview_close = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(RAIL_PREVIEW_CLOSE_MS))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.rail.preview_close = None;
                if this.rail.hovered_tick.is_none() && !this.rail.preview_hovered {
                    // 键盘焦点项的预览留着（焦点离开时一并收掉）
                    let keep = this
                        .rail
                        .focus_id
                        .clone()
                        .filter(|_| this.rail.hovered_tick.is_none());
                    if this.rail.preview != keep {
                        this.rail.preview = keep;
                        cx.notify();
                    }
                }
            });
        }));
    }

    /// 打开列表（键盘：对话框，焦点进筛选框）。
    fn open_rail_list_from_keyboard(
        &mut self,
        opener: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rail.list_open_task = None;
        self.rail.list_close_task = None;
        self.rail.list = Some(RailListMode::Focus);
        self.rail.list_opener = opener;
        self.rail.list_chosen = None;
        self.rail.preview = None;
        self.rail.filter.update(cx, |inp, cx| {
            inp.focus_handle(cx).focus(window, cx);
            inp.select_all(window, cx);
        });
        cx.notify();
    }

    /// 关掉列表；`latch` = Esc 关的，鼠标离开之前悬停不再打开。
    fn close_rail_list(&mut self, latch: bool, cx: &mut Context<Self>) {
        self.rail.list = None;
        self.rail.list_open_task = None;
        self.rail.list_close_task = None;
        self.rail.list_opener = None;
        if latch {
            self.rail.list_latched = true;
        }
        cx.notify();
    }

    /// 列表里选中一条：关列表，焦点从刻度打开的就还给刻度，再跳过去。
    fn pick_rail_list_item(
        &mut self,
        message_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_focus = self.rail.list == Some(RailListMode::Focus);
        let opener = self.rail.list_opener.clone();
        self.close_rail_list(false, cx);
        if was_focus {
            self.rail.focus_id = opener;
            self.rail.focus.focus(window, cx);
        }
        self.rail_select(&message_id, cx);
    }

    /// 列表里 ↑↓ 移动高亮。
    fn move_rail_list_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        let items = self.rail_items();
        let query = self.rail.filter.read(cx).value().to_string();
        let labels: Vec<String> = items.iter().map(|i| i.text.clone()).collect();
        let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let hits = filter_rail_items(&label_refs, &query);
        let active = self.rail_last_active_index(&items);
        let Some(current) = rail_list_highlight(&hits, self.rail.list_chosen, active, &query)
        else {
            return;
        };
        let next = (current as isize + delta).clamp(0, hits.len() as isize - 1) as usize;
        self.rail.list_chosen = Some(hits[next].index);
        self.rail.list_scroll.scroll_to_item(next);
        cx.notify();
    }

    fn confirm_rail_list_highlight(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.rail_items();
        let query = self.rail.filter.read(cx).value().to_string();
        let labels: Vec<String> = items.iter().map(|i| i.text.clone()).collect();
        let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let hits = filter_rail_items(&label_refs, &query);
        let active = self.rail_last_active_index(&items);
        if let Some(pos) = rail_list_highlight(&hits, self.rail.list_chosen, active, &query)
            && let Some(item) = items.get(hits[pos].index)
        {
            self.pick_rail_list_item(item.message_id.clone(), window, cx);
        }
    }

    /// 列表里的 Esc：有查询先清查询，否则关列表并把焦点还给刻度。
    fn rail_list_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.rail.filter.read(cx).value().is_empty() {
            self.rail
                .filter
                .update(cx, |inp, cx| inp.set_value("", window, cx));
            self.rail.list_chosen = None;
            cx.notify();
            return;
        }
        let opener = self.rail.list_opener.clone();
        self.close_rail_list(true, cx);
        self.rail.focus_id = opener;
        self.rail.focus.focus(window, cx);
    }

    /// rail 自己的按键（焦点在刻度栏上）：↑↓ / Home / End 在全部消息间移动并预览，Enter / 空格
    /// 跳转，Alt+↓ 打开列表，Esc 收掉预览。
    fn handle_rail_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let m = ks.modifiers;
        let items = self.rail_items();
        if items.is_empty() {
            return;
        }
        let max_ticks = rail_tick_capacity(self.rail_list_height());
        let list_mode = items.len() > max_ticks;
        if m.alt && !m.control && !m.platform && !m.shift && ks.key == "down" {
            if list_mode {
                let opener = self.rail_resting_tick();
                self.open_rail_list_from_keyboard(opener, window, cx);
            }
            cx.stop_propagation();
            return;
        }
        if m.control || m.alt || m.platform || m.function {
            return;
        }
        let tab_id = self.rail_resting_tick();
        let index = tab_id
            .as_deref()
            .and_then(|id| items.iter().position(|i| i.message_id == id));
        if let Some(next) = rail_key_step(ks.key.as_str(), index, items.len()) {
            let id = items[next].message_id.clone();
            self.rail.focus_id = Some(id.clone());
            if !list_mode {
                self.rail.preview = Some(id);
                self.rail.preview_close = None;
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        match ks.key.as_str() {
            "enter" | "space" => {
                if let Some(id) = tab_id {
                    self.rail_select(&id, cx);
                }
                cx.stop_propagation();
            }
            "escape" if self.rail.preview.is_some() => {
                self.rail.preview = None;
                cx.stop_propagation();
                cx.notify();
            }
            _ => {}
        }
    }

    /// 列表区高（上一帧量到的时间线区高度）。
    fn rail_list_height(&self) -> f32 {
        let p = self.dock_probe.get();
        if p.dock_top > p.pane_top {
            p.dock_top - p.pane_top
        } else {
            p.pane_height
        }
    }

    /// 画 rail（含预览卡与列表面板），挂在时间线区的叠加层里；不该显示时返回 `None`。
    pub(super) fn render_message_rail(
        &mut self,
        visible: bool,
        root_eid: &gpui::ElementId,
        tokens: ChatTokens,
        typo: ChatTypography,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let items = self.rail_items();
        let rail_focused = self.rail.focus.is_focused(window);
        // 焦点离开刻度栏：键盘焦点项作废（orca `onBlur → onFocusItem(null)`）
        if !rail_focused && self.rail.focus_id.is_some() {
            if self.rail.preview == self.rail.focus_id && self.rail.hovered_tick.is_none() {
                self.rail.preview = None;
            }
            self.rail.focus_id = None;
        }
        if !visible || items.is_empty() {
            if self.rail.list.is_some() {
                self.rail.list = None;
            }
            return None;
        }
        let list_h = self.rail_list_height();
        let max_ticks = rail_tick_capacity(list_h);
        let list_mode = items.len() > max_ticks;
        if !list_mode && self.rail.list.is_some() {
            self.rail.list = None;
        }
        if list_mode && self.rail.preview.is_some() {
            self.rail.preview = None;
        }
        let pos_of =
            |id: Option<&str>| id.and_then(|id| items.iter().position(|i| i.message_id == id));
        let active = self.rail_active_index(&items, cx);
        self.rail.last_active = active.map(|ix| items[ix].message_id.clone());
        let focus_ix = pos_of(self.rail.focus_id.as_deref());
        let preview_ix = pos_of(self.rail.preview.as_deref());
        let pending_ix = pos_of(self.rail.pending_jump.as_deref());
        let opener_ix = pos_of(self.rail.list_opener.as_deref());
        let ticks = select_rail_ticks(
            items.len(),
            &[active, opener_ix, focus_ix, pending_ix, preview_ix],
            max_ticks,
        );
        let lit_ix = preview_ix.or(active);
        let tab_ix = focus_ix
            .or(active)
            .filter(|ix| ticks.contains(ix))
            .or(ticks.first().copied());

        // 展开：悬停、键盘焦点、预览或列表打开（150ms 过渡）
        let expanded_target = self.rail.hovered
            || rail_focused
            || self.rail.preview.is_some()
            || self.rail.list.is_some();
        let expand = gpui_base::motion::transition(
            (root_eid.clone(), "rail-expand"),
            if expanded_target { 1.0_f32 } else { 0.0 },
            gpui_base::motion::Transition::new(Duration::from_millis(150)),
            window,
            cx,
        );
        let lerp = |a: f32, b: f32| a + (b - a) * expand;
        let fg = tokens.text_strong;

        let rail_top = rail_top_px(list_h, ticks.len());
        let tick_els: Vec<AnyElement> = ticks
            .iter()
            .enumerate()
            .map(|(pos, &ix)| {
                let item = &items[ix];
                let lit = Some(ix) == lit_ix;
                let pending = Some(ix) == pending_ix;
                let (width, alpha) = if lit {
                    (
                        lerp(10.0, 20.0),
                        if pending { 0.5 } else { lerp(0.30, 1.0) },
                    )
                } else {
                    (lerp(8.0, 12.0), if pending { 0.5 } else { lerp(0.18, 0.5) })
                };
                let id = item.message_id.clone();
                let hover_id = id.clone();
                let mark = div()
                    .h(px(2.0))
                    .w(px(width))
                    .rounded_full()
                    .bg(ui::with_alpha(fg, alpha));
                let mark: AnyElement = if pending {
                    use gpui::{Animation, AnimationExt as _};
                    mark.with_animation(
                        SharedString::from(format!("rail-pulse-{id}")),
                        Animation::new(Duration::from_millis(1000))
                            .repeat()
                            .with_easing(gpui::pulsating_between(0.35, 1.0)),
                        |el, delta| el.opacity(delta),
                    )
                    .into_any_element()
                } else {
                    mark.into_any_element()
                };
                div()
                    .id(SharedString::from(format!("agent-rail-tick-{pos}")))
                    .w_full()
                    .h(px(RAIL_TICK_PITCH_PX))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(3.0))
                    .cursor_pointer()
                    .when(rail_focused && Some(ix) == tab_ix, |el| {
                        el.border_1().border_color(tokens.focus_ring)
                    })
                    .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                        this.on_rail_tick_hover(&hover_id, *hovered, list_mode, cx);
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.rail.focus.focus(window, cx);
                        this.rail_select(&id, cx);
                    }))
                    .child(mark)
                    .into_any_element()
            })
            .collect();

        let rail = div()
            .id("agent-message-rail")
            .absolute()
            .top(px(rail_top))
            .right(px(RAIL_RIGHT_PX))
            .w(px(RAIL_WIDTH_PX))
            .flex()
            .flex_col()
            .track_focus(&self.rail.focus)
            .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                this.on_rail_hover(*hovered, list_mode, cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_rail_key_down(event, window, cx);
            }))
            .children(tick_els);

        // 预览卡（列表模式不出）：首行对齐所指刻度，夹在列表区内
        let preview_card = preview_ix
            .filter(|_| !list_mode)
            .and_then(|ix| ticks.iter().position(|t| *t == ix).map(|pos| (ix, pos)))
            .map(|(ix, pos)| {
                let item = &items[ix];
                let reply = self.rail_reply_preview(item);
                let line = 12.0 * 1.375;
                let est_h = 32.0
                    + 2.0 * line
                    + if reply.is_empty() {
                        0.0
                    } else {
                        4.0 + 3.0 * line
                    };
                let top = rail_preview_top_px(list_h, ticks.len(), pos, est_h);
                div()
                    .id("agent-rail-preview")
                    .absolute()
                    .top(px(top))
                    .right(px(RAIL_RIGHT_PX + RAIL_WIDTH_PX + RAIL_PREVIEW_GAP_PX))
                    .w(px(RAIL_PREVIEW_WIDTH_PX))
                    .p(px(16.0))
                    .rounded(px(8.0))
                    .bg(tokens.popover_bg)
                    .border_1()
                    .border_color(tokens.border_card)
                    .shadow_md()
                    .occlude()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .text_size(px(12.0))
                    .line_height(relative(1.375))
                    .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                        this.on_rail_preview_hover(*hovered, cx);
                    }))
                    .child(
                        div()
                            .text_color(tokens.text_strong)
                            .line_clamp(2)
                            .child(item.label()),
                    )
                    .when(!reply.is_empty(), |el| {
                        el.child(
                            div()
                                .text_color(tokens.text_muted)
                                .line_clamp(3)
                                .child(reply),
                        )
                    })
                    .into_any_element()
            });

        let panel = (list_mode && self.rail.list.is_some())
            .then(|| self.render_rail_panel(&items, active, list_h, tokens, typo, cx));

        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .child(rail)
                .children(preview_card)
                .children(panel)
                .into_any_element(),
        )
    }

    /// 长会话的消息列表面板（orca `NativeChatRailMessagePanel`）。
    fn render_rail_panel(
        &mut self,
        items: &[RailItem],
        active: Option<usize>,
        list_h: f32,
        tokens: ChatTokens,
        typo: ChatTypography,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focused_mode = self.rail.list == Some(RailListMode::Focus);
        let query = self.rail.filter.read(cx).value().to_string();
        let labels: Vec<String> = items.iter().map(|i| i.text.clone()).collect();
        let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let hits = filter_rail_items(&label_refs, &query);
        let highlight = rail_list_highlight(&hits, self.rail.list_chosen, active, &query);
        let panel_h = rail_panel_height_px(list_h, items.len(), FILTER_BAR_PX);
        let panel_top = ((list_h - panel_h) / 2.0).max(0.0);
        let count_text = (!query.trim().is_empty()).then(|| {
            tr!(
                "agentSession",
                "railMatchCount",
                count = hits.len(),
                total = items.len()
            )
        });

        let rows: Vec<AnyElement> = hits
            .iter()
            .enumerate()
            .map(|(pos, hit)| {
                let item = &items[hit.index];
                let current = Some(hit.index) == active;
                let selected = focused_mode && Some(pos) == highlight;
                let (text, mark) = rail_row_display(&item.label(), hit.mark.clone());
                let label: AnyElement = match mark {
                    Some(range) => StyledText::new(text)
                        .with_highlights([(
                            range,
                            HighlightStyle {
                                color: Some(tokens.theme_accent),
                                font_weight: Some(gpui::FontWeight::SEMIBOLD),
                                ..Default::default()
                            },
                        )])
                        .into_any_element(),
                    None => text.into_any_element(),
                };
                let time = super::message_rows::message_time_text(item.timestamp_ms)
                    .map(|(short, _)| short)
                    .unwrap_or_default();
                let id = item.message_id.clone();
                let index = hit.index;
                div()
                    .id(SharedString::from(format!("agent-rail-row-{pos}")))
                    .relative()
                    .h(px(RAIL_LIST_ROW_PX))
                    .w_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .text_size(px(12.0))
                    .cursor_pointer()
                    .text_color(if current {
                        tokens.text_strong
                    } else {
                        tokens.text_muted
                    })
                    .when(selected, |el| el.bg(tokens.hover_bg))
                    .hover(move |s| s.bg(tokens.hover_bg).text_color(tokens.text_strong))
                    .when(current, |el| {
                        el.child(
                            div()
                                .absolute()
                                .left(px(2.0))
                                .top(px((RAIL_LIST_ROW_PX - 14.0) / 2.0))
                                .w(px(3.0))
                                .h(px(14.0))
                                .rounded_full()
                                .bg(tokens.theme_accent),
                        )
                    })
                    .on_mouse_move(cx.listener(move |this, _, _window, cx| {
                        if this.rail.list == Some(RailListMode::Focus)
                            && this.rail.list_chosen != Some(index)
                        {
                            this.rail.list_chosen = Some(index);
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.pick_rail_list_item(id.clone(), window, cx);
                    }))
                    .child(
                        div()
                            .flex_none()
                            .min_w(px(24.0))
                            .text_right()
                            .opacity(0.7)
                            .child((hit.index + 1).to_string()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(current, |el| el.font_weight(gpui::FontWeight::SEMIBOLD))
                            .child(label),
                    )
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_color(tokens.text_muted)
                            .child(time),
                    )
                    .into_any_element()
            })
            .collect();

        div()
            .id("agent-rail-panel")
            .absolute()
            .top(px(panel_top))
            .right(px(RAIL_PANEL_RIGHT_PX))
            .w(px(RAIL_PANEL_WIDTH_PX))
            .h(px(panel_h))
            .flex()
            .flex_col()
            .rounded(px(10.0))
            .bg(tokens.popover_bg)
            .border_1()
            .border_color(tokens.border_card)
            .shadow_md()
            .occlude()
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                this.on_rail_panel_hover(*hovered, cx);
            }))
            // 悬停打开的列表不抢焦点：按在面板上（筛选框以外）不让时间线 / 根节点接走焦点
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            // 筛选框里的 ↑ / ↓ / Enter / Esc 归列表（单行输入框自己吞了这几个 action，捕获阶段先拿）
            .capture_action(cx.listener(|this, _: &MoveUp, _window, cx| {
                this.move_rail_list_highlight(-1, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _window, cx| {
                this.move_rail_list_highlight(1, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                this.confirm_rail_list_highlight(window, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                this.rail_list_escape(window, cx);
                cx.stop_propagation();
            }))
            .child(
                div()
                    .flex_none()
                    .m(px(8.0))
                    .mb(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(div().flex_1().min_w_0().child(
                        Input::new(&self.rail.filter).small().prefix(icon(
                            ICON_SEARCH,
                            12.0,
                            tokens.text_muted,
                        )),
                    ))
                    .when_some(count_text, |el, count| {
                        el.child(
                            div()
                                .flex_none()
                                .text_size(typo.xs_size())
                                .text_color(tokens.text_muted)
                                .child(count),
                        )
                    }),
            )
            .child(
                div()
                    .id("agent-rail-list")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.rail.list_scroll)
                    .px(px(8.0))
                    .py(px(RAIL_LIST_PAD_PX))
                    .flex()
                    .flex_col()
                    .when(hits.is_empty(), |el| {
                        el.child(
                            div()
                                .px(px(8.0))
                                .pt(px(8.0))
                                .text_size(px(12.0))
                                .text_color(tokens.text_muted)
                                .child(t("agentSession", "railNoMatches")),
                        )
                    })
                    .children(rows),
            )
            .into_any_element()
    }
}
