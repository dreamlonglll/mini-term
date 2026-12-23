//! 会话消息里的链接点击与动作菜单（R3#37，orca `LinkActionPopover` + `use-native-chat-file-link-click`）。
//!
//! 手势与菜单行的判定在 `mt_app_core::agent_session::link_actions`（纯逻辑、有单测），这里只管
//! 解析链接、核存在性、画菜单与执行动作：
//! - 不带修饰键的左键单击 → 菜单（长在点击处上方 6px、左缘对齐，orca `side="top" align="start"`）：
//!   头是等宽弱色的目标路径（最多两行）+ 复制钮（点后变 ✓ 并 toast），下面是主行（`Ctrl+Click`）、
//!   备选行（`Ctrl+Shift+Click`）与次级行；
//! - 带修饰键 → 直接执行主行，按着 Shift 执行备选行（单按 Shift 仍是默认程序打开，B5 口径）；
//! - 右键 / 中键不当链接点击（右键另有消息菜单）。
//!
//! 与 orca 的差异见 `link_actions` 模块注释（应用内预览代替 Orca Browser、多一行「在文件树中定位」、
//! 没有链接设置齿轮）。

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    App, ClickEvent, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, point, px,
};
use mt_app_core::agent_session::{
    LinkAction, LinkActionPlan, LinkClickGesture, LinkKind, MessageLinkTarget,
    classify_message_link, file_link_kind, foreign_network_path, link_action_plan,
    link_click_gesture,
};
use mt_ui::tooltip::TooltipExt as _;

use super::icons::{ICON_CHECK, ICON_COPY, ICON_EXTERNAL_LINK, ICON_GLOBE, icon};
use super::message_rows::MessageLinkCtx;
use crate::i18n::{t, tr};
use crate::menu::{self, MenuEntry, MenuItem, MenuOptions};
use crate::ui;
use mt_ui::wave::WaveExt as _;

/// orca `min-w-52`。
const LINK_MENU_MIN_WIDTH: f32 = 208.0;
/// orca `max-w-[21rem]`。
const LINK_MENU_MAX_WIDTH: f32 = 336.0;
/// orca `sideOffset={6}`。
const LINK_MENU_SIDE_OFFSET: f32 = 6.0;

/// 已经解析、核过存在性的链接目标。
#[derive(Clone, Debug)]
pub(super) enum ResolvedLink {
    Web(String),
    File {
        path: PathBuf,
        line: Option<u32>,
        /// 列号（`#L12C3` / `:12:3`），随行号传给编辑器（B5 E2E 修复）
        column: Option<u32>,
        kind: LinkKind,
        in_project: bool,
    },
}

impl ResolvedLink {
    fn kind(&self) -> LinkKind {
        match self {
            ResolvedLink::Web(_) => LinkKind::Web,
            ResolvedLink::File { kind, .. } => *kind,
        }
    }

    fn in_project(&self) -> bool {
        matches!(
            self,
            ResolvedLink::File {
                in_project: true,
                ..
            }
        )
    }

    /// 菜单头上显示 / 复制的那串（文件是绝对路径，网址原样）。
    fn destination(&self) -> String {
        match self {
            ResolvedLink::Web(url) => url.clone(),
            ResolvedLink::File { path, .. } => path.display().to_string(),
        }
    }

    pub(super) fn plan(&self) -> LinkActionPlan {
        link_action_plan(self.kind(), self.in_project())
    }
}

fn toast(ctx: &MessageLinkCtx, msg: String, cx: &mut App) {
    crate::toast::push_message(
        crate::notify::ToastKind::Info,
        ctx.project_id.clone(),
        ctx.title.clone(),
        msg,
        cx,
    );
}

