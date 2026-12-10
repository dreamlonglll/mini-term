//! B4 隐藏桌面 E2E 发现的问题的回归测试（悬停崩溃、真实按键分发、窄 / 矮面板等）。
//!
//! 与 `mod tests` 分文件放：这一批只测经真实事件链路（鼠标移动、`simulate_keystrokes`）走到的行为，
//! 单测直接调处理函数覆盖不到「键被输入框自己的动作吃掉」「悬停后下一帧 paint abort」这类问题。

use super::*;
use mt_app_core::agent_session::{AgentDriverKind, DriverEvent, SlashCommandOption};
use mt_service::agent_session::CreateSessionRequest;

/// 装配：组件库 + 应用快捷键（Enter → `AgentComposerSend` 等，与真机同一套绑定）+ 一个 Claude 会话视图。
fn open_view(
    cx: &mut gpui::TestAppContext,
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
    let (view, vcx) = cx.add_window_view(|window, cx| {
        AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
    });
    (view, vcx, mgr, id)
}

/// 回合进行中（发出的东西进队列，不会真起 CLI）。
fn start_turn(mgr: &Arc<AgentSessionManager>, id: &AgentSessionId, text: &str) {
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

/// 定好窗口尺寸、连画几帧（控件行分档、dock 分级都按上一帧量到的尺寸排）。
fn settle(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>, w: f32, h: f32) {
    vcx.simulate_resize(gpui::size(px(w), px(h)));
    for _ in 0..4 {
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
    }
}

fn composer_text(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>) -> String {
    view.read_with(&*vcx, |v, cx| v.composer_input.read(cx).value().to_string())
}

/// P0：鼠标移到 Plan 芯片、排队行上，下一帧照常画完（B4 曾在 `group_hover` 里切 display：
/// prepaint 时组悬停还读不到、子元素按 `display: none` 跳过 prepaint，paint 时组已悬停又按 flex
/// 去画，gpui 报「must call prepaint before paint」直接 abort）。
#[gpui::test]
fn 悬停plan芯片与排队行不崩(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view(cx);
    start_turn(&mgr, &id, "第一问");
    mgr.set_permission_mode(&id, PermissionMode::Plan);
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.composer_input
                .update(cx, |inp, cx| inp.set_value("排队的一条", window, cx));
            v.submit_composer(false, window, cx);
        });
    });
    assert_eq!(mgr.snapshot(&id).unwrap().queued_prompts.len(), 1);
    settle(vcx, &view, 900.0, 760.0);

    let queued_id = mgr.snapshot(&id).unwrap().queued_prompts[0].id;
    let hovered_row =
        |vcx: &mut gpui::VisualTestContext| view.read_with(&*vcx, |v, _| v.hovered_queued_row);
    for selector in ["agent-plan-mode-chip", "agent-queued-row-0"] {
        let is_row = selector.starts_with("agent-queued-row");
        let bounds = vcx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} 画出来了"));
        vcx.simulate_mouse_move(bounds.center(), None, gpui::Modifiers::none());
        // 悬停后的两帧：第一帧组悬停从无到有，第二帧稳定
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
            let _ = window.draw(cx);
        });
        if is_row {
            assert_eq!(
                hovered_row(vcx),
                Some(queued_id),
                "悬停的排队行出编辑 / 删除钮"
            );
        }
        // 移开再移回来：反方向的切换同样要画得完
        vcx.simulate_mouse_move(gpui::point(px(1.0), px(1.0)), None, gpui::Modifiers::none());
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        if is_row {
            assert_eq!(hovered_row(vcx), None, "移开后编辑 / 删除钮收起");
        }
        vcx.simulate_mouse_move(bounds.center(), None, gpui::Modifiers::none());
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }
}

