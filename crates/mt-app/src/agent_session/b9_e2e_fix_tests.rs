//! B9 隐藏桌面 E2E 顺带发现的两条旧缺陷的回归测试：
//!
//! 1. 输入框缩略图上的 × 圆心落在卡片里时，删图的同时还打开了看图浮层；
//! 2. 新建会话后台握手失败后，时间线一直挂着「运行中」与「正在发送给 Claude Code…」
//!    （用户一条消息都没发）。纯逻辑的边界在 `mt_app_core::agent_session::reducer` 与
//!    `mt_service::agent_session::manager` 的单测里。
//!
//! 与 `b5_e2e_fix_tests` 同一路子：点击走真实鼠标事件链路，连接走真实的后台热连（CLI 路径指向
//! 一个不存在的文件，拉起当场失败，不碰真 CLI）。

use std::time::{Duration, Instant};

use super::b7_tests::open_view_with;
use super::*;
use mt_app_core::agent_session::AgentDriverKind;
use mt_service::agent_session::CreateSessionRequest;

/// 一张小 PNG（每次新建目录，避免资源缓存串到别的用例）。
fn temp_png(tag: &str, name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mt-b9-e2e-fix-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    image::RgbaImage::from_pixel(64, 64, image::Rgba([40, 120, 200, 255]))
        .save_with_format(&path, image::ImageFormat::Png)
        .unwrap();
    path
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

fn lightbox_open(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>) -> bool {
    view.read_with(&*vcx, |v, _| v.media_lightbox.is_some())
}

fn attached_paths(
    vcx: &mut gpui::VisualTestContext,
    view: &Entity<AgentSessionView>,
) -> Vec<String> {
    view.read_with(&*vcx, |v, _| {
        v.attachments
            .iter()
            .filter_map(|a| match a {
                MessageAttachment::LocalImage { path, .. } => Some(path.clone()),
                MessageAttachment::FileMention { .. } => None,
            })
            .collect()
    })
}

/// 缺陷 1：× 浮在卡片右上角、圆心落在卡片里。gpui 的命中不互相遮挡，× 与整卡点击层都收到点击，
/// 以前删图的同时还打开了查看器（显示的正是刚删掉那张）。现在点 × 只删图；点卡片别处照常打开。
#[gpui::test]
fn 点缩略图的叉只删图不开查看器_点卡片别处照常打开(
    cx: &mut gpui::TestAppContext,
) {
    let a = temp_png("remove", "a.png");
    let b = temp_png("remove", "b.png");
    let (view, vcx, _mgr, _id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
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

    // `Attachment` 外层：卡片下移 6px、右侧让出 6px，× 是贴外层右上角的 20px 圆 ——
    // 圆心 (右 - 10, 上 + 10) 落在卡片里（E2E 复现的就是这一点）
    let tile = vcx
        .debug_bounds("agent-img-att-0")
        .expect("第一张缩略图画出来了");
    let remove_center = gpui::point(tile.right() - px(10.0), tile.top() + px(10.0));
    // × 悬停才显示（不显示时不登记点击），先把鼠标移上去
    vcx.simulate_mouse_move(remove_center, None, gpui::Modifiers::none());
    frames(vcx, &view, 2);
    vcx.simulate_click(remove_center, gpui::Modifiers::none());
    frames(vcx, &view, 2);
    assert_eq!(
        attached_paths(vcx, &view),
        vec![b.to_string_lossy().into_owned()],
        "× 删掉了第一张"
    );
    assert!(!lightbox_open(vcx, &view), "点 × 不打开查看器");

    // 点剩下那张卡片的中间：照常打开查看器
    let tile = vcx
        .debug_bounds("agent-img-att-0")
        .expect("剩下那张缩略图画出来了");
    vcx.simulate_click(tile.center(), gpui::Modifiers::none());
    frames(vcx, &view, 2);
    assert!(lightbox_open(vcx, &view), "点卡片照常打开查看器");
    assert_eq!(attached_paths(vcx, &view).len(), 1, "点卡片不删图");
}

/// 缺陷 2：新建会话（带后台热连）握手失败。以前状态一直停在「连接中」、失败通知另起了一个进行中
/// 的回合，时间线挂着「运行中 1m 2s」与「正在发送给 Claude Code…」一直转。现在只剩那条带「重试」的
/// 「连接失败」通知，状态落到错误态。
#[gpui::test]
fn 新建会话后台握手失败_时间线不挂运行中与正在发送(
    cx: &mut gpui::TestAppContext,
) {
    cx.background_executor.allow_parking();
    cx.update(gpui_component::init);
    cx.update(toast::init);
    cx.update(crate::menu::init);
    cx.update(crate::hotkeys::bind_keys);
    let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
    cx.update(|cx| AppStore::set_global(store.clone(), cx));
    let mgr = store.read_with(cx, |s, _| s.agent_manager());
    mgr.update_binaries(mt_service::agent_session::DriverBinaryConfig {
        claude_path: Some(std::env::temp_dir().join("mt-b9-e2e-no-such-claude.exe")),
        ..Default::default()
    });
    let id = mgr
        .create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: true,
            ephemeral: true,
        })
        .id;
    let (view, vcx) = cx.add_window_view(|window, cx| {
        AgentSessionView::new(id.clone(), store.clone(), mgr.clone(), window, cx)
    });

    // 等后台热连失败、把通知放进来
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let snap = mgr.snapshot(&id).unwrap();
        let has_notice = snap.turns.iter().any(|t| {
            t.items
                .iter()
                .any(|it| matches!(it, TimelineItem::SystemNotice { .. }))
        });
        if has_notice {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "等不到连接失败通知：{:?}",
            snap.status
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
    frames(vcx, &view, 3);

    let snap = mgr.snapshot(&id).unwrap();
    assert_eq!(snap.status, AgentRunStatus::Error, "不再挂着「连接中」");
    let sending = tr!(
        "agentSession",
        "sendingToAgent",
        agent = AgentDriverKind::ClaudeStream.label()
    );
    view.read_with(&*vcx, |v, _| {
        let rows = &v.cached_rows;
        assert!(
            !rows.iter().any(|r| matches!(
                r,
                TimelineRow::ActivityLine { .. } | TimelineRow::TurnStatusBar { .. }
            )),
            "没发过消息，不画活动行（{sending}）与「运行中」状态条"
        );
        assert!(
            rows.iter().any(|r| matches!(
                r,
                TimelineRow::SystemNotice {
                    action: Some(NoticeAction::Retry),
                    ..
                }
            )),
            "带「重试」的连接失败通知还在"
        );
    });
}