/// 解析链接并核存在性；解析不了 / 文件不在时 toast 并返回 `None`（orca
/// `showFileLinkUnresolvedToast` / 打开失败 toast）。
pub(super) fn resolve_message_link(
    href: &str,
    ctx: &MessageLinkCtx,
    cx: &mut App,
) -> Option<ResolvedLink> {
    match classify_message_link(href, &ctx.cwd) {
        MessageLinkTarget::Web(url) => Some(ResolvedLink::Web(url)),
        MessageLinkTarget::Ignore => None,
        MessageLinkTarget::File { path, line, column } => {
            // 别的主机上的网络共享不 stat：Windows 上一 stat 就连 SMB、交出 NTLM 凭据（同正文图片）
            if path.as_os_str().is_empty() || foreign_network_path(&path, &ctx.cwd) {
                toast(
                    ctx,
                    tr!("agentSession", "linkUnresolved", path = href.to_string()),
                    cx,
                );
                return None;
            }
            if !path.exists() {
                toast(
                    ctx,
                    tr!(
                        "agentSession",
                        "linkFileNotFound",
                        path = path.display().to_string()
                    ),
                    cx,
                );
                return None;
            }
            let kind = file_link_kind(&path.to_string_lossy(), path.is_dir());
            let in_project = crate::store::AppStore::global(cx)
                .read(cx)
                .project(&ctx.project_id)
                .is_some_and(|p| path.starts_with(&p.path));
            Some(ResolvedLink::File {
                path,
                line,
                column,
                kind,
                in_project,
            })
        }
    }
}

/// 消息里的链接被点（`TextView::on_link_click`）。
pub(super) fn handle_message_link_click(
    href: &SharedString,
    ev: &ClickEvent,
    ctx: &MessageLinkCtx,
    window: &mut Window,
    cx: &mut App,
) {
    let m = ev.modifiers();
    let gesture = link_click_gesture(ev.standard_click(), m.control || m.platform, m.shift, m.alt);
    if gesture == LinkClickGesture::Ignore {
        return;
    }
    let Some(link) = resolve_message_link(href.as_ref(), ctx, cx) else {
        return;
    };
    match gesture {
        LinkClickGesture::Menu => {
            let pos = ev.position();
            show_link_menu(
                point(pos.x, pos.y - px(LINK_MENU_SIDE_OFFSET)),
                link,
                ctx.clone(),
                window,
                cx,
            );
        }
        LinkClickGesture::Open { alternate } => {
            let action = link.plan().direct_action(alternate);
            run_link_action(action, &link, ctx, window, cx);
        }
        LinkClickGesture::Ignore => {}
    }
}

/// 执行菜单里的一行（也是修饰键单击直接走的那条路）。
pub(super) fn run_link_action(
    action: LinkAction,
    link: &ResolvedLink,
    ctx: &MessageLinkCtx,
    window: &mut Window,
    cx: &mut App,
) {
    use crate::fs_ops::{ExternalOpen, open_external};
    let ResolvedLink::File {
        path,
        line,
        column,
        in_project,
        ..
    } = link
    else {
        if let (LinkAction::SystemBrowser, ResolvedLink::Web(url)) = (action, link) {
            cx.open_url(url);
        }
        return;
    };
    let path = path.clone();
    match action {
        LinkAction::OpenFile => {
            let store = crate::store::AppStore::global(cx);
            crate::workbench_area::open_active_file(
                store,
                path,
                line.map(|line| crate::file_viewer::LineTarget::line(line).with_column(*column)),
                window,
                cx,
            );
        }
        // 文件页不带行号打开：`.html` 是 WebView 预览、`.md` 是渲染预览
        LinkAction::InAppPreview => {
            let store = crate::store::AppStore::global(cx);
            crate::workbench_area::open_active_file(store, path, None, window, cx);
        }
        LinkAction::OpenFolder => {
            if *in_project {
                crate::file_tree::reveal_in_tree(&ctx.project_id, path, cx);
            } else {
                open_external(ExternalOpen::DefaultApp, path, cx);
            }
        }
        LinkAction::OpenDefaultApp => open_external(ExternalOpen::DefaultApp, path, cx),
        // 走协议关联：`.html` 的默认程序常被设成编辑器（见 `ExternalOpen::Browser`）
        LinkAction::SystemBrowser => open_external(ExternalOpen::Browser, path, cx),
        LinkAction::RevealInTree => crate::file_tree::reveal_in_tree(&ctx.project_id, path, cx),
        LinkAction::RevealInFileManager => open_external(ExternalOpen::Reveal, path, cx),
    }
}

