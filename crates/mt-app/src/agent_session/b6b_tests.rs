//! B6b 补齐项的视图测试（模型弹层旧模型折叠 R1#9、输入卡闪一次 R1#51 等）。单放一个文件，
//! 免得与输入框那几个大文件的并行改动撞车。

use gpui::{AppContext as _, TestAppContext};
use mt_app_core::agent_session::{
    AgentDriverKind, DriverEvent, ModelOption, ModelPickerRow, PermissionMode,
};
use mt_service::agent_session::CreateSessionRequest;

use super::AgentSessionView;
use crate::store::AppStore;

fn model(id: &str, resolved: Option<&str>) -> ModelOption {
    ModelOption {
        id: id.into(),
        label: id.into(),
        resolved_id: resolved.map(String::from),
        ..Default::default()
    }
}

fn ids(rows: &[ModelPickerRow]) -> Vec<String> {
    rows.iter()
        .map(|r| match r {
            ModelPickerRow::Model(m) => m.id.clone(),
            ModelPickerRow::LegacyToggle { total, expanded } => {
                format!("<toggle {total} {expanded}>")
            }
        })
        .collect()
}

/// R1#9：不搜时同族短别名（`opus` → `claude-opus-5-5`）不列、被覆盖的旧别名折进「More models (N)」；
/// 高亮切换行按 Enter 展开、弹层不关；搜索时隐藏的也列出、不折叠；绘制不出错。
#[gpui::test]
fn r1_9_模型弹层折叠旧模型_隐藏同族别名_搜索时全出(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(gpui_component::init);
    cx.update(crate::toast::init);
    cx.update(crate::menu::init);
    let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
    cx.update(|cx| AppStore::set_global(store.clone(), cx));
    let mgr = store.read_with(cx, |s, _| s.agent_manager());
    let created = mgr.create_session(CreateSessionRequest {
        project_id: "p1".into(),
        driver: AgentDriverKind::ClaudeStream,
        cwd: std::env::temp_dir(),
        worktree_branch: None,
        model: Some("default".into()),
        effort: None,
        permission_mode: PermissionMode::Manual,
        warm_connect: false,
        ephemeral: true,
    });
    mgr.apply_driver_events_batch(
        &created.id,
        vec![DriverEvent::Initialized {
            cli_session_id: Some("cli-r19".into()),
            model: Some("default".into()),
            effort: None,
            permission_mode: None,
            models: vec![
                model("default", None),
                model("opus", Some("claude-opus-5-5")),
                model("claude-opus-5-5", Some("claude-opus-5-5")),
                model("sonnet", None),
                model("claude-sonnet-5-0", None),
            ],
            efforts: vec![],
            commands: vec![],
            skills: vec![],
        }],
    );
    let (view, vcx) = cx.add_window_view(|window, cx| {
        AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
    });
    let rows = |vcx: &mut gpui::VisualTestContext| {
        view.update(vcx, |v, cx| {
            let state = v.snapshot(cx).expect("会话快照");
            v.model_rows(&state, cx)
        })
    };

    vcx.update(|window, cx| view.update(cx, |v, cx| v.toggle_model_popover(window, cx)));
    assert_eq!(
        ids(&rows(vcx)),
        vec![
            "default",
            "claude-opus-5-5",
            "claude-sonnet-5-0",
            "<toggle 1 false>"
        ]
    );
    assert_eq!(
        view.read_with(&*vcx, |v, _| v.model_highlight),
        0,
        "高亮落在当前模型上"
    );
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });

    // 高亮切换行、Enter：展开，弹层不关
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.model_highlight = 3;
            v.confirm_model_highlight(window, cx);
        })
    });
    assert_eq!(
        ids(&rows(vcx)),
        vec![
            "default",
            "claude-opus-5-5",
            "claude-sonnet-5-0",
            "sonnet",
            "<toggle 1 true>"
        ]
    );
    assert!(view.read_with(&*vcx, |v, _| v.model_popover_open));
    assert_eq!(
        view.read_with(&*vcx, |v, _| v.model_highlight),
        4,
        "高亮留在切换行上"
    );
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });

    // 搜索：隐藏的别名也列出、不折叠
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.model_search_input
                .update(cx, |inp, cx| inp.set_value("opus".to_string(), window, cx));
        })
    });
    assert_eq!(ids(&rows(vcx)), vec!["opus", "claude-opus-5-5"]);

    // 每次打开弹层重来：收起
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.toggle_model_popover(window, cx);
            v.toggle_model_popover(window, cx);
        })
    });
    assert_eq!(
        ids(&rows(vcx)).last().cloned(),
        Some("<toggle 1 false>".to_string())
    );
}

