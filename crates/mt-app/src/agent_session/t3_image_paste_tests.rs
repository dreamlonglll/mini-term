//! 对标 T3 Code 完善后的 GUI 会话输入框贴图端到端视图回归测试：
//! 1. `CF_HTML` 混合剪贴板决策（Word/Excel 富文本快照不误贴图、浏览器「复制图片」丢弃 URL、QQ/微信图文混排两样都要）；
//! 2. `Ctrl/Cmd+Shift+V` 纯文本粘贴绕过图片附件与 ≥32 KiB 长文本折叠；
//! 3. 剪贴板同一张截图连贴字节级去重（不同像素不误去重）；
//! 4. SVG 走 `@file` 引用、不支持的图像格式（`.heic`/`.psd`）与损坏/0 字节图明确报错；
//! 5. 超 2000px 大图后台等比缩放到 2000px 长边且不覆盖原文件；
//! 6. 准备中占位卡、点 × 取消与等待就绪自动发送（Held Send + Esc 取消）；
//! 7. 焦点在查找条时按 `Ctrl/Cmd+V` 不被主 Composer 抢走；
//! 8. 多行本地图片路径与 `file://` URI 一次贴入多张图；
//! 9. 先输入一堆文本再粘贴图片：文本中间/末尾/空格前/换行前插图、选区替换、闭合代码围栏后自动换行；
//! 10. 后台准备期间继续打字 / 移动光标：chip 精准落回原粘贴点且不抢实时光标（对标 t3code `Before [Image #1] yazmaya`）；
//! 11. 中文 IME 组字期间图片就绪不丢 chip，组字提交后自动补插回原粘贴点；
//! 12. 图文混拖图片落于文件引用之前，且点击行内图片 chip 可打开大图查看器。

use gpui::{ClipboardEntry, ClipboardItem, ClipboardString};
use mt_app_core::agent_session::{
    AgentDriverKind, ComposerNoticeKind, InlinePillKind, LARGE_PASTE_THRESHOLD_BYTES,
    decode_pill_token_id, image_row,
};

use super::b7_tests::{composer_text, open_view_with, set_composer, settle, start_turn};
use super::*;

fn png_bytes(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    image::RgbaImage::from_pixel(w, h, image::Rgba(rgba))
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn temp_test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mt-t3-paste-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn paste_as_text_key() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-shift-v"
    } else {
        "ctrl-shift-v"
    }
}

fn paste_key() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-v"
    } else {
        "ctrl-v"
    }
}