/// 一行的文案。
pub(super) fn link_action_label(action: LinkAction) -> String {
    let key = match action {
        LinkAction::OpenFile => "linkOpenFile",
        LinkAction::OpenFolder => "linkOpenFolder",
        LinkAction::OpenDefaultApp => "linkOpenDefaultApp",
        LinkAction::SystemBrowser => "linkSystemBrowser",
        LinkAction::InAppPreview => "linkInAppPreview",
        LinkAction::RevealInTree => "linkRevealInTree",
        // orca `getRevealInFileManagerLabel`：按平台的文件管理器取名
        LinkAction::RevealInFileManager => {
            if cfg!(windows) {
                "linkRevealInExplorer"
            } else if cfg!(target_os = "macos") {
                "linkRevealInFinder"
            } else {
                "linkOpenContainingFolder"
            }
        }
    };
    t("agentSession", key).to_string()
}

/// 菜单头里显示的目标：每个路径分隔符后面补一个零宽空格，让折行落在分隔符处。
///
/// gpui 按 UAX #14 折行：`\` 前后挨着字母、数字都不许断，Windows 路径
/// `C:\Users\…\file.rs` 唯一的断点在 `C:` 后面 —— 第一行只剩「C:」、剩下的整串挤到第二行再被
/// 截掉（预览版 E2E）。orca 那边是 CSS `break-all`。复制 / 悬停提示仍用原串。
fn wrap_friendly_destination(destination: &str) -> String {
    let mut out = String::with_capacity(destination.len() + destination.len() / 4);
    for ch in destination.chars() {
        out.push(ch);
        if matches!(ch, '\\' | '/') {
            out.push('\u{200B}');
        }
    }
    out
}

