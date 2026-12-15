//! 预览版发版前统一 E2E 发现的小问题的回归测试（缺图 R3#22 在 `chat_images` 里）：单行 `$$…$$`
//! 居中、切语言后 GUI 会话页签名跟上、旧回复的悬停操作行不盖住紧跟着的系统提示、查找从只读历史
//! 窗口 Shift+Enter 跳回实时视图时把命中滚进视野。链接菜单头的折行在 `link_menu` 的测试里。
//!
//! 按键一律经真实分发（`simulate_keystrokes`），与 `b5_e2e_fix_tests` / `b7_tests` 同一路子。

use super::b7_tests::{open_view_with, settle};
use super::timeline::AssistantActions;
use super::*;
use gpui::point;
use mt_app_core::agent_session::{AgentDriverKind, DriverEvent, NoticeLevel, TurnOutcome};
use mt_service::agent_session::CreateSessionRequest;

fn finished_turn(
    mgr: &Arc<AgentSessionManager>,
    id: &AgentSessionId,
    n: usize,
    user: &str,
    answer: &str,
) {
    mgr.apply_driver_events_batch(
        id,
        vec![
            DriverEvent::TurnStarted {
                turn_id: format!("t{n}"),
                user_submission: Some(ComposerSubmission {
                    text: user.into(),
                    ..ComposerSubmission::default()
                }),
                now_ms: 1000 + n as i64,
            },
            DriverEvent::TextDelta {
                item_id: format!("a{n}"),
                delta: answer.into(),
            },
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 2000 + n as i64,
            },
        ],
    );
}

fn draw(vcx: &mut gpui::VisualTestContext) {
    for _ in 0..4 {
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
    }
}

/// 小项 4：段落里只有一个 `$$…$$`（单行写法）画成居中的展示式（orca `displayMath`）；和文字
/// 同段的 `$$…$$` 仍是行内公式。
#[gpui::test]
fn 单行双美元公式居中显示_同段带文字的仍是行内(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    finished_turn(
        &mgr,
        &id,
        1,
        "推一下",
        "勾股定理：\n\n$$x^2+y^2=z^2$$\n\n同段的 $$a+b$$ 不算展示式。\n",
    );
    settle(vcx, &view);
    settle(vcx, &view);
    let row = vcx
        .debug_bounds("agent-math-block")
        .expect("单行 $$ 画成展示式");
    let formula = vcx
        .debug_bounds("agent-math-block-formula")
        .expect("展示式公式本体");
    assert!(
        formula.size.width < row.size.width * 0.5,
        "公式比整行窄：{formula:?} / {row:?}"
    );
    assert!(
        (formula.center().x - row.center().x).abs() < px(2.0),
        "公式在整行里居中：{formula:?} / {row:?}"
    );
    assert!(
        vcx.debug_bounds("agent-math-inline").is_some(),
        "和文字同段的 $$ 仍是行内公式"
    );
}

/// 复测发现：比栏宽还宽的展示式公式居中后，左边溢出的那截滚不到（`justify_center` 两头溢出）。
/// 宽公式要从行首开始画，溢出只朝右，横向滚动能看到开头。
#[gpui::test]
fn 比栏宽还宽的展示式公式从行首画起_左边不溢出(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    let terms = (1..=120)
        .map(|k| format!("x_{{{k}}}^{{2}}"))
        .collect::<Vec<_>>()
        .join("+");
    finished_turn(&mgr, &id, 1, "长公式", &format!("$${terms}$$\n"));
    settle(vcx, &view);
    settle(vcx, &view);
    let row = vcx
        .debug_bounds("agent-math-block")
        .expect("宽公式也画成展示式");
    let formula = vcx
        .debug_bounds("agent-math-block-formula")
        .expect("展示式公式本体");
    assert!(
        formula.size.width > row.size.width,
        "测试前提：公式比整行宽：{formula:?} / {row:?}"
    );
    assert!(
        formula.origin.x >= row.origin.x - px(0.5),
        "宽公式从行首画起，左边不溢出到滚不到的地方：{formula:?} / {row:?}"
    );
}