/// 权限下拉的首字母跳转经真实按键分发：界面是中文时按 F / A 也能跳（另认英文档名）。
#[gpui::test]
fn 权限下拉首字母按英文档名跳转(cx: &mut gpui::TestAppContext) {
    let (view, vcx, _mgr, _id) = open_view(cx);
    settle(vcx, &view, 900.0, 760.0);
    vcx.update(|window, cx| view.update(cx, |v, cx| v.toggle_mode_popover(window, cx)));
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    let modes = PermissionMode::modes_for(AgentDriverKind::ClaudeStream);
    let at = |m: PermissionMode| modes.iter().position(|x| *x == m).unwrap();
    let highlight =
        |vcx: &mut gpui::VisualTestContext| view.read_with(&*vcx, |v, _| v.mode_highlight);

    vcx.simulate_keystrokes("f");
    assert_eq!(
        highlight(vcx),
        at(PermissionMode::FullAccess),
        "F → 完全访问 / Full access"
    );
    // A：Ask / Accept / Approve 依次轮转（从当前项之后找起）
    vcx.simulate_keystrokes("a");
    assert_eq!(highlight(vcx), at(PermissionMode::Manual));
    vcx.simulate_keystrokes("a");
    assert_eq!(highlight(vcx), at(PermissionMode::AcceptEdits));
}

/// 窄面板：排队卡暂停时的「继续执行 / 清空队列」不被挤窄裁掉；「…」弹层不比面板宽。
#[gpui::test]
fn 窄面板排队卡头按钮完整且更多弹层不超宽(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view(cx);
    // 有用量 → 上下文环在控件行上、窄了先收进「…」（弹层里带 236px 宽的上下文详情）
    mgr.apply_driver_events_batch(
        &id,
        vec![DriverEvent::UsageUpdated {
            input_tokens: Some(120_000),
            output_tokens: Some(8_500),
            cache_read_tokens: Some(65_000),
            turn_cost_usd: None,
            total_cost_usd: Some(0.245),
            context_used_tokens: Some(185_000),
            context_window_tokens: Some(200_000),
        }],
    );
    start_turn(&mgr, &id, "第一问");
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.composer_input.update(cx, |inp, cx| {
                inp.set_value("排队的一条，文字写长一点好占满一行", window, cx)
            });
            v.submit_composer(false, window, cx);
        });
    });
    // 回合失败 → 队列暂停（卡头出「继续执行」「清空队列」）
    mgr.apply_driver_events_batch(
        &id,
        vec![DriverEvent::TurnCompleted {
            outcome: mt_app_core::agent_session::TurnOutcome::Failed,
            error: None,
            cost_usd: None,
            now_ms: 3000,
        }],
    );
    assert!(mgr.snapshot(&id).unwrap().queue_paused);

    settle(vcx, &view, 900.0, 760.0);
    let wide_resume = vcx.debug_bounds("agent-queue-resume").expect("继续执行钮");
    let wide_clear = vcx
        .debug_bounds("agent-queue-clear-all")
        .expect("清空队列钮");

    // 测试字体下约 200px 起状态文字就该让位（修复前状态文字不缩、按钮组被挤出右缘裁掉）
    for w in [300.0_f32, 200.0, 180.0] {
        settle(vcx, &view, w, 760.0);
        let resume = vcx.debug_bounds("agent-queue-resume").expect("继续执行钮");
        let clear = vcx
            .debug_bounds("agent-queue-clear-all")
            .expect("清空队列钮");
        assert!(
            (resume.size.width - wide_resume.size.width).abs() < px(0.5)
                && (clear.size.width - wide_clear.size.width).abs() < px(0.5),
            "{w}px：按钮保持原宽（{resume:?} / {clear:?}）"
        );
        assert!(
            resume.right() <= px(w + 0.5),
            "{w}px：继续执行钮没出右边界 {resume:?}"
        );
        assert!(
            clear.left() >= px(-0.5),
            "{w}px：清空队列钮没出左边界 {clear:?}"
        );
    }

    // 「…」弹层：窄到控件收进「…」时，弹层夹在面板里
    let narrow = [240.0_f32, 200.0, 180.0, 160.0]
        .into_iter()
        .find(|&w| {
            settle(vcx, &view, w, 760.0);
            view.read_with(&*vcx, |v, _| !v.last_toolbar_fit.borrow().hidden.is_empty())
        })
        .expect("窄到一定程度有控件收进「…」");
    assert!(narrow < 288.0, "这一档比弹层的 288px 还窄：{narrow}");
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.toggle_more_controls(cx));
        let _ = window.draw(cx);
        let _ = window.draw(cx);
    });
    let pop = vcx
        .debug_bounds("agent-more-controls-popover")
        .expect("「…」弹层画出来了");
    assert!(
        pop.right() <= px(narrow + 0.5),
        "{narrow}px：「…」弹层不超出面板右缘：{pop:?}"
    );
    assert!(pop.left() >= px(-0.5), "{pop:?}");
}

