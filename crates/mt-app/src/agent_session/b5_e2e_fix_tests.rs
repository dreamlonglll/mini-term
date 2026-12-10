//! B5 隐藏桌面 E2E 发现的问题的回归测试（点图即崩、PageUp 步长、NEW 分隔线、链接 / 图片布局等）。
//!
//! 与 `e2e_fix_tests` 同一路子：尽量经真实事件链路（鼠标点击、`simulate_keystrokes`、页签切换）走到。

use super::*;
use mt_app_core::agent_session::{AgentDriverKind, DriverEvent, ToolStatus, TurnOutcome};
use mt_service::agent_session::CreateSessionRequest;

fn init_app(cx: &mut gpui::TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(gpui_component::init);
    cx.update(toast::init);
    cx.update(crate::menu::init);
    cx.update(crate::hotkeys::bind_keys);
}

fn new_session(mgr: &Arc<AgentSessionManager>, cwd: PathBuf) -> AgentSessionId {
    mgr.create_session(CreateSessionRequest {
        project_id: "p1".into(),
        driver: AgentDriverKind::ClaudeStream,
        cwd,
        worktree_branch: None,
        model: None,
        effort: None,
        permission_mode: PermissionMode::Manual,
        warm_connect: false,
        ephemeral: true,
    })
    .id
}

/// 独立视图（会话没挂进项目布局，视作可见）。
fn open_view(
    cx: &mut gpui::TestAppContext,
    cwd: PathBuf,
) -> (
    Entity<AgentSessionView>,
    &mut gpui::VisualTestContext,
    Arc<AgentSessionManager>,
    AgentSessionId,
) {
    init_app(cx);
    let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
    cx.update(|cx| AppStore::set_global(store.clone(), cx));
    let mgr = store.read_with(cx, |s, _| s.agent_manager());
    let id = new_session(&mgr, cwd);
    let (view, vcx) = cx.add_window_view(|window, cx| {
        AgentSessionView::new(id.clone(), store.clone(), mgr.clone(), window, cx)
    });
    (view, vcx, mgr, id)
}

fn finished_turn(mgr: &Arc<AgentSessionManager>, id: &AgentSessionId, user: &str, answer: &str) {
    mgr.apply_driver_events_batch(
        id,
        vec![
            DriverEvent::TurnStarted {
                turn_id: format!("t-{user}"),
                user_submission: Some(ComposerSubmission {
                    text: user.into(),
                    ..ComposerSubmission::default()
                }),
                now_ms: 1000,
            },
            DriverEvent::TextDelta {
                item_id: format!("a-{user}"),
                delta: answer.into(),
            },
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 2000,
            },
        ],
    );
}

/// 连画几帧并让后台任务（读图、解码）跑完。
fn frames(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>, n: usize) {
    for _ in 0..n {
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
    }
}

/// 一张 `w×h` 的纯色 PNG（每次新建目录，避免资源缓存串到别的用例）。
fn temp_png(tag: &str, name: &str, w: u32, h: u32) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mt-b5-e2e-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    image::RgbaImage::from_pixel(w, h, image::Rgba([40, 120, 200, 255]))
        .save_with_format(&path, image::ImageFormat::Png)
        .unwrap();
    path
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// 最后一条助手回复所在行的 key。
fn last_assistant_key(
    vcx: &mut gpui::VisualTestContext,
    view: &Entity<AgentSessionView>,
) -> String {
    view.read_with(&*vcx, |v, _| {
        v.cached_rows
            .iter()
            .rev()
            .find(|r| matches!(r, TimelineRow::AssistantMessage { .. }))
            .map(|r| r.row_key().to_string())
            .expect("有助手回复行")
    })
}

fn lightbox_index(
    vcx: &mut gpui::VisualTestContext,
    view: &Entity<AgentSessionView>,
) -> Option<usize> {
    view.read_with(&*vcx, |v, cx| {
        v.media_lightbox
            .as_ref()
            .and_then(|lb| lb.read(cx).gallery_index())
    })
}