/// 1. `CF_HTML` 混合剪贴板决策：
/// - Word / Excel 复制富文本附带文字截图（HTML 无 `<img>`）→ 只贴文字、0 图片；
/// - 浏览器「复制图片」（HTML 仅 `<img>` + URL 纯文本）→ 只附图片、不贴 URL；
/// - QQ / 微信图文混排（HTML 同时有 `<img>` 与文字）→ 先贴文字再附图。
#[gpui::test]
fn cf_html_混合剪贴板精准区分富文本快照与浏览器复制图和聊天图文(
    cx: &mut gpui::TestAppContext,
) {
    let (view, vcx, _mgr, _id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    settle(vcx, &view);

    let png = png_bytes(4, 4, [10, 120, 220, 255]);

    // Case A: Word / Excel 富文本快照（CF_HTML 无 <img>）→ 只留文字，不误附截图
    set_composer(vcx, &view, "");
    vcx.update(|window, cx| {
        view.update(cx, |v, _| {
            v.test_clipboard_html = Some(
                "Version:0.9\r\n<!--StartFragment--><p>Excel A1 单元格</p><!--EndFragment-->"
                    .into(),
            );
        });
        cx.write_to_clipboard(ClipboardItem {
            entries: vec![
                ClipboardEntry::String(ClipboardString::new("Excel A1 单元格".into())),
                ClipboardEntry::Image(gpui::Image::from_bytes(gpui::ImageFormat::Png, png.clone())),
            ],
        });
        window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
    });
    vcx.run_until_parked();
    assert_eq!(composer_text(vcx, &view), "Excel A1 单元格");
    assert!(
        view.read_with(&*vcx, |v, _| v.attachments.is_empty()),
        "Word/Excel 富文本快照不应被误附为图片"
    );

    // Case B: 浏览器右键「复制图片」（CF_HTML 仅 <img>，纯文本是图片 URL）→ 只附图，不贴 URL
    set_composer(vcx, &view, "");
    vcx.update(|window, cx| {
        view.update(cx, |v, _| {
            v.test_clipboard_html = Some(
                "Version:0.9\r\n<!--StartFragment--><img src=\"https://cdn.example.com/a.png\"/><!--EndFragment-->".into(),
            );
        });
        cx.write_to_clipboard(ClipboardItem {
            entries: vec![
                ClipboardEntry::String(ClipboardString::new(
                    "https://cdn.example.com/a.png".into(),
                )),
                ClipboardEntry::Image(gpui::Image::from_bytes(gpui::ImageFormat::Png, png.clone())),
            ],
        });
        window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
    });
    vcx.run_until_parked();
    assert_eq!(
        composer_text(vcx, &view),
        "[Image #1] ",
        "浏览器复制图片不应把冗余 URL 贴进输入框"
    );
    let browser_img = view.read_with(&*vcx, |v, _| image_row(&v.attachments));
    assert_eq!(browser_img.len(), 1);
    let _ = std::fs::remove_file(&browser_img[0]);

    // Case C: QQ / 微信图文混排（CF_HTML 同时有 <img> 与文字）→ 两样都要
    set_composer(vcx, &view, "");
    vcx.update(|_, cx| view.update(cx, |v, _| v.attachments.clear()));
    vcx.update(|window, cx| {
        view.update(cx, |v, _| {
            v.test_clipboard_html = Some(
                "<!--StartFragment--><div>看看这个截图<img src=\"file:///tmp/1.png\"/></div><!--EndFragment-->".into(),
            );
        });
        cx.write_to_clipboard(ClipboardItem {
            entries: vec![
                ClipboardEntry::String(ClipboardString::new("看看这个截图".into())),
                ClipboardEntry::Image(gpui::Image::from_bytes(gpui::ImageFormat::Png, png)),
            ],
        });
        window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
    });
    vcx.run_until_parked();
    assert_eq!(composer_text(vcx, &view), "看看这个截图 [Image #1] ");
    let mixed_img = view.read_with(&*vcx, |v, _| image_row(&v.attachments));
    assert_eq!(mixed_img.len(), 1);
    let _ = std::fs::remove_file(&mixed_img[0]);
}

/// 2. `Ctrl+Shift+V` / `Cmd+Shift+V` 纯文本粘贴绕过图片附件和 ≥32 KiB 长文本折叠。
#[gpui::test]
fn ctrl_shift_v_纯文本粘贴跳过图片附件与长文本折叠(cx: &mut gpui::TestAppContext) {
    let (view, vcx, _mgr, _id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    settle(vcx, &view);
    set_composer(vcx, &view, "");

    // 2a. 图文剪贴板按 Ctrl+Shift+V → 只粘纯文本，不附图片
    let png = png_bytes(4, 4, [200, 10, 10, 255]);
    vcx.update(|_, cx| {
        cx.write_to_clipboard(ClipboardItem {
            entries: vec![
                ClipboardEntry::String(ClipboardString::new("只要纯文本".into())),
                ClipboardEntry::Image(gpui::Image::from_bytes(gpui::ImageFormat::Png, png)),
            ],
        });
    });
    vcx.simulate_keystrokes(paste_as_text_key());
    vcx.run_until_parked();
    assert_eq!(composer_text(vcx, &view), "只要纯文本");
    assert!(
        view.read_with(&*vcx, |v, _| v.attachments.is_empty()),
        "Ctrl+Shift+V 不应附加图片"
    );

    // 2b. >= 32 KiB 长文本按 Ctrl+Shift+V → 直接内联展开，不折成 PastedText pill
    set_composer(vcx, &view, "");
    let big_text = "x".repeat(LARGE_PASTE_THRESHOLD_BYTES + 128);
    vcx.update(|_, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(big_text.clone()));
    });
    vcx.simulate_keystrokes(paste_as_text_key());
    vcx.run_until_parked();
    assert_eq!(composer_text(vcx, &view), big_text);
    let token_count = view.read_with(&*vcx, |v, cx| v.composer_input.read(cx).tokens().len());
    assert_eq!(token_count, 0, "Ctrl+Shift+V 不应把长文本折成 pill");
}

