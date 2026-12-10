//! 会话消息里链接的点击手势与动作菜单（R3#37）。
//!
//! 对照 orca：`use-native-chat-file-link-click.ts`（文件链接：不带修饰键的单击弹菜单，
//! 带修饰键直接打开、按着 Shift 用系统默认程序）、`native-chat-web-link-actions.ts`
//! （网址同一套手势）、`terminal-file-link-actions.ts::buildFileLinkActions`（菜单的
//! 主行 / 备选行 / 次级行）与 `LinkActionPopover.tsx`（主行标 `Ctrl Click`、备选行标
//! `⇧ Ctrl Click`）。
//!
//! mini-term 与 orca 的对应（取舍写在这里，视图层只照表执行）：
//! - orca 的「Orca Browser」= 文件页里的应用内预览（`.html` 走 WebView、`.md` 走渲染预览，
//!   文件页不带行号打开时默认就是预览）；没有可以打开任意网址的应用内浏览器，网址只有
//!   「系统浏览器」一行。
//! - orca 聊天菜单不给「在新标签页打开」（`omitOpenInNewTab`），这里也不给；mini-term
//!   多一行「在文件树中定位」（项目内的文件 / `.html`）。
//! - orca 菜单头上的齿轮通往「终端链接」设置；mini-term 没有链接点击行为的设置，不画。

/// 一次链接点击按鼠标键与修饰键落到哪（orca `isTerminalLinkActionActivation` /
/// `isTerminalLinkDirectActivation`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkClickGesture {
    /// 不带任何修饰键的左键单击：弹动作菜单。
    Menu,
    /// 带修饰键的左键单击：直接打开。`alternate` = 按着 Shift（走菜单里的备选行）。
    Open { alternate: bool },
    /// 不是左键（右键另有消息菜单，中键不处理）。
    Ignore,
}

/// `platform_mod` 是 Windows / Linux 的 Ctrl、macOS 的 ⌘。
///
/// orca 对文件链接是「不是纯单击就直接打开，Shift 换默认程序」—— 单按 Shift 也算直接打开
/// （B5 起 mini-term 的 Shift+单击用默认程序打开，口径一致）；Alt 单击同样直接打开主行。
pub fn link_click_gesture(
    left_button: bool,
    platform_mod: bool,
    shift: bool,
    alt: bool,
) -> LinkClickGesture {
    if !left_button {
        return LinkClickGesture::Ignore;
    }
    if !platform_mod && !shift && !alt {
        return LinkClickGesture::Menu;
    }
    LinkClickGesture::Open { alternate: shift }
}

/// 链接指向什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// 普通文件（含 Markdown：文件页默认渲染预览）。
    File,
    /// `.html` / `.htm`：orca 按网页处理（`isHtmlFilePath` → 浏览器目的地）。
    Html,
    Folder,
    /// http(s) 网址。
    Web,
}

/// orca `isHtmlFilePath`：`/\.html?$/i`。
pub fn is_html_link_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".html") || lower.ends_with(".htm")
}

/// 文件链接的种类（`is_dir` 由调用方 stat 过）。
pub fn file_link_kind(path: &str, is_dir: bool) -> LinkKind {
    if is_dir {
        LinkKind::Folder
    } else if is_html_link_path(path) {
        LinkKind::Html
    } else {
        LinkKind::File
    }
}

/// 菜单里的一行（也是直接打开时执行的动作）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkAction {
    /// 在文件页打开（带行号跳到行；Markdown 不带行号时是渲染预览）。
    OpenFile,
    /// 打开文件夹：项目内在文件树里定位，项目外交给文件管理器（B5 口径）。
    OpenFolder,
    /// 系统默认程序打开（orca `Open with default app`）。
    OpenDefaultApp,
    /// 系统浏览器（orca `System Browser`）。
    SystemBrowser,
    /// 文件页里的应用内预览（orca `Orca Browser` 的对应物，只给 `.html`）。
    InAppPreview,
    /// 在文件树中定位（mini-term 独有）。
    RevealInTree,
    /// 在文件管理器里选中它（orca `Reveal in File Explorer` / `Reveal in Finder`）。
    RevealInFileManager,
}

impl LinkAction {
    /// 打开到 mini-term 外面的那几行（orca `external: true`，行首画外链图标）。
    pub fn is_external(self) -> bool {
        matches!(
            self,
            LinkAction::SystemBrowser | LinkAction::RevealInFileManager
        )
    }

    /// 打开到应用内网页视图的那一行（orca `external: false`，行首画地球图标）。
    pub fn is_in_app_web(self) -> bool {
        matches!(self, LinkAction::InAppPreview)
    }
}

/// 一条链接的菜单：主行（`Ctrl Click`）、可选的备选行（`⇧ Ctrl Click`）、次级行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkActionPlan {
    pub primary: LinkAction,
    pub alternate: Option<LinkAction>,
    pub secondary: Vec<LinkAction>,
}

impl LinkActionPlan {
    /// 修饰键单击直接执行哪一行：Shift 走备选行（没有备选行时仍是主行）。
    pub fn direct_action(&self, alternate: bool) -> LinkAction {
        if alternate {
            self.alternate.unwrap_or(self.primary)
        } else {
            self.primary
        }
    }
}

