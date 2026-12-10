//! B7（Goal / Markdown 行键 / 提示建议 / 侧聊 / 数学公式 / 异步提问卡）的视图测试。
//!
//! 按键一律经真实分发（`hotkeys::bind_keys` 装真机绑定后 `simulate_keystrokes`）：输入框在
//! "Input" 上下文把 Enter / Tab / 方向键绑成动作、处理完不冒泡，只测处理函数测不出这类问题。

use super::*;
use mt_app_core::agent_session::{AgentDriverKind, DriverEvent};
use mt_service::agent_session::CreateSessionRequest;

/// 装配：组件库 + 应用快捷键（与真机同一套绑定）+ 一个会话视图。
pub(super) fn open_view_with(
    cx: &mut gpui::TestAppContext,
    driver: AgentDriverKind,
) -> (
    Entity<AgentSessionView>,
    &mut gpui::VisualTestContext,
    Arc<AgentSessionManager>,
    AgentSessionId,
) {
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
        driver,
        cwd: std::env::temp_dir(),
        worktree_branch: None,
        model: None,
        effort: None,
        permission_mode: PermissionMode::Manual,
        warm_connect: false,
        ephemeral: true,
    });
    let id = created.id.clone();
    let (view, vcx) = cx.add_window_view(|window, cx| {
        AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
    });
    (view, vcx, mgr, id)
}

/// 回合进行中：Enter 发出的东西进队列，不会真起 CLI。
pub(super) fn start_turn(mgr: &Arc<AgentSessionManager>, id: &AgentSessionId, text: &str) {
    mgr.apply_driver_events_batch(
        id,
        vec![DriverEvent::TurnStarted {
            turn_id: format!("t-{text}"),
            user_submission: Some(ComposerSubmission {
                text: text.into(),
                ..ComposerSubmission::default()
            }),
            now_ms: 1000,
        }],
    );
}

pub(super) fn settle(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>) {
    vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
    for _ in 0..3 {
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
    }
}

pub(super) fn composer_text(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>) -> String {
    view.read_with(&*vcx, |v, cx| v.composer_input.read(cx).value().to_string())
}

pub(super) fn set_composer(
    vcx: &mut gpui::VisualTestContext,
    view: &Entity<AgentSessionView>,
    text: &str,
) {
    let text = text.to_string();
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.composer_input.update(cx, |inp, cx| {
                inp.set_value(text.clone(), window, cx);
                let len = text.len();
                inp.set_selected_range(len..len, cx);
            });
            v.focus_composer(window, cx);
        });
    });
    vcx.run_until_parked();
}

fn queued_texts(mgr: &Arc<AgentSessionManager>, id: &AgentSessionId) -> Vec<String> {
    mgr.snapshot(id)
        .unwrap()
        .queued_prompts
        .iter()
        .map(|q| q.text.clone())
        .collect()
}

/// R1#41：围栏代码块里 Enter 换行不发送，未闭合块末尾两个空行补上闭合围栏，块外 Enter 照常发出。
#[gpui::test]
fn 代码块里_enter_换行不发送_两个空行收尾(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    start_turn(&mgr, &id, "第一问");
    settle(vcx, &view);
    set_composer(vcx, &view, "```ts");
    vcx.simulate_keystrokes("enter");
    assert_eq!(composer_text(vcx, &view), "```ts\n", "开围栏行上 Enter 只换行");
    assert!(queued_texts(&mgr, &id).is_empty(), "没有发出去");
    vcx.simulate_input("let a = 1;");
    vcx.simulate_keystrokes("enter enter");
    assert_eq!(composer_text(vcx, &view), "```ts\nlet a = 1;\n\n");
    vcx.simulate_keystrokes("enter");
    assert_eq!(
        composer_text(vcx, &view),
        "```ts\nlet a = 1;\n```\n",
        "第二个空行上 Enter 补闭合围栏"
    );
    assert!(queued_texts(&mgr, &id).is_empty());
    vcx.simulate_input("看看这段");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert_eq!(
        queued_texts(&mgr, &id),
        ["```ts\nlet a = 1;\n```\n看看这段"],
        "块外 Enter 照常发出"
    );
}

/// R1#41：Shift+Enter 续写列表、Tab / Shift+Tab 嵌套与提出、末尾闭合围栏上 → 跳出代码块。
#[gpui::test]
fn 列表续写与嵌套_闭合围栏上右键跳出(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    start_turn(&mgr, &id, "第一问");
    settle(vcx, &view);
    set_composer(vcx, &view, "1. 第一步");
    vcx.simulate_keystrokes("shift-enter");
    assert_eq!(composer_text(vcx, &view), "1. 第一步\n2. ", "Shift+Enter 续写下一项");
    vcx.simulate_input("第二步");
    vcx.simulate_keystrokes("tab");
    assert_eq!(composer_text(vcx, &view), "1. 第一步\n   1. 第二步", "Tab 嵌到上一项下面");
    vcx.simulate_keystrokes("shift-tab");
    assert_eq!(composer_text(vcx, &view), "1. 第一步\n2. 第二步", "Shift+Tab 提出一层");
    // 普通段落里 Shift+Enter 仍是普通换行
    set_composer(vcx, &view, "普通一行");
    vcx.simulate_keystrokes("shift-enter");
    assert_eq!(composer_text(vcx, &view), "普通一行\n");
    // 末尾的闭合围栏上按 →：跳到块下面
    set_composer(vcx, &view, "```\nx\n```");
    vcx.simulate_keystrokes("right");
    assert_eq!(composer_text(vcx, &view), "```\nx\n```\n");
    assert!(queued_texts(&mgr, &id).is_empty(), "行键都不发送");
}
