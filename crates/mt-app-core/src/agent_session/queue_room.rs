//! 排队卡显示几行，以及 dock 放不下时把列表自动折起（R2#21）。
//!
//! 对照 orca `326470a4`：
//! - 行数上限：`queue/use-native-chat-queue-room.ts`。默认 6；输入框上方有提问卡时 3；面板矮于
//!   165 个间距单位（默认字号下 660px，随聊天字号缩放）时 1；
//! - 显示哪几行、「+N more / Show less」、用户折叠、手动展开、编辑、焦点：
//!   `queue/NativeChatQueuedMessageList.tsx`。
//!
//! 6 行就是「不封顶」：只有上限低于 6（有提问卡或面板矮）时才截行、出「+N more」。不封顶时
//! 所有行都排进列表，列表最高 160px（编辑时 288px），多出来的在列表里滚动。
//!
//! dock 分级收缩的首档（[`DockFitLevel::Queue`](super::chat_layout::DockFitLevel)）把列表折起，
//! 三种情况不折：用户在 dock 折起之后手动展开过（直到队列清空都算数）、正在原地编辑某一条、
//! 焦点在列表里（含「+N more」）。

use super::async_questions::visible_async_questions;
use super::model::{AgentThreadState, PendingInteraction};

/// 不封顶时的名义上限（orca `NATIVE_CHAT_QUEUE_FULL_ROWS`）。
pub const QUEUE_FULL_ROWS: usize = 6;
/// 输入框上方有提问卡时的上限。
pub const QUEUE_QUESTION_ROWS: usize = 3;
/// 面板矮时的上限。
pub const QUEUE_SHORT_PANE_ROWS: usize = 1;
/// 面板矮的门槛：165 个间距单位（默认 4px 一个单位 → 660px）。
pub const QUEUE_SHORT_PANE_UNITS: f32 = 165.0;
/// 列表最高（`max-h-40`）与编辑时最高（`max-h-72`），px。
pub const QUEUE_LIST_MAX_PX: f32 = 160.0;
pub const QUEUE_LIST_EDITING_MAX_PX: f32 = 288.0;

/// 列表最高多少 px：编辑时放宽，让原地编辑框有地方长。
pub fn queue_list_max_px(editing: bool) -> f32 {
    if editing {
        QUEUE_LIST_EDITING_MAX_PX
    } else {
        QUEUE_LIST_MAX_PX
    }
}

/// 行数上限。`pane_height_px` 是整个面板的高（还没量到时为 0，这时不按矮面板算，免得首帧闪成 1 行），
/// `spacing_px` 是当前聊天字号下一个间距单位的 px。
pub fn queue_row_cap(pane_height_px: f32, spacing_px: f32, question_open: bool) -> usize {
    let short = pane_height_px > 0.0
        && spacing_px > 0.0
        && pane_height_px < spacing_px * QUEUE_SHORT_PANE_UNITS;
    if short {
        QUEUE_SHORT_PANE_ROWS
    } else if question_open {
        QUEUE_QUESTION_ROWS
    } else {
        QUEUE_FULL_ROWS
    }
}

/// 输入框上方有没有展开着的提问卡（orca `[data-native-chat-question-card]:not([hidden])`）：
/// 只算提问，审批卡不算；同步提问卡折成 strip 时不算；交互卡没出时看异步提问卡。
pub fn queue_question_open(state: &AgentThreadState, card_collapsed: bool) -> bool {
    match state.pending_interactions.first() {
        Some(PendingInteraction::UserQuestion { .. }) => !card_collapsed,
        // 审批卡顶替输入框时，异步提问卡也一起让位
        Some(_) => false,
        None => {
            let queued: Vec<&str> = state
                .queued_prompts
                .iter()
                .map(|q| q.text.as_str())
                .collect();
            !visible_async_questions(&state.async_questions, &queued).is_empty()
        }
    }
}

/// 这一帧排几行。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueueRows {
    /// 排进列表的行数（从队首数）。
    pub shown: usize,
    /// 超出上限的行数（「+N more」里的 N；展开全部时照样算）。
    pub hidden: usize,
    /// 要不要出「+N more / Show less」。
    pub offers_more: bool,
}

/// 排几行（orca `offersMore` / `shownCards`）：上限低于 6 且有超出、又不在编辑时才截行；
/// 编辑时全部排出来。
pub fn queue_rows(count: usize, cap: usize, show_all: bool, editing: bool) -> QueueRows {
    let hidden = count.saturating_sub(cap);
    let offers_more = !editing && cap < QUEUE_FULL_ROWS && hidden > 0;
    let shown = if offers_more && !show_all { cap } else { count };
    QueueRows {
        shown,
        hidden,
        offers_more,
    }
}

