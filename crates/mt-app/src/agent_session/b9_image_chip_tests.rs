//! B9（R1#18 / R2#33）输入框里的「Image #N」行内 chip 的视图测试：每个入口附图都在光标处插 chip、
//! 编号跟缩略图行、删图连 chip 一起删（撤销带不回来）而删 chip 不动图、发出去写成 `[Image #k]`、
//! 草稿存取 / 投递失败编辑 / 回到此处 / 排队编辑退回都把标记还原成 chip、气泡与大纲与 ↑ 取回不带
//! 这次发送的标记。纯逻辑的边界在 `mt_app_core::agent_session::image_refs` 的单测里。
//!
//! 按键一律经真实分发（`b7_tests::open_view_with` 装了真机绑定），与 `b7_tests` 同一路子。

use std::ops::Range;

use super::b7_tests::{composer_text, open_view_with, set_composer, settle, start_turn};
use super::image_chips::image_chip_face;
use super::*;
use gpui::{ClipboardEntry, ClipboardItem};
use mt_app_core::agent_session::{
    AgentDriverKind, AgentErrorInfo, DriverEvent, SEND_FAILED_CODE, TurnOutcome, image_chip_path,
    image_row, is_pasted_image_path,
};

/// 一张小 PNG（每次新建目录，避免资源缓存串到别的用例）。
fn temp_png(tag: &str, name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mt-b9-chip-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    image::RgbaImage::from_pixel(2, 2, image::Rgba([40, 120, 200, 255]))
        .save_with_format(&path, image::ImageFormat::Png)
        .unwrap();
    path
}

fn img(path: &Path) -> MessageAttachment {
    MessageAttachment::LocalImage {
        path: path.to_string_lossy().into_owned(),
        name: path.file_name().unwrap().to_string_lossy().into_owned(),
    }
}

fn path_of(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// 输入框里的图片 chip：（原始文字，指向的图片路径），按位置排。
fn chips(
    vcx: &mut gpui::VisualTestContext,
    view: &Entity<AgentSessionView>,
) -> Vec<(String, String)> {
    view.read_with(&*vcx, |v, cx| {
        let inp = v.composer_input.read(cx);
        let value = inp.value();
        inp.tokens()
            .iter()
            .filter_map(|span| {
                let path = image_chip_path(span.token().id())?;
                Some((value[span.range()].to_string(), path))
            })
            .collect()
    })
}

fn row(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>) -> Vec<String> {
    view.read_with(&*vcx, |v, _| image_row(&v.attachments))
}

fn selection(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>) -> Range<usize> {
    view.read_with(&*vcx, |v, cx| v.composer_input.read(cx).selected_range())
}

fn attach(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>, paths: &[&Path]) {
    let paths: Vec<PathBuf> = paths.iter().map(|p| p.to_path_buf()).collect();
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.attach_external_paths(&paths, window, cx));
    });
    vcx.run_until_parked();
}

fn undo_key() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-z"
    } else {
        "ctrl-z"
    }
}

