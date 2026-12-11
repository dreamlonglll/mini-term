//! 排队卡的显示行数与 dock 放不下时自动折起（R2#21）的视图接线。纯逻辑（行数上限、排几行、
//! 三种不折的例外、队尾新加一条的判定）在 `mt_app_core::agent_session::queue_room`。
//!
//! - 行数上限按上一帧量到的面板高与提问卡算，每帧排版前定好（[`AgentSessionView::sync_queue_room`]）；
//! - 折起接在 B1 的 dock 分级收缩上：首档 [`DockFitLevel::Queue`] 适不适用、档位到了以后折不折，
//!   都由这里按三种例外给出；
//! - 「焦点在列表里」用一个包住列表与「+N more」的焦点句柄表示：点一下行、编辑框或「+N more」，
//!   焦点就落在它里面（卡头不在里面，与 orca 相同）；
//! - 列表自带滚动句柄：队尾新加一条时在这一帧的 prepaint 里滚到底，新的那条不会先画出一帧再滚。

use std::hash::{Hash, Hasher};

use gpui::{App, FocusHandle, ScrollHandle, Window, point, px};
use mt_app_core::agent_session::AgentThreadState;
use mt_app_core::agent_session::chat_layout::DockFitLevel;
use mt_app_core::agent_session::queue_room::{
    QueueRoom, QueueRoomFrame, QueueRoomInput, queue_question_open, queue_row_cap,
};

use super::AgentSessionView;
use super::theme::ChatTypography;

/// 排队卡的折叠状态、列表的焦点与滚动句柄，以及这一帧排版用的结论。
pub(super) struct QueueRoomView {
    pub(super) room: QueueRoom,
    /// 包住列表与「+N more」的焦点句柄（「焦点在列表里」的判据）。
    pub(super) list_focus: FocusHandle,
    pub(super) list_scroll: ScrollHandle,
    /// 这一帧的结论（`render` 开头算好，排队卡照它排）。
    pub(super) frame: QueueRoomFrame,
    list_focused: bool,
}

impl QueueRoomView {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            room: QueueRoom::default(),
            list_focus: cx.focus_handle(),
            list_scroll: ScrollHandle::new(),
            frame: QueueRoomFrame::default(),
            list_focused: false,
        }
    }

    /// 并进 dock 内容指纹：这些一变，排队卡的高度就可能变（折起 / 展开、截行、例外进出），
    /// 分级收缩要从首档重新试。`queue_folded_by_fit` 这类分级收缩自己改的东西不进来。
    pub(super) fn hash_fit_signature<H: Hasher>(&self, h: &mut H) {
        self.room.collapsed().hash(h);
        self.room.user_open().hash(h);
        self.room.show_all().hash(h);
        self.frame.cap.hash(h);
        self.list_focused.hash(h);
    }
}

impl AgentSessionView {
    /// 每帧排版前调一次：定行数上限、折不折、要不要把新加的那条滚进视野。返回 dock 分级收缩的
    /// 「折队列」档适不适用（折起会不会让 dock 变矮）。
    pub(super) fn sync_queue_room(
        &mut self,
        state: &AgentThreadState,
        fit_level: DockFitLevel,
        typo: ChatTypography,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let ids: Vec<u64> = state.queued_prompts.iter().map(|q| q.id).collect();
        let editing = self.editing_queued.is_some();
        let mut list_focused = self.queue_room.list_focus.contains_focused(window, cx);
        if ids.is_empty() {
            if list_focused {
                // 列表随队列清空没了：焦点交还面板，键入照样转进输入框
                self.focus_handle.focus(window, cx);
                list_focused = false;
            }
            self.queue_room
                .list_scroll
                .set_offset(point(px(0.0), px(0.0)));
        }
        let question_open = queue_question_open(state, self.interaction_card.collapsed);
        let cap = queue_row_cap(
            self.dock_pane_height(),
            typo.scale().spacing_px,
            question_open,
        );
        let frame = self.queue_room.room.frame(QueueRoomInput {
            ids: &ids,
            editing,
            list_focused,
            fit_folds_queue: fit_level.folds_queue(),
            cap,
        });
        if frame.scroll_to_newest && frame.list_shown {
            self.queue_room.list_scroll.scroll_to_bottom();
        }
        self.queue_room.frame = frame;
        self.queue_room.list_focused = list_focused;
        frame.fit_can_fold
    }

    /// 焦点在排队列表里（行、原地编辑框、「+N more」）。
    pub(super) fn queue_list_focused(&self, window: &Window) -> bool {
        self.queue_room.list_focus.is_focused(window)
    }
}
