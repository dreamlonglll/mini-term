//! 本地 HTML 的真预览:系统 WebView(Windows = WebView2,macOS = WKWebView),经
//! gpui-wry 挂在主窗口上。CSS 与脚本照跑,效果与浏览器一致;Linux(wry 要
//! webkit2gtk)、WebView 建不起来(没装 WebView2 运行时等)或设了
//! `MT_DISABLE_HTML_WEBVIEW=1` 时,回落到 [`super::preview`] 里的富文本简版渲染。
//!
//! # 与 GPUI 画面的合成
//!
//! 挖洞 / 逐帧显隐 / 键盘焦点归还全在 [`crate::native_view`],这里只管「这一页」:
//! 建 WebView、喂内容、处置导航。
//!
//! # 内容怎么进 WebView:自定义协议,不是 `file://`
//!
//! 页面挂在 [`ORIGIN`] 下,路径 = 文件相对**项目根**的路径;请求由
//! [`plan_request`] 判定后从盘上读(文档本身用预览源码,未保存的草稿也看得到)。
//! 这样相对路径(`css/a.css`、`../img/b.png`)与站点根路径(`/assets/x.js`,按项目根
//! 解析)都走得通,编辑后重载也不必落盘。
//!
//! # 安全口径
//!
//! 页面里的脚本与浏览器里一样照跑,但**同源**这件事比浏览器宽:浏览器打开
//! `file://` 时页面读不到别的本地文件,而这里整个项目都在同一个源下。于是
//! [`plan_request`] 收紧成「只给页面资源」:
//!
//! - 只放行网页资源的扩展名([`mime_for`] 的白名单)——`.env`、`config.json`、源码
//!   一律 403,`fetch` 读不到、`<iframe>` 也嵌不进来;
//! - `Sec-Fetch-Dest: empty`(`fetch` / XHR)一律 403,与浏览器 `file://` 下「本地
//!   页面 fetch 不到本地文件」同一口径;
//! - 只认项目根之内(规范化后比前缀,符号链接指到外面同样拒绝);
//! - 响应带 `nosniff`,扩展名骗不过 MIME 检查。
//!
//! 外链不在 WebView 里开:导航与新窗口请求一律拦下,交给与 Markdown 预览同一套
//! 处置(外链弹确认后交系统浏览器,本地文件作为页签打开);下载一律拒绝。
//!
//! # PDF 借同一套
//!
//! PDF 页签也是这么一个 WebView([`PageKind::Pdf`]),文档以 `application/pdf` 应答,
//! 由 WebView 内置的阅读器显示:Windows 上是 Edge 那套,目录(书签)、页码跳转、
//! 搜索、缩放、旋转都是现成的;macOS 的 WKWebView 只有翻页与缩放,没有目录栏。
//! 口径比 HTML 更紧 —— 只给文档本身这一个文件,别的请求一律 403,顶层导航也只
//! 放行文档自己。文档每次从盘上现读(PDF 没有草稿),盘上改了由页签去抖后重载。
//! Windows 上把阅读器的「保存 / 另存为」按钮藏掉:下载被拒,留着就是两个点了没
//! 反应的按钮,何况文件本来就在盘上。

// Linux 上没有 WebView 分支,下面的纯逻辑只剩单测在用
#![cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]

use std::path::{Path, PathBuf};

/// 自定义协议名。
const SCHEME: &str = "mtpreview";

/// 预览页的源。WebView2 只拦得住 http(s),wry 在 Windows 上把自定义协议映射成
/// `http://<scheme>.localhost`;macOS 的 WKWebView 是真正的 `<scheme>://`。
#[cfg(not(target_os = "macos"))]
pub(super) const ORIGIN: &str = "http://mtpreview.localhost";
#[cfg(target_os = "macos")]
pub(super) const ORIGIN: &str = "mtpreview://localhost";

/// WebView 里装的是什么。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum PageKind {
    /// 本地 HTML:页面资源按项目根解析,文档是预览源码(草稿也算)。
    Html,
    /// PDF:只服务文档本身,交给 WebView 内置的阅读器。
    Pdf,
}

