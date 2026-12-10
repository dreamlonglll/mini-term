use super::*;

fn result(content: &str) -> FileContentResult {
    FileContentResult::text(
        content.to_string(),
        mt_project::encoding::TextEncoding::Utf8,
    )
}

#[test]
fn 远程_html_只走源码而本地_html_保留预览() {
    assert!(supports_rich_preview(false, "index.html"));
    assert!(!supports_rich_preview(true, "index.html"));
    assert!(supports_rich_preview(false, "README.md"));
    assert!(supports_rich_preview(true, "README.md"));
}

/// 大小上限:HTML / Markdown / 纯文本跟设置走(且不低于缺省的 1 MB),其余固定 1 MB。
#[test]
fn html_markdown_与纯文本的大小上限跟设置走() {
    let default = mt_project::fs::MAX_FILE_VIEW_SIZE;
    let raised = 10 * default;
    for path in [
        "README.md",
        "notes.MARKDOWN",
        "docs/x.mdx",
        "index.html",
        "a.HTM",
        "notes.txt",
        "logs/app.log",
        "logs/app.log.3",
        "data.csv",
    ] {
        assert!(has_adjustable_size_limit(path), "{path}");
        assert_eq!(document_size_limit(path, raised), raised, "{path}");
        // 设置里的值再小也不比其它文件更严
        assert_eq!(document_size_limit(path, 1024), default, "{path}");
    }
    for path in ["main.rs", "data.json", "pom.xml", "page.xhtml", "a.zip"] {
        assert!(!has_adjustable_size_limit(path), "{path}");
        assert_eq!(document_size_limit(path, raised), default, "{path}");
    }
}

#[test]
fn 命中行定位拒绝越界行号() {
    let text = "a\nb\nc\n";
    let line = |n| Some(LineTarget::line(n));
    assert_eq!(highlight_target(line(2), text), line(2));
    assert_eq!(highlight_target(line(3), text), line(3));
    // 越界不动(原版 `highlightLine > doc.lines` 直接 return)
    assert_eq!(highlight_target(line(9), text), None);
    assert_eq!(highlight_target(line(0), text), None, "行号是 1-based");
    // 文件树那条路压根不给行号
    assert_eq!(highlight_target(None, text), None);
    // 空文件也算有第 1 行
    assert_eq!(highlight_target(line(1), ""), line(1));
    // 范围的终点夹到末行
    let range = |line, end| {
        Some(LineTarget {
            end: Some(end),
            ..LineTarget::line(line)
        })
    };
    assert_eq!(highlight_target(range(1, 222), text), range(1, 3));
}

#[test]
fn 四种渲染分支的判定顺序() {
    // 图片先于一切:原版图片分支压根不读文件
    assert_eq!(branch_of(true, true, false, None), Branch::Image);
    assert_eq!(branch_of(false, true, false, None), Branch::Loading);
    assert_eq!(branch_of(false, false, true, None), Branch::Error);

    let mut binary = result("");
    binary.is_binary = true;
    let mut large = result("");
    large.too_large = true;
    // 二进制先于过大 —— 二进制文件的 content 也是空的,顺序换了会显示成「文件过大」
    assert_eq!(
        branch_of(false, false, false, Some(&binary)),
        Branch::Binary
    );
    assert_eq!(
        branch_of(false, false, false, Some(&large)),
        Branch::TooLarge
    );
    assert_eq!(
        branch_of(false, false, false, Some(&result("x"))),
        Branch::Editor
    );
    // 读完了但既没结果也没错(不该发生)按 loading 处理,不画空编辑器
    assert_eq!(branch_of(false, false, false, None), Branch::Loading);
}

#[test]
fn 三种不可编辑的情况都不画编辑器() {
    let mut binary = result("");
    binary.is_binary = true;
    let mut large = result("");
    large.too_large = true;
    assert!(!can_edit(true, Some(&result("x"))), "图片");
    assert!(!can_edit(false, Some(&binary)), "二进制");
    assert!(!can_edit(false, Some(&large)), "过大");
    assert!(!can_edit(false, None), "还没读到");
    assert!(can_edit(false, Some(&result("x"))));
}

/// 后端的两道防线(1MB 上限 / 非 UTF-8 即二进制)与前端分支合起来跑一遍真磁盘。
#[test]
fn 二进制与超限探测走真文件() {
    let dir = std::env::temp_dir().join(format!("mt-fv-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);

    // 非 UTF-8 且开头有 NUL → is_binary(`FF FE` 开头的是 UTF-16 文本,不再算二进制)
    let bin = dir.join("bin.dat");
    std::fs::write(&bin, [0x89, 0x50, 0x00, 0x01, 0xff]).unwrap();
    let res = mt_project::fs::read_file_content(&dir, &bin).unwrap();
    assert!(res.is_binary && !res.too_large);
    assert_eq!(branch_of(false, false, false, Some(&res)), Branch::Binary);
    assert!(!can_edit(false, Some(&res)));

    // > 1MB → too_large(且 content 为空)
    let big = dir.join("big.txt");
    std::fs::write(
        &big,
        vec![b'a'; (mt_project::fs::MAX_FILE_VIEW_SIZE + 1) as usize],
    )
    .unwrap();
    let res = mt_project::fs::read_file_content(&dir, &big).unwrap();
    assert!(res.too_large && !res.is_binary && res.content.is_empty());
    assert_eq!(branch_of(false, false, false, Some(&res)), Branch::TooLarge);

    let _ = std::fs::remove_dir_all(&dir);
}

/// B5 E2E：会话里点 `src/main.rs:42:5` 跳到 42 行，光标却停在第 1 列 —— 列号一路带到编辑器。
#[gpui::test]
fn 打开文件定位带列号时光标落在那一列(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext as _;
    cx.background_executor.allow_parking();
    cx.update(gpui_component::init);
    let dir = std::env::temp_dir().join(format!(
        "mini-term-reveal-column-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("main.rs");
    std::fs::write(&path, "fn a() {}\nfn b() {}\n    let x = 中文变量 + 1;\nfn c() {}\n").unwrap();
    let source = DocumentSource::Local {
        project_id: "p1".into(),
        project_root: dir.clone(),
        path: path.clone(),
    };
    let target = LineTarget::line(3).with_column(Some(9));
    let mut slot = None;
    let (_, vcx) = cx.add_window_view(|window, cx| {
        let viewer = cx.new(|cx| FileViewer::new_document(source, Some(target), window, cx));
        slot = Some(viewer.clone());
        gpui_component::Root::new(viewer, window, cx)
    });
    let viewer = slot.unwrap();
    for _ in 0..20 {
        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();
        if viewer.read_with(vcx, |v, _| !v.doc.loading() && v.editor.is_some()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    for _ in 0..3 {
        let _ = vcx.refresh();
        vcx.run_until_parked();
    }
    let pos = viewer.read_with(vcx, |v, cx| {
        v.editor.as_ref().map(|e| e.read(cx).cursor_position())
    });
    let pos = pos.expect("编辑器建好了");
    assert_eq!((pos.line, pos.character), (2, 8), "第 3 行第 9 列（0 起算 2 / 8）");
    let _ = std::fs::remove_dir_all(&dir);
}