/// 一帧的输入。
#[derive(Clone, Copy, Debug)]
pub struct QueueRoomInput<'a> {
    /// 队列里各条的稳定 id，按队列顺序。
    pub ids: &'a [u64],
    /// 正在原地编辑某一条。
    pub editing: bool,
    /// 焦点在列表里（行、原地编辑框、「+N more」）。卡头不算。
    pub list_focused: bool,
    /// dock 分级收缩到了折队列那一档（或更高，档位是累积的）。
    pub fit_folds_queue: bool,
    /// [`queue_row_cap`] 的结果。
    pub cap: usize,
}

/// 一帧的结论。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueueRoomFrame {
    pub cap: usize,
    pub rows: QueueRows,
    /// 列表被 dock 折起了（卡头照样显示「N queued」）。
    pub fit_folded: bool,
    /// 列表显示着（没被用户折起，也没被 dock 折起）。
    pub list_shown: bool,
    /// dock 折队列这一档适用：折起会让 dock 变矮（列表正显示着、且不在三种例外里）。
    pub fit_can_fold: bool,
    /// 队尾新加了一条：把列表滚到底，让它露出来。
    pub scroll_to_newest: bool,
}

/// 排队卡的折叠状态，随队列的一「轮」存活：队列清空就回到初始（展开、没手动展开过、没展开全部）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueueRoom {
    /// 用户点卡头折起了（orca `!expanded`）。
    collapsed: bool,
    /// 用户在 dock 折起之后手动展开过（orca `userOpen`）。
    user_open: bool,
    /// 「+N more」展开了全部行（orca `showAll`）。
    show_all: bool,
    /// 上一帧在不在编辑（编辑一开始就把用户折起的列表打开，orca `editSeen`）。
    edit_seen: bool,
    /// 上一帧的各条 id（认出「队尾新加了一条」，orca `shownIds`）。
    seen_ids: Vec<u64>,
}

impl QueueRoom {
    pub fn collapsed(&self) -> bool {
        self.collapsed
    }

    pub fn user_open(&self) -> bool {
        self.user_open
    }

    pub fn show_all(&self) -> bool {
        self.show_all
    }

    /// 每帧排版前调一次：先按这一帧的队列收拾状态，再给出结论。
    pub fn frame(&mut self, input: QueueRoomInput<'_>) -> QueueRoomFrame {
        if input.ids.is_empty() {
            self.collapsed = false;
            self.user_open = false;
            self.show_all = false;
        }
        if input.editing != self.edit_seen {
            self.edit_seen = input.editing;
            if input.editing {
                // 从别处开始的编辑也要看得见；开了之后用户照样能折起
                self.collapsed = false;
            }
        }
        // 「展开全部」只在封顶期间有意义：提问卡走了 / 面板长高了就收回
        if input.cap >= QUEUE_FULL_ROWS {
            self.show_all = false;
        }
        let exempt = self.user_open || input.editing || input.list_focused;
        let fit_folded = input.fit_folds_queue && !exempt;
        let list_shown = !self.collapsed && !fit_folded;
        let fit_can_fold = !input.ids.is_empty() && !self.collapsed && !exempt;
        let rows = queue_rows(input.ids.len(), input.cap, self.show_all, input.editing);
        let scroll_to_newest = !self.seen_ids.is_empty()
            && input
                .ids
                .last()
                .is_some_and(|newest| !self.seen_ids.contains(newest));
        self.seen_ids.clear();
        self.seen_ids.extend_from_slice(input.ids);
        QueueRoomFrame {
            cap: input.cap,
            rows,
            fit_folded,
            list_shown,
            fit_can_fold,
            scroll_to_newest,
        }
    }

    /// 卡头折叠钮（orca `toggle`）：列表正被 dock 折着时，点一下就是用户要看 —— 记成手动展开
    /// （用户之前自己折起的也一并打开），直到队列清空；否则在展开 / 折起之间切换。
    pub fn toggle(&mut self, fit_folded: bool) {
        if fit_folded {
            self.user_open = true;
            self.collapsed = false;
        } else {
            self.collapsed = !self.collapsed;
        }
    }

    /// 「+N more / Show less」。
    pub fn toggle_show_all(&mut self) {
        self.show_all = !self.show_all;
    }
}

#[cfg(test)]
mod tests {
    use super::super::async_questions::{AsyncQuestion, AsyncQuestionSet};
    use super::super::model::{
        AgentDriverKind, AgentSessionId, ComposerSubmission, InteractiveQuestion, QueuedPrompt,
    };
    use super::*;