/// 设了 `MT_DISABLE_HTML_WEBVIEW=1` 就不建 WebView:HTML 一律走简版渲染,PDF 落到
/// 「使用默认工具打开」(排障开关)。
pub(super) fn disabled() -> bool {
    std::env::var_os("MT_DISABLE_HTML_WEBVIEW").is_some_and(|v| v == "1")
}

/// URL 路径段编码:保留 RFC 3986 的 unreserved 字符与 `/`,其余按 UTF-8 字节 `%XX`。
pub(super) fn encode_path(rel: &str) -> String {
    let mut out = String::with_capacity(rel.len());
    for byte in rel.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `%XX` 解码。坏的转义原样保留;解出来不是 UTF-8 返回 `None`。
pub(super) fn decode_path(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 3 <= bytes.len()
            && let Some(byte) = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// 文件相对项目根的路径(正斜杠)。不在根之内返回 `None`。
pub(super) fn rel_of(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Option<_>>()?;
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// 相对路径 → 预览页 URL。
pub(super) fn page_url(rel: &str) -> String {
    format!("{ORIGIN}/{}", encode_path(rel))
}

/// 同源 URL → 相对项目根的路径(去掉查询串与片段、解码)。别的源返回 `None`。
pub(super) fn same_origin_rel(url: &str) -> Option<String> {
    let rest = url.strip_prefix(ORIGIN)?;
    let rest = rest
        .strip_prefix('/')
        .or_else(|| rest.is_empty().then_some(""))?;
    let path = rest.split(['?', '#']).next().unwrap_or("");
    decode_path(path)
}

/// 放行的网页资源及其 MIME。不在表里的扩展名一律不给页面读(见模块注释「安全口径」)。
pub(super) fn mime_for(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" | "cjs" => "text/javascript",
        "map" => "application/json",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "eot" => "application/vnd.ms-fontobject",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "ogv" => "video/ogg",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "ogg" | "oga" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "vtt" => "text/vtt",
        _ => return None,
    })
}

/// 顶层导航放不放行:同源的 HTML 页照常在 WebView 里跳(本地页面互链),
/// `about:blank` 放行,其余一律拦下交给宿主处置。PDF 页签只放行文档自己
/// (PDF 里指向别的本地文件的链接同样拦下,作为页签打开)。
pub(super) fn navigation_allowed(kind: PageKind, url: &str, doc_rel: &str) -> bool {
    if url == "about:blank" {
        return true;
    }
    let Some(rel) = same_origin_rel(url) else {
        return false;
    };
    match kind {
        PageKind::Html => rel
            .rsplit('/')
            .next()
            .and_then(mime_for)
            .is_some_and(|mime| mime == "text/html"),
        PageKind::Pdf => rel == doc_rel,
    }
}

/// 一次资源请求的处置。
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Plan {
    /// 文档本身:HTML 回预览源码(草稿也算),PDF 从盘上现读。
    Doc,
    /// 盘上的文件(还没规范化 —— 读之前要再验一次在不在根里)。
    File(PathBuf),
    /// 拒绝,带 HTTP 状态码。
    Deny(u16),
}

/// 判定一次资源请求。`uri_path` 是请求 URL 的路径部分(未解码),`fetch_dest` 是
/// `Sec-Fetch-Dest` 请求头(平台不给就是 `None`)。
pub(super) fn plan_request(
    kind: PageKind,
    method: &str,
    uri_path: &str,
    fetch_dest: Option<&str>,
    doc_rel: &str,
    root: &Path,
) -> Plan {
    if method != "GET" && method != "HEAD" {
        return Plan::Deny(405);
    }
    let Some(decoded) = decode_path(uri_path.trim_start_matches('/')) else {
        return Plan::Deny(400);
    };
    let segments: Vec<&str> = decoded.split('/').filter(|s| !s.is_empty()).collect();
    // `..` / `.` 浏览器已经规范化掉了,再来就是手搓的请求;`:` 与 `\` 会让
    // `Path::join` 换盘符或跨段(`C:` 拼上去整个根就被替换了)
    if segments.is_empty()
        || segments
            .iter()
            .any(|s| *s == ".." || *s == "." || s.contains([':', '\\']))
    {
        return Plan::Deny(400);
    }
    let rel = segments.join("/");
    if rel == doc_rel {
        return Plan::Doc;
    }
    // PDF 没有页面资源可言,文档之外一个文件都不给
    if kind == PageKind::Pdf || fetch_dest == Some("empty") {
        return Plan::Deny(403);
    }
    if mime_for(segments[segments.len() - 1]).is_none() {
        return Plan::Deny(403);
    }
    let mut path = root.to_path_buf();
    for segment in segments {
        path.push(segment);
    }
    Plan::File(path)
}

/// 打开前复核磁盘真实路径:规范化后仍在项目根内,且**真实文件名**同样落在网页资源
/// 白名单里(拦截项目内 `evil.html -> .env` 这类符号链接绕过 `plan_request` 的扩展名校验)。
pub(super) fn resolve_served_file(
    path: &Path,
    root: Option<&Path>,
) -> Result<(PathBuf, &'static str), u16> {
    let Some(root) = root else {
        return Err(403);
    };
    let Ok(real) = mt_core::path::canonicalize(path) else {
        return Err(404);
    };
    if !real.starts_with(root) {
        return Err(403);
    }
    let Some(mime) = real
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(mime_for)
    else {
        return Err(403);
    };
    Ok((real, mime))
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) use imp::PreviewWebView;

/// 本页签的 WebView 走到哪一步了。
pub(super) enum WebPreview {
    /// 还没建。
    Idle,
    /// 建的任务已经排上(建 WebView2 要跑一段嵌套消息循环,不在渲染途中做)。
    Creating,
    #[cfg(any(windows, target_os = "macos"))]
    Ready(std::rc::Rc<PreviewWebView>),
    /// 建不起来(原因已进日志),本页签此后一直走回落:HTML 简版渲染,PDF
    /// 「使用默认工具打开」。
    Failed,
}

#[cfg(any(windows, target_os = "macos"))]
mod imp {
    #[cfg(target_os = "macos")]
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::{Arc, Mutex, OnceLock, mpsc};

    use futures::StreamExt as _;
    use futures::channel::mpsc::{UnboundedSender, unbounded};
    use gpui::{
        AnyElement, Context, IntoElement, ParentElement as _, Styled as _, Task, Window, div,
    };
    #[cfg(windows)]
    use gpui::{AsyncWindowContext, WeakEntity};
    use raw_window_handle::HasWindowHandle;
    #[cfg(windows)]
    use raw_window_handle::{HandleError, RawWindowHandle, Win32WindowHandle, WindowHandle};
    use wry::RequestAsyncResponder;
    use wry::http::{Request, Response};

    use super::{
        PageKind, Plan, SCHEME, WebPreview, disabled, navigation_allowed, page_url, plan_request,
    };
    use crate::file_viewer::{DocumentSource, FileViewer};
    use crate::i18n::t;
    use crate::native_view::{Hosted, Slot};
    use crate::ui;

    /// 资源服务要读的那几样。`Mutex` 是因为读盘在后台线程上完成。
    struct ServeState {
        kind: PageKind,
        root: PathBuf,
        /// 规范化后的项目根(读盘前比前缀用)。规范化失败 = 一个文件都不给。
        root_canonical: Option<PathBuf>,
        doc_rel: String,
        /// 文档在盘上的路径。PDF 每次请求都从这里现读。
        doc_path: PathBuf,
        /// HTML 文档本身的内容:预览源码(草稿或磁盘现内容)。PDF 不用。
        doc_body: Arc<str>,
    }

    pub(in crate::file_viewer) struct PreviewWebView {
        pub(in crate::file_viewer) hosted: Rc<Hosted>,
        serve: Arc<Mutex<ServeState>>,
        doc_url: String,
        _links: Task<()>,
    }

    /// WebView2 的用户数据目录:数据目录下的 `webview/`。不设的话 WebView2 默认往 exe
    /// 旁边建 `mini-term.exe.WebView2`,装在 Program Files 里时没有写权限,WebView 直接
    /// 建不起来。
    fn web_data_dir() -> Option<PathBuf> {
        mt_config::active_data_dir()
            .ok()
            .map(|dir| dir.join("webview"))
    }

    #[cfg(target_os = "macos")]
    thread_local! {
        /// 全进程一份 WebView 上下文([`web_data_dir`])。macOS 上它还记着自定义协议,
        /// 得一直留着。Windows 上 `WebContext` 只带一个目录、建环境时读一次,每次建立
        /// 现造一个(见 `FileViewer::build_web_preview_unborrowed`)。
        static WEB_CONTEXT: RefCell<Option<wry::WebContext>> = const { RefCell::new(None) };
    }

    /// 建一个 WebView 要的、又用不着 `App` 的那几样。先在宿主借用里备好,建立本身
    /// (会跑一段嵌套消息循环)就可以放掉借用再做,见 Windows 上的
    /// `FileViewer::build_web_preview_unborrowed`。
    struct PendingWebView {
        kind: PageKind,
        /// 建给哪个文件(建完复核页签还是不是它)。
        doc: PathBuf,
        doc_rel: String,
        doc_url: String,
        serve: Arc<Mutex<ServeState>>,
        links: UnboundedSender<String>,
        links_task: Task<()>,
    }

    impl PendingWebView {
        fn new(
            kind: PageKind,
            root: &Path,
            doc: &Path,
            body: &str,
            links: UnboundedSender<String>,
            links_task: Task<()>,
        ) -> Result<Self, String> {
            let doc_rel = super::rel_of(root, doc)
                .ok_or_else(|| format!("{} 不在项目目录 {} 之内", doc.display(), root.display()))?;
            let serve = Arc::new(Mutex::new(ServeState {
                kind,
                root: root.to_path_buf(),
                root_canonical: mt_core::path::canonicalize(root).ok(),
                doc_rel: doc_rel.clone(),
                doc_path: doc.to_path_buf(),
                doc_body: Arc::from(body),
            }));
            Ok(Self {
                kind,
                doc: doc.to_path_buf(),
                doc_url: page_url(&doc_rel),
                doc_rel,
                serve,
                links,
                links_task,
            })
        }

        /// 建系统 WebView(藏着,还没接进合成)。WebView2 建环境与控制器时会跑嵌套
        /// 消息循环(`webview2_com::wait_with_pump`)。
        fn build(
            &self,
            context: &mut wry::WebContext,
            parent: &impl HasWindowHandle,
        ) -> Result<wry::WebView, String> {
            let kind = self.kind;
            let protocol_state = self.serve.clone();
            let navigation_doc = self.doc_rel.clone();
            let navigation_links = self.links.clone();
            let window_links = self.links.clone();
            let webview = wry::WebViewBuilder::new_with_web_context(context)
                .with_visible(false)
                .with_focused(false)
                .with_devtools(cfg!(debug_assertions))
                .with_url(&self.doc_url)
                .with_asynchronous_custom_protocol(
                    SCHEME.to_string(),
                    move |_id, request, responder| {
                        handle_request(&protocol_state, request, responder)
                    },
                )
                .with_navigation_handler(move |url| {
                    if navigation_allowed(kind, &url, &navigation_doc) {
                        return true;
                    }
                    let _ = navigation_links.unbounded_send(url);
                    false
                })
                // Windows 上这个回调跑在别的线程上(wry 为防死锁),只转发不处置
                .with_new_window_req_handler(move |url, _features| {
                    let _ = window_links.unbounded_send(url);
                    wry::NewWindowResponse::Deny
                })
                .with_download_started_handler(|_, _| false)
                .build_as_child(parent)
                .map_err(|err| err.to_string())?;
            #[cfg(windows)]
            if kind == PageKind::Pdf {
                hide_pdf_save_buttons(&webview);
            }
            Ok(webview)
        }

        /// 接进逐帧对账,成为页签的 WebView。链接通道的发送端只留在 WebView 的回调里
        /// (WebView 销毁,链接任务随之收尾)。
        fn finish(
            self,
            webview: wry::WebView,
            window: &mut Window,
            cx: &mut gpui::App,
        ) -> PreviewWebView {
            PreviewWebView {
                hosted: Hosted::register(webview, window, cx),
                serve: self.serve,
                doc_url: self.doc_url,
                _links: self.links_task,
            }
        }
    }

    /// 主窗口 HWND 的 `HasWindowHandle` 包装:建 WebView 时用它当父窗口,就不必拿着
    /// gpui 的 `Window`(拿着它就是拿着 `App` 的借用)。
    #[cfg(windows)]
    struct ParentHwnd(std::num::NonZeroIsize);

    #[cfg(windows)]
    impl ParentHwnd {
        /// **必须显式走 `HasWindowHandle` trait**(理由见 `tray::main_window_handle`)。
        fn of(window: &Window) -> Option<Self> {
            let handle = HasWindowHandle::window_handle(window).ok()?;
            let RawWindowHandle::Win32(win32) = handle.as_raw() else {
                return None;
            };
            Some(Self(win32.hwnd))
        }
    }

    #[cfg(windows)]
    impl HasWindowHandle for ParentHwnd {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            let raw = RawWindowHandle::Win32(Win32WindowHandle::new(self.0));
            // SAFETY: 句柄取自主窗口,只在建立期间同步用一次;窗口若在建立途中被销毁,
            // 建子窗口 / 控制器的系统调用报错返回,不会解引用悬空句柄
            Ok(unsafe { WindowHandle::borrow_raw(raw) })
        }
    }

    impl PreviewWebView {
        /// 重新载入文档(PDF 在盘上被改写了)。
        pub(in crate::file_viewer) fn reload(&self) {
            if let Some(webview) = self.hosted.webview() {
                let _ = webview.load_url(&self.doc_url);
            }
        }

        /// 预览源码变了(保存、外部改动、切预览时的草稿快照)就重新载入文档。
        /// 每帧都调,没变时只是一次字符串比较。只用于 HTML。
        fn sync(&self, body: &str) {
            let changed = {
                let mut state = self.serve.lock().unwrap_or_else(|e| e.into_inner());
                if *state.doc_body != *body {
                    state.doc_body = Arc::from(body);
                    true
                } else {
                    false
                }
            };
            if changed {
                self.reload();
            }
        }
    }

    /// 藏掉 Edge PDF 阅读器的「保存 / 另存为」(理由见模块注释「PDF 借同一套」)。
    /// 设置是这一个 WebView 自己的,不波及 HTML 预览。失败只记日志:按钮留着,
    /// 点了没反应,不影响看。
    #[cfg(windows)]
    fn hide_pdf_save_buttons(webview: &wry::WebView) {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_PDF_TOOLBAR_ITEMS_SAVE, COREWEBVIEW2_PDF_TOOLBAR_ITEMS_SAVE_AS,
            ICoreWebView2Settings7,
        };
        use webview2_windows_core::Interface as _;
        use wry::WebViewExtWindows as _;
        // SAFETY: 都是 COM 调用,接口指针由 wry 持有、在 UI 线程上用
        let result = unsafe {
            webview
                .webview()
                .Settings()
                .and_then(|settings| settings.cast::<ICoreWebView2Settings7>())
                .and_then(|settings| {
                    settings.SetHiddenPdfToolbarItems(
                        COREWEBVIEW2_PDF_TOOLBAR_ITEMS_SAVE
                            | COREWEBVIEW2_PDF_TOOLBAR_ITEMS_SAVE_AS,
                    )
                })
        };
        if let Err(err) = result {
            tracing::warn!("[pdf-preview] 隐藏阅读器保存按钮失败: {err}");
        }
    }

    /// 自定义协议的入口(UI 线程)。判定在这里做,读盘丢给后台线程,
    /// wry 负责把应答送回 UI 线程。
    fn handle_request(
        state: &Arc<Mutex<ServeState>>,
        request: Request<Vec<u8>>,
        responder: RequestAsyncResponder,
    ) {
        let state = state.lock().unwrap_or_else(|e| e.into_inner());
        let dest = request
            .headers()
            .get("sec-fetch-dest")
            .and_then(|value| value.to_str().ok());
        match plan_request(
            state.kind,
            request.method().as_str(),
            request.uri().path(),
            dest,
            &state.doc_rel,
            &state.root,
        ) {
            Plan::Doc => match state.kind {
                PageKind::Html => {
                    let body = state.doc_body.as_bytes().to_vec();
                    responder.respond(response(200, Some("text/html; charset=utf-8"), body));
                }
                PageKind::Pdf => {
                    let path = state.doc_path.clone();
                    drop(state);
                    run_in_background(move || {
                        responder.respond(match std::fs::read(&path) {
                            Ok(bytes) => response(200, Some("application/pdf"), bytes),
                            Err(_) => response(404, None, Vec::new()),
                        })
                    });
                }
            },
            Plan::File(path) => {
                let root = state.root_canonical.clone();
                drop(state);
                run_in_background(move || responder.respond(read_file(&path, root.as_deref())));
            }
            Plan::Deny(status) => responder.respond(response(status, None, Vec::new())),
        }
    }

    fn read_file(path: &Path, root: Option<&Path>) -> Response<Vec<u8>> {
        let (real, mime) = match super::resolve_served_file(path, root) {
            Ok(resolved) => resolved,
            Err(status) => return response(status, None, Vec::new()),
        };
        match std::fs::read(&real) {
            Ok(bytes) => response(200, Some(mime), bytes),
            Err(_) => response(404, None, Vec::new()),
        }
    }

    fn response(status: u16, mime: Option<&str>, body: Vec<u8>) -> Response<Vec<u8>> {
        let mut builder = Response::builder()
            .status(status)
            .header("Cache-Control", "no-store")
            .header("X-Content-Type-Options", "nosniff");
        if let Some(mime) = mime {
            builder = builder.header("Content-Type", mime);
        }
        builder
            .body(body)
            .unwrap_or_else(|_| Response::new(Vec::new()))
    }

    /// 读盘用的一条常驻后台线程。页面资源多是小文件,一条足够;不用 gpui 的
    /// background executor 是因为协议回调里拿不到 `App`。
    fn run_in_background(job: impl FnOnce() + Send + 'static) {
        type Job = Box<dyn FnOnce() + Send>;
        static QUEUE: OnceLock<Option<mpsc::Sender<Job>>> = OnceLock::new();
        let queue = QUEUE.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Job>();
            std::thread::Builder::new()
                .name("html-preview-io".into())
                .spawn(move || {
                    for job in rx {
                        job();
                    }
                })
                .ok()
                .map(|_| tx)
        });
        match queue {
            Some(tx) => {
                let _ = tx.send(Box::new(job));
            }
            None => job(),
        }
    }

    impl FileViewer {
        /// HTML 预览与 PDF 页签的 WebView 分支。返回 `None` = 走回落(HTML 简版渲染,
        /// PDF「使用默认工具打开」)。
        pub(in crate::file_viewer) fn render_web_preview(
            &self,
            kind: PageKind,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) -> Option<AnyElement> {
            if disabled() || self.source.is_remote() {
                return None;
            }
            let ready = match &*self.web_preview.borrow() {
                WebPreview::Failed => return None,
                WebPreview::Ready(view) => Some(view.clone()),
                WebPreview::Idle | WebPreview::Creating => None,
            };
            if let Some(view) = ready {
                if kind == PageKind::Html {
                    view.sync(self.preview_source());
                }
                return Some(
                    div()
                        .size_full()
                        .child(Slot::new(view.hosted.clone()))
                        .into_any_element(),
                );
            }
            let idle = matches!(*self.web_preview.borrow(), WebPreview::Idle);
            if idle {
                *self.web_preview.borrow_mut() = WebPreview::Creating;
                cx.spawn_in(window, async move |this, cx| {
                    #[cfg(windows)]
                    Self::build_web_preview_unborrowed(&this, kind, cx);
                    #[cfg(not(windows))]
                    let _ = this.update_in(cx, |view: &mut FileViewer, window, cx| {
                        view.create_web_preview(kind, window, cx)
                    });
                })
                .detach();
            }
            Some(
                self.render_center(t("fileViewer", "loading").to_string(), ui::text_muted())
                    .into_any_element(),
            )
        }

        /// PDF 在盘上被改写了(去抖之后):WebView 已经建好就重新载入。
        pub(in crate::file_viewer) fn reload_web_preview(&self) {
            if let WebPreview::Ready(view) = &*self.web_preview.borrow() {
                view.reload();
            }
        }

        /// Windows:分三步建,**建 WebView 那一步不拿 `App` 的借用**。
        ///
        /// WebView2 建环境与控制器时会跑一段嵌套消息循环,期间派发到主窗口的 WM_PAINT
        /// 会进 gpui 的帧回调,它要可变借用 `App`;若这时还在 `update_in` 里(借用没放),
        /// 帧回调拿不到借用(日志里一对 `RefCell already borrowed`,撞上有需求的帧还会
        /// 吞掉 next-frame 回调),而键盘布局 / 显示器 / 节电等平台回调直接 `borrow_mut`,
        /// 送到就 panic。所以:
        ///
        /// 1. 短借用:确认还在 `Creating`,取主窗口 HWND,备好资源服务与链接通道;
        /// 2. 放掉借用,同步建 WebView —— 循环里照常画帧、收输入(页签上是「加载中」);
        /// 3. 再借用:页签还在、还在 `Creating`、文件与页种类都没变,才接进合成、置
        ///    `Ready`;否则新建的 WebView 随闭包一起 drop(子窗口随之销毁),换了文件的
        ///    复位成 `Idle`,下一帧按新文件重建。
        ///
        /// ⚠️ 不能挪进 render / `on_next_frame` / `cx.defer`:那时正在画帧,循环里会重入
        /// 前台任务(别的任务里的 `borrow_mut` 会 panic)。spawn 出来的任务执行期间
        /// 前台任务不会被重入(gpui 只在没有任务在跑时才投递任务消息)。
        #[cfg(windows)]
        fn build_web_preview_unborrowed(
            this: &WeakEntity<FileViewer>,
            kind: PageKind,
            cx: &mut AsyncWindowContext,
        ) {
            let prepared = this.update_in(cx, |view: &mut FileViewer, window, cx| {
                if !matches!(*view.web_preview.borrow(), WebPreview::Creating) {
                    return None;
                }
                let Some(parent) = ParentHwnd::of(window) else {
                    view.fail_web_preview(kind, "取不到主窗口句柄", cx);
                    return None;
                };
                Some((view.prepare_web_preview(kind, window, cx)?, parent))
            });
            let Ok(Some((pending, parent))) = prepared else {
                return;
            };
            // 每次现造一个指向同一目录的上下文:Windows 上它只带用户数据目录,不必共享,
            // 也就不必在嵌套消息循环里一直借着一份全局的
            let mut context = wry::WebContext::new(web_data_dir());
            let built = pending.build(&mut context, &parent);
            let _ = this.update_in(cx, move |view: &mut FileViewer, window, cx| {
                let current = matches!(*view.web_preview.borrow(), WebPreview::Creating);
                if !current {
                    return;
                }
                if view.current_path != pending.doc || view.is_pdf() != (kind == PageKind::Pdf) {
                    // 建到一半换了文件:这个作废(随闭包 drop),下一帧按新文件重建
                    *view.web_preview.borrow_mut() = WebPreview::Idle;
                    cx.notify();
                    return;
                }
                let state = match built {
                    Ok(webview) => WebPreview::Ready(Rc::new(pending.finish(webview, window, cx))),
                    Err(err) => {
                        tracing::warn!(
                            "[web-preview] {kind:?} 的 WebView 建立失败,改走回落: {err}"
                        );
                        WebPreview::Failed
                    }
                };
                *view.web_preview.borrow_mut() = state;
                cx.notify();
            });
        }

        /// macOS:整段在一次 `update_in` 里建(WKWebView 的建立不跑嵌套消息循环)。
        #[cfg(not(windows))]
        fn create_web_preview(
            &mut self,
            kind: PageKind,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) {
            let Some(pending) = self.prepare_web_preview(kind, window, cx) else {
                return;
            };
            let built = WEB_CONTEXT.with(|context| {
                let mut context = context.borrow_mut();
                let context = context.get_or_insert_with(|| wry::WebContext::new(web_data_dir()));
                pending.build(context, window)
            });
            let state = match built {
                Ok(webview) => WebPreview::Ready(Rc::new(pending.finish(webview, window, cx))),
                Err(err) => {
                    tracing::warn!("[web-preview] {kind:?} 的 WebView 建立失败,改走回落: {err}");
                    WebPreview::Failed
                }
            };
            *self.web_preview.borrow_mut() = state;
            cx.notify();
        }

        /// 建不起来:记日志,本页签此后走回落。
        fn fail_web_preview(&mut self, kind: PageKind, err: &str, cx: &mut Context<Self>) {
            tracing::warn!("[web-preview] {kind:?} 的 WebView 建立失败,改走回落: {err}");
            *self.web_preview.borrow_mut() = WebPreview::Failed;
            cx.notify();
        }

        /// 建 WebView 之前、要用到页签状态与 `Context` 的那一半:资源服务的状态、
        /// 链接通道与处置它的任务。失败时已置 `Failed`。
        fn prepare_web_preview(
            &mut self,
            kind: PageKind,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) -> Option<PendingWebView> {
            let DocumentSource::Local { project_root, .. } = &self.source else {
                *self.web_preview.borrow_mut() = WebPreview::Failed;
                return None;
            };
            let (tx, mut rx) = unbounded::<String>();
            let links_task = cx.spawn_in(window, async move |this, cx| {
                while let Some(url) = rx.next().await {
                    if this
                        .update_in(cx, |view: &mut FileViewer, window, cx| {
                            view.on_webview_link(&url, window, cx)
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            });
            let root = project_root.clone();
            let doc = self.current_path.clone();
            // PDF 每次请求都从盘上现读,用不着预览源码
            let body = match kind {
                PageKind::Html => self.preview_source().to_string(),
                PageKind::Pdf => String::new(),
            };
            match PendingWebView::new(kind, &root, &doc, &body, tx, links_task) {
                Ok(pending) => Some(pending),
                Err(err) => {
                    self.fail_web_preview(kind, &err, cx);
                    None
                }
            }
        }

        /// WebView 里被拦下的导航 / 新窗口请求。同源的本地文件作为页签打开,
        /// 其余交给 Markdown 预览那套链接处置(外链与 mailto/tel 均弹确认后交系统)。
        fn on_webview_link(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
            let href = match super::same_origin_rel(url) {
                Some(rel) => {
                    let DocumentSource::Local { project_root, .. } = &self.source else {
                        return;
                    };
                    let mut path = project_root.clone();
                    path.extend(rel.split('/').filter(|s| !s.is_empty()));
                    // follow_link 会再解一遍 %XX、按 `#` / `?` 截断,这三个字符先转义
                    path.to_string_lossy()
                        .replace('\\', "/")
                        .replace('%', "%25")
                        .replace('#', "%23")
                        .replace('?', "%3F")
                }
                None => {
                    let lower = url.to_ascii_lowercase();
                    let handled = ["http://", "https://", "mailto:", "tel:"];
                    if !handled.iter().any(|prefix| lower.starts_with(prefix)) {
                        return;
                    }
                    url.to_string()
                }
            };
            self.follow_link(&href, window, cx);
        }
    }
}

#[cfg(test)]
#[path = "webview_tests.rs"]
mod tests;