/// R1#51：「Add to chat」把文字交给输入框时输入卡闪一次（记下起点、画得出阴影），再触发从头来。
#[gpui::test]
fn r1_51_add_to_chat_输入卡闪一次(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(gpui_component::init);
    cx.update(crate::toast::init);
    cx.update(crate::menu::init);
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
        ephemeral: true,
    });
    let (view, vcx) = cx.add_window_view(|window, cx| {
        AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
    });
    assert!(view.read_with(&*vcx, |v, _| v.composer_glow_at.is_none()));
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.append_quote_to_composer("引用这一段", window, cx)
        });
        let _ = window.draw(cx);
    });
    let first = view
        .read_with(&*vcx, |v, _| v.composer_glow_at)
        .expect("闪一次");
    let text = view.read_with(&*vcx, |v, cx| v.composer_input.read(cx).value().to_string());
    assert!(text.contains("> 引用这一段"), "{text}");
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.append_quote_to_composer("再来一段", window, cx)
        });
        let _ = window.draw(cx);
    });
    let second = view.read_with(&*vcx, |v, _| v.composer_glow_at).unwrap();
    assert!(second >= first, "再触发从头来");
}

/// B6 遗留：子代理还在跑时 sheet 正文贴着底就跟着新内容滚到底；用户往上翻过就不抢滚动。
#[gpui::test]
fn b6_子代理sheet贴底跟随新内容_翻上去不抢(cx: &mut TestAppContext) {
    use mt_app_core::agent_session::ComposerSubmission;
    cx.background_executor.allow_parking();
    cx.update(gpui_component::init);
    cx.update(crate::toast::init);
    cx.update(crate::menu::init);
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
        ephemeral: true,
    });
    let id = created.id.clone();
    let paragraphs = |from: usize, n: usize| -> String {
        (from..from + n)
            .map(|i| format!("第 {i} 段子代理输出。\n\n"))
            .collect()
    };
    let delta = |text: String| DriverEvent::SubagentContent {
        parent_tool_use_id: "task-a".into(),
        event: Box::new(DriverEvent::TextDelta {
            item_id: "a-text".into(),
            delta: text,
        }),
    };
    mgr.apply_driver_events_batch(
        &id,
        vec![
            DriverEvent::TurnStarted {
                turn_id: "t-sub".into(),
                user_submission: Some(ComposerSubmission {
                    text: "派一个子代理".into(),
                    attachments: vec![],
                    steer: false,
                    reply_to: None,
                }),
                now_ms: 1000,
            },
            DriverEvent::ToolStarted {
                item_id: "task-a".into(),
                name: "Task".into(),
                summary: "Explore repo".into(),
                input_json: r#"{"prompt":"look","description":"Explore repo"}"#.into(),
                file_diff: None,
                started_at_ms: Some(1000),
                parent_tool_use_id: None,
            },
            delta(paragraphs(0, 60)),
        ],
    );
    let (view, vcx) = cx.add_window_view(|window, cx| {
        AgentSessionView::new(id.clone(), store.clone(), mgr.clone(), window, cx)
    });
    // Markdown 正文在后台解析：画一帧、等解析完、再画两帧（第二帧才用上新的最大可滚距离）
    let draw = |vcx: &mut gpui::VisualTestContext| {
        for _ in 0..3 {
            vcx.update(|window, cx| {
                view.update(cx, |_, cx| cx.notify());
                let _ = window.draw(cx);
            });
            vcx.run_until_parked();
        }
    };
    // (已往下滚的距离, 最大可滚距离)
    let pos = |vcx: &mut gpui::VisualTestContext| {
        view.read_with(&*vcx, |v, _| {
            let s = &v.subagent_sheet.scroll;
            (-f32::from(s.offset().y), f32::from(s.max_offset().y))
        })
    };
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.open_subagent_sheet("task-a", window, cx));
    });
    draw(vcx);
    let (scrolled, max) = pos(vcx);
    assert!(max > 0.0, "内容要超过一屏：{max}");
    assert!((max - scrolled).abs() < 1.0, "打开在底部：{scrolled}/{max}");

    // 贴着底：新内容进来跟着滚到底
    mgr.apply_driver_events_batch(&id, vec![delta(paragraphs(60, 30))]);
    draw(vcx);
    let (scrolled2, max2) = pos(vcx);
    assert!(max2 > max, "内容变长：{max} → {max2}");
    assert!(
        (max2 - scrolled2).abs() < 1.0,
        "跟到新底：{scrolled2}/{max2}"
    );

    // 往上翻：不抢
    view.read_with(&*vcx, |v, _| {
        v.subagent_sheet
            .scroll
            .set_offset(gpui::point(gpui::px(0.), gpui::px(-40.)))
    });
    mgr.apply_driver_events_batch(&id, vec![delta(paragraphs(90, 30))]);
    draw(vcx);
    let (scrolled3, max3) = pos(vcx);
    assert!(max3 > max2);
    assert!(
        (scrolled3 - 40.0).abs() < 1.0,
        "翻上去后停在原处：{scrolled3}/{max3}"
    );
}