/// 小项 6：旧回复的操作行悬停才出、绝对定位在正文下方 16px 的空隙里；紧跟着的系统提示行原先贴着
/// 上一行（8px），操作行一出来就盖住它的上半截。现在那一行退回整档间距，操作行整个在它上方。
#[gpui::test]
fn 旧回复的悬停操作行不盖住紧跟着的系统提示(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    mgr.apply_driver_events_batch(
        &id,
        vec![
            DriverEvent::TurnStarted {
                turn_id: "t1".into(),
                user_submission: Some(ComposerSubmission {
                    text: "第一问".into(),
                    ..ComposerSubmission::default()
                }),
                now_ms: 1000,
            },
            DriverEvent::TextDelta {
                item_id: "a1".into(),
                delta: "第一答。".into(),
            },
            DriverEvent::Notice {
                level: NoticeLevel::Info,
                text: "CLI 状态提示：已登录".into(),
            },
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 2000,
            },
        ],
    );
    finished_turn(&mgr, &id, 2, "第二问", "第二答。");
    settle(vcx, &view);
    settle(vcx, &view);

    let (prev_is_old_reply, compact_top) = view.read_with(&*vcx, |v, _| {
        let rows = &v.cached_rows;
        let ix = rows
            .iter()
            .position(|r| matches!(r, TimelineRow::SystemNotice { .. }))
            .expect("有系统提示行");
        let prev_is_old_reply = matches!(
            &rows[ix - 1],
            TimelineRow::AssistantMessage {
                actions: Some(AssistantActions {
                    is_latest: false,
                    ..
                }),
                ..
            }
        );
        let compact_top = match &rows[ix] {
            TimelineRow::SystemNotice { compact_top, .. } => *compact_top,
            _ => unreachable!(),
        };
        (prev_is_old_reply, compact_top)
    });
    assert!(prev_is_old_reply, "提示行紧跟在旧回复后面");
    assert!(!compact_top, "提示行退回整档间距，给操作行让位");

    // 悬停在旧回复上：操作行显出来，整个在提示行上方
    let notice = vcx.debug_bounds("agent-event-row").expect("提示行画出来了");
    vcx.simulate_mouse_move(
        point(notice.left() + px(40.0), notice.top() - px(30.0)),
        None,
        gpui::Modifiers::none(),
    );
    draw(vcx);
    let host = vcx
        .debug_bounds("asst-hover-host")
        .expect("旧回复正文容器画出来了");
    let controls = vcx
        .debug_bounds("asst-hover-controls")
        .expect("旧回复的操作行画出来了");
    let copy_btn = vcx
        .debug_bounds("asst-hover-copy-btn")
        .expect("旧回复的复制按钮画出来了");
    let notice = vcx.debug_bounds("agent-event-row").expect("提示行画出来了");
    assert!(
        (controls.top() - host.bottom()).abs() <= px(0.5),
        "操作槽 {controls:?} 顶边紧贴旧回复底边 {host:?} 以桥接悬停 hitbox"
    );
    assert!(
        copy_btn.top() >= host.bottom() + px(1.5),
        "复制按钮（含水波纹）{copy_btn:?} 不向上穿入旧回复底边 {host:?}"
    );
    assert!(
        controls.bottom() <= notice.top() + px(0.5) && copy_btn.bottom() <= notice.top() + px(0.5),
        "操作行 {controls:?} 与按钮 {copy_btn:?} 不压到提示行 {notice:?}"
    );
}

