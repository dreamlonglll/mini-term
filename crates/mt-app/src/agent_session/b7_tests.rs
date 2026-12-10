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

fn click(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>, selector: &'static str) {
    let bounds = vcx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} 画出来了"));
    vcx.simulate_click(bounds.center(), gpui::Modifiers::none());
    settle(vcx, view);
}

/// R4#22：Codex 的异步提问不挡输入框；点选项「发送回答」发出 `> 问题\n\n答案` 并收起，
/// 没选时发送钮不动；「跳过」只收起、不发东西。
#[gpui::test]
fn 异步提问卡_点选项发送回答_跳过收起(cx: &mut gpui::TestAppContext) {
    use mt_app_core::agent_session::AsyncQuestion;
    let ask = |item: &str| DriverEvent::AsyncQuestionsAsked {
        item_id: item.into(),
        questions: vec![
            AsyncQuestion {
                title: "用哪个数据库？".into(),
                options: vec!["SQLite".into(), "Postgres".into()],
            },
            AsyncQuestion {
                title: "还有别的要求吗？".into(),
                options: Vec::new(),
            },
        ],
    };
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::CodexAppServer);
    start_turn(&mgr, &id, "第一问");
    // 停止中：发出的东西一律排队（不会真去插话）
    mgr.apply_driver_events_batch(&id, vec![ask("m1"), DriverEvent::Stopping]);
    settle(vcx, &view);
    assert!(drawn(vcx, "agent-async-question-card"));
    assert!(drawn(vcx, "agent-composer-card"), "异步提问不挡输入框");
    click(vcx, &view, "agent-async-question-send");
    assert!(queued_texts(&mgr, &id).is_empty(), "一题没选时发送钮不动");

    click(vcx, &view, "agent-async-option-0-1");
    click(vcx, &view, "agent-async-question-send");
    assert_eq!(queued_texts(&mgr, &id), ["> 用哪个数据库？\n\nPostgres"]);
    assert!(mgr.snapshot(&id).unwrap().async_questions.is_empty());
    assert!(!drawn(vcx, "agent-async-question-card"), "答完收起");

    // 排队里的答复引用了这道题：同一道题再问也先藏着
    mgr.apply_driver_events_batch(&id, vec![ask("m2")]);
    settle(vcx, &view);
    assert!(!drawn(vcx, "agent-async-question-card"), "排队里已有答复");
    mgr.apply_driver_events_batch(
        &id,
        vec![DriverEvent::AsyncQuestionsAsked {
            item_id: "m3".into(),
            questions: vec![AsyncQuestion {
                title: "部署到哪？".into(),
                options: vec!["本机".into()],
            }],
        }],
    );
    settle(vcx, &view);
    assert!(drawn(vcx, "agent-async-question-card"));
    click(vcx, &view, "agent-async-question-skip");
    assert!(!drawn(vcx, "agent-async-question-card"), "跳过收起");
    assert_eq!(queued_texts(&mgr, &id).len(), 1, "跳过不发东西");
}

fn goal_mode(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>) -> bool {
    view.read_with(&*vcx, |v, _| v.aux.goal_mode)
}

fn drawn(vcx: &mut gpui::VisualTestContext, selector: &'static str) -> bool {
    vcx.debug_bounds(selector).is_some()
}

