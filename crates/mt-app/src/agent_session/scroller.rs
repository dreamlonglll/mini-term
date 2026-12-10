//! 聊天时间线的虚拟列表状态（替代 gpui-component 的 `MessageScroller`）。
//!
//! `MessageScrollerState` 把 `ListState` 藏成私有字段、阈值写死（离底 ≤1px 才重新跟随、
//! 不在底部就显示「回到最新」），对不上 orca `native-chat-autoscroll.ts` 的口径：离底 ≤4px
//! 重新跟随、离底 >48px 才出按钮。这里直接持有 `ListState`，方法名与它保持一致（调用点不用改），
//! 另外暴露离底距离、按像素滚动、滚到顶，供键盘滚动与「回到最新」按钮用。
//!
//! 渲染（虚拟列表 + 回弹 + 滚动条）在 `AgentSessionView::render_timeline_viewport`，
//! 行的上下留白骑在首尾两行上（同 `MessageScroller`：列表自带 padding 会让滚动范围短一截）。

use std::ops::Range;

use gpui::{Context, FollowMode, ListAlignment, ListOffset, ListState, px};
use mt_app_core::agent_session::{should_rearm_follow, shows_jump_to_latest};

/// 视口上下各多排的像素（同 `MessageScroller`）。
const LIST_OVERDRAW: gpui::Pixels = px(400.);
/// 键盘滚动一帧最多挪的像素：不越过视口外已经实测过的那段 overdraw。
///
/// 列表按「各行高度之和」换算落点，没测过的行按 0（或 `remeasure` 留下的旧估算）计。重启后
/// 跟随尾部只测了视口加上方 400px，一次 PageUp（视口的 7/8）越过这段就会按错的高度落点
/// （E2E：重启后从底部第一次 PageUp 跳过超过一屏）。分几帧走，每一步都落在实测过的区间里，
/// 下一帧排版又会把新的 overdraw 测出来。
///
/// ⚠️ 每两步之间必须隔一次排版：`sync_on_render` 在本帧排版**之前**跑，按键当场走的那一步之后
/// 紧接着的那次 render 还没排过版（上方测过的只剩 1px），再走就越过没测的行、按 0 高落点
/// （B5 E2E：重启后 PageUp 只上翻约 437px，预期约 707px）。见 [`ChatScrollerState::awaiting_layout`]。
const MAX_SCROLL_STEP_PX: f32 = 399.0;

pub(super) struct ChatScrollerState {
    list_state: ListState,
    /// 上一次滚动事件时的离底距离（重新跟随只认「朝末尾靠近」）。
    last_distance: f32,
    /// 上一次判定时「回到最新」是否该显示（只在它变了时通知视图）。
    jump_shown: bool,
    /// 键盘滚动还没走完的距离（正数向下），下一帧渲染时接着走（见 [`MAX_SCROLL_STEP_PX`]）。
    pending_scroll: f32,
    /// 帧外（按键当场）走了一步、还没排过版：下一次 render 先不走，等这一帧排版把新位置上方的
    /// overdraw 测出来，再下一帧接着走。render 里走的那一步本帧随即排版，不用等。
    awaiting_layout: bool,
}

impl ChatScrollerState {
    pub fn new(item_count: usize, cx: &mut Context<Self>) -> Self {
        let list_state = ListState::new(item_count, ListAlignment::Top, LIST_OVERDRAW);
        list_state.set_follow_mode(FollowMode::Tail);
        let weak = cx.weak_entity();
        list_state.set_scroll_handler(move |_, _, cx| {
            let weak = weak.clone();
            // 列表在调用处理器时还借着自己的内部状态，推迟到借用释放后再读
            cx.defer(move |cx| {
                let _ = weak.update(cx, |this, cx| this.on_scrolled(cx));
            });
        });
        Self {
            list_state,
            last_distance: 0.0,
            jump_shown: false,
            pending_scroll: 0.0,
            awaiting_layout: false,
        }
    }

    pub fn list_state(&self) -> &ListState {
        &self.list_state
    }

    pub fn item_count(&self) -> usize {
        self.list_state.item_count()
    }

    /// 读者离开了最新内容（没在跟随、也不在底部）。
    pub fn is_scrolled_up(&self) -> bool {
        self.list_state.max_offset_for_scrollbar().y > px(0.)
            && !self.list_state.is_following_tail()
            && !self.list_state.is_scrolled_to_end().unwrap_or(false)
    }

