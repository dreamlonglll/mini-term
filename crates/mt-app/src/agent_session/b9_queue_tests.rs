//! R2#21 排队卡显示行数与 dock 放不下时自动折起的视图测试。纯逻辑（行数上限、三种例外、
//! 队尾新加一条）的单测在 `mt_app_core::agent_session::queue_room`。
//!
//! 窗口尺寸、点击、按键都走真实链路（`simulate_resize` / `simulate_click` /
//! `simulate_keystrokes`）：dock 分级收缩按上一帧量到的尺寸逐帧升档，所以每次改动后连画几帧。

use super::b7_tests::{open_view_with, start_turn};
use super::*;
use mt_app_core::agent_session::chat_layout::DockFitLevel;
use mt_app_core::agent_session::{
    AgentDriverKind, ApprovalDetail, DriverEvent, InteractiveQuestion,
};

/// 定好窗口尺寸、连画几帧（行数上限、dock 分级都按上一帧量到的尺寸排）。
fn settle_at(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>, w: f32, h: f32) {
    vcx.simulate_resize(gpui::size(px(w), px(h)));
    draw(vcx, view);
}

fn draw(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>) {
    for _ in 0..8 {
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
    }
}

/// 回合进行中排进 `n` 条（Enter 发出的进队列，不会真起 CLI）。
fn queue_messages(
    vcx: &mut gpui::VisualTestContext,
    view: &Entity<AgentSessionView>,
    from: usize,
    n: usize,
) {
    for i in from..from + n {
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.composer_input.update(cx, |inp, cx| {
                    inp.set_value(format!("排队的第 {i} 条"), window, cx)
                });
                v.submit_composer(false, window, cx);
            });
        });
    }
}

fn row_shown(vcx: &mut gpui::VisualTestContext, ix: usize) -> bool {
    // `debug_bounds` 只收 `&'static str`
    let selector: &'static str = format!("agent-queued-row-{ix}").leak();
    vcx.debug_bounds(selector).is_some()
}

fn fit_level(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>) -> DockFitLevel {
    view.read_with(&*vcx, |v, _| v.dock_fit.level())
}

fn list_shown(vcx: &mut gpui::VisualTestContext) -> bool {
    vcx.debug_bounds("agent-queue-list").is_some()
}

/// 面板够高、没有提问卡：不封顶，所有排队行都排进列表，不出「+N more」；列表最高 160px、
/// 超出在列表里滚动；队尾新加的一条滚进视野。
#[gpui::test]
fn 不封顶时全部行进可滚动列表_新加的一条滚进视野(
    cx: &mut gpui::TestAppContext,
) {
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    start_turn(&mgr, &id, "第一问");
    queue_messages(vcx, &view, 0, 8);
    settle_at(vcx, &view, 900.0, 900.0);

    assert_eq!(
        fit_level(vcx, &view),
        DockFitLevel::Fits,
        "前提：dock 放得下"
    );
    assert!(
        vcx.debug_bounds("agent-queue-more").is_none(),
        "不封顶时不出 +N more"
    );
    assert!((0..8).all(|ix| row_shown(vcx, ix)), "8 条全排进列表");
    let list = vcx.debug_bounds("agent-queue-list").expect("列表画出来了");
    assert!(list.size.height <= px(160.5), "列表最高 160px：{list:?}");
    let scroll = |vcx: &mut gpui::VisualTestContext| {
        view.read_with(&*vcx, |v, _| {
            let s = &v.queue_room.list_scroll;
            (s.offset().y, s.max_offset().y)
        })
    };
    let (_, max) = scroll(vcx);
    assert!(max > px(0.0), "8 行超出 160px，列表可滚");

    // 读者把列表滚回队首；没有新加的就一直停在那里
    view.read_with(&*vcx, |v, _| {
        v.queue_room
            .list_scroll
            .set_offset(gpui::point(px(0.0), px(0.0)))
    });
    draw(vcx, &view);
    assert!(scroll(vcx).0.abs() < px(0.5), "没有新加的不滚");

    queue_messages(vcx, &view, 8, 1);
    draw(vcx, &view);
    let (offset, max) = scroll(vcx);
    assert!(
        (offset + max).abs() < px(0.5),
        "新加的一条进来后列表滚到底：offset {offset:?} / max {max:?}"
    );
    let list = vcx.debug_bounds("agent-queue-list").expect("列表画出来了");
    let newest = vcx
        .debug_bounds("agent-queued-row-8")
        .expect("新加的一条画出来了");
    assert!(
        newest.bottom() <= list.bottom() + px(0.5) && newest.top() >= list.top() - px(0.5),
        "新加的一条在列表视野里：{newest:?} / {list:?}"
    );
}

