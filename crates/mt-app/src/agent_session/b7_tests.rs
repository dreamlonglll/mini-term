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

pub(super) fn composer_text(
    vcx: &mut gpui::VisualTestContext,
    view: &Entity<AgentSessionView>,
) -> String {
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
    assert_eq!(
        composer_text(vcx, &view),
        "```ts\n",
        "开围栏行上 Enter 只换行"
    );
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
    assert_eq!(
        composer_text(vcx, &view),
        "1. 第一步\n2. ",
        "Shift+Enter 续写下一项"
    );
    vcx.simulate_input("第二步");
    vcx.simulate_keystrokes("tab");
    assert_eq!(
        composer_text(vcx, &view),
        "1. 第一步\n   1. 第二步",
        "Tab 嵌到上一项下面"
    );
    vcx.simulate_keystrokes("shift-tab");
    assert_eq!(
        composer_text(vcx, &view),
        "1. 第一步\n2. 第二步",
        "Shift+Tab 提出一层"
    );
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

fn click(
    vcx: &mut gpui::VisualTestContext,
    view: &Entity<AgentSessionView>,
    selector: &'static str,
) {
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

    // 长选项标题在异步提问卡里自动折行，不溢出卡片边界
    mgr.apply_driver_events_batch(
        &id,
        vec![DriverEvent::AsyncQuestionsAsked {
            item_id: "m4".into(),
            questions: vec![AsyncQuestion {
                title: "你希望优先完善哪些方面的搜索能力？".into(),
                options: vec![
                    "扩展搜索字段与筛选语法（支持收件人 To/Cc、附件名、引号短语、-排除词及 from:/to:/subject:/has:attachment 等常用过滤条件）".into(),
                    "短选项".into(),
                ],
            }],
        }],
    );
    vcx.simulate_resize(gpui::size(px(520.0), px(600.0)));
    for _ in 0..3 {
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
    }
    let card = vcx
        .debug_bounds("agent-async-question-card")
        .expect("异步提问卡已绘制");
    let long_opt = vcx
        .debug_bounds("agent-async-option-0-0")
        .expect("异步长选项已绘制");
    let short_opt = vcx
        .debug_bounds("agent-async-option-0-1")
        .expect("异步短选项已绘制");
    assert!(
        long_opt.right() <= card.right() + gpui::px(0.5),
        "异步提问卡长选项不应溢出卡片右边界: opt={long_opt:?}, card={card:?}"
    );
    assert!(
        long_opt.size.height > short_opt.size.height + gpui::px(4.0),
        "异步提问卡长选项应折成多行: long={long_opt:?}, short={short_opt:?}"
    );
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
    assert_eq!(
        queued_texts(&mgr, &id),
        ["/goal 让 CI 全绿"],
        "发成 agent 自己的 /goal"
    );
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
    assert!(
        !drawn(vcx, "agent-goal-pause"),
        "agent 自己的 /goal 没有暂停"
    );
    // 回合在跑：清除 = 一条要开新回合的消息，先不让点
    let clear = vcx.debug_bounds("agent-goal-clear").unwrap();
    vcx.simulate_click(clear.center(), gpui::Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        queued_texts(&mgr, &id),
        ["/goal 让 CI 全绿"],
        "没有多发 /goal clear"
    );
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

/// 会话开在项目布局里（侧聊要在它旁边分屏），CLI 路径指向不存在的文件：分叉后的预热连接与问题
/// 发送都会当场失败，不会真起 claude。
fn open_project_view(
    cx: &mut gpui::TestAppContext,
) -> (
    Entity<AgentSessionView>,
    &mut gpui::VisualTestContext,
    Arc<AgentSessionManager>,
    AgentSessionId,
    Entity<AppStore>,
) {
    cx.background_executor.allow_parking();
    cx.update(gpui_component::init);
    cx.update(toast::init);
    cx.update(crate::menu::init);
    cx.update(crate::hotkeys::bind_keys);
    let root = std::env::temp_dir();
    let config = mt_config::AppConfig {
        projects: vec![mt_config::ProjectConfig::new(
            "p1",
            "b7-proj",
            root.to_string_lossy().into_owned(),
        )],
        last_active_project_id: Some("p1".into()),
        ..Default::default()
    };
    let store = cx.new(|cx| AppStore::git_test_store(config, cx));
    cx.update(|cx| AppStore::set_global(store.clone(), cx));
    let mgr = store.read_with(cx, |s, _| s.agent_manager());
    let missing = root.join("mt-b7-no-such-cli.exe");
    mgr.update_binaries(mt_service::agent_session::DriverBinaryConfig {
        codex_path: Some(missing.clone()),
        claude_path: Some(missing.clone()),
        agy_path: Some(missing),
        pi_path: None,
    });
    let created = mgr.create_session(CreateSessionRequest {
        project_id: "p1".into(),
        driver: AgentDriverKind::ClaudeStream,
        cwd: root,
        worktree_branch: None,
        model: None,
        effort: None,
        permission_mode: PermissionMode::Manual,
        warm_connect: false,
        ephemeral: true,
    });
    let id = created.id.clone();
    struct Host(Entity<AgentSessionView>);
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }
    let (host, vcx) = cx.add_window_view(|window, cx| {
        Host(store.update(cx, |s, cx| {
            s.open_agent_pane("p1", created.id.clone(), None, window, cx);
            s.agent_view(&created.id).unwrap().clone()
        }))
    });
    let view = host.read_with(&*vcx, |h, _| h.0.clone());
    (view, vcx, mgr, id, store)
}

fn notice_texts(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>) -> Vec<String> {
    view.read_with(&*vcx, |v, _| {
        v.composer_notices
            .ordered()
            .into_iter()
            .map(|n| n.text.clone())
            .collect()
    })
}

/// R1#46：`/btw 问题` 从最新一条已结束的回复分叉，分叉开在源会话右侧新分出的一格，问题发到分叉；
/// 源会话不多回合、不排队，草稿清掉。还没有回复时拒绝并提示；带附件时拒绝；菜单选中只补全。
#[gpui::test]
fn 侧聊_btw_分叉到右侧一格_问题发到分叉_源会话不动(
    cx: &mut gpui::TestAppContext,
) {
    let (view, vcx, mgr, id, store) = open_project_view(cx);
    settle(vcx, &view);

    // 还没有回复：拒绝，草稿留着
    set_composer(vcx, &view, "/btw 先问一句");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert_eq!(
        notice_texts(vcx, &view),
        [t("agentSession", "sideChatNoReply").to_string()]
    );
    assert_eq!(composer_text(vcx, &view), "/btw 先问一句");
    assert_eq!(mgr.all_snapshots().len(), 1, "没有分叉");

    // 一个结束了的回合
    mgr.apply_driver_events_batch(
        &id,
        vec![
            DriverEvent::TurnStarted {
                turn_id: "t1".into(),
                user_submission: Some(ComposerSubmission {
                    text: "第一问".into(),
                    ..ComposerSubmission::default()
                }),
                now_ms: 1_000,
            },
            DriverEvent::TextDelta {
                item_id: "a1".into(),
                delta: "第一答".into(),
            },
            DriverEvent::TurnCompleted {
                outcome: mt_app_core::agent_session::TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 2_000,
            },
        ],
    );
    settle(vcx, &view);
    let source_turns = mgr.snapshot(&id).unwrap().turns.len();

    // 菜单里选中 /btw 只补全成「/btw 」，不执行
    set_composer(vcx, &view, "");
    vcx.simulate_input("/bt");
    let menu_has_btw = view.read_with(&*vcx, |v, _| {
        v.completion
            .as_ref()
            .is_some_and(|p| p.items.iter().any(|i| i.label == "/btw"))
    });
    assert!(menu_has_btw, "菜单里有 /btw");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert_eq!(composer_text(vcx, &view), "/btw ");
    assert_eq!(mgr.all_snapshots().len(), 1, "只补全，不分叉");

    vcx.simulate_input("这个函数为什么慢？");
    vcx.simulate_keystrokes("enter");
    settle(vcx, &view);

    let all = mgr.all_snapshots();
    assert_eq!(all.len(), 2, "分叉出一个新会话");
    let fork = all.iter().find(|s| s.id != id).unwrap();
    assert_eq!(fork.forked_from.as_ref().unwrap().source_id, id.as_str());
    let asked = |st: &mt_app_core::agent_session::AgentThreadState| {
        st.queued_prompts.iter().any(|q| q.text == "这个函数为什么慢？")
            || st.turns.iter().flat_map(|t| t.items.iter()).any(|it| {
                matches!(it, TimelineItem::UserMessage { text, .. } if text == "这个函数为什么慢？")
            })
    };
    assert!(asked(&mgr.snapshot(&fork.id).unwrap()), "问题发到分叉里");
    let source = mgr.snapshot(&id).unwrap();
    assert_eq!(source.turns.len(), source_turns, "源会话不多回合");
    assert!(
        source.queued_prompts.is_empty() && !asked(&source),
        "源会话不收这个问题"
    );
    assert_eq!(composer_text(vcx, &view), "", "发出去了清草稿");

    // 分叉开在源会话旁边新分出的一格（不是同一格里的页签）
    let (src_pane, fork_pane) = (id.tracker_id(), fork.id.tracker_id());
    store.read_with(&*vcx, |s, _| {
        let state = s.project_state("p1").unwrap();
        let panel = state.panel_id_of_pane(&src_pane).unwrap();
        assert_eq!(
            state.panel_id_of_pane(&fork_pane),
            Some(panel),
            "同一个面板"
        );
        let layout = &state.panels.iter().find(|p| p.id == panel).unwrap().layout;
        match layout {
            crate::tree::SplitNode::Split {
                direction,
                children,
                ..
            } => {
                assert_eq!(*direction, crate::tree::SplitDirection::Horizontal);
                assert_eq!(children.len(), 2, "左右两格");
                assert!(children[0].pane(&src_pane).is_some(), "源会话在左");
                assert!(children[1].pane(&fork_pane).is_some(), "分叉在右");
            }
            other => panic!("应当分屏：{other:?}"),
        }
    });

    // 草稿里带附件：拒绝
    view.update(&mut *vcx, |v, _| {
        v.attachments.push(MessageAttachment::FileMention {
            path: "src/main.rs".into(),
            display: "main.rs".into(),
        });
    });
    set_composer(vcx, &view, "/side 带文件");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert!(
        notice_texts(vcx, &view).contains(&t("agentSession", "sideChatTextOnly").to_string()),
        "只带文字"
    );
    assert_eq!(mgr.all_snapshots().len(), 2);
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
    mgr.apply_driver_events_batch(
        &id,
        vec![DriverEvent::ThreadGoalUpdated {
            goal: Some(goal.clone()),
        }],
    );
    settle(vcx, &view);
    assert!(drawn(vcx, "agent-goal-resume"));
    assert!(!drawn(vcx, "agent-goal-pause"));
    goal.status = ThreadGoalStatus::Complete;
    mgr.apply_driver_events_batch(
        &id,
        vec![DriverEvent::ThreadGoalUpdated { goal: Some(goal) }],
    );
    settle(vcx, &view);
    assert!(!drawn(vcx, "agent-goal-banner"), "完成的目标不出横幅");
}

/// 一个已经结束的回合（会话闲着）。
fn finish_turn(mgr: &Arc<AgentSessionManager>, id: &AgentSessionId, text: &str) {
    mgr.apply_driver_events_batch(
        id,
        vec![
            DriverEvent::TurnStarted {
                turn_id: format!("t-{text}"),
                user_submission: Some(ComposerSubmission {
                    text: text.into(),
                    ..ComposerSubmission::default()
                }),
                now_ms: 1_000,
            },
            DriverEvent::TextDelta {
                item_id: format!("a-{text}"),
                delta: "好了".into(),
            },
            DriverEvent::TurnCompleted {
                outcome: mt_app_core::agent_session::TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 2_000,
            },
        ],
    );
}

fn suggest(mgr: &Arc<AgentSessionManager>, id: &AgentSessionId, text: &str) {
    mgr.apply_driver_events_batch(
        id,
        vec![DriverEvent::PromptSuggestion(
            mt_app_core::agent_session::PromptSuggestion {
                id: format!("u-{text}"),
                text: text.into(),
            },
        )],
    );
}

fn placeholder(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>) -> String {
    view.read_with(&*vcx, |v, _| v.last_placeholder_text.clone())
}

/// R1#42（照 orca `suggestionReaders`）：只把正显示着的会话报给管理器当提示建议的读者，后台会话
/// 不生成（Claude 暂停、Codex 不采样）—— 同一格里只算活动页签，分屏两格都算，最大化只算铺满的
/// 那一格，切到别的项目谁都不算。
#[gpui::test]
fn 提示建议_只把正显示着的会话报给管理器当读者(cx: &mut gpui::TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(gpui_component::init);
    cx.update(toast::init);
    cx.update(crate::menu::init);
    let root = std::env::temp_dir().to_string_lossy().into_owned();
    let config = mt_config::AppConfig {
        projects: vec![
            mt_config::ProjectConfig::new("p1", "readers-a", &root),
            mt_config::ProjectConfig::new("p2", "readers-b", &root),
        ],
        last_active_project_id: Some("p1".into()),
        ..Default::default()
    };
    let store = cx.new(|cx| AppStore::git_test_store(config, cx));
    cx.update(|cx| AppStore::set_global(store.clone(), cx));
    let mgr = store.read_with(cx, |s, _| s.agent_manager());
    let session = |driver| {
        mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        })
        .id
    };
    let a = session(AgentDriverKind::ClaudeStream);
    let b = session(AgentDriverKind::CodexAppServer);
    let c = session(AgentDriverKind::CodexAppServer);
    let readers = |vcx: &mut gpui::VisualTestContext| -> Vec<&'static str> {
        vcx.run_until_parked();
        [(&a, "a"), (&b, "b"), (&c, "c")]
            .into_iter()
            .filter(|(id, _)| mgr.is_prompt_suggestion_reader(id))
            .map(|(_, name)| name)
            .collect()
    };
    let vcx = cx.add_empty_window();
    assert!(readers(vcx).is_empty(), "还没挂进 pane：谁都不算");

    // 同一格两个页签：只算活动的那个
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| {
            s.open_agent_pane("p1", a.clone(), None, window, cx);
            s.open_agent_pane("p1", b.clone(), None, window, cx);
        });
    });
    assert_eq!(readers(vcx), ["b"]);
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| {
            s.activate_pane("p1", &a.tracker_id(), window, cx)
        });
    });
    assert_eq!(readers(vcx), ["a"], "切页签");

    // 分出右侧一格：两格都显示
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| {
            s.open_agent_pane_beside("p1", c.clone(), &a.tracker_id(), window, cx);
        });
    });
    assert_eq!(readers(vcx), ["a", "c"], "分屏两格都在看");

    // 最大化右侧那格：只算它；还原后两格都算
    vcx.update(|_, cx| {
        store.update(cx, |s, cx| {
            s.toggle_maximized_leaf("p1", &c.tracker_id(), cx)
        });
    });
    assert_eq!(readers(vcx), ["c"], "最大化");
    vcx.update(|_, cx| {
        store.update(cx, |s, cx| {
            s.toggle_maximized_leaf("p1", &c.tracker_id(), cx)
        });
    });
    assert_eq!(readers(vcx), ["a", "c"]);

    // 切到别的项目：谁都不算；切回来恢复
    vcx.update(|_, cx| store.update(cx, |s, cx| s.set_active_project("p2", cx)));
    assert!(readers(vcx).is_empty(), "别的项目");
    vcx.update(|_, cx| store.update(cx, |s, cx| s.set_active_project("p1", cx)));
    assert_eq!(readers(vcx), ["a", "c"]);
}

