use super::*;

#[test]
fn 远程图片必须先获批准_本地图片保持自动加载() {
    assert!(!markdown_image_can_load(true, false));
    assert!(markdown_image_can_load(true, true));
    assert!(markdown_image_can_load(false, false));
}

#[test]
fn svg_判定_不被查询串骗到() {
    // 徽章 URL 常带 `?style=`,扩展名只看路径那一截
    assert!(is_svg_target(
        "https://img.shields.io/badge/a-b.svg?style=flat"
    ));
    assert!(is_svg_target("D:\\icons\\a.SVG"));
    assert!(!is_svg_target("https://x.dev/a.png"));
    assert!(!is_svg_target("a/b.svg.png"), "只看最后一段扩展名");
}

#[test]
fn 外链徽章与普通图片分流() {
    let mut img = MdImage {
        url: "a.png".into(),
        ..Default::default()
    };
    assert_eq!(external_image_link(&img), None);

    img.link = Some("https://github.com/a/b".into());
    assert_eq!(external_image_link(&img), Some("https://github.com/a/b"));

    img.link = Some("  HTTP://EXAMPLE.COM  ".into());
    assert_eq!(external_image_link(&img), Some("HTTP://EXAMPLE.COM"));

    // 非 http(s) 的链接不走外链截流,允许点开放大浮层
    img.link = Some("./other.md".into());
    assert_eq!(external_image_link(&img), None);
    img.link = Some("   ".into());
    assert_eq!(external_image_link(&img), None);
}

#[test]
fn 图片悬停提示拼上_title_与放大说明() {
    let open = t("fileViewer", "lightboxOpen");
    assert_eq!(md_image_tooltip(None), open);
    assert_eq!(md_image_tooltip(Some("   ")), open);
    assert_eq!(md_image_tooltip(Some("架构图")), format!("架构图\n{open}"));
}

#[test]
fn html_宽高属性决定正文显示尺寸且等比夹在列宽内() {
    let frame = image::Frame::new(image::RgbaImage::from_pixel(
        400,
        200,
        image::Rgba([0, 0, 0, 255]),
    ));
    let render_img = gpui::RenderImage::new(vec![frame]);

    let plain = MdImage::default();
    let (w, ratio) = md_image_display_size(&render_img, false, &plain, 860.0);
    assert_eq!(w, 400.0);
    assert!((ratio - 2.0).abs() < 1e-4);

    let sized = MdImage {
        html_width: Some(128),
        html_height: Some(128),
        ..Default::default()
    };
    let (w, ratio) = md_image_display_size(&render_img, false, &sized, 860.0);
    assert_eq!(w, 128.0);
    assert!((ratio - 1.0).abs() < 1e-4);

    // 显式宽高超过列宽时按列宽压窄,但保留原宽高比
    let wide = MdImage {
        html_width: Some(1000),
        html_height: Some(500),
        ..Default::default()
    };
    let (w, ratio) = md_image_display_size(&render_img, false, &wide, 600.0);
    assert_eq!(w, 600.0);
    assert!((ratio - 2.0).abs() < 1e-4);

    let height_only = MdImage {
        html_height: Some(100),
        ..Default::default()
    };
    let (w, ratio) = md_image_display_size(&render_img, false, &height_only, 860.0);
    assert_eq!(w, 200.0);
    assert!((ratio - 2.0).abs() < 1e-4);
}

/// frontmatter 那一块真在 TextView 里画一遍:开了扩展才是代码块(右上角有复制
/// 按钮),复制出来的是 YAML 原文;同一段原文不开扩展就只是分隔线 + 标题。
mod frontmatter_view {
    use gpui::{
        AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, SharedString,
        Styled as _, TestAppContext, VisualTestContext, Window, div,
    };
    use gpui_component::text::TextView;

    use super::super::super::code_copy::{CodeCopyFeedback, code_copy_actions};
    use super::super::super::markdown::{MdSegment, split_md_document};
    use super::super::frontmatter_text_view;

    type BuildView = Box<dyn Fn(&Entity<CodeCopyFeedback>) -> TextView>;