/// R5#7：Claude 的 `/goal` 菜单项进 Goal 模式（占位、芯片），发送 = 发 `/goal 目标`；
/// 合成回复报回目标后出横幅（Claude 没有暂停），回合在跑时清除钮不可点。
#[gpui::test]
fn claude_goal_菜单进模式_发送成_goal_命令_横幅出现(cx: &mut gpui::TestAppContext) {
    use mt_app_core::agent_session::SlashCommandOption;
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    mgr.apply_driver_events_batch(
        &id,
        vec![DriverEvent::CommandsUpdated(vec![SlashCommandOption {
            name: "goal".into(),
            description: "Set a goal".into(),
            builtin: true,
            ..Default::default()
        }])],
    );
    start_turn(&mgr, &id, "第一问");
    settle(vcx, &view);
    set_composer(vcx, &view, "");
    vcx.simulate_input("/goal");
    let menu_has_goal = view.read_with(&*vcx, |v, _| {
        v.completion
            .as_ref()
            .is_some_and(|p| p.items.iter().any(|i| i.label == "/goal"))
    });
    assert!(menu_has_goal, "agent 自带 /goal 时菜单里有宿主那一行");
    vcx.simulate_keystrokes("enter");
    assert!(goal_mode(vcx, &view), "Enter 选中 /goal 进 Goal 模式");
    assert_eq!(composer_text(vcx, &view), "", "命令本身从草稿里拿掉");
    settle(vcx, &view);
    assert!(drawn(vcx, "agent-goal-mode-chip"), "控件行出「目标」芯片");
    let placeholder = view.read_with(&*vcx, |v, _| v.last_placeholder_text.clone());
    assert_eq!(placeholder, t("agentSession", "goalPlaceholder"));

    vcx.simulate_input("让 CI 全绿");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert_eq!(queued_texts(&mgr, &id), ["/goal 让 CI 全绿"], "发成 agent 自己的 /goal");
    assert!(!goal_mode(vcx, &view), "发出去就退出 Goal 模式");
    assert_eq!(composer_text(vcx, &view), "");

    // 合成回复报回目标：横幅出来；Claude 的目标没有暂停
    mgr.apply_driver_events_batch(
        &id,
        vec![DriverEvent::ClaudeGoalReported {
            objective: Some("让 CI 全绿".into()),
            now_ms: 2_000,
        }],
    );
    settle(vcx, &view);
    assert!(drawn(vcx, "agent-goal-banner"));
    assert!(drawn(vcx, "agent-goal-clear"));
    assert!(!drawn(vcx, "agent-goal-pause"), "agent 自己的 /goal 没有暂停");
    // 回合在跑：清除 = 一条要开新回合的消息，先不让点
    let clear = vcx.debug_bounds("agent-goal-clear").unwrap();
    vcx.simulate_click(clear.center(), gpui::Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(queued_texts(&mgr, &id), ["/goal 让 CI 全绿"], "没有多发 /goal clear");
    // 展开看完整目标
    let expand = vcx.debug_bounds("agent-goal-expand").unwrap();
    vcx.simulate_click(expand.center(), gpui::Modifiers::none());
    assert!(view.read_with(&*vcx, |v, _| v.aux.goal_expanded));

    // 再进一次 Goal 模式，点芯片退出（只退模式，不动目标）
    vcx.update(|window, cx| view.update(cx, |v, cx| v.enter_goal_mode(window, cx)));
    settle(vcx, &view);
    let chip = vcx.debug_bounds("agent-goal-mode-chip").unwrap();
    vcx.simulate_click(chip.center(), gpui::Modifiers::none());
    assert!(!goal_mode(vcx, &view));
    assert!(mgr.snapshot(&id).unwrap().thread_goal.is_some());
}

/// Claude 上直接敲的 `/goal 目标` 不被宿主截下，原样发给 agent；没有自带 `/goal` 的 agent 菜单里
/// 也没有这一行。
#[gpui::test]
fn claude_直接敲的_goal_原样发给_agent(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    start_turn(&mgr, &id, "第一问");
    settle(vcx, &view);
    set_composer(vcx, &view, "");
    vcx.simulate_input("/go");
    let menu_has_goal = view.read_with(&*vcx, |v, _| {
        v.completion
            .as_ref()
            .is_some_and(|p| p.items.iter().any(|i| i.label == "/goal"))
    });
    assert!(!menu_has_goal, "agent 没有自带 /goal：菜单不给");
    vcx.simulate_input("al 修完 lint");
    assert_eq!(composer_text(vcx, &view), "/goal 修完 lint");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert_eq!(queued_texts(&mgr, &id), ["/goal 修完 lint"]);
    assert!(!goal_mode(vcx, &view));
}

/// Codex（宿主管目标）：光秃秃的 `/goal` 进 Goal 模式；目标快照来了出横幅，在跑的目标给暂停、
/// 暂停的给恢复。
#[gpui::test]
fn codex_光秃秃的_goal_进模式_横幅给暂停与恢复(cx: &mut gpui::TestAppContext) {
    use mt_app_core::agent_session::{ThreadGoal, ThreadGoalStatus};
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::CodexAppServer);
    start_turn(&mgr, &id, "第一问");
    settle(vcx, &view);
    set_composer(vcx, &view, "/goal");
    vcx.simulate_keystrokes("enter");
    assert!(goal_mode(vcx, &view));
    assert_eq!(composer_text(vcx, &view), "");
    assert!(queued_texts(&mgr, &id).is_empty(), "宿主命令不发给 agent");

    let mut goal = ThreadGoal::new_active("Inspect samples", 1_000);
    goal.time_used_seconds = 75;
    mgr.apply_driver_events_batch(
        &id,
        vec![DriverEvent::ThreadGoalUpdated {
            goal: Some(goal.clone()),
        }],
    );
    settle(vcx, &view);
    assert!(drawn(vcx, "agent-goal-banner"));
    assert!(drawn(vcx, "agent-goal-pause"));
    goal.status = ThreadGoalStatus::Paused;
    mgr.apply_driver_events_batch(&id, vec![DriverEvent::ThreadGoalUpdated { goal: Some(goal.clone()) }]);
    settle(vcx, &view);
    assert!(drawn(vcx, "agent-goal-resume"));
    assert!(!drawn(vcx, "agent-goal-pause"));
    goal.status = ThreadGoalStatus::Complete;
    mgr.apply_driver_events_batch(&id, vec![DriverEvent::ThreadGoalUpdated { goal: Some(goal) }]);
    settle(vcx, &view);
    assert!(!drawn(vcx, "agent-goal-banner"), "完成的目标不出横幅");
}