    fn input(ids: &[u64]) -> QueueRoomInput<'_> {
        QueueRoomInput {
            ids,
            editing: false,
            list_focused: false,
            fit_folds_queue: false,
            cap: QUEUE_FULL_ROWS,
        }
    }

    #[test]
    fn 行数上限_矮面板一行_提问卡三行_否则六行() {
        // 默认字号一个间距单位 4px：门槛 660px
        assert_eq!(queue_row_cap(659.0, 4.0, false), 1);
        assert_eq!(queue_row_cap(659.0, 4.0, true), 1, "矮面板优先");
        assert_eq!(queue_row_cap(660.0, 4.0, true), 3);
        assert_eq!(queue_row_cap(660.0, 4.0, false), 6);
        // 门槛随字号缩放：单位 5px 时 825px 才算够高
        assert_eq!(queue_row_cap(800.0, 5.0, false), 1);
        assert_eq!(queue_row_cap(825.0, 5.0, false), 6);
        // 还没量到面板高时不按矮面板算
        assert_eq!(queue_row_cap(0.0, 4.0, false), 6);
    }

    #[test]
    fn 列表最高_平时160_编辑时288() {
        assert_eq!(queue_list_max_px(false), 160.0);
        assert_eq!(queue_list_max_px(true), 288.0);
    }

    #[test]
    fn 不封顶时全部排出_不出加n条() {
        assert_eq!(
            queue_rows(9, QUEUE_FULL_ROWS, false, false),
            QueueRows {
                shown: 9,
                hidden: 3,
                offers_more: false
            }
        );
    }

    #[test]
    fn 封顶时截行_展开全部后全排出_编辑时不截也不出切换() {
        assert_eq!(
            queue_rows(6, 3, false, false),
            QueueRows {
                shown: 3,
                hidden: 3,
                offers_more: true
            }
        );
        assert_eq!(
            queue_rows(6, 3, true, false),
            QueueRows {
                shown: 6,
                hidden: 3,
                offers_more: true
            }
        );
        assert_eq!(
            queue_rows(6, 1, false, true),
            QueueRows {
                shown: 6,
                hidden: 5,
                offers_more: false
            }
        );
        // 没超出就不截
        assert!(!queue_rows(3, 3, false, false).offers_more);
    }

    fn question_state() -> AgentThreadState {
        AgentThreadState::new(
            AgentSessionId("s".into()),
            "p".into(),
            AgentDriverKind::ClaudeStream,
            ".".into(),
            None,
            0,
        )
    }

    #[test]
    fn 提问卡_只认展开着的提问_审批卡不算_没交互卡时看异步提问() {
        let mut st = question_state();
        assert!(!queue_question_open(&st, false));

        st.pending_interactions
            .push(PendingInteraction::UserQuestion {
                request_id: "q1".into(),
                tool_use_id: None,
                questions: vec![InteractiveQuestion::default()],
            });
        assert!(queue_question_open(&st, false));
        assert!(!queue_question_open(&st, true), "折成 strip 不算");

        st.pending_interactions[0] = PendingInteraction::PlanApproval {
            request_id: "p1".into(),
            tool_use_id: None,
            plan_markdown: String::new(),
            restore_mode: None,
        };
        assert!(!queue_question_open(&st, false), "审批卡不算");

        st.async_questions.push(AsyncQuestionSet {
            item_id: "m1".into(),
            questions: vec![AsyncQuestion {
                title: "用哪个数据库？".into(),
                options: vec!["Postgres".into()],
            }],
        });
        assert!(
            !queue_question_open(&st, false),
            "审批卡顶着时异步提问卡也让位"
        );
        st.pending_interactions.clear();
        assert!(queue_question_open(&st, false), "异步提问卡算");
        st.queued_prompts.push(QueuedPrompt {
            id: 1,
            submission: ComposerSubmission {
                text: "> 用哪个数据库？\n\nPostgres".into(),
                ..ComposerSubmission::default()
            },
        });
        assert!(
            !queue_question_open(&st, false),
            "排队里已有答复引用它时卡片藏起，不算"
        );
    }

    #[test]
    fn dock_折队列档_三种例外都不折() {
        let ids = [1, 2];
        let fold = |room: &mut QueueRoom, editing, list_focused| {
            room.frame(QueueRoomInput {
                editing,
                list_focused,
                fit_folds_queue: true,
                ..input(&ids)
            })
        };
        let mut room = QueueRoom::default();
        let f = fold(&mut room, false, false);
        assert!(f.fit_folded && !f.list_shown && f.fit_can_fold);

        let f = fold(&mut room, true, false);
        assert!(!f.fit_folded && f.list_shown && !f.fit_can_fold, "正在编辑");

        let mut room = QueueRoom::default();
        let f = fold(&mut room, false, true);
        assert!(
            !f.fit_folded && f.list_shown && !f.fit_can_fold,
            "焦点在列表里"
        );

        let mut room = QueueRoom::default();
        room.toggle(true);
        let f = fold(&mut room, false, false);
        assert!(
            !f.fit_folded && f.list_shown && !f.fit_can_fold,
            "手动展开过"
        );
    }

    #[test]
    fn 手动展开_用户再折起也不被_dock_折_队列清空才作废() {
        let ids = [1, 2];
        let mut room = QueueRoom::default();
        room.toggle(true);
        assert!(room.user_open() && !room.collapsed());
        // 手动展开之后用户自己又折起：仍算手动展开过，dock 首档不适用（折起也不会更矮）
        room.toggle(false);
        let f = room.frame(QueueRoomInput {
            fit_folds_queue: true,
            ..input(&ids)
        });
        assert!(!f.list_shown && !f.fit_folded && !f.fit_can_fold);
        room.toggle(false);
        let f = room.frame(QueueRoomInput {
            fit_folds_queue: true,
            ..input(&ids)
        });
        assert!(f.list_shown, "再展开：dock 仍不折");

        // 队列清空：回到初始
        room.frame(input(&[]));
        assert!(!room.user_open() && !room.collapsed());
        let f = room.frame(QueueRoomInput {
            fit_folds_queue: true,
            ..input(&[3])
        });
        assert!(f.fit_folded, "下一轮重新由 dock 决定");
    }

    #[test]
    fn 用户折起在前_被_dock_折时点一下_一次就打开() {
        let ids = [1, 2];
        let mut room = QueueRoom::default();
        room.toggle(false);
        assert!(room.collapsed());
        let f = room.frame(QueueRoomInput {
            fit_folds_queue: true,
            ..input(&ids)
        });
        assert!(!f.list_shown && f.fit_folded);
        room.toggle(f.fit_folded);
        let f = room.frame(QueueRoomInput {
            fit_folds_queue: true,
            ..input(&ids)
        });
        assert!(f.list_shown);
    }

    #[test]
    fn 用户折起的列表不算_dock_首档() {
        let ids = [1];
        let mut room = QueueRoom::default();
        room.toggle(false);
        let f = room.frame(input(&ids));
        assert!(!f.list_shown && !f.fit_can_fold && !f.fit_folded);
    }

    #[test]
    fn 开始编辑时打开用户折起的列表_之后照样能折() {
        let ids = [1, 2];
        let mut room = QueueRoom::default();
        room.toggle(false);
        let f = room.frame(QueueRoomInput {
            editing: true,
            ..input(&ids)
        });
        assert!(f.list_shown, "编辑一开始就打开");
        room.toggle(false);
        let f = room.frame(QueueRoomInput {
            editing: true,
            ..input(&ids)
        });
        assert!(!f.list_shown, "编辑中用户照样能折起");
    }

    #[test]
    fn 展开全部只在封顶期间有效() {
        let ids = [1, 2, 3, 4, 5];
        let mut room = QueueRoom::default();
        room.toggle_show_all();
        let f = room.frame(QueueRoomInput {
            cap: 3,
            ..input(&ids)
        });
        assert_eq!(f.rows.shown, 5);
        assert!(room.show_all());
        // 提问卡走了：回到不封顶，展开全部作废
        room.frame(input(&ids));
        assert!(!room.show_all());
        let f = room.frame(QueueRoomInput {
            cap: 3,
            ..input(&ids)
        });
        assert_eq!(f.rows.shown, 3, "再封顶时从截行开始");
    }

    #[test]
    fn 队尾新加一条才滚_首轮第一条与重排不滚() {
        let mut room = QueueRoom::default();
        assert!(!room.frame(input(&[1, 2])).scroll_to_newest, "首帧不滚");
        assert!(room.frame(input(&[1, 2, 3])).scroll_to_newest, "队尾新加");
        assert!(!room.frame(input(&[1, 2, 3])).scroll_to_newest, "没变化");
        assert!(!room.frame(input(&[3, 1, 2])).scroll_to_newest, "重排");
        assert!(!room.frame(input(&[1, 2])).scroll_to_newest, "删掉一条");
        room.frame(input(&[]));
        assert!(
            !room.frame(input(&[4])).scroll_to_newest,
            "清空后的第一条不滚（列表本来就在开头）"
        );
        assert!(room.frame(input(&[4, 5])).scroll_to_newest);
    }

    #[test]
    fn 队列清空时展开全部与用户折叠一并复位() {
        let mut room = QueueRoom::default();
        room.toggle(false);
        room.toggle_show_all();
        room.frame(input(&[]));
        assert!(!room.collapsed() && !room.show_all());
    }
}