    /// 排过版、且内容不满一屏（滚不动）。未测的行按 0 高计，跟随尾部排版时会一路往回测到
    /// 填满视口为止，所以这里不会把「没测到」误判成「不满一屏」。
    pub fn content_fits_viewport(&self) -> bool {
        self.list_state.viewport_bounds().size.height > px(0.)
            && self.list_state.item_count() > 0
            && self.list_state.max_offset_for_scrollbar().y <= px(0.)
    }

    pub fn is_following_tail(&self) -> bool {
        self.list_state.is_following_tail()
    }

    pub fn logical_scroll_top(&self) -> ListOffset {
        self.list_state.logical_scroll_top()
    }

    /// 视口底边离内容底边的距离（px）；跟随中恒为 0。
    pub fn distance_from_bottom(&self) -> f32 {
        if self.list_state.is_following_tail() {
            return 0.0;
        }
        let max = self.list_state.max_offset_for_scrollbar().y;
        let offset = -self.list_state.scroll_px_offset_for_scrollbar().y;
        f32::from(max - offset).max(0.0)
    }

    /// 是否显示「回到最新」：已脱离跟随且离底 >48px。
    pub fn shows_jump_button(&self) -> bool {
        shows_jump_to_latest(self.is_following_tail(), self.distance_from_bottom())
    }

    pub fn viewport_height(&self) -> f32 {
        f32::from(self.list_state.viewport_bounds().size.height)
    }

    pub fn reset(&mut self, item_count: usize, cx: &mut Context<Self>) {
        self.list_state.reset(item_count);
        self.list_state.set_follow_mode(FollowMode::Tail);
        self.last_distance = 0.0;
        self.pending_scroll = 0.0;
        cx.notify();
    }

    /// 把 `old_range` 换成 `count` 行；越界返回 `false` 且不动。首尾行的留白随位置变化，
    /// 涉及的邻行一并重测（同 `MessageScrollerState::splice`）。
    pub fn splice(
        &mut self,
        old_range: Range<usize>,
        count: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.valid_range(&old_range) {
            return false;
        }
        let neighbor = old_range.start.checked_sub(1);
        let touches_start = old_range.start == 0;
        self.list_state.splice(old_range, count);
        if let Some(last) = self.list_state.item_count().checked_sub(1) {
            self.list_state.remeasure_items(last..last + 1);
            if let Some(neighbor) = neighbor.filter(|n| *n != last) {
                self.list_state.remeasure_items(neighbor..neighbor + 1);
            }
        }
        if touches_start {
            for index in [0, count] {
                if index < self.list_state.item_count() {
                    self.list_state.remeasure_items(index..index + 1);
                }
            }
        }
        cx.notify();
        true
    }

    pub fn remeasure(&mut self, cx: &mut Context<Self>) {
        self.list_state.remeasure();
        cx.notify();
    }