/// P0：点回复里的本地图片 → 查看器打开（以前在点击回调里 `use_asset`，debug 断言直接中止进程）；
/// 同一行两张图不随行高拉伸；查看器里 → 翻到第二张。
#[gpui::test]
fn 点回复里的图片打开查看器不崩且能翻页(cx: &mut gpui::TestAppContext) {
    let wide = temp_png("reply", "wide.png", 240, 60);
    let tall = temp_png("reply", "tall.png", 60, 180);
    let (view, vcx, mgr, id) = open_view(cx, std::env::temp_dir());
    let md = format!(
        "看这两张：\n\n![宽图]({}) ![高图]({})\n\n就这些。",
        wide.display().to_string().replace('\\', "/"),
        tall.display().to_string().replace('\\', "/")
    );
    finished_turn(&mgr, &id, "截图", &md);
    vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
    frames(vcx, &view, 4);

    let key = last_assistant_key(vcx, &view);
    let wide_sel = leak(format!("{key}-seg1-img-0"));
    let tall_sel = leak(format!("{key}-seg1-img-1"));
    let wide_box = vcx.debug_bounds(wide_sel).expect("宽图画出来了");
    let tall_box = vcx.debug_bounds(tall_sel).expect("高图画出来了");
    // 同一行：宽图高度只由宽 × 比例定（240×60 → 60px 高），不被拉到高图的 180px
    assert!(
        (f32::from(wide_box.size.height) - 60.0).abs() <= 2.5,
        "宽图不随行高拉伸：{:?}",
        wide_box.size
    );
    assert!(
        f32::from(tall_box.size.height) > 150.0,
        "高图照原比例：{:?}",
        tall_box.size
    );

    vcx.simulate_click(wide_box.center(), gpui::Modifiers::none());
    frames(vcx, &view, 3);
    assert_eq!(lightbox_index(vcx, &view), Some(0), "查看器打开在第一张");

    vcx.simulate_keystrokes("right");
    frames(vcx, &view, 3);
    assert_eq!(lightbox_index(vcx, &view), Some(1), "→ 翻到第二张");
    vcx.simulate_keystrokes("left");
    frames(vcx, &view, 3);
    assert_eq!(lightbox_index(vcx, &view), Some(0), "← 翻回第一张");
}

/// P0：点输入框里的图片附件缩略图同样不崩，查看器以附件组为画廊。
#[gpui::test]
fn 点输入框附件缩略图打开查看器不崩(cx: &mut gpui::TestAppContext) {
    let a = temp_png("att", "a.png", 80, 60);
    let b = temp_png("att", "b.png", 64, 64);
    let (view, vcx, _mgr, _id) = open_view(cx, std::env::temp_dir());
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            for p in [&a, &b] {
                v.attachments.push(MessageAttachment::LocalImage {
                    path: p.to_string_lossy().into_owned(),
                    name: p.file_name().unwrap().to_string_lossy().into_owned(),
                });
            }
            cx.notify();
        });
    });
    vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
    frames(vcx, &view, 4);
    let thumb = vcx
        .debug_bounds("agent-img-att-1")
        .expect("第二张缩略图画出来了");
    vcx.simulate_click(thumb.center(), gpui::Modifiers::none());
    frames(vcx, &view, 3);
    assert_eq!(lightbox_index(vcx, &view), Some(1), "从点的那张开始");
    vcx.simulate_keystrokes("left");
    frames(vcx, &view, 3);
    assert_eq!(lightbox_index(vcx, &view), Some(0), "← 翻到第一张");
}