/// R1#42：回合结束后 agent 猜的下一句显示成空输入框的占位；Tab / → 把它填进草稿（不发送）；
/// 有草稿、新回合开始、关掉设置时都不显示。输入框里不画 Tab 键帽（用户拍板去掉）。
#[gpui::test]
fn 提示建议_占位显示_tab_右键接受_不发送(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    finish_turn(&mgr, &id, "第一问");
    suggest(&mgr, &id, "跑一下全部测试");
    settle(vcx, &view);
    set_composer(vcx, &view, "");
    settle(vcx, &view);
    assert_eq!(placeholder(vcx, &view), "跑一下全部测试");
    let turns = mgr.snapshot(&id).unwrap().turns.len();

    // Tab 接受：填进草稿、不发送
    vcx.simulate_keystrokes("tab");
    vcx.run_until_parked();
    assert_eq!(composer_text(vcx, &view), "跑一下全部测试");
    assert_eq!(mgr.snapshot(&id).unwrap().turns.len(), turns, "不发送");
    assert!(queued_texts(&mgr, &id).is_empty());
    // 有草稿时 Tab 照常（不再填一遍）
    vcx.simulate_keystrokes("tab");
    vcx.run_until_parked();
    assert!(composer_text(vcx, &view).starts_with("跑一下全部测试"));
    assert_eq!(composer_text(vcx, &view).matches("跑一下").count(), 1);

    // → 也接受
    set_composer(vcx, &view, "");
    settle(vcx, &view);
    vcx.simulate_keystrokes("right");
    vcx.run_until_parked();
    assert_eq!(composer_text(vcx, &view), "跑一下全部测试");

    // 关掉设置：不显示，Tab 不填
    set_composer(vcx, &view, "");
    vcx.update(|_, cx| {
        AppStore::global(cx).update(cx, |s, cx| s.set_chat_prompt_suggestions(false, cx));
    });
    settle(vcx, &view);
    assert_ne!(placeholder(vcx, &view), "跑一下全部测试");
    vcx.simulate_keystrokes("tab");
    vcx.run_until_parked();
    assert_ne!(
        composer_text(vcx, &view),
        "跑一下全部测试",
        "关设置后 Tab 不填"
    );
    set_composer(vcx, &view, "");
    assert!(
        mgr.snapshot(&id).unwrap().prompt_suggestion.is_none(),
        "关设置作废建议"
    );
    vcx.update(|_, cx| {
        AppStore::global(cx).update(cx, |s, cx| s.set_chat_prompt_suggestions(true, cx));
    });

    // 新回合开始：作废
    suggest(&mgr, &id, "提交");
    settle(vcx, &view);
    assert_eq!(placeholder(vcx, &view), "提交");
    start_turn(&mgr, &id, "第二问");
    settle(vcx, &view);
    assert_ne!(placeholder(vcx, &view), "提交");
    vcx.simulate_keystrokes("tab");
    vcx.run_until_parked();
    assert_ne!(composer_text(vcx, &view), "提交");
}