    pub fn remeasure_items(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> bool {
        if !self.valid_range(&range) {
            return false;
        }
        self.list_state.remeasure_items(range);
        cx.notify();
        true
    }

    pub fn scroll_to_item(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        self.scroll_to_offset(
            ListOffset {
                item_ix: index,
                offset_in_item: px(0.),
            },
            cx,
        )
    }

    pub fn scroll_to_offset(&mut self, offset: ListOffset, cx: &mut Context<Self>) -> bool {
        if offset.item_ix >= self.list_state.item_count() {
            return false;
        }
        self.pending_scroll = 0.0;
        // 跳过去之后的第一次判定不重新跟随：那一次多半在排版之前（`sync_on_render`），刚
        // `reset` 过的列表各行都没测、离底距离算出来是 0，会当场把跟随接回来、下一帧又贴回底部
        // （预览版 E2E：查找从只读历史窗口 Shift+Enter 跳回实时视图，命中没滚进视野）。
        // 从排过版之后的那次判定起照常按「朝末尾靠近、离底 ≤4px」认。
        self.last_distance = f32::NEG_INFINITY;
        self.list_state.scroll_to(offset);
        cx.notify();
        true
    }

    /// 恢复跟随并滚到最新。
    pub fn scroll_to_end(&mut self, cx: &mut Context<Self>) {
        self.list_state.set_follow_mode(FollowMode::Tail);
        self.list_state.scroll_to_end();
        self.last_distance = 0.0;
        self.pending_scroll = 0.0;
        cx.notify();
    }

    /// 按像素滚动（正数向下）。往上立即脱离跟随；往下到底由 [`Self::on_scrolled`] 判重新跟随。
    /// 一步超过 [`MAX_SCROLL_STEP_PX`] 的分帧走完。
    pub fn scroll_by(&mut self, delta: f32, cx: &mut Context<Self>) {
        if delta == 0.0 {
            return;
        }
        self.pending_scroll = delta;
        self.step_pending_scroll();
        // 这一步是在帧外走的：紧接着的那次 render 还没排过版，不能接着走
        self.awaiting_layout = true;
        self.on_scrolled(cx);
        if self.pending_scroll != 0.0 {
            cx.notify();
        }
    }

    /// 还有没走完的键盘滚动（测试用）。
    #[cfg(test)]
    pub fn has_pending_scroll(&self) -> bool {
        self.pending_scroll != 0.0
    }

    /// 走一步待走的键盘滚动。
    fn step_pending_scroll(&mut self) {
        let delta = self.pending_scroll;
        if delta == 0.0 {
            return;
        }
        let step = delta.clamp(-MAX_SCROLL_STEP_PX, MAX_SCROLL_STEP_PX);
        self.pending_scroll = if (delta - step).abs() < 0.5 {
            0.0
        } else {
            delta - step
        };
        if step < 0.0 {
            self.list_state.pause_following_tail();
        } else if self.list_state.is_following_tail() {
            // 跟随中已经在底，往下没得走
            self.pending_scroll = 0.0;
            return;
        }
        self.list_state.scroll_by(px(step));
    }

    /// 滚到最顶（脱离跟随）。
    pub fn scroll_to_top(&mut self, cx: &mut Context<Self>) {
        if self.list_state.item_count() == 0 {
            return;
        }
        self.pending_scroll = 0.0;
        self.list_state.pause_following_tail();
        self.list_state.scroll_to(ListOffset {
            item_ix: 0,
            offset_in_item: px(0.),
        });
        self.on_scrolled(cx);
    }

    /// 每次滚动之后：离底 ≤4px 且是朝末尾靠近时重新跟随（orca `FOLLOW_REARM_PX`）。
    /// 只在跟随态或「回到最新」显隐变了时通知 —— 视图观察本实体，逐像素通知会让整页跟着重排。
    fn on_scrolled(&mut self, cx: &mut Context<Self>) {
        if self.settle() {
            cx.notify();
        }
    }

    /// [`Self::on_scrolled`] 的判定部分；返回跟随态或按钮显隐有没有变。
    fn settle(&mut self) -> bool {
        let shown_before = self.jump_shown;
        let following_before = self.list_state.is_following_tail();
        let distance = self.distance_from_bottom();
        if should_rearm_follow(following_before, distance, self.last_distance) {
            self.list_state.set_follow_mode(FollowMode::Tail);
            self.last_distance = 0.0;
        } else {
            self.last_distance = distance;
        }
        self.jump_shown = self.shows_jump_button();
        self.jump_shown != shown_before || self.list_state.is_following_tail() != following_before
    }

    /// 回弹手势与拖滚动条会绕过列表自己的滚动处理器：渲染时补判一次（不通知，本帧就在重画）。
    /// 键盘滚动没走完时在这里接着走一步；返回 `true` = 还没走完，调用方要再请求一帧。
    pub fn sync_on_render(&mut self) -> bool {
        if std::mem::take(&mut self.awaiting_layout) {
            // 上一步在帧外走的、还没排过版：这一帧只排版，下一帧再走
        } else {
            self.step_pending_scroll();
        }
        let _ = self.settle();
        self.pending_scroll != 0.0
    }

    /// 回弹手势滚了列表本身，由渲染层转告（读者自己接手了，没走完的键盘滚动作废）。
    pub fn note_external_scroll(&mut self, cx: &mut Context<Self>) {
        self.pending_scroll = 0.0;
        self.awaiting_layout = false;
        self.on_scrolled(cx);
    }

    fn valid_range(&self, range: &Range<usize>) -> bool {
        range.start <= range.end && range.end <= self.list_state.item_count()
    }
}