/// 重启后（新视图、只测了视口 + 上方 overdraw）在底部按 PageUp：最终走够视口的 7/8，
/// 不能越过没测的行按 0 高落点（B5 E2E：只上翻约 437px）。
#[gpui::test]
fn 重启后底部pageup走够一屏的八分之七(cx: &mut gpui::TestAppContext) {
    init_app(cx);
    let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
    cx.update(|cx| AppStore::set_global(store.clone(), cx));
    let mgr = store.read_with(cx, |s, _| s.agent_manager());
    let id = new_session(&mgr, std::env::temp_dir());
    for i in 0..40 {
        finished_turn(
            &mgr,
            &id,
            &format!("问题 {i}"),
            &format!("第 {i} 条回答。\n\n{}", "一段话。".repeat(30)),
        );
    }
    // 会话已有历史时才建视图 = 重启后打开
    let (view, vcx) = cx.add_window_view(|window, cx| {
        AgentSessionView::new(id.clone(), store.clone(), mgr.clone(), window, cx)
    });
    vcx.simulate_resize(gpui::size(px(900.0), px(900.0)));
    for _ in 0..3 {
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
    }
    let (list, viewport) = view.read_with(&*vcx, |v, cx| {
        let sc = v.scroller_state.read(cx);
        (sc.list_state().clone(), sc.viewport_height())
    });
    assert!(viewport > 300.0, "时间线有高度：{viewport}");
    assert!(list.is_following_tail(), "打开时贴底跟随");
    let top_ix = list.logical_scroll_top().item_ix;
    let before = list.bounds_for_item(top_ix).expect("顶行量过").top();

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.timeline_focus.focus(window, cx));
    });
    vcx.simulate_keystrokes("pageup");
    for _ in 0..8 {
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
    }
    assert!(
        !view.read_with(&*vcx, |v, cx| v
            .scroller_state
            .read(cx)
            .has_pending_scroll()),
        "分帧滚动走完了"
    );
    let after = list.bounds_for_item(top_ix).expect("原顶行仍可定位").top();
    let moved = f32::from(after - before);
    let Some(ReaderScroll::By(expected)) = reader_scroll_for_key("pageup", false, false, viewport)
    else {
        panic!("pageup 有步长");
    };
    assert!(
        (moved + expected).abs() <= 2.0,
        "PageUp 走了 {moved}px，应为 {}px（视口 {viewport}）",
        -expected
    );
}

/// 只把「活动页签」那个会话视图画出来的根视图（模拟工作区：隐藏的页签不画）。
struct ActiveTabRoot {
    store: Entity<AppStore>,
    sids: Vec<AgentSessionId>,
    _sub: gpui::Subscription,
}

impl Render for ActiveTabRoot {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store.read(cx);
        let shown = self
            .sids
            .iter()
            .find(|sid| store.is_agent_pane_visible(sid))
            .and_then(|sid| store.agent_view(sid).cloned());
        div().size_full().children(shown)
    }
}

/// NEW 分隔线：两个会话同在一组页签里，切到别的页签离开 → 离开期间来了新回复 → 点回来，
/// NEW 画在离开后新到的第一行前。窗口始终不激活（隐藏桌面就是这样），页签这条路要独立成立。
#[gpui::test]
fn 切页签离开再回来出new分隔线(cx: &mut gpui::TestAppContext) {
    init_app(cx);
    let root_dir = std::env::temp_dir();
    let config = mt_config::AppConfig {
        projects: vec![mt_config::ProjectConfig::new(
            "p1",
            "b5-new-proj",
            root_dir.to_string_lossy().into_owned(),
        )],
        last_active_project_id: Some("p1".into()),
        ..Default::default()
    };
    let store = cx.new(|cx| AppStore::git_test_store(config, cx));
    cx.update(|cx| AppStore::set_global(store.clone(), cx));
    let mgr = store.read_with(cx, |s, _| s.agent_manager());
    let a = new_session(&mgr, root_dir.clone());
    let b = new_session(&mgr, root_dir.clone());
    finished_turn(&mgr, &a, "第一问", "第一答。");

    let sids = vec![a.clone(), b.clone()];
    let (_root, vcx) = cx.add_window_view(|window, cx| {
        for sid in &sids {
            store.update(cx, |s, cx| {
                s.open_agent_pane("p1", sid.clone(), None, window, cx);
            });
        }
        let sub = cx.observe(&store, |_, _, cx| cx.notify());
        ActiveTabRoot {
            store: store.clone(),
            sids: sids.clone(),
            _sub: sub,
        }
    });
    vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
    // 隐藏桌面：窗口从来不是激活的
    vcx.deactivate_window();
    let view_a = store.read_with(&*vcx, |s, _| s.agent_view(&a).unwrap().clone());
    let pane = |sid: &AgentSessionId| sid.tracker_id();
    let draw = |vcx: &mut gpui::VisualTestContext| {
        for _ in 0..3 {
            vcx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            vcx.run_until_parked();
        }
    };
    // 先在 A 上读到最新
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| s.activate_pane("p1", &pane(&a), window, cx));
    });
    draw(vcx);
    assert!(store.read_with(&*vcx, |s, _| s.is_agent_pane_visible(&a)));

    // 切到 B 离开
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| s.activate_pane("p1", &pane(&b), window, cx));
    });
    draw(vcx);
    assert!(
        !store.read_with(&*vcx, |s, _| s.is_agent_pane_visible(&a)),
        "A 已隐藏"
    );

    // 离开期间 A 来了新回复（与真机一样经 store 广播）
    finished_turn(&mgr, &a, "第二问", "离开期间到的回答。");
    vcx.update(|_, cx| {
        store.update(cx, |_, cx| {
            cx.emit(StoreEvent::AgentSessionsChanged);
            cx.emit(StoreEvent::AgentSessionContentChanged);
        });
    });
    draw(vcx);

    // 点回 A
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| s.activate_pane("p1", &pane(&a), window, cx));
    });
    draw(vcx);
    let rows = view_a.read_with(&*vcx, |v, _| v.cached_rows.clone());
    let divider = rows
        .iter()
        .position(|r| matches!(r, TimelineRow::NewDivider { .. }))
        .expect("回来后出 NEW 分隔线");
    let next_user = rows[divider + 1..].iter().find_map(|r| match r {
        TimelineRow::UserBubble { text, .. } => Some(text.clone()),
        _ => None,
    });
    assert_eq!(
        next_user.as_deref(),
        Some("第二问"),
        "NEW 画在离开后新到的第一行前"
    );
}