/// 3. 同一张剪贴板截图连贴两次：字节级去重只留一张缩略图且不留重复文件；换不同像素截图则新增 #2。
#[gpui::test]
fn 同一张截图连贴字节去重_不同像素截图独立保留(cx: &mut gpui::TestAppContext) {
    let (view, vcx, _mgr, _id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    settle(vcx, &view);
    set_composer(vcx, &view, "");

    let red = png_bytes(8, 8, [220, 30, 30, 255]);
    let blue = png_bytes(8, 8, [30, 30, 220, 255]);

    for _ in 0..2 {
        vcx.update(|window, cx| {
            cx.write_to_clipboard(ClipboardItem {
                entries: vec![ClipboardEntry::Image(gpui::Image::from_bytes(
                    gpui::ImageFormat::Png,
                    red.clone(),
                ))],
            });
            window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
        });
        vcx.run_until_parked();
    }

    let after_dup = view.read_with(&*vcx, |v, _| image_row(&v.attachments));
    assert_eq!(
        after_dup.len(),
        1,
        "同一张截图连贴两次应字节去重为 1 张缩略图"
    );
    assert_eq!(composer_text(vcx, &view), "[Image #1] [Image #1] ");

    // 同尺寸不同像素截图：不得误去重
    vcx.update(|window, cx| {
        cx.write_to_clipboard(ClipboardItem {
            entries: vec![ClipboardEntry::Image(gpui::Image::from_bytes(
                gpui::ImageFormat::Png,
                blue,
            ))],
        });
        window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
    });
    vcx.run_until_parked();

    let after_blue = view.read_with(&*vcx, |v, _| image_row(&v.attachments));
    assert_eq!(after_blue.len(), 2, "不同像素截图应作为第 2 张独立缩略图");
    assert_eq!(
        composer_text(vcx, &view),
        "[Image #1] [Image #1] [Image #2] "
    );
    for p in after_blue {
        let _ = std::fs::remove_file(p);
    }
}

/// 4. SVG 走 `@file` 引用、`.heic` 报不支持格式、损坏/空 PNG 报无法读取且不进附件条。
#[gpui::test]
fn svg走文件引用_不支持格式与损坏图明确报错不进附件条(
    cx: &mut gpui::TestAppContext,
) {
    let dir = temp_test_dir("classify");
    let svg = dir.join("diagram.svg");
    std::fs::write(&svg, "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>").unwrap();
    let broken = dir.join("broken.png");
    std::fs::write(&broken, b"not-a-valid-png").unwrap();
    let heic = dir.join("photo.heic");
    std::fs::write(&heic, b"fake-heic-payload").unwrap();

    let (view, vcx, _mgr, _id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    settle(vcx, &view);
    set_composer(vcx, &view, "");

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.attach_external_paths(&[svg.clone(), heic.clone(), broken.clone()], window, cx);
        });
    });
    vcx.run_until_parked();

    let (atts, tokens, notices) = view.read_with(&*vcx, |v, cx| {
        (
            v.attachments.clone(),
            v.composer_input
                .read(cx)
                .tokens()
                .iter()
                .filter_map(|sp| decode_pill_token_id(sp.token().id().as_ref()))
                .collect::<Vec<_>>(),
            v.composer_notices
                .ordered()
                .iter()
                .map(|n| (n.kind, n.text.clone()))
                .collect::<Vec<_>>(),
        )
    });

    assert!(
        atts.is_empty(),
        "SVG、HEIC 与损坏 PNG 都不应作为光栅图附件入列"
    );
    assert!(
        tokens.iter().any(
            |k| matches!(k, InlinePillKind::File { rel_path } if rel_path.ends_with("diagram.svg"))
        ),
        "SVG 应转为 @file 行内引用: {tokens:?}"
    );
    assert!(
        notices
            .iter()
            .any(|(k, _)| *k == ComposerNoticeKind::Attachment),
        "HEIC / 损坏图应在输入卡提示条报错: {notices:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 5. 超过 2000px 的大图在后台自动缩放到长边 2000px，不修改磁盘原文件。
#[gpui::test]
fn 超2000px大图后台自动缩放且不改原文件(cx: &mut gpui::TestAppContext) {
    let dir = temp_test_dir("big");
    let big = dir.join("4k.png");
    image::RgbaImage::from_pixel(2400, 12, image::Rgba([20, 180, 90, 255]))
        .save_with_format(&big, image::ImageFormat::Png)
        .unwrap();

    let (view, vcx, _mgr, _id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    settle(vcx, &view);
    set_composer(vcx, &view, "");

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.attach_external_paths(std::slice::from_ref(&big), window, cx);
        });
    });
    vcx.run_until_parked();

    let imgs = view.read_with(&*vcx, |v, _| image_row(&v.attachments));
    assert_eq!(imgs.len(), 1);
    let prepared_path = PathBuf::from(&imgs[0]);
    assert_ne!(prepared_path, big, "缩放副本不应覆盖原文件");
    let scaled = image::open(&prepared_path).unwrap();
    assert_eq!((scaled.width(), scaled.height()), (2000, 10));
    let original = image::open(&big).unwrap();
    assert_eq!((original.width(), original.height()), (2400, 12));

    let _ = std::fs::remove_file(&prepared_path);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 6. 准备中占位卡、等待发送（Held Send）、按 Esc 取消等待与点 × 取消占位卡都能正常渲染与生效。