    struct Host {
        feedback: Entity<CodeCopyFeedback>,
        build: BuildView,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child((self.build)(&self.feedback))
        }
    }

    fn open(cx: &mut TestAppContext, build: BuildView) -> &mut VisualTestContext {
        cx.update(gpui_component::init);
        let feedback = cx.new(|_| CodeCopyFeedback::default());
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let host = cx.new(|_| Host { feedback, build });
            gpui_component::Root::new(host, window, cx)
        });
        cx.run_until_parked();
        cx
    }

    fn frontmatter_source() -> SharedString {
        let doc = split_md_document("---\ntitle: 示例\nlayout: post\n---\n\n# 正文\n");
        let Some(MdSegment::Frontmatter(raw)) = doc.segs.first() else {
            panic!("应切出 frontmatter 块:{:?}", doc.segs);
        };
        raw.clone().into()
    }

    #[gpui::test]
    fn 开了扩展画成代码块_复制得到_yaml_原文(cx: &mut TestAppContext) {
        let raw = frontmatter_source();
        let cx = open(
            cx,
            Box::new(move |feedback| {
                frontmatter_text_view("fm".into(), raw.clone())
                    .code_block_actions(code_copy_actions(feedback, 0))
            }),
        );
        let button = cx
            .debug_bounds("md-code-copy")
            .expect("frontmatter 应画成带复制按钮的代码块");
        cx.simulate_click(button.center(), Default::default());
        cx.run_until_parked();
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("title: 示例\nlayout: post".to_string())
        );
    }

    #[gpui::test]
    fn 不开扩展时同一段原文不是代码块(cx: &mut TestAppContext) {
        let raw = frontmatter_source();
        let cx = open(
            cx,
            Box::new(move |feedback| {
                TextView::markdown("fm", raw.clone())
                    .code_block_actions(code_copy_actions(feedback, 0))
            }),
        );
        assert!(
            cx.debug_bounds("md-code-copy").is_none(),
            "不开 frontmatter 时它是分隔线 + setext 标题,没有代码块"
        );
    }
}

/// Markdown 预览里的图片点击放大端到端视图测试:
/// 覆盖顶层图片段落、列表/引用/表格/混合段落/纯 HTML `<img>`、缩放与关闭交互,
/// 以及外链徽章(`[![alt](img)](https://...)`)不被放大浮层劫持。
mod markdown_image_lightbox {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use gpui::{
        AppContext as _, Entity, Modifiers, ScrollDelta, TestAppContext, VisualTestContext, point,
        px,
    };

    use super::super::super::{DocumentSource, FileViewer};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDoc {
        dir: PathBuf,
        md_path: PathBuf,
    }

    impl Drop for TempDoc {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn write_test_doc(md_content: &str) -> TempDoc {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mini-term-md-img-lightbox-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("创建临时测试目录");

        // 写一张真实的 120×80 PNG(让 ImageAssetLoader 真读盘解码)
        let img = image::RgbaImage::from_pixel(120, 80, image::Rgba([40, 120, 220, 255]));
        img.save(dir.join("shot.png")).expect("写出测试 PNG");

        let md_path = dir.join("README.md");
        std::fs::write(&md_path, md_content).expect("写出测试 Markdown");
        TempDoc { dir, md_path }
    }