/// 同上，但用真实的工作区（`WorkbenchArea` → `TerminalArea` 叶子，带切页签过渡，旧页签在过渡里还会被画）、
/// 离开时 A 的回合正在跑（思考 + 工具，工作过程行展开着）：离开期间回合结束、工作过程折叠起来，离开时
/// 读到的那几行都不在了 —— 以前按「离开时最后一行」定锚，锚行一折叠就整个不画（B5 E2E：NEW 完全不出现）。
#[gpui::test]
fn 真实工作区里回复写到一半切走再回来出new分隔线(
    cx: &mut gpui::TestAppContext,
) {
    init_app(cx);
    let root_dir = std::env::temp_dir();
    let config = mt_config::AppConfig {
        projects: vec![mt_config::ProjectConfig::new(
            "p1",
            "b5-new-proj2",
            root_dir.to_string_lossy().into_owned(),
        )],
        last_active_project_id: Some("p1".into()),
        ..Default::default()
    };
    let store = cx.new(|cx| AppStore::git_test_store(config, cx));
    cx.update(|cx| AppStore::set_global(store.clone(), cx));
    let terminal_area = cx.new(|cx| crate::terminal_area::TerminalArea::new(store.clone(), cx));
    let workbench = cx.new(|cx| {
        crate::workbench_area::WorkbenchArea::new(store.clone(), terminal_area.clone(), cx)
    });
    cx.update(|cx| crate::workbench_area::install(workbench.clone(), cx));
    struct Shell(Entity<crate::workbench_area::WorkbenchArea>);
    impl Render for Shell {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }
    let (_shell, vcx) = cx.add_window_view(|_, _| Shell(workbench.clone()));
    vcx.simulate_resize(gpui::size(px(1000.0), px(800.0)));
    vcx.deactivate_window();
    let mgr = store.read_with(&*vcx, |s, _| s.agent_manager());
    let a = new_session(&mgr, root_dir.clone());
    let b = new_session(&mgr, root_dir.clone());
    finished_turn(&mgr, &a, "第一问", "第一答。");
    for sid in [&a, &b] {
        vcx.update(|window, cx| {
            store.update(cx, |s, cx| {
                s.open_agent_pane("p1", sid.clone(), None, window, cx);
            });
        });
        vcx.run_until_parked();
    }
    let broadcast = |vcx: &mut gpui::VisualTestContext| {
        vcx.update(|_, cx| {
            store.update(cx, |_, cx| {
                cx.emit(StoreEvent::AgentSessionsChanged);
                cx.emit(StoreEvent::AgentSessionContentChanged);
            });
        });
    };
    let draw = |vcx: &mut gpui::VisualTestContext, n: usize| {
        for _ in 0..n {
            vcx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            vcx.run_until_parked();
        }
    };
    let view_a = store.read_with(&*vcx, |s, _| s.agent_view(&a).unwrap().clone());
    // 在 A 上：发了第二问，回复写了个开头
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| {
            s.activate_pane("p1", &a.tracker_id(), window, cx)
        });
    });
    draw(vcx, 3);
    mgr.apply_driver_events_batch(
        &a,
        vec![
            DriverEvent::TurnStarted {
                turn_id: "t-2".into(),
                user_submission: Some(ComposerSubmission {
                    text: "第二问".into(),
                    ..ComposerSubmission::default()
                }),
                now_ms: 3000,
            },
            DriverEvent::ThinkingDelta {
                item_id: "th-2".into(),
                delta: "想一想。".into(),
            },
            DriverEvent::ThinkingFinished {
                item_id: "th-2".into(),
                duration_ms: Some(800),
            },
            // 工具之间的过程话：回合结束后折进工作过程，不再单独成行
            DriverEvent::TextDelta {
                item_id: "a-2a".into(),
                delta: "我先看看目录。".into(),
            },
            DriverEvent::ToolStarted {
                item_id: "tool-2".into(),
                name: "Bash".into(),
                summary: "ls".into(),
                input_json: r#"{"command":"ls"}"#.into(),
                file_diff: None,
                started_at_ms: Some(3100),
                parent_tool_use_id: None,
            },
        ],
    );
    broadcast(vcx);
    draw(vcx, 3);

    // 切到 B；过渡期间 A 还在被画，同时继续收字
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| {
            s.activate_pane("p1", &b.tracker_id(), window, cx)
        });
    });
    mgr.apply_driver_events_batch(
        &a,
        vec![DriverEvent::ToolOutputDelta {
            item_id: "tool-2".into(),
            delta: "a.txt\n".into(),
        }],
    );
    broadcast(vcx);
    draw(vcx, 2);
    vcx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    draw(vcx, 2);
    // 离开期间：回复写完
    mgr.apply_driver_events_batch(
        &a,
        vec![
            DriverEvent::ToolCompleted {
                item_id: "tool-2".into(),
                output_text: Some("a.txt\n".into()),
                file_diff: None,
                status: ToolStatus::Completed,
                exit_code: Some(0),
                duration_ms: Some(50),
            },
            DriverEvent::TextDelta {
                item_id: "a-2b".into(),
                delta: "离开期间写完的后半段。".into(),
            },
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 5000,
            },
        ],
    );
    broadcast(vcx);
    draw(vcx, 2);
    vcx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    draw(vcx, 2);

    // 点回 A
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| {
            s.activate_pane("p1", &a.tracker_id(), window, cx)
        });
    });
    draw(vcx, 3);
    vcx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    draw(vcx, 2);
    let rows = view_a.read_with(&*vcx, |v, _| v.cached_rows.clone());
    let divider = rows
        .iter()
        .position(|r| matches!(r, TimelineRow::NewDivider { .. }))
        .unwrap_or_else(|| {
            panic!(
                "回来后出 NEW 分隔线：{:?}",
                rows.iter()
                    .map(|r| r.row_key().to_string())
                    .collect::<Vec<_>>()
            )
        });
    assert!(
        rows[divider + 1..]
            .iter()
            .any(|r| matches!(r, TimelineRow::AssistantMessage { raw_markdown, .. } if raw_markdown.contains("后半段"))),
        "NEW 画在离开后才到的最终回复之前"
    );
}