/// 有提问卡时最多 3 行、「+N more」展开全部 / Show less 收回；审批卡不算提问卡；
/// 面板矮于 660px 时只显示 1 行。
#[gpui::test]
fn 提问卡三行_审批卡不封顶_矮面板一行(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    start_turn(&mgr, &id, "第一问");
    queue_messages(vcx, &view, 0, 5);
    mgr.apply_driver_events_batch(
        &id,
        vec![DriverEvent::InteractionRequested(
            PendingInteraction::UserQuestion {
                request_id: "q1".into(),
                tool_use_id: None,
                questions: vec![InteractiveQuestion {
                    question: "选哪个？".into(),
                    ..InteractiveQuestion::default()
                }],
            },
        )],
    );
    settle_at(vcx, &view, 900.0, 1100.0);
    assert!(
        (0..3).all(|ix| row_shown(vcx, ix)) && !row_shown(vcx, 3),
        "提问卡在：只显示 3 行"
    );
    let more = vcx.debug_bounds("agent-queue-more").expect("出 +N more");
    vcx.simulate_click(more.center(), gpui::Modifiers::none());
    draw(vcx, &view);
    assert!((0..5).all(|ix| row_shown(vcx, ix)), "展开全部");
    assert!(view.read_with(&*vcx, |v, _| v.queue_room.room.show_all()));
    let less = vcx.debug_bounds("agent-queue-more").expect("出 Show less");
    vcx.simulate_click(less.center(), gpui::Modifiers::none());
    draw(vcx, &view);
    assert!(!row_shown(vcx, 3), "Show less 收回到 3 行");

    // 换成审批卡：不算提问卡，回到不封顶
    mgr.apply_driver_events_batch(
        &id,
        vec![
            DriverEvent::InteractionResolved {
                request_id: "q1".into(),
                denied: false,
                summary_text: None,
                record: None,
            },
            DriverEvent::InteractionRequested(PendingInteraction::ToolApproval {
                request_id: "r1".into(),
                tool_use_id: None,
                tool_name: "shell".into(),
                title: String::new(),
                detail: ApprovalDetail::Command {
                    command: "ls".into(),
                    cwd: None,
                    reason: None,
                },
                suggestions: vec![],
                decision_reason: None,
                blocked_path: None,
                available_decisions: Vec::new(),
            }),
        ],
    );
    draw(vcx, &view);
    assert!(
        (0..5).all(|ix| row_shown(vcx, ix)),
        "审批卡不封顶，5 行全显示"
    );
    assert!(vcx.debug_bounds("agent-queue-more").is_none());

    // 面板矮于 660px：只显示 1 行
    mgr.apply_driver_events_batch(
        &id,
        vec![DriverEvent::InteractionResolved {
            request_id: "r1".into(),
            denied: false,
            summary_text: None,
            record: None,
        }],
    );
    settle_at(vcx, &view, 900.0, 600.0);
    assert!(list_shown(vcx), "前提：600px 时 dock 放得下、列表显示着");
    assert!(row_shown(vcx, 0) && !row_shown(vcx, 1), "矮面板只显示 1 行");
    assert!(vcx.debug_bounds("agent-queue-more").is_some(), "出 +4 more");
}

/// 找一个「列表展开放不下、折起放得下」的窗口高度：dock 停在折队列那一档。
fn settle_folded(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>) -> f32 {
    for h in [360.0_f32, 340.0, 320.0, 300.0, 280.0] {
        settle_at(vcx, view, 900.0, h);
        if fit_level(vcx, view) == DockFitLevel::Queue {
            return h;
        }
    }
    panic!("没找到 dock 停在折队列档的窗口高度")
}