/// 悬停操作条按钮（及其水波纹）不能向上穿透用户气泡底边框，也不能向下压住紧随其后的行；
/// 同时外层悬停槽顶边须紧贴气泡底边以无缝桥接 hover hitbox。
#[gpui::test]
fn 用户气泡悬停操作按钮不穿入气泡底边且不压下一行(
    cx: &mut gpui::TestAppContext,
) {
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    finished_turn(&mgr, &id, 1, "检查悬停操作按钮和水波纹边界", "收到。");
    settle(vcx, &view);
    settle(vcx, &view);

    let bubble = vcx
        .debug_bounds("user-bubble-box")
        .expect("用户气泡画出来了");
    // 悬停在用户气泡内，触发悬停 meta 显示
    vcx.simulate_mouse_move(bubble.center(), None, gpui::Modifiers::none());
    draw(vcx);

    let bubble = vcx
        .debug_bounds("user-bubble-box")
        .expect("用户气泡仍在视口内");
    let meta = vcx
        .debug_bounds("user-hover-meta")
        .expect("用户悬停 meta 槽画出来了");
    let copy_btn = vcx
        .debug_bounds("user-hover-copy-btn")
        .expect("用户悬停复制按钮画出来了");
    let status = vcx
        .debug_bounds("turn-status-row")
        .expect("紧随用户气泡的回合状态条画出来了");

    assert!(
        (meta.top() - bubble.bottom()).abs() <= px(0.5),
        "悬停 meta 槽 {meta:?} 顶边紧贴气泡底边 {bubble:?}，避免鼠标移下时丢失 hover"
    );
    assert!(
        copy_btn.top() >= bubble.bottom() + px(1.5),
        "复制按钮（含水波纹）{copy_btn:?} 顶边须位于气泡底边 {bubble:?} 下方，不穿模"
    );
    assert!(
        copy_btn.bottom() <= status.top() - px(1.0),
        "复制按钮 {copy_btn:?} 底边须位于下一行 {status:?} 上方，不向下重叠"
    );
}

/// 小项 5（页签名）：GUI 会话的页签名是摘要里拼好的串（分叉会话带「分叉 · / Fork ·」前缀），
/// 切语言后要按新语言重拼，不能等这个会话下次有动静。
///
/// 全局语言是进程级原子量、并行测试共用，这里不真的切到英文：把摘要里的页签名先改成按另一种
/// 语言拼好的旧串，再「选一次当前语言」（配置里还没记语言时照常走完切换流程），看它被重拼。
#[gpui::test]
fn 切语言后_gui_会话页签名按新语言重拼(cx: &mut gpui::TestAppContext) {
    // 建会话会在 tokio 线程上扫技能、扫完经事件泵唤醒前台任务，不放开 TestScheduler 判「不确定」
    cx.background_executor.allow_parking();
    cx.update(gpui_component::init);
    let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
    let mgr = store.read_with(cx, |s, _| s.agent_manager());
    let sid = mgr
        .create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        })
        .id;
    let fresh_title = mgr.snapshot(&sid).unwrap().title;
    let stale = format!("Fork · {fresh_title}");
    let pane = crate::tree::PaneState::new_agent(sid.clone(), Some("claude"), stale.clone(), None);
    let pane_id = pane.id.clone();
    store.update(cx, |s, cx| {
        s.set_test_layout("p1", crate::tree::SplitNode::leaf(pane), cx);
        s.sync_agent_summaries();
        s.set_agent_summary_title_for_test(&sid, &stale);
    });
    let title = |cx: &mut gpui::TestAppContext| {
        store.read_with(cx, |s, _| {
            let pane = s.project_state("p1").unwrap().pane(&pane_id).unwrap();
            (s.pane_title_parts("p1", pane).0, pane.shell_name.clone())
        })
    };
    assert_eq!(title(cx).0, stale, "前提：页签名还是按旧语言拼的");

    store.update(cx, |s, cx| s.set_locale(mt_i18n::locale(), cx));
    assert_eq!(
        title(cx),
        (fresh_title.clone(), fresh_title),
        "切语言当场重拼页签名与 pane 名"
    );
}