#[gpui::test]
fn 准备中占位卡与等待发送横幅渲染及esc和取消交互(
    cx: &mut gpui::TestAppContext,
) {
    let (view, vcx, mgr, id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    start_turn(&mgr, &id, "第一问");
    settle(vcx, &view);
    set_composer(vcx, &view, "看图");

    // 模拟一张仍在后台准备的图片占位槽位
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.preparing_images.push(image_intake::PreparingImageSlot {
                id: 42,
                name: "4k.png".into(),
                anchor_id: 0,
                hidden_duplicate: false,
            });
            v.submit_composer(false, window, cx);
        });
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();

    assert!(
        view.read_with(&*vcx, |v, _| v.held_send.is_some()),
        "存在准备中图片时发送应挂起为 held_send"
    );
    assert!(
        mgr.snapshot(&id).unwrap().queued_prompts.is_empty(),
        "挂起期间不应提前发出漏掉图片的消息"
    );

    // 按 Esc 优先取消等待发送（且不触发其他误操作）
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(
        view.read_with(&*vcx, |v, _| v.held_send.is_none()),
        "Esc 应取消等待发送"
    );

    // 再次挂起后点击取消准备中占位卡：槽位消失且 held_send 一并取消
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.submit_composer(false, window, cx);
            assert!(v.held_send.is_some());
            v.cancel_preparing_image(42, cx);
        });
        let _ = window.draw(cx);
    });
    assert!(view.read_with(&*vcx, |v, _| v.preparing_images.is_empty()
        && v.held_send.is_none()));
}

/// 7. 焦点停在会话内查找条时按 `Ctrl/Cmd+V`，根节点不得把剪贴板图片抢进主 Composer。
#[gpui::test]
fn 查找条持焦时粘贴不被主输入框劫持(cx: &mut gpui::TestAppContext) {
    let (view, vcx, _mgr, _id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    settle(vcx, &view);

    let png = png_bytes(4, 4, [90, 90, 200, 255]);
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.open_chat_find_bar(window, cx));
        cx.write_to_clipboard(ClipboardItem {
            entries: vec![ClipboardEntry::Image(gpui::Image::from_bytes(
                gpui::ImageFormat::Png,
                png,
            ))],
        });
        let _ = window.draw(cx);
    });
    vcx.simulate_keystrokes(paste_key());
    vcx.run_until_parked();

    assert!(
        view.read_with(&*vcx, |v, _| v.attachments.is_empty()
            && v.preparing_images.is_empty()),
        "查找条持焦时主 Composer 不应偷接剪贴板图片"
    );
}