/// 窗口失去激活时页签还显示着：记下离开；之后窗口没报激活（隐藏桌面恒为假），读者直接在会话里
/// 按了一下 —— 这一下就算回来了：离开期间到的内容上方出 NEW，但不滚（读者自己动过了）。
#[gpui::test]
fn 窗口失活后在会话里按下算回来出new分隔线(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view(cx, std::env::temp_dir());
    finished_turn(&mgr, &id, "第一问", "第一答。");
    vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
    frames(vcx, &view, 3);
    vcx.update(|window, _| window.activate_window());
    vcx.run_until_parked();
    vcx.deactivate_window();
    assert!(
        view.read_with(&*vcx, |v, _| v.left_at.is_some() && v.left_by_window),
        "窗口失活记下离开"
    );
    finished_turn(&mgr, &id, "第二问", "窗口失活期间到的回答。");
    frames(vcx, &view, 2);
    let has_divider = |vcx: &mut gpui::VisualTestContext| {
        view.read_with(&*vcx, |v, _| {
            v.cached_rows
                .iter()
                .any(|r| matches!(r, TimelineRow::NewDivider { .. }))
        })
    };
    assert!(!has_divider(vcx), "还没回来，不画");
    // 读者在会话里按了一下（窗口仍未激活）
    vcx.simulate_mouse_down(
        gpui::point(px(450.0), px(200.0)),
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        gpui::point(px(450.0), px(200.0)),
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    frames(vcx, &view, 2);
    assert!(has_divider(vcx), "按下算回来，出 NEW");
    assert!(
        view.read_with(&*vcx, |v, _| v.left_at.is_none() && !v.new_divider_arriving),
        "回来了、且读者动过不再滚"
    );
}

fn composer_notice_texts(
    vcx: &mut gpui::VisualTestContext,
    view: &Entity<AgentSessionView>,
) -> Vec<String> {
    view.read_with(&*vcx, |v, _| {
        v.composer_notices
            .ordered()
            .iter()
            .map(|n| n.text.clone())
            .collect()
    })
}

/// #11：还没有回复时 `/fork` 也列在菜单里，Enter 执行它（提示「还没有可以分叉的回复」），
/// 不会选中模糊命中的技能、也不会当消息发出去。
#[gpui::test]
fn 没有回复时输入fork回车执行分叉命令不选模糊命中的技能(
    cx: &mut gpui::TestAppContext,
) {
    let (view, vcx, mgr, id) = open_view(cx, std::env::temp_dir());
    mgr.apply_driver_events_batch(
        &id,
        vec![DriverEvent::SkillsUpdated(vec![
            mt_app_core::agent_session::SkillOption {
                name: "format-work".into(),
                description: "Format the work".into(),
                scope: "project".into(),
                ..Default::default()
            },
        ])],
    );
    vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
    frames(vcx, &view, 2);
    vcx.update(|window, cx| view.update(cx, |v, cx| v.focus_composer(window, cx)));
    vcx.simulate_input("/fork");
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    let top = view.read_with(&*vcx, |v, _| {
        v.completion
            .as_ref()
            .and_then(|p| p.items.get(p.selected).map(|i| i.label.to_string()))
    });
    assert_eq!(top.as_deref(), Some("/fork"), "菜单里 /fork 排第一、选中");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    let notices = composer_notice_texts(vcx, &view);
    assert!(
        notices
            .iter()
            .any(|t| t == crate::i18n::t("agentSession", "forkCommandNothing")),
        "提示还没有可以分叉的回复：{notices:?}"
    );
    let st = mgr.snapshot(&id).unwrap();
    assert!(
        st.turns.is_empty() && st.queued_prompts.is_empty(),
        "没当消息发出去"
    );
}

/// #12：模型目录里一档推理强度都没有时 `/effort high` 说清楚「当前模型没有可选的推理强度」，
/// 不再报「可选：」后面跟个空列表。
#[gpui::test]
fn 推理强度目录为空时effort命令提示没有可选档位(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view(cx, std::env::temp_dir());
    assert!(
        mgr.snapshot(&id).unwrap().available_efforts.is_empty(),
        "新会话还没有强度目录"
    );
    vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
    frames(vcx, &view, 2);
    vcx.update(|window, cx| view.update(cx, |v, cx| v.focus_composer(window, cx)));
    vcx.simulate_input("/effort high");
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    let notices = composer_notice_texts(vcx, &view);
    assert_eq!(
        notices,
        vec![crate::i18n::t("agentSession", "hostEffortNoLevels").to_string()],
        "只提示没有可选档位"
    );
    let st = mgr.snapshot(&id).unwrap();
    assert!(
        st.turns.is_empty() && st.reasoning_effort.is_none(),
        "没发出去也没改强度"
    );
}

/// #7：约 200px 宽的面板里模型 / 强度弹层夹在面板内，左侧不伸出去被裁掉。
#[gpui::test]
fn 窄面板里模型弹层不伸出面板左侧(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view(cx, std::env::temp_dir());
    let effort = |id: &str| mt_app_core::agent_session::EffortOption {
        id: id.into(),
        label: id.into(),
        description: None,
    };
    mgr.apply_driver_events_batch(
        &id,
        vec![DriverEvent::ConfigOptionsUpdated {
            model: Some("opus".into()),
            effort: Some("high".into()),
            models: Some(vec![mt_app_core::agent_session::ModelOption {
                id: "opus".into(),
                label: "Opus 5.5 with a fairly long label".into(),
                supported_efforts: vec![effort("low"), effort("high")],
                ..Default::default()
            }]),
            efforts: Some(vec![effort("low"), effort("high")]),
            permission_mode: None,
        }],
    );
    for w in [200.0_f32, 240.0, 900.0] {
        vcx.simulate_resize(gpui::size(px(w), px(600.0)));
        frames(vcx, &view, 2);
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                if !v.model_popover_open {
                    v.toggle_model_popover(window, cx);
                }
            })
        });
        frames(vcx, &view, 3);
        let pop = vcx
            .debug_bounds("agent-model-effort-popover")
            .expect("弹层画出来了");
        assert!(
            pop.left() >= px(-0.5) && pop.right() <= px(w + 0.5),
            "{w}px：弹层在面板内（{pop:?}）"
        );
        if w >= 900.0 {
            assert!(
                (f32::from(pop.size.width) - 384.0).abs() <= 0.5,
                "宽面板照常 384px：{pop:?}"
            );
        }
    }
}