/// 小项 8：查找从只读历史窗口第一次 Shift+Enter 跳回实时视图，命中要滚进视野（预览版 E2E 1/4
/// 偶发没滚过去）。根因：回到实时要 `reset` 列表，各行都没测；跳过去之后的第一次跟随判定在排版
/// 之前，离底距离算出来是 0，当场接回跟随，下一帧又贴回底部。
#[gpui::test]
fn 查找从历史窗口_shift_enter_跳回实时_命中滚进视野(
    cx: &mut gpui::TestAppContext,
) {
    const MID: usize = 85;
    cx.background_executor.allow_parking();
    cx.update(gpui_component::init);
    cx.update(toast::init);
    cx.update(crate::menu::init);
    cx.update(crate::hotkeys::bind_keys);
    let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
    cx.update(|cx| AppStore::set_global(store.clone(), cx));
    let mgr = store.read_with(cx, |s, _| s.agent_manager());
    let created = mgr.create_session(CreateSessionRequest {
        project_id: "p1".into(),
        driver: AgentDriverKind::ClaudeStream,
        cwd: std::env::temp_dir(),
        worktree_branch: None,
        model: None,
        effort: None,
        permission_mode: PermissionMode::Manual,
        warm_connect: false,
        ephemeral: false,
    });
    let id = created.id.clone();
    finished_turn(&mgr, &id, 1, "远古的问题 needle", "远古的回答");
    for n in 2..=100 {
        let user = if n == MID {
            "中段的问题 needle".to_string()
        } else {
            format!("问题 {n}")
        };
        finished_turn(&mgr, &id, n, &user, &format!("回答 {n}"));
    }
    mgr.flush_persistence();
    // 关掉再打开：只分页读回最近一段，更早的留在库里
    mgr.close_tab(&id);
    mgr.flush_persistence();
    let reopened = mgr.reopen_session(&id).unwrap().unwrap();
    assert!(reopened.has_older_turns);
    let first_live = reopened.turns.first().unwrap().seq;
    assert!(
        first_live > 1 && first_live <= MID as u64,
        "中段那一处在实时尾部里：{first_live}"
    );

    let (view, vcx) = cx.add_window_view(|window, cx| {
        AgentSessionView::new(id.clone(), store.clone(), mgr.clone(), window, cx)
    });
    vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
    draw(vcx);
    let wait_host = |vcx: &mut gpui::VisualTestContext| {
        for _ in 0..3 {
            vcx.background_executor
                .advance_clock(Duration::from_millis(200));
            vcx.run_until_parked();
        }
        draw(vcx);
    };

    vcx.update(|window, cx| view.update(cx, |v, cx| v.open_chat_find_bar(window, cx)));
    vcx.simulate_input("needle");
    wait_host(vcx);
    assert_eq!(
        view.read_with(&*vcx, |v, _| (v.find.total(), v.find.current_drawn())),
        (2, Some(0)),
        "先落在画着的中段那一处"
    );

    // Shift+Enter：上一处是库里的远古那一处 → 开以它结尾的只读历史窗口
    vcx.simulate_keystrokes("shift-enter");
    wait_host(vcx);
    assert!(view.read_with(&*vcx, |v, _| v.history_window_shown()));

    // 再 Shift+Enter（首尾相接，落回实时里中段那一处）：回到实时，命中在视口里、不再跟随底部
    vcx.simulate_keystrokes("shift-enter");
    wait_host(vcx);
    let (shown, visible, following) = view.read_with(&*vcx, |v, cx| {
        let sc = v.scroller_state.read(cx);
        let list = sc.list_state();
        let viewport = list.viewport_bounds();
        let visible = v
            .find
            .current_drawn()
            .and_then(|ix| v.find.hits.get(ix))
            .and_then(|hit| list.bounds_for_item(hit.row_ix))
            .is_some_and(|b| b.bottom() > viewport.top() && b.top() < viewport.bottom());
        (v.history_window_shown(), visible, sc.is_following_tail())
    });
    assert!(!shown, "回到了实时视图");
    assert!(visible, "命中滚进了视野");
    assert!(!following, "没有被接回跟随、贴回底部");
}