/// 8. 多行本地图片路径与 `file://` URI 一次粘贴可附进多张图。
#[gpui::test]
fn 多行路径与file_uri一次粘贴附多张图(cx: &mut gpui::TestAppContext) {
    let dir = temp_test_dir("multi-uri");
    let a = dir.join("one.png");
    let b = dir.join("two pic.png");
    std::fs::write(&a, png_bytes(4, 4, [10, 20, 30, 255])).unwrap();
    std::fs::write(&b, png_bytes(4, 4, [40, 50, 60, 255])).unwrap();

    let b_uri = {
        let s = b.to_string_lossy().replace('\\', "/").replace(' ', "%20");
        if s.starts_with('/') {
            format!("file://{s}")
        } else {
            format!("file:///{s}")
        }
    };
    let text = format!("\"{}\"\n{b_uri}", a.display());

    let (view, vcx, _mgr, _id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    settle(vcx, &view);
    set_composer(vcx, &view, "");

    vcx.update(|window, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
    });
    vcx.run_until_parked();

    assert_eq!(composer_text(vcx, &view), "[Image #1] [Image #2] ");
    assert_eq!(
        view.read_with(&*vcx, |v, _| image_row(&v.attachments))
            .len(),
        2
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 9. 先输入一堆文本再粘贴图片：覆盖文本中间空格前、选区替换、换行前与闭合代码围栏后插图，
/// 确保无双空格、光标落在合理位置且不破坏 Markdown 代码块。
#[gpui::test]
fn 先输入文本再在中间末尾选区与代码围栏后粘贴图片(
    cx: &mut gpui::TestAppContext,
) {
    let (view, vcx, _mgr, _id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    settle(vcx, &view);

    let p1 = png_bytes(4, 4, [20, 120, 220, 255]);
    let p2 = png_bytes(4, 4, [220, 80, 20, 255]);
    let p3 = png_bytes(4, 4, [40, 200, 90, 255]);

    // 9a. 先输入一堆中文文本，光标停在已有空格前（"请帮我分析一下| 这一段的报错"）粘贴截图：
    //     吸收后面的空格并补尾随空格，绝不出现双空格，且光标停在空格后、继续打字不与 chip 粘连
    set_composer(vcx, &view, "请帮我分析一下 这一段的报错");
    let before_space = "请帮我分析一下".len();
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.composer_input.update(cx, |inp, cx| {
                inp.set_selected_range(before_space..before_space, cx);
            });
        });
        cx.write_to_clipboard(ClipboardItem {
            entries: vec![ClipboardEntry::Image(gpui::Image::from_bytes(
                gpui::ImageFormat::Png,
                p1,
            ))],
        });
        window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
    });
    vcx.run_until_parked();
    assert_eq!(
        composer_text(vcx, &view),
        "请帮我分析一下 [Image #1] 这一段的报错",
        "光标后已有空格时应吸收单空格，不产生双空格"
    );
    let expected_caret = "请帮我分析一下 [Image #1] ".len();
    assert_eq!(
        view.read_with(&*vcx, |v, cx| v.composer_input.read(cx).selected_range()),
        expected_caret..expected_caret,
        "光标应停在尾随空格之后"
    );

    // 9b. 选中中间一段文字（"这一段"）再贴第二张图：直接替换选中文本且不留多余空格
    let sel_start = "请帮我分析一下 [Image #1] ".len();
    let sel_end = "请帮我分析一下 [Image #1] 这一段".len();
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.composer_input.update(cx, |inp, cx| {
                inp.set_selected_range(sel_start..sel_end, cx);
            });
        });
        cx.write_to_clipboard(ClipboardItem {
            entries: vec![ClipboardEntry::Image(gpui::Image::from_bytes(
                gpui::ImageFormat::Png,
                p2,
            ))],
        });
        window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
    });
    vcx.run_until_parked();
    assert_eq!(
        composer_text(vcx, &view),
        "请帮我分析一下 [Image #1] [Image #2] 的报错"
    );

    // 9c. 先输入完整 Markdown 代码块，光标停在闭合围栏 ``` 后再贴图：自动换新行再插 chip
    let fenced = "```ts\nconst x = 1;\n```";
    set_composer(vcx, &view, fenced);
    vcx.update(|window, cx| {
        cx.write_to_clipboard(ClipboardItem {
            entries: vec![ClipboardEntry::Image(gpui::Image::from_bytes(
                gpui::ImageFormat::Png,
                p3,
            ))],
        });
        window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
    });
    vcx.run_until_parked();
    assert_eq!(
        composer_text(vcx, &view),
        "```ts\nconst x = 1;\n```\n[Image #3] ",
        "闭合代码围栏后贴图必须另起一行，防止破坏围栏闭合"
    );

    for p in view.read_with(&*vcx, |v, _| image_row(&v.attachments)) {
        let _ = std::fs::remove_file(p);
    }
}