/// 拖入 / 粘贴 / `+` 选的图片都走 `attach_external_paths`：在光标处插 chip（两侧按需补空格），
/// 编号就是缩略图行里的位置；同一张图再附一次不另起缩略图，只多一个指向它的 chip；运行中
/// Enter 排队，正文里 chip 写成 `[Image #k]`、附件按缩略图行的顺序。
#[gpui::test]
fn 附图在光标处插_chip_编号跟缩略图行_发出去写成标记(
    cx: &mut gpui::TestAppContext,
) {
    let a = temp_png("attach", "a.png");
    let b = temp_png("attach", "b.png");
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    start_turn(&mgr, &id, "第一问");
    settle(vcx, &view);

    // 光标停在「看图：」与「对比」之间
    set_composer(vcx, &view, "看图：对比");
    let caret = "看图：".len();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.composer_input
                .update(cx, |inp, cx| inp.set_selected_range(caret..caret, cx));
        });
    });
    attach(vcx, &view, &[&a, &b]);
    assert_eq!(
        composer_text(vcx, &view),
        "看图： [Image #1] [Image #2] 对比",
        "chip 插在光标处，与两侧文字各隔一个空格"
    );
    assert_eq!(
        chips(vcx, &view),
        vec![
            ("[Image #1]".to_string(), path_of(&a)),
            ("[Image #2]".to_string(), path_of(&b)),
        ]
    );
    assert_eq!(row(vcx, &view), vec![path_of(&a), path_of(&b)]);
    let after = "看图： [Image #1] [Image #2] ".len();
    assert_eq!(selection(vcx, &view), after..after, "光标停在插入内容之后");

    // 同一张图再附一次：缩略图不变，只多一个指向它的 chip
    attach(vcx, &view, &[&a]);
    assert_eq!(row(vcx, &view), vec![path_of(&a), path_of(&b)]);
    assert_eq!(
        composer_text(vcx, &view),
        "看图： [Image #1] [Image #2] [Image #1] 对比"
    );
    assert_eq!(chips(vcx, &view).len(), 3);
    // 画得出来（chip 渲染器读缩略图行）
    settle(vcx, &view);

    vcx.simulate_keystrokes("enter");
    let snap = mgr.snapshot(&id).unwrap();
    let queued = snap.queued_prompts.last().expect("运行中 Enter 进排队");
    assert_eq!(queued.text, "看图： [Image #1] [Image #2] [Image #1] 对比");
    assert_eq!(queued.attachments, vec![img(&a), img(&b)]);
    assert_eq!(composer_text(vcx, &view), "", "发出去后输入框清空");
    assert!(row(vcx, &view).is_empty());
}

/// 缩略图上的 ×：那张图的 chip 连同其后空格一起删掉，后面的 chip 改号，光标跟着走；这一步
/// 撤销带不回来（orca `addToHistory: false`）。反过来删 chip 只是普通编辑：图留着，撤销能找回 chip。
#[gpui::test]
fn 移除缩略图连带删_chip_其余改号_删_chip_不动图(cx: &mut gpui::TestAppContext) {
    let a = temp_png("remove", "a.png");
    let b = temp_png("remove", "b.png");
    let (view, vcx, _mgr, _id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    settle(vcx, &view);
    set_composer(vcx, &view, "");
    attach(vcx, &view, &[&a, &b]);
    assert_eq!(composer_text(vcx, &view), "[Image #1] [Image #2] ");

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.remove_attachment(0, window, cx));
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();
    assert_eq!(row(vcx, &view), vec![path_of(&b)]);
    assert_eq!(
        composer_text(vcx, &view),
        "[Image #1] ",
        "b 的 chip 改成 #1"
    );
    assert_eq!(
        chips(vcx, &view),
        vec![("[Image #1]".to_string(), path_of(&b))]
    );
    let end = "[Image #1] ".len();
    assert_eq!(selection(vcx, &view), end..end, "光标跟着改写回到原处");

    // 删图那一步撤销不回来：a 的 chip 不会复活
    vcx.simulate_keystrokes(undo_key());
    assert_eq!(composer_text(vcx, &view), "[Image #1] ");
    assert_eq!(chips(vcx, &view).len(), 1);

    // 删 chip（退格先删空格、再整个删掉 chip）：缩略图不动
    vcx.simulate_keystrokes("backspace backspace");
    assert_eq!(composer_text(vcx, &view), "");
    assert!(chips(vcx, &view).is_empty());
    assert_eq!(row(vcx, &view), vec![path_of(&b)], "删 chip 不删图");
    // 普通编辑照常能撤销：chip 回来
    vcx.simulate_keystrokes(undo_key());
    assert_eq!(
        chips(vcx, &view),
        vec![("[Image #1]".to_string(), path_of(&b))]
    );
}