/// dock 放不下时自动折起列表（卡头写「N queued」）；用户点卡头手动展开后不再被折，
/// 直到队列清空；正在原地编辑时不折。
#[gpui::test]
fn dock_放不下时折起列表_手动展开与编辑时不折(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    start_turn(&mgr, &id, "第一问");
    queue_messages(vcx, &view, 0, 3);
    settle_at(vcx, &view, 900.0, 900.0);
    assert!(list_shown(vcx), "前提：够高时列表显示着");

    let h = settle_folded(vcx, &view);
    assert!(!list_shown(vcx), "{h}px：放不下时列表折起");
    assert!(vcx.debug_bounds("agent-queue-toggle").is_some(), "卡头还在");
    assert!(view.read_with(&*vcx, |v, _| v.queue_room.frame.fit_folded));

    // 正在编辑：不折（编辑行画出来），dock 改用后面的档
    let first = mgr.snapshot(&id).unwrap().queued_prompts[0].id;
    vcx.update(|window, cx| view.update(cx, |v, cx| v.begin_edit_queued(first, window, cx)));
    draw(vcx, &view);
    assert!(list_shown(vcx), "编辑中不折");
    assert!(vcx.debug_bounds("agent-queue-list").is_some());
    assert!(fit_level(vcx, &view) > DockFitLevel::Queue);
    vcx.update(|window, cx| view.update(cx, |v, cx| v.cancel_edit_queued(window, cx)));
    draw(vcx, &view);
    assert!(!list_shown(vcx), "编辑结束后照样折起");
    assert_eq!(fit_level(vcx, &view), DockFitLevel::Queue);

    // 点卡头：手动展开，之后不再被 dock 折
    let toggle = vcx.debug_bounds("agent-queue-toggle").expect("卡头折叠钮");
    vcx.simulate_click(toggle.center(), gpui::Modifiers::none());
    draw(vcx, &view);
    assert!(list_shown(vcx), "手动展开");
    assert!(view.read_with(&*vcx, |v, _| v.queue_room.room.user_open()));
    assert!(fit_level(vcx, &view) > DockFitLevel::Queue);
    // 焦点离开、再变一次尺寸：仍不折
    vcx.update(|window, cx| view.update(cx, |v, cx| v.focus_composer(window, cx)));
    settle_at(vcx, &view, 900.0, h - 4.0);
    assert!(list_shown(vcx), "手动展开过的不再被折");

    // 队列清空：手动展开作废，下一轮重新由 dock 决定
    vcx.update(|window, cx| view.update(cx, |v, cx| v.clear_queued_all(window, cx)));
    draw(vcx, &view);
    assert!(mgr.snapshot(&id).unwrap().queued_prompts.is_empty());
    assert!(!view.read_with(&*vcx, |v, _| v.queue_room.room.user_open()));
    queue_messages(vcx, &view, 10, 3);
    settle_at(vcx, &view, 900.0, h);
    assert!(!list_shown(vcx), "新一轮放不下时照样折起");
}

/// 焦点在列表里（点了「+N more」）时不折；焦点离开后折起。焦点在列表里时打字照样进输入框。
#[gpui::test]
fn 焦点在列表里时不折_离开后折起_打字进输入框(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    start_turn(&mgr, &id, "第一问");
    queue_messages(vcx, &view, 0, 3);
    // 600px：矮面板 1 行 + 「+2 more」，dock 放得下
    settle_at(vcx, &view, 900.0, 600.0);
    assert_eq!(fit_level(vcx, &view), DockFitLevel::Fits);
    let more = vcx.debug_bounds("agent-queue-more").expect("出 +N more");
    vcx.simulate_click(more.center(), gpui::Modifiers::none());
    draw(vcx, &view);
    assert!(
        vcx.update(|window, cx| view
            .read(cx)
            .queue_room
            .list_focus
            .contains_focused(window, cx)),
        "点「+N more」焦点落在列表里"
    );
    assert!((0..3).all(|ix| row_shown(vcx, ix)), "展开全部");

    // 变矮到放不下：焦点在列表里，不折，dock 改用后面的档
    let h = {
        let mut found = None;
        for h in [360.0_f32, 340.0, 320.0, 300.0, 280.0] {
            settle_at(vcx, &view, 900.0, h);
            if fit_level(vcx, &view) > DockFitLevel::Queue {
                found = Some(h);
                break;
            }
        }
        found.expect("变矮后 dock 升到折队列之后的档")
    };
    assert!(list_shown(vcx), "{h}px：焦点在列表里时不折");

    // 焦点在列表里时打字：转进输入框
    vcx.simulate_keystrokes("x");
    draw(vcx, &view);
    let (text, composer_focused) = vcx.update(|window, cx| {
        let v = view.read(cx);
        (
            v.composer_input.read(cx).value().to_string(),
            v.composer_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window),
        )
    });
    assert_eq!(text, "x", "键入转进输入框");
    assert!(composer_focused);

    // 焦点到了输入框：列表折起
    draw(vcx, &view);
    assert!(!list_shown(vcx), "焦点离开列表后折起");
    assert_eq!(fit_level(vcx, &view), DockFitLevel::Queue);
}