/// orca `buildFileLinkActions` / `buildHttpLinkActions` 在 mini-term 里的那张表。
///
/// `in_project`：目标在当前会话所属项目目录里（才有「在文件树中定位」）。
pub fn link_action_plan(kind: LinkKind, in_project: bool) -> LinkActionPlan {
    let reveal_rows = |tree: bool| {
        let mut rows = Vec::new();
        if tree {
            rows.push(LinkAction::RevealInTree);
        }
        rows.push(LinkAction::RevealInFileManager);
        rows
    };
    match kind {
        LinkKind::File => LinkActionPlan {
            primary: LinkAction::OpenFile,
            alternate: Some(LinkAction::OpenDefaultApp),
            secondary: reveal_rows(in_project),
        },
        // orca：本机 HTML 按网页处理，缺省设置下主行系统浏览器、备选行应用内浏览器
        LinkKind::Html => LinkActionPlan {
            primary: LinkAction::SystemBrowser,
            alternate: Some(LinkAction::InAppPreview),
            secondary: reveal_rows(in_project),
        },
        // orca：文件夹没有「默认程序」行（Open folder 本身就交给系统 / 定位）
        LinkKind::Folder => LinkActionPlan {
            primary: LinkAction::OpenFolder,
            alternate: None,
            secondary: vec![LinkAction::RevealInFileManager],
        },
        LinkKind::Web => LinkActionPlan {
            primary: LinkAction::SystemBrowser,
            alternate: None,
            secondary: Vec::new(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 单击弹菜单_修饰键直接打开_shift走备选() {
        assert_eq!(
            link_click_gesture(true, false, false, false),
            LinkClickGesture::Menu
        );
        assert_eq!(
            link_click_gesture(true, true, false, false),
            LinkClickGesture::Open { alternate: false }
        );
        assert_eq!(
            link_click_gesture(true, true, true, false),
            LinkClickGesture::Open { alternate: true }
        );
        // 单按 Shift：B5 起就是默认程序打开
        assert_eq!(
            link_click_gesture(true, false, true, false),
            LinkClickGesture::Open { alternate: true }
        );
        assert_eq!(
            link_click_gesture(true, false, false, true),
            LinkClickGesture::Open { alternate: false }
        );
        // 右键 / 中键：不当链接点击（右键另有消息菜单）
        assert_eq!(
            link_click_gesture(false, false, false, false),
            LinkClickGesture::Ignore
        );
        assert_eq!(
            link_click_gesture(false, true, false, false),
            LinkClickGesture::Ignore
        );
    }

    #[test]
    fn 种类按扩展名与目录判定() {
        assert_eq!(file_link_kind("/p/a.rs", false), LinkKind::File);
        assert_eq!(file_link_kind("/p/README.md", false), LinkKind::File);
        assert_eq!(file_link_kind("/p/index.HTML", false), LinkKind::Html);
        assert_eq!(file_link_kind("/p/a.htm", false), LinkKind::Html);
        assert_eq!(file_link_kind("/p/a.html.bak", false), LinkKind::File);
        assert_eq!(file_link_kind("/p/site.html", true), LinkKind::Folder);
    }

    #[test]
    fn 文件菜单_打开_默认程序_定位() {
        let plan = link_action_plan(LinkKind::File, true);
        assert_eq!(plan.primary, LinkAction::OpenFile);
        assert_eq!(plan.alternate, Some(LinkAction::OpenDefaultApp));
        assert_eq!(
            plan.secondary,
            vec![LinkAction::RevealInTree, LinkAction::RevealInFileManager]
        );
        assert_eq!(plan.direct_action(false), LinkAction::OpenFile);
        assert_eq!(plan.direct_action(true), LinkAction::OpenDefaultApp);
        // 项目外的文件没有文件树可定位
        let outside = link_action_plan(LinkKind::File, false);
        assert_eq!(outside.secondary, vec![LinkAction::RevealInFileManager]);
    }

    #[test]
    fn html_按网页_主行系统浏览器_备选应用内预览() {
        let plan = link_action_plan(LinkKind::Html, true);
        assert_eq!(plan.primary, LinkAction::SystemBrowser);
        assert_eq!(plan.alternate, Some(LinkAction::InAppPreview));
        assert!(plan.primary.is_external());
        assert!(LinkAction::InAppPreview.is_in_app_web());
        assert_eq!(plan.direct_action(true), LinkAction::InAppPreview);
        assert_eq!(
            plan.secondary,
            vec![LinkAction::RevealInTree, LinkAction::RevealInFileManager]
        );
    }

    #[test]
    fn 文件夹没有默认程序行_网址只有系统浏览器() {
        let folder = link_action_plan(LinkKind::Folder, true);
        assert_eq!(folder.primary, LinkAction::OpenFolder);
        assert_eq!(folder.alternate, None);
        assert_eq!(folder.secondary, vec![LinkAction::RevealInFileManager]);
        assert_eq!(folder.direct_action(true), LinkAction::OpenFolder);

        let web = link_action_plan(LinkKind::Web, false);
        assert_eq!(web.primary, LinkAction::SystemBrowser);
        assert_eq!(web.alternate, None);
        assert!(web.secondary.is_empty());
        assert_eq!(web.direct_action(true), LinkAction::SystemBrowser);
    }
}