/// 剪贴板里的位图（截图）：落盘后在光标处插 chip。
#[gpui::test]
fn 粘贴截图在光标处插_chip(cx: &mut gpui::TestAppContext) {
    let (view, vcx, _mgr, _id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    settle(vcx, &view);
    set_composer(vcx, &view, "看这个");
    let mut png = Vec::new();
    image::RgbaImage::from_pixel(2, 2, image::Rgba([200, 20, 20, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    vcx.update(|window, cx| {
        cx.write_to_clipboard(ClipboardItem {
            entries: vec![ClipboardEntry::Image(gpui::Image::from_bytes(
                gpui::ImageFormat::Png,
                png,
            ))],
        });
        window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
    });
    vcx.run_until_parked();
    assert_eq!(composer_text(vcx, &view), "看这个 [Image #1] ");
    let kept = row(vcx, &view);
    assert_eq!(kept.len(), 1);
    assert!(is_pasted_image_path(&kept[0]));
    assert_eq!(
        chips(vcx, &view),
        vec![("[Image #1]".to_string(), kept[0].clone())]
    );
    settle(vcx, &view);
    let _ = std::fs::remove_file(&kept[0]);
}

/// 草稿（`agent_drafts` 的 token + 附件）存下再打开：chip 与缩略图一一对得上。
#[gpui::test]
fn 草稿保存恢复后_chip_与缩略图对得上(cx: &mut gpui::TestAppContext) {
    let a = temp_png("draft", "a.png");
    let b = temp_png("draft", "b.png");
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    settle(vcx, &view);
    set_composer(vcx, &view, "看 ");
    attach(vcx, &view, &[&a, &b]);
    assert_eq!(composer_text(vcx, &view), "看 [Image #1] [Image #2] ");
    vcx.background_executor
        .advance_clock(Duration::from_millis(300));
    vcx.run_until_parked();
    let draft = mgr.load_draft(&id).expect("草稿存下了");
    assert_eq!(draft.attachments, vec![img(&a), img(&b)]);
    let saved: Vec<Option<String>> = draft
        .tokens
        .iter()
        .map(|t| image_chip_path(&t.id))
        .collect();
    assert_eq!(saved, vec![Some(path_of(&a)), Some(path_of(&b))]);
    let store = view.read_with(&*vcx, |v, _| v.store.clone());

    let (restored, vcx2) = cx.add_window_view(|window, cx| {
        AgentSessionView::new(id.clone(), store.clone(), mgr.clone(), window, cx)
    });
    settle(vcx2, &restored);
    assert_eq!(composer_text(vcx2, &restored), "看 [Image #1] [Image #2] ");
    assert_eq!(
        chips(vcx2, &restored),
        vec![
            ("[Image #1]".to_string(), path_of(&a)),
            ("[Image #2]".to_string(), path_of(&b)),
        ]
    );
    assert_eq!(row(vcx2, &restored), vec![path_of(&a), path_of(&b)]);
}

/// 投递失败「编辑」与「回到此处」把消息退回输入框：附件回到缩略图行，正文里的 `[Image #k]`
/// 还原成指向第 k 张图的 chip（orca `returnMessageToComposer`）。
#[gpui::test]
fn 投递失败编辑与回到此处把标记还原成_chip(cx: &mut gpui::TestAppContext) {
    let a = temp_png("return", "a.png");
    let b = temp_png("return", "b.png");
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    mgr.apply_driver_events_batch(
        &id,
        vec![
            DriverEvent::TurnStarted {
                turn_id: "t-unsent".into(),
                user_submission: Some(ComposerSubmission {
                    text: "[Image #1] 对比 [Image #2]".into(),
                    attachments: vec![img(&a), img(&b)],
                    ..ComposerSubmission::default()
                }),
                now_ms: 1000,
            },
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Failed,
                error: Some(AgentErrorInfo {
                    code: SEND_FAILED_CODE.into(),
                    message: "发送失败".into(),
                    auth_required: false,
                }),
                cost_usd: None,
                now_ms: 1500,
            },
        ],
    );
    settle(vcx, &view);
    let seq = mgr.snapshot(&id).unwrap().turns.last().unwrap().seq;
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.edit_unsent_turn(seq, window, cx));
    });
    settle(vcx, &view);
    assert_eq!(composer_text(vcx, &view), "[Image #1] 对比 [Image #2]");
    assert_eq!(
        chips(vcx, &view),
        vec![
            ("[Image #1]".to_string(), path_of(&a)),
            ("[Image #2]".to_string(), path_of(&b)),
        ]
    );
    assert_eq!(row(vcx, &view), vec![path_of(&a), path_of(&b)]);

    // 回到此处：第二问带一张图，回填后它的标记变回 chip
    mgr.apply_driver_events_batch(
        &id,
        vec![
            DriverEvent::TurnStarted {
                turn_id: "t1".into(),
                user_submission: Some(ComposerSubmission {
                    text: "第一问".into(),
                    ..ComposerSubmission::default()
                }),
                now_ms: 2000,
            },
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 2100,
            },
            DriverEvent::TurnStarted {
                turn_id: "t2".into(),
                user_submission: Some(ComposerSubmission {
                    text: "看 [Image #1] 这里".into(),
                    attachments: vec![img(&b)],
                    ..ComposerSubmission::default()
                }),
                now_ms: 3000,
            },
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 3100,
            },
        ],
    );
    settle(vcx, &view);
    let second = mgr.snapshot(&id).unwrap().turns.last().unwrap().seq;
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.open_rewind_here_dialog(second, false, cx));
        let _ = window.draw(cx);
        view.update(cx, |v, cx| v.execute_rewind_here(window, cx));
    });
    vcx.run_until_parked();
    settle(vcx, &view);
    assert_eq!(composer_text(vcx, &view), "看 [Image #1] 这里");
    assert_eq!(
        chips(vcx, &view),
        vec![("[Image #1]".to_string(), path_of(&b))]
    );
    assert_eq!(row(vcx, &view), vec![path_of(&b)]);
}