    fn open_viewer<'a>(
        cx: &'a mut TestAppContext,
        doc: &TempDoc,
    ) -> (Entity<FileViewer>, &'a mut VisualTestContext) {
        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        let source = DocumentSource::Local {
            project_id: "p1".into(),
            project_root: doc.dir.clone(),
            path: doc.md_path.clone(),
        };
        let mut viewer_slot: Option<Entity<FileViewer>> = None;
        let (_, vcx) = cx.add_window_view(|window, cx| {
            let viewer = cx.new(|cx| FileViewer::new_document(source, None, window, cx));
            viewer_slot = Some(viewer.clone());
            gpui_component::Root::new(viewer, window, cx)
        });
        // 等待后台读盘、图片解码和帧刷新落定
        for _ in 0..20 {
            vcx.run_until_parked();
            let _ = vcx.refresh();
            vcx.run_until_parked();
            if !viewer_slot
                .as_ref()
                .unwrap()
                .read_with(vcx, |v, _| v.doc.loading())
            {
                // 再给图片后台解码两轮机会
                std::thread::sleep(std::time::Duration::from_millis(15));
                vcx.run_until_parked();
                let _ = vcx.refresh();
                vcx.run_until_parked();
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        (viewer_slot.expect("viewer 已创建"), vcx)
    }

    fn pump(vcx: &mut VisualTestContext) {
        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();
    }

    fn wait_bounds(
        vcx: &mut VisualTestContext,
        selector: &'static str,
    ) -> Option<gpui::Bounds<gpui::Pixels>> {
        for _ in 0..30 {
            if let Some(bounds) = vcx.debug_bounds(selector) {
                return Some(bounds);
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
            pump(vcx);
        }
        vcx.debug_bounds(selector)
    }

    #[gpui::test]
    fn 点击顶层_markdown_图片打开浮层并支持缩放切换与关闭(
        cx: &mut TestAppContext,
    ) {
        let doc = write_test_doc("# 示例\n\n![主界面](shot.png \"截图说明\")\n");
        let (viewer, vcx) = open_viewer(cx, &doc);

        let img_bounds =
            wait_bounds(vcx, "file-viewer-md-img-1-0").expect("顶层 Markdown 图片应渲染出可点击框");
        assert!(vcx.debug_bounds("image-lightbox").is_none());

        // 点图 → 打开放大浮层(默认适应窗口,120×80 小图在默认窗口下封顶 2.0×)
        vcx.simulate_click(img_bounds.center(), Modifiers::default());
        pump(vcx);
        let lb_bounds = wait_bounds(vcx, "image-lightbox").expect("点击图片后应打开放大浮层");
        // 等浮层开场滑入动画到位(工具栏从顶边外滑进窗口内,y >= 0 才在视口可点区域)
        let actual_btn = (0..30)
            .find_map(|_| {
                let b = vcx.debug_bounds("lightbox-actual");
                if b.is_some_and(|b| b.origin.y >= px(0.0)) {
                    return b;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
                pump(vcx);
                None
            })
            .expect("浮层工具栏应滑入视口");
        assert!(vcx.debug_bounds("lightbox-zoom-in").is_some());
        assert!(vcx.debug_bounds("lightbox-fit").is_some());
        let initial_zoom = viewer.read_with(vcx, |v, cx| {
            let lb = v.lightbox.as_ref().expect("lightbox 打开");
            assert!(lb.read(cx).is_fitted());
            lb.read(cx).current_zoom()
        });
        assert!(
            (initial_zoom - 2.0).abs() < 1e-3,
            "小图初始适应封顶 2×: {initial_zoom}"
        );

        // 点「原始大小」→ 缩放到 100%
        vcx.simulate_click(actual_btn.center(), Modifiers::default());
        pump(vcx);
        let actual_zoom = viewer.read_with(vcx, |v, cx| {
            let lb = v.lightbox.as_ref().unwrap().read(cx);
            assert!(!lb.is_fitted());
            lb.current_zoom()
        });
        assert!(
            (actual_zoom - 1.0).abs() < 1e-3,
            "原始大小应为 100%: {actual_zoom}"
        );

        // 点「+」→ 跳到下一档 125%
        let zoom_in_btn = vcx.debug_bounds("lightbox-zoom-in").unwrap();
        vcx.simulate_click(zoom_in_btn.center(), Modifiers::default());
        pump(vcx);
        let stepped = viewer.read_with(vcx, |v, cx| {
            v.lightbox.as_ref().unwrap().read(cx).current_zoom()
        });
        assert!((stepped - 1.25).abs() < 1e-3, "点 + 应跳到 125%: {stepped}");

        // 滚轮放大一格(×1.25)
        vcx.simulate_event(gpui::ScrollEvent {
            position: lb_bounds.center(),
            delta: ScrollDelta::Pixels(point(px(0.0), px(60.0))),
            modifiers: Modifiers::default(),
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        });
        pump(vcx);
        let scrolled = viewer.read_with(vcx, |v, cx| {
            v.lightbox.as_ref().unwrap().read(cx).current_zoom()
        });
        assert!(
            scrolled > stepped + 0.1,
            "向上滚轮应继续放大: {stepped} -> {scrolled}"
        );

        // 点「适应窗口」→ 回到适应态
        let fit_btn = vcx.debug_bounds("lightbox-fit").unwrap();
        vcx.simulate_click(fit_btn.center(), Modifiers::default());
        pump(vcx);
        viewer.read_with(vcx, |v, cx| {
            let lb = v.lightbox.as_ref().unwrap().read(cx);
            assert!(lb.is_fitted());
            assert!((lb.current_zoom() - initial_zoom).abs() < 1e-3);
        });

        // 按 Esc → 关闭浮层
        vcx.simulate_keystrokes("escape");
        pump(vcx);
        assert!(
            viewer.read_with(vcx, |v, _| v.lightbox.is_none()),
            "按 Esc 后宿主应释放浮层"
        );
    }

    #[gpui::test]
    fn 列表_引用_混合段落_表格与纯_html_图片均可点开放大(
        cx: &mut TestAppContext,
    ) {
        let cases = [
            ("列表图片", "- ![列表图](shot.png)\n", "md-blk-img-2-0"),
            ("引用图片", "> ![引用图](shot.png)\n", "md-blk-img-2-0"),
            (
                "混合行内图片",
                "说明文字 ![行内图](shot.png) 后续\n",
                "md-inline-img-13-0",
            ),
            (
                "表格图片",
                "| 说明 | 图 |\n|---|---|\n| 示例 | ![表图](shot.png) |\n",
                "md-blk-img-0-0",
            ),
            (
                "纯 HTML img",
                "<p align=\"center\"><img src=\"shot.png\" width=\"64\" height=\"40\" alt=\"Logo\"></p>\n",
                "md-blk-img-0-0",
            ),
            // 有引用就整篇交给一个 TextView,定义表从插件收到的全文里取
            (
                "引用式图片",
                "![引用式][shot]\n\n[shot]: shot.png\n",
                "md-blk-img-0-0",
            ),
            (
                "行内引用式图片",
                "说明文字 ![行内][Shot] 后续\n\n[shot]: shot.png\n",
                "md-inline-img-13-0",
            ),
        ];
        for (name, md, elem_id) in cases {
            let doc = write_test_doc(md);
            let (viewer, vcx) = open_viewer(cx, &doc);
            let bounds = wait_bounds(vcx, elem_id)
                .unwrap_or_else(|| panic!("{name}: 应渲染出可点击图片框 ({elem_id})"));
            vcx.simulate_click(bounds.center(), Modifiers::default());
            pump(vcx);
            assert!(
                viewer.read_with(vcx, |v, _| v.lightbox.is_some()),
                "{name}: 点击图片应打开放大浮层"
            );
            vcx.simulate_keystrokes("escape");
            pump(vcx);
            assert!(
                viewer.read_with(vcx, |v, _| v.lightbox.is_none()),
                "{name}: 按 Esc 应关闭浮层"
            );
        }
    }

    /// 浮层快捷键:`=` 放大、Ctrl+1 原始大小、`0` 回适应窗口。真窗口里 Ctrl+1 还要
    /// Workspace 的 `selectPaneN` 让路放行(`Workspace::on_select_pane`),这里没有
    /// Workspace,只钉住浮层自己认这组键。
    #[gpui::test]
    fn 浮层快捷键_ctrl_1_回原始大小(cx: &mut TestAppContext) {
        let doc = write_test_doc("![主界面](shot.png)\n");
        let (viewer, vcx) = open_viewer(cx, &doc);
        let img_bounds = wait_bounds(vcx, "file-viewer-md-img-0-0").expect("图片应渲染");
        vcx.simulate_click(img_bounds.center(), Modifiers::default());
        pump(vcx);
        let zoom_of = |vcx: &mut VisualTestContext| {
            viewer.read_with(vcx, |v, cx| {
                let lb = v.lightbox.as_ref().expect("浮层开着").read(cx);
                (lb.current_zoom(), lb.is_fitted())
            })
        };
        let (fit_zoom, fitted) = zoom_of(vcx);
        assert!(fitted);

        vcx.simulate_keystrokes("=");
        pump(vcx);
        let (zoomed, fitted) = zoom_of(vcx);
        assert!(!fitted && zoomed > fit_zoom + 0.1, "= 应放大: {zoomed}");

        vcx.simulate_keystrokes("ctrl-1");
        pump(vcx);
        let (actual, fitted) = zoom_of(vcx);
        assert!(
            !fitted && (actual - 1.0).abs() < 1e-3,
            "Ctrl+1 应回 100%: {actual}"
        );

        vcx.simulate_keystrokes("0");
        pump(vcx);
        let (back, fitted) = zoom_of(vcx);
        assert!(
            fitted && (back - fit_zoom).abs() < 1e-3,
            "0 应回适应窗口: {back}"
        );
    }

    #[gpui::test]
    fn 外链徽章图片不被放大浮层劫持(cx: &mut TestAppContext) {
        let doc = write_test_doc("[![CI](shot.png)](https://example.com)\n");
        let (viewer, vcx) = open_viewer(cx, &doc);
        let link_bounds =
            wait_bounds(vcx, "file-viewer-md-img-0-link-0").expect("外链图片应挂外链容器");
        // 外链图片不再给内层挂放大点击框
        assert!(vcx.debug_bounds("file-viewer-md-img-0-0").is_none());
        vcx.simulate_click(link_bounds.center(), Modifiers::default());
        pump(vcx);
        assert!(
            viewer.read_with(vcx, |v, _| v.lightbox.is_none()),
            "点外链徽章不应弹出放大浮层"
        );
    }
}