/// 守门：`group_hover` 的样式闭包里不许切 display（`hidden()` / `flex()` / `block()` / `grid()` /
/// `display(..)`）——组悬停在 prepaint 阶段读不到、paint 阶段才生效，切 display 会让刚显示出来的
/// 子树没 prepaint 就被 paint，gpui-fast abort（B4 E2E P0）。显隐改用 `visible()` / `invisible()` /
/// `opacity`，或 `on_hover` 记状态后按条件渲染。
///
/// 与上面的视图测试互补：视图测试只覆盖到这两处控件，这条扫整个 `src/`，新写法一出现就红。
#[test]
fn group_hover_里不切_display() {
    const FORBIDDEN: [&str; 6] = [
        ".hidden()",
        ".flex()",
        ".block()",
        ".grid()",
        ".display(",
        "Display::",
    ];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let this_file = std::path::Path::new(file!())
        .file_name()
        .expect("测试文件名")
        .to_owned();
    let mut stack = vec![root];
    let mut scanned = 0usize;
    let mut offenders = Vec::new();
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("读目录") {
            let path = entry.expect("目录项").path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().is_none_or(|e| e != "rs")
                || path.file_name() == Some(this_file.as_os_str())
            {
                continue;
            }
            scanned += 1;
            let text = std::fs::read_to_string(&path).expect("读源码");
            // 整行注释换成空行（文档里会提到反面写法），行号不变
            let code: String = text
                .lines()
                .map(|l| {
                    if l.trim_start().starts_with("//") {
                        ""
                    } else {
                        l
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            let mut from = 0;
            while let Some(pos) = code[from..].find("group_hover(") {
                let start = from + pos + "group_hover(".len();
                // 截到配对的右括号
                let mut depth = 1usize;
                let mut end = start;
                for (i, ch) in code[start..].char_indices() {
                    match ch {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                end = start + i;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                let args = &code[start..end.max(start)];
                if let Some(bad) = FORBIDDEN.iter().find(|f| args.contains(*f)) {
                    let line = code[..start].matches('\n').count() + 1;
                    offenders.push(format!("{}:{line}：{bad}", path.display()));
                }
                from = start;
            }
        }
    }
    assert!(scanned > 50, "扫到了源码：{scanned}");
    assert!(
        offenders.is_empty(),
        "group_hover 里切了 display：\n{}",
        offenders.join("\n")
    );
}

/// 补全菜单打开时 ↓ / ↑ / Tab / Enter 经真实按键分发到达处理函数（输入框自己的
/// `MoveUp` / `MoveDown` / `IndentInline` 绑定会先把键吃掉，冒泡阶段的 `on_key_down` 收不到）。
#[gpui::test]
fn 补全菜单的方向键tab与enter经真实按键分发生效(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view(cx);
    mgr.apply_driver_events_batch(
        &id,
        vec![DriverEvent::CommandsUpdated(vec![
            SlashCommandOption {
                name: "compact".into(),
                description: "Compact context".into(),
                builtin: true,
                ..Default::default()
            },
            SlashCommandOption {
                name: "clear".into(),
                description: "Clear".into(),
                builtin: true,
                ..Default::default()
            },
            SlashCommandOption {
                name: "context".into(),
                description: "Show context".into(),
                builtin: true,
                ..Default::default()
            },
        ])],
    );
    start_turn(&mgr, &id, "第一问");
    settle(vcx, &view, 900.0, 760.0);
    vcx.update(|window, cx| view.update(cx, |v, cx| v.focus_composer(window, cx)));
    vcx.simulate_input("/c");
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    let (len, first) = view.read_with(&*vcx, |v, _| {
        let popup = v.completion.as_ref().expect("输入 /c 弹出补全菜单");
        (popup.items.len(), popup.selected)
    });
    assert!(len >= 2, "至少两项才看得出移动：{len}");

    vcx.simulate_keystrokes("down");
    let after_down = view.read_with(&*vcx, |v, _| v.completion.as_ref().map(|p| p.selected));
    assert_eq!(after_down, Some((first + 1) % len), "↓ 移到下一项");
    assert_eq!(composer_text(vcx, &view), "/c", "↓ 不动输入框");

    vcx.simulate_keystrokes("up");
    let after_up = view.read_with(&*vcx, |v, _| v.completion.as_ref().map(|p| p.selected));
    assert_eq!(after_up, Some(first), "↑ 回到原来那项");

    vcx.simulate_keystrokes("up");
    let wrapped = view.read_with(&*vcx, |v, _| v.completion.as_ref().map(|p| p.selected));
    assert_eq!(
        wrapped,
        Some((first + len - 1) % len),
        "↑ 首项再往上绕到末项"
    );
    vcx.simulate_keystrokes("down");

    // Tab：只补全（命令不派发），不插缩进
    let picked = view.read_with(&*vcx, |v, _| {
        let popup = v.completion.as_ref().unwrap();
        popup.items[popup.selected].label.to_string()
    });
    vcx.simulate_keystrokes("tab");
    vcx.run_until_parked();
    assert_eq!(
        composer_text(vcx, &view),
        format!("{picked} "),
        "Tab 补全成命令文本"
    );
    assert!(
        mgr.snapshot(&id).unwrap().queued_prompts.is_empty(),
        "Tab 不派发"
    );

    // Enter：选中项是句首 agent 命令时直接发出（回合进行中 → 进队列）
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.composer_input
                .update(cx, |inp, cx| inp.set_value("", window, cx));
        });
    });
    vcx.run_until_parked();
    vcx.simulate_input("/compa");
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    assert!(view.read_with(&*vcx, |v, _| v.completion.is_some()));
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    let queued: Vec<String> = mgr
        .snapshot(&id)
        .unwrap()
        .queued_prompts
        .iter()
        .map(|q| q.text.clone())
        .collect();
    assert_eq!(queued, ["/compact"], "Enter 选中补全项并发出");
}