/// 排队消息的原地编辑没能写回（那条已经不在了）：编辑内容接到输入框草稿后面，它的图并进
/// 缩略图行，编辑内容里的 `[Image #k]` 变回指向那张图的 chip（编号按它在行里的位置）。
#[gpui::test]
fn 排队编辑退回输入框时标记还原成_chip(cx: &mut gpui::TestAppContext) {
    let a = temp_png("queue", "a.png");
    let b = temp_png("queue", "b.png");
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    start_turn(&mgr, &id, "第一问");
    mgr.send_submission(
        &id,
        ComposerSubmission {
            text: "[Image #1] 排队看图".into(),
            attachments: vec![img(&b)],
            ..ComposerSubmission::default()
        },
    );
    let qid = mgr.snapshot(&id).unwrap().queued_prompts[0].id;
    settle(vcx, &view);
    // 输入框里已经有一张别的图：退回的那张排在它后面，是 #2
    set_composer(vcx, &view, "我的草稿 ");
    attach(vcx, &view, &[&a]);
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.begin_edit_queued(qid, window, cx);
            assert_eq!(
                v.queue_edit_input.read(cx).value().as_ref(),
                "[Image #1] 排队看图",
                "排队卡里原地编辑的是带标记的原文"
            );
            v.queue_edit_input.update(cx, |inp, cx| {
                inp.set_value("[Image #1] 排队看图（改）", window, cx);
            });
        });
    });
    mgr.remove_queued_prompt(&id, qid);
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.save_edit_queued(window, cx));
    });
    settle(vcx, &view);
    assert_eq!(
        composer_text(vcx, &view),
        "我的草稿 [Image #1]\n\n[Image #2] 排队看图（改）"
    );
    assert_eq!(
        chips(vcx, &view),
        vec![
            ("[Image #1]".to_string(), path_of(&a)),
            ("[Image #2]".to_string(), path_of(&b)),
        ]
    );
    assert_eq!(row(vcx, &view), vec![path_of(&a), path_of(&b)]);
}