/// 菜单头：等宽弱色的目标（最多两行，悬停看全）+ 复制钮（orca 的头行）。
fn link_menu_header(link: &ResolvedLink, ctx: MessageLinkCtx) -> MenuEntry {
    let destination = SharedString::from(link.destination());
    let shown = SharedString::from(wrap_friendly_destination(&destination));
    let is_file = !matches!(link, ResolvedLink::Web(_));
    let copied = Rc::new(Cell::new(false));
    MenuEntry::Custom(Rc::new(move |_window, _cx| {
        let done = copied.get();
        let copy_label = if done {
            t("agentSession", "copied")
        } else if is_file {
            t("agentSession", "linkCopyFilePath")
        } else {
            t("agentSession", "linkCopyLink")
        };
        let (value, flag, ctx) = (destination.clone(), copied.clone(), ctx.clone());
        div()
            .debug_selector(|| "chat-link-menu-header".into())
            .mb(px(2.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .overflow_hidden()
            .border_b_1()
            .border_color(ui::border_subtle())
            .px(px(6.0))
            .py(px(2.0))
            .text_size(ui::font_px(12.0))
            .text_color(ui::text_muted())
            .child(ui::mono(
                div()
                    .id("chat-link-destination")
                    .debug_selector(|| "chat-link-destination".into())
                    .min_w_0()
                    .flex_1()
                    .line_clamp(2)
                    .tip(destination.clone())
                    .child(shown.clone()),
            ))
            .child(
                div()
                    .id("chat-link-copy")
                    .debug_selector(|| "chat-link-copy".into())
                    .flex_none()
                    .size(px(24.0))
                    .rounded(px(4.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(ui::with_alpha(ui::accent(), 0.2)))
                    .wave_rounded(px(4.0))
                    .tip(copy_label)
                    .on_click(move |_, _window, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(value.to_string()));
                        flag.set(true);
                        let msg = if is_file {
                            t("agentSession", "linkCopiedFilePath")
                        } else {
                            t("agentSession", "linkCopiedLink")
                        };
                        toast(&ctx, msg.to_string(), cx);
                        menu::layer(cx).update(cx, |_, cx| cx.notify());
                    })
                    .child(icon(
                        if done { ICON_CHECK } else { ICON_COPY },
                        14.0,
                        if done {
                            ui::color_success()
                        } else {
                            ui::text_muted()
                        },
                    )),
            )
            .into_any_element()
    }))
}

/// 菜单条目（测试也走这里）。
pub(super) fn link_menu_entries(link: &ResolvedLink, ctx: &MessageLinkCtx) -> Vec<MenuEntry> {
    let plan = link.plan();
    let mut entries = vec![link_menu_header(link, ctx.clone())];
    let row = |action: LinkAction, shortcut: Option<String>| {
        let (link, ctx) = (link.clone(), ctx.clone());
        let mut item = MenuItem::new(link_action_label(action))
            .on_click(move |window, cx| run_link_action(action, &link, &ctx, window, cx));
        if action.is_external() {
            item = item
                .icon(|_, _| icon(ICON_EXTERNAL_LINK, 14.0, ui::text_muted()).into_any_element());
        } else if action.is_in_app_web() {
            item = item.icon(|_, _| icon(ICON_GLOBE, 14.0, ui::text_muted()).into_any_element());
        }
        if let Some(shortcut) = shortcut {
            item = item.shortcut(shortcut);
        }
        MenuEntry::Item(item)
    };
    entries.push(row(
        plan.primary,
        Some(menu::hotkey_label(true, false, false, "Click")),
    ));
    if let Some(alternate) = plan.alternate {
        entries.push(row(
            alternate,
            Some(menu::hotkey_label(true, true, false, "Click")),
        ));
    }
    for action in plan.secondary {
        entries.push(row(action, None));
    }
    entries
}

/// 在 `anchor`（菜单左下角）处弹出链接的动作菜单。
pub(super) fn show_link_menu(
    anchor: gpui::Point<gpui::Pixels>,
    link: ResolvedLink,
    ctx: MessageLinkCtx,
    window: &mut Window,
    cx: &mut App,
) {
    let entries = link_menu_entries(&link, &ctx);
    menu::show_with(
        anchor,
        entries,
        MenuOptions {
            min_width: Some(px(LINK_MENU_MIN_WIDTH)),
            max_width: Some(px(LINK_MENU_MAX_WIDTH)),
            anchor_bottom: true,
            ..Default::default()
        },
        window,
        cx,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        AppContext as _, Context, Entity, Modifiers, MouseButton, MouseClickEvent, MouseDownEvent,
        MouseUpEvent, Render, TestAppContext, VisualTestContext,
    };

    /// 只画菜单层的宿主（工作区里菜单层由 `Workspace` 画）。
    struct Host {
        menu: Entity<menu::ContextMenu>,
    }

    impl Render for Host {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.menu.clone())
        }
    }

    fn host(cx: &mut TestAppContext) -> &mut VisualTestContext {
        cx.update(gpui_component::init);
        cx.update(crate::toast::init);
        cx.update(menu::init);
        let store = cx
            .new(|cx| crate::store::AppStore::git_test_store(mt_config::AppConfig::default(), cx));
        cx.update(|cx| crate::store::AppStore::set_global(store, cx));
        let (_host, vcx) = cx.add_window_view(|_, cx| Host {
            menu: menu::layer(cx),
        });
        vcx
    }

    fn click(button: MouseButton, modifiers: Modifiers) -> ClickEvent {
        let position = point(px(200.0), px(300.0));
        ClickEvent::Mouse(MouseClickEvent {
            down: MouseDownEvent {
                button,
                position,
                modifiers,
                click_count: 1,
                first_mouse: false,
            },
            up: MouseUpEvent {
                button,
                position,
                modifiers,
                click_count: 1,
            },
        })
    }

    fn ctx(cwd: &std::path::Path) -> MessageLinkCtx {
        MessageLinkCtx {
            cwd: cwd.to_path_buf(),
            project_id: "p-none".into(),
            title: "chat".into(),
        }
    }

    /// 每个测试一个独立目录（mt-app 没有 tempfile 依赖）。
    fn scratch_dir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mini-term-link-menu-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn label(key: &'static str) -> String {
        t("agentSession", key).to_string()
    }

    fn reveal_label() -> String {
        link_action_label(LinkAction::RevealInFileManager)
    }

    /// R3#37：单击文件链接弹菜单（头 + 打开 / 默认程序 / 文件管理器），`.html` 主行是系统浏览器、
    /// 备选应用内预览，目录没有默认程序行，网址只有系统浏览器；菜单长在点击处上方。
    #[gpui::test]
    fn r3_37_单击链接弹动作菜单_按种类给行_菜单长在点击处上方(
        cx: &mut TestAppContext,
    ) {
        let dir = scratch_dir("kinds");
        std::fs::write(dir.join("README.md"), "# hi").unwrap();
        std::fs::write(dir.join("index.html"), "<p>hi</p>").unwrap();
        std::fs::create_dir(dir.join("sub")).unwrap();
        let link_ctx = ctx(&dir);
        let vcx = host(cx);

        let open_menu = |vcx: &mut VisualTestContext, href: &str| -> Option<Vec<String>> {
            let href = SharedString::from(href.to_string());
            vcx.update(|window, cx| {
                menu::close(window, cx);
                handle_message_link_click(
                    &href,
                    &click(MouseButton::Left, Modifiers::none()),
                    &link_ctx,
                    window,
                    cx,
                );
                menu::open_entries_snapshot(cx)
            })
        };

        assert_eq!(
            open_menu(vcx, "README.md#L3"),
            Some(vec![
                "[custom]".to_string(),
                label("linkOpenFile"),
                label("linkOpenDefaultApp"),
                reveal_label(),
            ]),
            "项目外的文件：没有「在文件树中定位」"
        );
        // 菜单长在点击处上方 6px（orca side=top、sideOffset 6），头在面板顶上
        vcx.run_until_parked();
        let header = vcx
            .debug_bounds("chat-link-menu-header")
            .expect("头画出来了");
        assert!(
            header.bottom() < px(300.0 - LINK_MENU_SIDE_OFFSET),
            "菜单在点击处上方：{header:?}"
        );
        assert!(
            (header.left() - px(200.0)).abs() < px(8.0),
            "左缘对齐点击处：{header:?}"
        );

        assert_eq!(
            open_menu(vcx, "index.html"),
            Some(vec![
                "[custom]".to_string(),
                label("linkSystemBrowser"),
                label("linkInAppPreview"),
                reveal_label(),
            ])
        );
        assert_eq!(
            open_menu(vcx, "sub"),
            Some(vec![
                "[custom]".to_string(),
                label("linkOpenFolder"),
                reveal_label()
            ])
        );
        assert_eq!(
            open_menu(vcx, "https://example.com/a"),
            Some(vec!["[custom]".to_string(), label("linkSystemBrowser")])
        );

        // 不存在的文件：不弹菜单（toast 说明）
        assert_eq!(open_menu(vcx, "missing.rs"), None);
    }

    /// 合入 B5 E2E 修复后的解析口径：列号随行号带到「打开」动作；工作目录外的网络共享不 stat、
    /// 当解析不了（不弹菜单）。
    #[gpui::test]
    fn 解析链接带列号_工作目录外的网络共享不认(cx: &mut TestAppContext) {
        let dir = scratch_dir("resolve");
        std::fs::write(dir.join("a.rs"), "fn main() {}\n").unwrap();
        let link_ctx = ctx(&dir);
        let vcx = host(cx);

        let link = vcx.update(|_, cx| resolve_message_link("a.rs#L3C5", &link_ctx, cx));
        match link {
            Some(ResolvedLink::File {
                line, column, kind, ..
            }) => {
                assert_eq!((line, column), (Some(3), Some(5)));
                assert_eq!(
                    kind,
                    file_link_kind(&dir.join("a.rs").to_string_lossy(), false)
                );
            }
            other => panic!("应解析成文件：{other:?}"),
        }

        for href in [
            "//mt-no-such-host/share/x.rs",
            "file:////mt-no-such-host/share/x.rs",
            "/%5Cmt-no-such-host/share/x.rs",
        ] {
            let link = vcx.update(|_, cx| resolve_message_link(href, &link_ctx, cx));
            assert!(link.is_none(), "{href} 不该 stat / 打开：{link:?}");
            let href = SharedString::from(href);
            vcx.update(|window, cx| {
                handle_message_link_click(
                    &href,
                    &click(MouseButton::Left, Modifiers::none()),
                    &link_ctx,
                    window,
                    cx,
                );
            });
            assert!(!vcx.update(|_, cx| menu::is_open(cx)), "{href} 不弹菜单");
        }
    }

    /// 头上的复制钮写剪贴板、菜单不关；修饰键单击直接打开（网址 → 系统浏览器），右键不当链接点击。
    #[gpui::test]
    fn r3_37_复制钮写路径不关菜单_修饰键直接打开_右键不处理(
        cx: &mut TestAppContext,
    ) {
        let dir = scratch_dir("copy");
        let file = dir.join("a.rs");
        std::fs::write(&file, "fn main() {}").unwrap();
        let link_ctx = ctx(&dir);
        let vcx = host(cx);

        let href = SharedString::from("a.rs");
        vcx.update(|window, cx| {
            handle_message_link_click(
                &href,
                &click(MouseButton::Left, Modifiers::none()),
                &link_ctx,
                window,
                cx,
            );
        });
        // 根面板进场动画（`MENU_IN`，按真实时钟）播完前命中区被裁在展开框里
        std::thread::sleep(mt_ui::motion::MENU_IN.duration + std::time::Duration::from_millis(50));
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
        let copy = vcx.debug_bounds("chat-link-copy").expect("复制钮画出来了");
        vcx.simulate_mouse_move(copy.center(), None, Modifiers::none());
        vcx.simulate_click(copy.center(), Modifiers::none());
        assert_eq!(
            vcx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text())),
            Some(file.display().to_string())
        );
        assert!(
            vcx.update(|_, cx| menu::is_open(cx)),
            "复制后菜单还开着（orca 头上的钮）"
        );

        // Ctrl+单击网址：直接交给系统浏览器、不弹菜单
        vcx.update(menu::close);
        let web = SharedString::from("https://example.com/x");
        let ctrl = Modifiers {
            control: true,
            ..Default::default()
        };
        vcx.update(|window, cx| {
            handle_message_link_click(&web, &click(MouseButton::Left, ctrl), &link_ctx, window, cx);
        });
        assert_eq!(vcx.opened_url(), Some("https://example.com/x".to_string()));
        assert!(!vcx.update(|_, cx| menu::is_open(cx)));

        // 右键：不当链接点击（消息自己的右键菜单另管）
        vcx.update(|window, cx| {
            handle_message_link_click(
                &href,
                &click(MouseButton::Right, Modifiers::none()),
                &link_ctx,
                window,
                cx,
            );
        });
        assert!(!vcx.update(|_, cx| menu::is_open(cx)));
    }

    /// 预览版 E2E：菜单头的路径在「C:」后面就折行。gpui 按 UAX #14 折行，`\` 两边挨着字母、数字
    /// 都不许断，整串唯一的断点在 `C:` 后面；显示串在每个分隔符后补零宽空格，折行落到分隔符处
    /// （复制 / 悬停提示仍是原串，复制见上一个测试）。
    #[gpui::test]
    fn 菜单头的路径在分隔符处折行_不在盘符后断开(cx: &mut TestAppContext) {
        let raw = r"C:\Users\someone\AppData\Local\Temp\miniterm\very\deep\folder\file.rs";
        let shown = wrap_friendly_destination(raw);
        assert_eq!(shown.replace('\u{200B}', ""), raw, "只多了零宽空格");
        assert!(shown.starts_with("C:\\\u{200B}Users\\\u{200B}someone"));
        assert_eq!(
            wrap_friendly_destination("https://a.b/c"),
            "https:/\u{200B}/\u{200B}a.b/\u{200B}c"
        );

        let vcx = host(cx);
        // 折到整串宽度的三分之一：看「Users」落在第几行
        let users_line_top = |vcx: &mut VisualTestContext, text: &str| {
            let text = SharedString::from(text.to_string());
            vcx.update(|window, _cx| {
                let run = gpui::TextRun {
                    len: text.len(),
                    font: gpui::font("Cascadia Mono"),
                    color: gpui::black(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let font_size = px(12.0);
                let system = window.text_system();
                let full = system
                    .shape_text(
                        text.clone(),
                        font_size,
                        std::slice::from_ref(&run),
                        None,
                        None,
                    )
                    .unwrap();
                let wrap = full[0].width() / 3.0;
                let lines = system
                    .shape_text(text.clone(), font_size, &[run], Some(wrap), None)
                    .unwrap();
                let users = text.find("Users").unwrap();
                lines[0].position_for_index(users, px(16.0)).unwrap().y
            })
        };
        assert!(
            users_line_top(vcx, raw) > px(0.0),
            "原串：第一行只剩「C:」（根因）"
        );
        assert_eq!(
            users_line_top(vcx, &shown),
            px(0.0),
            "补了零宽空格：第一行排到分隔符处"
        );

        // 真实菜单照常画出头部（显示串补过零宽空格）
        let dir = scratch_dir("wrap");
        let deep = dir.join("very").join("deep").join("folder");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("file.rs"), "fn main() {}").unwrap();
        let href = SharedString::from("very/deep/folder/file.rs");
        vcx.update(|window, cx| {
            handle_message_link_click(
                &href,
                &click(MouseButton::Left, Modifiers::none()),
                &ctx(&dir),
                window,
                cx,
            );
        });
        vcx.run_until_parked();
        assert!(
            vcx.debug_bounds("chat-link-destination").is_some(),
            "菜单头的路径画出来了"
        );
    }
}