/// 10. 对标 t3code `composerAttachmentInsertion.test.ts`：
/// 先输入文本 → 粘贴图片（捕获锚点）→ 后台准备期间继续打字 / 移开光标选中别处 → 图片就绪后 chip
/// 精准落回原粘贴点，且用户实时光标与选区保持原位不被抢走。
#[gpui::test]
fn 粘贴图片准备期间继续打字_chip精准落回原粘贴点且不抢光标(
    cx: &mut gpui::TestAppContext,
) {
    let dir = temp_test_dir("anchor-typing");
    let a = dir.join("shot.png");
    let b = dir.join("shot2.png");
    std::fs::write(&a, png_bytes(8, 8, [60, 140, 220, 255])).unwrap();
    std::fs::write(&b, png_bytes(8, 8, [220, 140, 60, 255])).unwrap();

    let (view, vcx, _mgr, _id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    settle(vcx, &view);

    // 1. 先输入 `Before `，在末尾捕获粘贴锚点（模拟异步准备窗口）
    set_composer(vcx, &view, "Before ");
    let anchor_id = vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            let (text, range) = {
                let inp = v.composer_input.read(cx);
                (inp.value().to_string(), inp.selected_range())
            };
            v.last_composer_text = text;
            v.pending_image_insertions.capture(range)
        })
    });

    // 2. 后台还在压缩时用户继续键入 `yaz`（走真实输入框编辑，触发 `InputEvent::Change` 追踪锚点）
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.composer_input.update(cx, |inp, cx| {
                inp.insert("yaz", window, cx);
            });
        });
    });
    vcx.run_until_parked();
    assert_eq!(composer_text(vcx, &view), "Before yaz");

    // 3. 图片准备完成并按原锚点插入：chip 应落在 `Before ` 与 `yaz` 之间，且光标保持在 `yaz` 末尾
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.attach_images_with_chips_at(
                vec![(a.clone(), "shot.png".into())],
                Some(anchor_id),
                window,
                cx,
            );
            v.release_anchor_if_unused(anchor_id);
        });
    });
    vcx.run_until_parked();
    assert_eq!(composer_text(vcx, &view), "Before [Image #1] yaz");

    // 4. 用户无感继续输入 `maya`，精准接在 `yaz` 后面
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.composer_input.update(cx, |inp, cx| {
                inp.insert("maya", window, cx);
            });
        });
    });
    vcx.run_until_parked();
    assert_eq!(
        composer_text(vcx, &view),
        "Before [Image #1] yazmaya",
        "继续打字应紧接在原有输入之后，完整对齐 t3code 行为"
    );

    // 5. 在 "First Second" 中间捕获锚点后用户拖选右侧 "Second"：图片插入不应覆盖或吞并用户的选区
    set_composer(vcx, &view, "First Second");
    let mid = "First ".len();
    let anchor2 = vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.last_composer_text = "First Second".into();
            v.composer_input.update(cx, |inp, cx| {
                inp.set_selected_range(mid..mid, cx);
            });
            let id = v.pending_image_insertions.capture(mid..mid);
            // 后台准备期间用户拖选了右侧的 "Second"
            v.composer_input.update(cx, |inp, cx| {
                inp.set_selected_range(mid.."First Second".len(), cx);
            });
            id
        })
    });
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.attach_images_with_chips_at(
                vec![(b.clone(), "shot2.png".into())],
                Some(anchor2),
                window,
                cx,
            );
            v.release_anchor_if_unused(anchor2);
        });
    });
    vcx.run_until_parked();
    assert_eq!(composer_text(vcx, &view), "First [Image #2] Second");
    let sel_text = view.read_with(&*vcx, |v, cx| {
        let inp = v.composer_input.read(cx);
        let r = inp.selected_range();
        inp.value()[r].to_string()
    });
    assert_eq!(sel_text, "Second", "用户另选的文字应保持完好且维持选中态");

    let _ = std::fs::remove_dir_all(&dir);
}