/// 空输入按 ↑ 取回上一条、再按取回更早的、↓ 回到较新的（经真实按键分发；E2E 连按 5 次都没反应）。
#[gpui::test]
fn 空输入按上下键经真实按键分发取回历史(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view(cx);
    for (i, text) in ["最早那条", "第二条"].iter().enumerate() {
        mgr.apply_driver_events_batch(
            &id,
            vec![
                DriverEvent::TurnStarted {
                    turn_id: format!("t{i}"),
                    user_submission: Some(ComposerSubmission {
                        text: (*text).into(),
                        ..ComposerSubmission::default()
                    }),
                    now_ms: 1000 + i as i64,
                },
                DriverEvent::TurnCompleted {
                    outcome: mt_app_core::agent_session::TurnOutcome::Completed,
                    error: None,
                    cost_usd: None,
                    now_ms: 2000 + i as i64,
                },
            ],
        );
    }
    settle(vcx, &view, 900.0, 760.0);
    vcx.update(|window, cx| view.update(cx, |v, cx| v.focus_composer(window, cx)));
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });

    vcx.simulate_keystrokes("up");
    assert_eq!(composer_text(vcx, &view), "第二条", "↑ 取回最近一条");
    vcx.simulate_keystrokes("up");
    assert_eq!(composer_text(vcx, &view), "最早那条", "再按 ↑ 取回更早的");
    // 到最旧一条后再按，停在最旧那条（按键交还给光标移动）
    vcx.simulate_keystrokes("up up up");
    assert_eq!(composer_text(vcx, &view), "最早那条");
    vcx.simulate_keystrokes("down");
    assert_eq!(composer_text(vcx, &view), "第二条", "↓ 回到较新的");
    assert!(
        view.read_with(&*vcx, |v, _| v.completion.is_none()),
        "取回的文本不弹补全"
    );
}

/// 面板只有 170px 高：dock 收掉时间线下限后时间线区只剩顶栏那 24px，空态标题要整行落在里面
/// （B4 E2E：带着 8px 上内边距，标题下半截被时间线区裁掉）。
#[gpui::test]
fn 矮面板空态标题不被时间线区裁掉(cx: &mut gpui::TestAppContext) {
    let (view, vcx, _mgr, _id) = open_view(cx);
    for h in [170.0_f32, 192.0, 260.0] {
        settle(vcx, &view, 520.0, h);
        settle(vcx, &view, 520.0, h);
        let area = vcx.debug_bounds("agent-timeline-area").expect("时间线区");
        let title = vcx.debug_bounds("agent-empty-title").expect("空态标题");
        assert!(
            title.top() >= area.top() - px(0.5) && title.bottom() <= area.bottom() + px(0.5),
            "{h}px：标题整行在时间线区里（{title:?} / {area:?}）"
        );
    }
}