/// R3#41：助手正文里的 `$…$` 画成行内公式、`$$…$$` 画成居中的展示式；价格那样的 `$` 文字
/// 不当公式（定界判断见 mt-app-core `math_markup` 的单测）。
#[gpui::test]
fn 助手正文里的公式画出来(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    mgr.apply_driver_events_batch(
        &id,
        vec![
            DriverEvent::TurnStarted {
                turn_id: "t1".into(),
                user_submission: Some(ComposerSubmission {
                    text: "推一下".into(),
                    ..ComposerSubmission::default()
                }),
                now_ms: 1_000,
            },
            DriverEvent::TextDelta {
                item_id: "a1".into(),
                delta: "面积是 $\\pi r^2$，花了 $5 和 $10。\n\n$$\n\\int_0^1 x^2\\,dx = \\frac{1}{3}\n$$\n".into(),
            },
            DriverEvent::TurnCompleted {
                outcome: mt_app_core::agent_session::TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 2_000,
            },
        ],
    );
    settle(vcx, &view);
    settle(vcx, &view);
    assert!(drawn(vcx, "agent-math-inline"), "行内公式");
    assert!(drawn(vcx, "agent-math-block"), "展示式公式");
    let block = vcx.debug_bounds("agent-math-block").unwrap();
    let inline = vcx.debug_bounds("agent-math-inline").unwrap();
    assert!(inline.size.height < block.size.height, "行内比展示式矮");
}