/// 11. 中文 IME 正在组字时后台图片准备完成：不再静默丢弃 chip，而是暂存并在组字提交后自动补插回原粘贴点。
#[gpui::test]
fn ime组字期间图片就绪不丢chip_组字提交后自动补插回原粘贴点(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::EntityInputHandler as _;

    let dir = temp_test_dir("ime-defer");
    let shot = dir.join("ime.png");
    std::fs::write(&shot, png_bytes(6, 6, [120, 200, 80, 255])).unwrap();

    let (view, vcx, _mgr, _id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    settle(vcx, &view);

    set_composer(vcx, &view, "先看这里 ");
    let anchor_id = vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            let (text, range) = {
                let inp = v.composer_input.read(cx);
                (inp.value().to_string(), inp.selected_range())
            };
            v.last_composer_text = text;
            let id = v.pending_image_insertions.capture(range);
            // 模拟中文输入法进入组字态（preedit = "nihao"）
            v.composer_input.update(cx, |inp, cx| {
                inp.replace_and_mark_text_in_range(None, "nihao", None, window, cx);
            });
            // 组字期间后台图片完成：chip 应暂存进 deferred 队列而非静默丢失
            v.attach_images_with_chips_at(
                vec![(shot.clone(), "ime.png".into())],
                Some(id),
                window,
                cx,
            );
            assert_eq!(
                v.deferred_image_chips.len(),
                1,
                "IME 组字态下应暂缓插入行内 chip 而非静默丢弃"
            );
            id
        })
    });

    // 用户按空格上屏中文「你好」：触发 Change，IME 结束并自动把暂存的 chip 补插回原粘贴点
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.composer_input.update(cx, |inp, cx| {
                inp.replace_text_in_range(None, "你好", window, cx);
            });
        });
    });
    vcx.run_until_parked();

    assert_eq!(composer_text(vcx, &view), "先看这里 [Image #1] 你好");
    assert!(
        view.read_with(&*vcx, |v, _| v.deferred_image_chips.is_empty()),
        "组字提交后暂存队列应已清空"
    );
    assert!(
        view.read_with(&*vcx, |v, _| v
            .pending_image_insertions
            .resolve(anchor_id, "先看这里 [Image #1] 你好")
            .is_none()),
        "补插完成后锚点应自动释放"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 12. 同一批拖入/粘贴「图片 + 普通文件」时图片 chip 落在文件引用之前，且点击行内图片 chip 可打开大图查看器。
#[gpui::test]
fn 图文混拖图片落于文件引用之前_点击行内图片chip打开大图预览(
    cx: &mut gpui::TestAppContext,
) {
    let dir = temp_test_dir("mixed-and-click");
    let shot = dir.join("ui.png");
    let doc = dir.join("spec.md");
    std::fs::write(&shot, png_bytes(6, 6, [180, 40, 160, 255])).unwrap();
    std::fs::write(&doc, "# spec").unwrap();

    let (view, vcx, _mgr, _id) = open_view_with(cx, AgentDriverKind::ClaudeStream);
    settle(vcx, &view);
    set_composer(vcx, &view, "对照一下");

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.attach_external_paths(&[shot.clone(), doc.clone()], window, cx);
        });
    });
    vcx.run_until_parked();

    let text = composer_text(vcx, &view);
    let img_pos = text.find("[Image #1]").expect("应包含图片 chip");
    let file_pos = text.find("spec.md").expect("应包含文件引用");
    assert!(
        img_pos < file_pos,
        "异步图片完成后应按粘贴锚点插在同步文件引用之前，实际: {text:?}"
    );

    // 点击行内图片 chip 打开大图查看器（对齐 t3code ImageContextChip）
    let opened = vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.open_inline_image_chip(&shot.to_string_lossy(), window, cx)
        })
    });
    assert!(
        opened,
        "图片仍在附件栏且存在时，点击行内 chip 应打开大图预览"
    );
    assert!(
        view.read_with(&*vcx, |v, _| v.media_lightbox.is_some()),
        "点击行内图片 chip 后应呈现大图灯箱"
    );
    settle(vcx, &view);

    let _ = std::fs::remove_dir_all(&dir);
}