/// 缺图卡「重新附加」换了文件：chip 跟着改指新图，编号不变。
#[gpui::test]
fn 缺图重新附加后_chip_改指新图(cx: &mut gpui::TestAppContext) {
    let a = temp_png("retarget", "a.png");
    let c = temp_png("retarget", "c.png");
    let (view, vcx, _mgr, _id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    settle(vcx, &view);
    set_composer(vcx, &view, "");
    attach(vcx, &view, &[&a]);
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.replace_image_attachment(0, img(&c), window, cx)
        });
    });
    settle(vcx, &view);
    assert_eq!(row(vcx, &view), vec![path_of(&c)]);
    assert_eq!(composer_text(vcx, &view), "[Image #1] ");
    assert_eq!(
        chips(vcx, &view),
        vec![("[Image #1]".to_string(), path_of(&c))]
    );
}

/// 图已经不在缩略图行里的 chip 画成「图片已移除」（ImageOff）；发出去不写标记、也不另加附件。
#[gpui::test]
fn 图不在行里的_chip_画成已移除_发出去不写标记(cx: &mut gpui::TestAppContext) {
    let a = temp_png("orphan", "a.png");
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    start_turn(&mgr, &id, "第一问");
    settle(vcx, &view);
    set_composer(vcx, &view, "看");
    attach(vcx, &view, &[&a]);
    // 只拿掉缩略图、不动 chip（例如旧草稿里附件没带回来）
    vcx.update(|_, cx| view.update(cx, |v, _| v.attachments.clear()));
    settle(vcx, &view);
    let (_, label) = image_chip_face(&path_of(&a), &[]);
    assert_eq!(&*label, t("agentSession", "imageChipRemoved"));
    let (_, label) = image_chip_face(&path_of(&a), &[path_of(&a)]);
    assert_eq!(
        &*label,
        tr!("agentSession", "imageChipLabel", number = 1).as_str()
    );

    vcx.simulate_keystrokes("enter");
    let snap = mgr.snapshot(&id).unwrap();
    let queued = snap.queued_prompts.last().expect("运行中 Enter 进排队");
    assert_eq!(queued.text, "看");
    assert!(queued.attachments.is_empty());
}

/// 用户气泡、rail 大纲与 ↑ 取回都不带这次发送写进去的 `[Image #k]`；序号超出这次图片张数的照留。
#[gpui::test]
fn 气泡_大纲_取回都不带这次发送的标记(cx: &mut gpui::TestAppContext) {
    let a = temp_png("bubble", "a.png");
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    mgr.apply_driver_events_batch(
        &id,
        vec![
            DriverEvent::TurnStarted {
                turn_id: "t1".into(),
                user_submission: Some(ComposerSubmission {
                    text: "[Image #1] 看看这个和 [Image #2]".into(),
                    attachments: vec![img(&a)],
                    ..ComposerSubmission::default()
                }),
                now_ms: 1000,
            },
            DriverEvent::TextDelta {
                item_id: "a1".into(),
                delta: "好的。".into(),
            },
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 2000,
            },
        ],
    );
    settle(vcx, &view);
    let bubble = view.read_with(&*vcx, |v, _| {
        v.cached_rows.iter().find_map(|r| match r {
            TimelineRow::UserBubble { text, .. } => Some(text.clone()),
            _ => None,
        })
    });
    assert_eq!(bubble.as_deref(), Some("看看这个和 [Image #2]"));
    let rail = view.read_with(&*vcx, |v, _| v.rail_items());
    assert_eq!(rail[0].text, "看看这个和 [Image #2]");
    assert_eq!(
        mgr.snapshot(&id).unwrap().title,
        "看看这个和 [Image #2]",
        "标题也不带这次发送的标记"
    );

    set_composer(vcx, &view, "");
    vcx.simulate_keystrokes("up");
    vcx.run_until_parked();
    assert_eq!(composer_text(vcx, &view), "看看这个和 [Image #2]");
}