/// #8：200×220 的窄矮面板里空态标题不压到顶栏右侧的按钮簇（`>_` / ⚙）下面。
#[gpui::test]
fn 窄矮面板空态标题不压到顶栏按钮(cx: &mut gpui::TestAppContext) {
    let (view, vcx, _mgr, _id) = open_view(cx, std::env::temp_dir());
    for (w, h) in [(200.0_f32, 220.0_f32), (200.0, 170.0), (240.0, 260.0)] {
        vcx.simulate_resize(gpui::size(px(w), px(h)));
        frames(vcx, &view, 4);
        frames(vcx, &view, 2);
        let actions = vcx
            .debug_bounds("agent-pane-header-actions")
            .expect("顶栏按钮簇");
        let Some(title) = vcx.debug_bounds("agent-empty-title") else {
            continue;
        };
        assert!(
            !title.intersects(&actions),
            "{w}×{h}：空态标题与按钮簇不重叠（{title:?} / {actions:?}）"
        );
        assert!(
            title.left() >= px(-0.5) && title.right() <= px(w + 0.5),
            "{w}×{h}：标题在面板内 {title:?}"
        );
    }
}

/// #14：输入框带图片附件时不算空（orca「attachments make the composer non-empty」），
/// ↑ 不翻历史、附件留着；去掉附件后 ↑ 照常取回上一条。
#[gpui::test]
fn 带附件时上键不翻历史_去掉附件后照常取回(cx: &mut gpui::TestAppContext) {
    let img = temp_png("recall", "a.png", 32, 32);
    let (view, vcx, mgr, id) = open_view(cx, std::env::temp_dir());
    finished_turn(&mgr, &id, "上一条消息", "好的。");
    vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
    frames(vcx, &view, 2);
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.attachments.push(MessageAttachment::LocalImage {
                path: img.to_string_lossy().into_owned(),
                name: "a.png".into(),
            });
            v.focus_composer(window, cx);
            cx.notify();
        })
    });
    frames(vcx, &view, 2);
    let text = |vcx: &mut gpui::VisualTestContext| {
        view.read_with(&*vcx, |v, cx| v.composer_input.read(cx).value().to_string())
    };
    vcx.simulate_keystrokes("up");
    vcx.run_until_parked();
    assert_eq!(text(vcx), "", "带附件 ↑ 不取回");
    assert_eq!(
        view.read_with(&*vcx, |v, _| v.attachments.len()),
        1,
        "附件还在"
    );

    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.attachments.clear();
            cx.notify();
        })
    });
    frames(vcx, &view, 1);
    vcx.simulate_keystrokes("up");
    vcx.run_until_parked();
    assert_eq!(text(vcx), "上一条消息", "没附件时 ↑ 取回上一条");
}
