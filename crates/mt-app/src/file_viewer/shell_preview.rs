//! 本地 Office 文档的只读预览(Windows):系统为该扩展名注册的**预览处理器**
//! (`IPreviewHandler`,资源管理器「预览窗格」用的同一套)画在页签里。Office 自己给
//! Word / Excel / PowerPoint / Visio 注册了预览处理器(本机实测是 `WINWORD.EXE` 这些
//! exe 的 LocalServer32),所以画出来的就是 Office 官方的渲染;没装 Office 时找不到处理器,
//! 落到「使用默认工具打开」。只读:预览处理器本来就不给编辑,要改交给工具栏那个按钮。
//!
//! 别的平台没有这一支(`FileViewer::is_office` 只在 Windows 上为真),Office 文档照旧是
//! 「二进制文件」那一页;远程文档同样不预览(处理器要本地文件),给「下载」。
//!
//! # 进程与线程
//!
//! - 处理器一律以 `CLSCTX_LOCAL_SERVER` 拉起:Office 的是它自己的 exe,shell 自带的那些
//!   走 `prevhost.exe` 代理。**不在本进程里加载**第三方代码 —— 只注册了进程内服务器、
//!   又关掉进程隔离的处理器建不起来,落到回落页。
//! - 每个页签一条专用的 STA 线程(`office-preview`)持有处理器、跑自己的消息循环。
//!   `DoPreview` 对大表格要好几秒;同步 COM 调用期间 STA 跑模态消息循环,放在 UI 线程上
//!   既卡界面,又会把 GPUI 的消息重入进来(`native_view` 模块注释里记过一次
//!   `ClassicSTAThreadCanMakeOutRemReleaseCall` 空转)。
//!
//! # 窗口层级
//!
//! ```text
//! GPUI 主窗口
//! └─ 容器 MtOfficePreviewHost    UI 线程建;native_view 摆位置 / 显隐 / 禁用 / 裁区域
//!    └─ 视图 MtOfficePreviewView  预览线程建;处理器 SetWindow 的父窗口,画「加载中」
//!       └─ 处理器自己的窗口       WINWORD.EXE / prevhost.exe 进程里
//! ```
//!
//! 与 WebView2 外面那层 `WRY_WEBVIEW` 同一个思路:合成只碰 UI 线程上的容器,里面跨线程 /
//! 跨进程的窗口随父窗口裁剪、禁用。UI 线程**从不同步调用**视图窗口(跨线程的
//! `SetWindowPos` 是同步发消息,预览线程卡在处理器里时 UI 跟着卡):容器收到 `WM_SIZE`
//! 只给视图投一条消息,由预览线程自己量容器、挪视图、`SetRect`。
//!
//! **容器是分层子窗口**(`WS_EX_LAYERED` + 不透明的 `SetLayeredWindowAttributes`,要求清单声明
//! Win8+,`resources/mini-term.manifest.xml` 声明的是 Win10)。GPUI 主窗口带
//! `WS_EX_NOREDIRECTIONBITMAP`、整窗走 DirectComposition,没有重定向表面:WebView2 自己走
//! DirectComposition 不受影响,但 PowerPoint 的幻灯片面是往重定向表面上画的,挂在普通子窗口
//! 下面就画不出来 —— 那块透明,露出主窗口后面的东西(11-30 真机实测)。分层子窗口有自己的
//! 重定向表面,整棵子树(视图、处理器跨进程的窗口)都画进它里面。PowerToys Peek 在同样没有
//! 重定向表面的 WinUI 3 窗口里嵌预览处理器,也是这个做法。
//!
//! # 重入
//!
//! 预览线程上每次 COM 调用期间(`busy`),模态循环可能派发窗口消息(发来的消息一定派发,
//! 投来的消息默认不派发)。这期间到的「收场」与「改尺寸」里调处理器的那一半(`SetRect`)
//! 只记下来,调用返回之后再补做([`imp`] 的 `drain`),不在处理器的调用里套调用。也因为
//! 投来的「改尺寸」在加载期间轮不到,视图要等容器被摆好才建(`wait_until_placed`),
//! 否则加载中视图铺不开、「加载中」看不见。
//!
//! # 内容怎么交给处理器
//!
//! 交之前先认文件头([`header_matches`]):内容不是 Office 格式的(HTML 版 `.xls`、改了扩展名
//! 的文本、坏文件)不交 —— Office 处理器碰上它们会弹模态的格式转换对话框,弹在用户桌面上。
//!
//! 优先 `IInitializeWithStream`,流是**内存里的一份拷贝**(`CreateStreamOnHGlobal`):
//! 处理器不握着磁盘上的文件。处理器不认流(或流初始化失败)才退到 `IInitializeWithFile`
//! (按路径,`STGM_READ`),再退到 `IInitializeWithItem`。用的是哪一种记在日志里。
//! 盘上改了由页签去抖后整份重建。
//!
//! 2026-11 实测(Microsoft 365 / Office 16,`imp` 里的 `office_preview_smoke`):Word /
//! Excel / PowerPoint 三个处理器都**不认流**,走的是 `IInitializeWithFile`;加载完之后原文件
//! 照样能写、能改名,不妨碍文件树改名 / 删除与在 Word 里保存。
//!
//! # 收场
//!
//! 页签关掉 → 容器先藏起来、给视图投「收场」→ 预览线程 `Unload`、销毁视图、退出消息循环
//! → 给容器投「销毁」→ UI 线程销毁容器。哪一边先走完都行:后走完的那一边销毁容器(见
//! [`imp`] 的 `Shared`)。预览线程卡死在处理器里时,藏着的容器留到进程退出。

use gpui::{AnyElement, Context, Hsla, IntoElement as _, Window};

use super::FileViewer;
use crate::i18n::t;

/// 设了 `MT_DISABLE_OFFICE_PREVIEW=1` 就不预览(排障开关):Office 文档落回「二进制文件」
/// 那一页,与没有这一支时一模一样。每帧都要问(类型判定在渲染路径上),进程里只读一次。
pub(super) fn disabled() -> bool {
    static DISABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DISABLED
        .get_or_init(|| std::env::var_os("MT_DISABLE_OFFICE_PREVIEW").is_some_and(|v| v == "1"))
}

/// GDI 的 `COLORREF`(`0x00BBGGRR`),透明度丢掉。
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn colorref(color: Hsla) -> u32 {
    let rgba = gpui::Rgba::from(color);
    let channel = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    channel(rgba.r) | (channel(rgba.g) << 8) | (channel(rgba.b) << 16)
}

/// 判文件头要读的字节数(OLE 复合文档头最长,8 字节)。
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) const HEADER_LEN: usize = 8;

/// 文件头与扩展名对不对得上。**对不上就不交给处理器**:内容不是 Office 格式的文件(网页系统
/// 导出的 HTML「.xls」、改了扩展名的文本、坏文件)交给 Word / Excel,它们会弹「文件转换 /
/// 请选择编码」「格式与扩展名不一致」这类模态对话框 —— 预览线程卡在 `Initialize` 里等它,
/// 对话框还直接弹到用户桌面上(2026-11 E2E 实测:随机字节的 `.docx` 让 Word 弹出选编码框)。
///
/// - OOXML(含 `xlsb`、Visio 的 `vsdx` / `vsdm`)与 OpenDocument 都是 zip:`PK\x03\x04`;
/// - 老格式 doc / xls / ppt / vsd 是 OLE 复合文档:`D0 CF 11 E0 A1 B1 1A E1`;`.doc` / `.dot`
///   另外放行 RTF(老系统常把 RTF 存成 `.doc`,Word 直接认,不弹框)。
///
/// 加了密的 OOXML 文档外面是 OLE 复合文档,按这里的口径不交给处理器,落到「使用默认工具打开」
/// (Word 打开时自己会问密码)。
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn header_matches(ext: &str, head: &[u8]) -> bool {
    const ZIP: &[u8] = b"PK\x03\x04";
    const OLE: &[u8] = &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    match ext.to_ascii_lowercase().as_str() {
        "docx" | "dotx" | "xlsx" | "xltx" | "xlsb" | "pptx" | "ppsx" | "potx" | "vsdx" | "vsdm"
        | "odt" | "ods" | "odp" => head.starts_with(ZIP),
        "doc" | "dot" => head.starts_with(OLE) || head.starts_with(b"{\\rtf"),
        "xls" | "xlt" | "ppt" | "pps" | "pot" | "vsd" => head.starts_with(OLE),
        // 名单之外的扩展名走不到这里(见 `file_kind::OFFICE_EXTENSIONS`),不拦
        _ => true,
    }
}

/// 本页签的 Office 预览走到哪一步了。别的平台上只有 `Idle` 这一态(预览从不开始)。
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) enum ShellPreview {
    /// 还没建。
    Idle,
    /// 建的任务已经排上(不在渲染途中建窗口)。
    Creating,
    /// 容器与预览线程都在了。处理器可能还在加载(视图上画着「加载中」),加载失败时
    /// 由等结局的任务改成 [`Self::Failed`]。
    #[cfg(windows)]
    Live(std::rc::Rc<imp::PreviewHost>),
    /// 本机没有这种文件的预览处理器(没装 Office)。换路径之前不再试。
    Unavailable,
    /// 建不起来 / 加载失败(原因已进日志)。盘上改了会再试一次。
    Failed,
}

#[cfg(windows)]
mod imp {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::{Arc, OnceLock};

    use futures::channel::oneshot;
    use gpui::{AnyElement, Context, IntoElement, ParentElement as _, Styled as _, Window, div};
    use windows::Win32::Foundation::{
        COLORREF, GlobalFree, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
    };
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreateSolidBrush,
        DEFAULT_CHARSET, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteObject,
        DrawTextW, EndPaint, FillRect, HDC, InvalidateRect, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
        RDW_ALLCHILDREN, RDW_INVALIDATE, RedrawWindow, SelectObject, SetBkMode, SetTextColor,
        TRANSPARENT, UpdateWindow,
    };
    use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
    use windows::Win32::System::Com::{
        CLSCTX_LOCAL_SERVER, CLSIDFromString, CoCreateInstance, IStream, STGM_READ,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithStream};
    use windows::Win32::UI::Shell::{
        ASSOCF_NONE, ASSOCSTR_SHELLEXTENSION, AssocQueryStringW, IInitializeWithItem,
        IPreviewHandler, IPreviewHandlerVisuals, IShellItem, SHCreateItemFromParsingName,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
        GetClientRect, GetMessageW, GetWindowLongPtrW, IDC_ARROW, LWA_ALPHA, LoadCursorW, MSG,
        PostMessageW, PostQuitMessage, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
        SWP_NOZORDER, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, ShowWindow,
        TranslateMessage, WM_APP, WM_DESTROY, WM_ERASEBKGND, WM_NCDESTROY, WM_PAINT,
        WM_PRINTCLIENT, WM_SIZE, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
        WS_EX_LAYERED, WS_EX_NOPARENTNOTIFY, WS_VISIBLE,
    };
    use windows::core::{GUID, HSTRING, Interface as _, PCWSTR, PWSTR, w};

    use super::{ShellPreview, colorref};
    use crate::file_viewer::{DocumentSource, FileViewer};
    use crate::i18n::t;
    use crate::native_view::{Hosted, NativeChild, Slot};
    use crate::ui;

    /// `IPreviewHandler` 的 IID:查「这个扩展名的预览处理器」时作为 shellex 的键。
    const PREVIEW_HANDLER_KEY: PCWSTR = w!("{8895B1C6-B41F-4C1C-A562-0D564250836F}");
    const CONTAINER_CLASS: PCWSTR = w!("MtOfficePreviewHost");
    const VIEW_CLASS: PCWSTR = w!("MtOfficePreviewView");

    /// 投给视图:按容器现在的大小重摆(UI 线程 → 预览线程)。
    const WM_MT_RESIZE: u32 = WM_APP + 0x31;
    /// 投给视图:收场(UI 线程 → 预览线程)。
    const WM_MT_QUIT: u32 = WM_APP + 0x32;
    /// 投给容器:预览线程走完了(预览线程 → UI 线程)。
    const WM_MT_DESTROY: u32 = WM_APP + 0x33;

    /// 「加载中」那行字的字号(逻辑像素),与 `render_center` 同一档。
    const PLACEHOLDER_FONT_PX: i32 = 13;

    /// 建视图前等容器被摆好的上限(见 `wait_until_placed`)。
    const PLACE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

    /// 这个扩展名在本机注册的预览处理器。没有扩展名 / 没注册(没装 Office)返回 `None`。
    pub(in crate::file_viewer) fn handler_for(path: &Path) -> Option<GUID> {
        let ext = path.extension()?.to_str()?;
        let ext = HSTRING::from(format!(".{ext}"));
        let mut buf = [0u16; 64];
        let mut len = buf.len() as u32;
        // SAFETY: 输出缓冲与长度都是本地的,长度按 u16 个数给
        let found = unsafe {
            AssocQueryStringW(
                ASSOCF_NONE,
                ASSOCSTR_SHELLEXTENSION,
                &ext,
                PREVIEW_HANDLER_KEY,
                Some(PWSTR(buf.as_mut_ptr())),
                &mut len,
            )
        };
        if found.is_err() {
            return None;
        }
        // SAFETY: AssocQueryStringW 成功时写的是以 0 结尾的串
        unsafe { CLSIDFromString(PCWSTR(buf.as_ptr())) }.ok()
    }

    /// 视图上「加载中」那一页的样子。
    pub(in crate::file_viewer) struct Placeholder {
        pub(in crate::file_viewer) background: u32,
        pub(in crate::file_viewer) text_color: u32,
        pub(in crate::file_viewer) text: String,
    }

    /// 预览线程交回来的结局:成功时是用了哪一种初始化。线程没走到这一步就被叫停时
    /// 不交结局(发送端直接丢掉)。
    type Outcome = Result<&'static str, String>;

    /// 容器与预览线程之间的几样共享状态。容器窗口的 `GWLP_USERDATA` 里也挂着一份。
    struct Shared {
        /// 视图窗口(预览线程建好后填进来,0 = 还没有)。
        view: AtomicIsize,
        /// UI 侧要收场了(视图还没建好时靠它叫停)。
        cancel: AtomicBool,
        /// UI 侧已经放手:之后收到「预览线程走完了」就销毁容器。
        released: AtomicBool,
        /// 预览线程走完了:之后 UI 侧放手时直接销毁容器。
        thread_done: AtomicBool,
        /// 容器的底色(视图还没盖上来、或比容器小的那几帧露出来)。
        background: u32,
    }

    /// 一个页签的 Office 预览:合成里的容器 + 背后的预览线程。丢掉 = 收场。
    pub(in crate::file_viewer) struct PreviewHost {
        pub(in crate::file_viewer) hosted: Rc<Hosted>,
    }

    impl PreviewHost {
        /// 建容器、起预览线程。容器建好时藏着,等第一次被 [`Slot`] 摆放才现身;
        /// 处理器加载的结局从返回的接收端拿。
        fn start(
            parent: HWND,
            clsid: GUID,
            path: PathBuf,
            placeholder: Placeholder,
        ) -> Result<(Self, oneshot::Receiver<Outcome>), String> {
            let instance = register_classes().ok_or("注册预览窗口类失败")?;
            let shared = Arc::new(Shared {
                view: AtomicIsize::new(0),
                cancel: AtomicBool::new(false),
                released: AtomicBool::new(false),
                thread_done: AtomicBool::new(false),
                background: placeholder.background,
            });
            // SAFETY: 父窗口是 GPUI 的主窗口,在 UI 线程上
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_NOPARENTNOTIFY | WS_EX_LAYERED,
                    CONTAINER_CLASS,
                    PCWSTR::null(),
                    WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                    0,
                    0,
                    0,
                    0,
                    Some(parent),
                    None,
                    Some(instance),
                    None,
                )
            }
            .map_err(|err| format!("建容器窗口失败: {err}"))?;
            // SAFETY: 窗口刚建好;这份引用计数在 WM_NCDESTROY 里还回去
            unsafe {
                // 分层窗口要先定透明度才会显示;不透明 = 有自己的重定向表面(理由见模块注释
                // 「窗口层级」)。失败只记日志:PowerPoint 那类会透明,Word / Excel 照常
                if let Err(err) = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA) {
                    tracing::warn!("[office-preview] 容器设分层属性失败: {err}");
                }
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, Arc::into_raw(shared.clone()) as isize);
            }
            let container = Container {
                hwnd,
                parent,
                shared: shared.clone(),
            };
            let (done, outcome) = oneshot::channel();
            let args = ThreadArgs {
                container: hwnd.0 as isize,
                instance: instance.0 as isize,
                clsid,
                path,
                placeholder,
                shared,
                done,
            };
            if let Err(err) = std::thread::Builder::new()
                .name("office-preview".into())
                .spawn(move || run(args))
            {
                // 线程没起来就当它已经走完:容器随 `container` 一起销毁
                container.shared.thread_done.store(true, Ordering::SeqCst);
                return Err(format!("起预览线程失败: {err}"));
            }
            Ok((
                Self {
                    hosted: Hosted::register_child(Box::new(container)),
                },
                outcome,
            ))
        }
    }

    /// UI 线程上的容器窗口,交给 [`Hosted`] 合成。
    struct Container {
        hwnd: HWND,
        parent: HWND,
        shared: Arc<Shared>,
    }

    impl NativeChild for Container {
        fn set_bounds(&self, x: i32, y: i32, width: u32, height: u32) {
            // SAFETY: 容器在 UI 线程上;改大小触发的 WM_SIZE 也在这里同步处理完
            let _ = unsafe {
                SetWindowPos(
                    self.hwnd,
                    None,
                    x,
                    y,
                    width as i32,
                    height as i32,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
        }

        fn set_visible(&self, visible: bool) {
            let cmd = if visible { SW_SHOWNOACTIVATE } else { SW_HIDE };
            // SAFETY: 同上
            let _ = unsafe { ShowWindow(self.hwnd, cmd) };
        }

        fn focus_parent(&self) {
            // SAFETY: 父窗口是 GPUI 主窗口,在 UI 线程上
            let _ = unsafe { SetFocus(Some(self.parent)) };
        }

        fn container(&self) -> isize {
            self.hwnd.0 as isize
        }
    }

    impl Drop for Container {
        fn drop(&mut self) {
            let shared = &self.shared;
            // SAFETY: 容器在 UI 线程上;投给视图的消息视图已没了时只是失败
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
                shared.released.store(true, Ordering::SeqCst);
                // 先叫停、再读视图:与预览线程「先填视图、再看叫停」配对,两边至少有一边
                // 看得见对方(都看见时收场做两遍,第二遍是空操作)
                shared.cancel.store(true, Ordering::SeqCst);
                let view = shared.view.load(Ordering::SeqCst);
                if view != 0 {
                    let _ =
                        PostMessageW(Some(HWND(view as *mut _)), WM_MT_QUIT, WPARAM(0), LPARAM(0));
                }
                if shared.thread_done.load(Ordering::SeqCst) {
                    let _ = DestroyWindow(self.hwnd);
                }
            }
        }
    }

    /// 两个窗口类(进程级,注册一次)。返回模块句柄。
    fn register_classes() -> Option<HINSTANCE> {
        type Proc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;
        static INSTANCE: OnceLock<Option<isize>> = OnceLock::new();
        let instance = INSTANCE.get_or_init(|| {
            // SAFETY: 取本模块句柄、注册窗口类,参数都是静态的
            unsafe {
                let instance: HINSTANCE = GetModuleHandleW(PCWSTR::null()).ok()?.into();
                let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
                let classes: [(PCWSTR, Proc); 2] =
                    [(CONTAINER_CLASS, container_proc), (VIEW_CLASS, view_proc)];
                for (name, proc) in classes {
                    let class = WNDCLASSW {
                        lpfnWndProc: Some(proc),
                        hInstance: instance,
                        hCursor: cursor,
                        lpszClassName: name,
                        ..Default::default()
                    };
                    if RegisterClassW(&class) == 0 {
                        tracing::warn!("[office-preview] 注册窗口类失败");
                        return None;
                    }
                }
                Some(instance.0 as isize)
            }
        });
        instance.map(|raw| HINSTANCE(raw as *mut _))
    }

    /// 用 `color` 铺满 `hwnd` 的客户区。
    unsafe fn fill(hwnd: HWND, hdc: HDC, color: u32) {
        // SAFETY: 调用方给的是正在处理绘制消息的窗口与它的 DC;刷子用完即删
        unsafe {
            let mut rect = RECT::default();
            let _ = GetClientRect(hwnd, &mut rect);
            let brush = CreateSolidBrush(COLORREF(color));
            FillRect(hdc, &rect, brush);
            let _ = DeleteObject(brush.into());
        }
    }

    /// 容器的窗口过程(UI 线程)。
    unsafe extern "system" fn container_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: GWLP_USERDATA 里是 `start` 挂上的 `Arc<Shared>`,活到 WM_NCDESTROY
        unsafe {
            let shared = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Shared;
            match msg {
                WM_SIZE => {
                    // 只投不发:预览线程自己量容器、挪视图(见模块注释「窗口层级」)
                    if let Some(shared) = shared.as_ref() {
                        let view = shared.view.load(Ordering::SeqCst);
                        if view != 0 {
                            let _ = PostMessageW(
                                Some(HWND(view as *mut _)),
                                WM_MT_RESIZE,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    return LRESULT(0);
                }
                WM_ERASEBKGND => {
                    if let Some(shared) = shared.as_ref() {
                        fill(hwnd, HDC(wparam.0 as *mut _), shared.background);
                    }
                    return LRESULT(1);
                }
                WM_MT_DESTROY => {
                    if shared
                        .as_ref()
                        .is_some_and(|shared| shared.released.load(Ordering::SeqCst))
                    {
                        let _ = DestroyWindow(hwnd);
                    }
                    return LRESULT(0);
                }
                WM_NCDESTROY if !shared.is_null() => {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Arc::from_raw(shared));
                }
                _ => {}
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }

    // ── 预览线程 ──────────────────────────────────────────

    struct ThreadArgs {
        container: isize,
        instance: isize,
        clsid: GUID,
        path: PathBuf,
        placeholder: Placeholder,
        shared: Arc<Shared>,
        done: oneshot::Sender<Outcome>,
    }

    /// 预览线程上视图窗口的状态(一条线程只有一个视图)。
    struct View {
        hwnd: HWND,
        container: HWND,
        handler: Option<IPreviewHandler>,
        /// 正在调处理器(见模块注释「重入」)。
        busy: bool,
        pending_resize: bool,
        pending_quit: bool,
        /// 已经收场(或视图被别人销毁了),此后什么都不做。
        closed: bool,
        /// 处理器已经画出来了:视图不再画「加载中」。
        ready: bool,
        background: u32,
        text_color: u32,
        text: Vec<u16>,
    }

    thread_local! {
        static VIEW: RefCell<Option<View>> = const { RefCell::new(None) };
    }

    /// 短借一下视图状态(调处理器之前务必还回去 —— 调用期间会重入)。
    fn with_view<R: Default>(f: impl FnOnce(&mut View) -> R) -> R {
        VIEW.with(|view| view.borrow_mut().as_mut().map(f).unwrap_or_default())
    }

    fn run(args: ThreadArgs) {
        let ThreadArgs {
            container,
            instance,
            clsid,
            path,
            placeholder,
            shared,
            done,
        } = args;
        let container = HWND(container as *mut _);
        let instance = HINSTANCE(instance as *mut _);
        wait_until_placed(container, &shared);
        // SAFETY: 本线程自己的 OLE 初始化与窗口;处理器只在本线程上用
        unsafe {
            match OleInitialize(None) {
                Err(err) => {
                    let _ = done.send(Err(format!("OleInitialize: {err}")));
                }
                Ok(()) => {
                    match create_view(container, instance) {
                        Err(err) => {
                            let _ = done.send(Err(format!("建视图窗口失败: {err}")));
                        }
                        Ok(view) => {
                            let Placeholder {
                                background,
                                text_color,
                                text,
                            } = placeholder;
                            VIEW.with(|slot| {
                                *slot.borrow_mut() = Some(View {
                                    hwnd: view,
                                    container,
                                    handler: None,
                                    busy: false,
                                    pending_resize: false,
                                    pending_quit: false,
                                    closed: false,
                                    ready: false,
                                    background,
                                    text_color,
                                    text: text.encode_utf16().collect(),
                                })
                            });
                            // 先填视图、再看叫停(配对见 `Container::drop`)
                            shared.view.store(view.0 as isize, Ordering::SeqCst);
                            // 先登记视图、再按容器现在的大小摆一次:容器在登记之前就被摆过的话,
                            // 那次 WM_SIZE 找不到视图、投不过来,视图会一直是建它时的 0×0
                            // (「加载中」看不见,处理器 SetWindow 拿到空矩形;E2E 实测)
                            resize();
                            // 进处理器之前先把「加载中」同步画出来:加载期间 COM 的模态循环
                            // 连 WM_PAINT 都不派发,不先画,拉起 Word 的那一两秒这块是黑的
                            // (容器的底色被视图挡着;E2E 实测)
                            let _ = UpdateWindow(view);
                            if shared.cancel.load(Ordering::SeqCst) {
                                drop(done);
                                close();
                            } else {
                                load(view, clsid, &path, background, text_color, done);
                            }
                            pump();
                            // 处理器正常收场时已经 Unload 过;视图被别人销毁的话这里只剩 Release
                            VIEW.with(|slot| slot.borrow_mut().take());
                        }
                    }
                    OleUninitialize();
                }
            }
        }
        shared.thread_done.store(true, Ordering::SeqCst);
        // SAFETY: 容器已经被 UI 线程销毁时只是投递失败
        unsafe {
            let _ = PostMessageW(Some(container), WM_MT_DESTROY, WPARAM(0), LPARAM(0));
        }
    }

    /// 建视图:容器的子窗口,铺满容器。
    unsafe fn create_view(container: HWND, instance: HINSTANCE) -> windows::core::Result<HWND> {
        // SAFETY: 跨线程读容器的客户区不发消息;建子窗口时不通知父窗口
        // (WS_EX_NOPARENTNOTIFY:否则要同步给 UI 线程发 WM_PARENTNOTIFY)
        unsafe {
            let mut rect = RECT::default();
            let _ = GetClientRect(container, &mut rect);
            CreateWindowExW(
                WS_EX_NOPARENTNOTIFY,
                VIEW_CLASS,
                PCWSTR::null(),
                WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                0,
                0,
                rect.right - rect.left,
                rect.bottom - rect.top,
                Some(container),
                None,
                Some(instance),
                None,
            )
        }
    }

    /// 建处理器、初始化、画出来,结局交给 UI。
    fn load(
        view: HWND,
        clsid: GUID,
        path: &Path,
        background: u32,
        text_color: u32,
        done: oneshot::Sender<Outcome>,
    ) {
        with_view(|v| v.busy = true);
        // SAFETY: 本线程是 STA,处理器只在本线程上用
        let outcome = unsafe { open(view, clsid, path, background, text_color) };
        with_view(|v| v.busy = false);
        match outcome {
            Ok((handler, how)) => {
                with_view(|v| {
                    v.handler = Some(handler);
                    v.ready = true;
                });
                // SAFETY: 本线程的窗口
                let _ = unsafe { InvalidateRect(Some(view), None, true) };
                let _ = done.send(Ok(how));
                // 加载期间容器可能已经改过大小:补一次
                with_view(|v| v.pending_resize = true);
            }
            Err(err) => {
                let _ = done.send(Err(err));
                with_view(|v| v.pending_quit = true);
            }
        }
        drain();
    }

    unsafe fn open(
        view: HWND,
        clsid: GUID,
        path: &Path,
        background: u32,
        text_color: u32,
    ) -> Result<(IPreviewHandler, &'static str), String> {
        check_header(path)?;
        // SAFETY: 都是本线程上的 COM 调用;失败时把已经交给处理器的窗口收回来
        unsafe {
            let handler: IPreviewHandler = CoCreateInstance(&clsid, None, CLSCTX_LOCAL_SERVER)
                .map_err(|err| format!("拉起预览处理器 {clsid:?} 失败: {err}"))?;
            // 处理器自己的底色 / 字色(Office 的大多不认,认的跟着主题走)
            if let Ok(visuals) = handler.cast::<IPreviewHandlerVisuals>() {
                let _ = visuals.SetBackgroundColor(COLORREF(background));
                let _ = visuals.SetTextColor(COLORREF(text_color));
            }
            let how = initialize(&handler, path)?;
            let mut rect = RECT::default();
            let _ = GetClientRect(view, &mut rect);
            if let Err(err) = handler.SetWindow(view, &rect) {
                return Err(format!("SetWindow: {err}"));
            }
            if let Err(err) = handler.DoPreview() {
                let _ = handler.Unload();
                return Err(format!("DoPreview: {err}"));
            }
            Ok((handler, how))
        }
    }

    /// 文件头对不上扩展名就不交给处理器(理由见 [`super::header_matches`])。
    fn check_header(path: &Path) -> Result<(), String> {
        use std::io::Read as _;

        let mut head = Vec::with_capacity(super::HEADER_LEN);
        std::fs::File::open(path)
            .and_then(|file| file.take(super::HEADER_LEN as u64).read_to_end(&mut head))
            .map_err(|err| format!("读文件头: {err}"))?;
        let ext = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
        if super::header_matches(ext, &head) {
            Ok(())
        } else {
            Err(format!(
                "文件头 {head:02X?} 不是 .{ext} 的格式,不交给处理器(Office 会弹格式转换对话框)"
            ))
        }
    }

    /// 依次试三种初始化(理由见模块注释「内容怎么交给处理器」),返回用上的那种。
    unsafe fn initialize(handler: &IPreviewHandler, path: &Path) -> Result<&'static str, String> {
        let mut errors = Vec::new();
        // SAFETY: 本线程上的 COM 调用
        unsafe {
            if let Ok(init) = handler.cast::<IInitializeWithStream>() {
                match std::fs::read(path)
                    .map_err(|err| format!("读文件: {err}"))
                    .and_then(|bytes| memory_stream(&bytes))
                {
                    Ok(stream) => match init.Initialize(&stream, STGM_READ.0) {
                        Ok(()) => return Ok("stream"),
                        Err(err) => errors.push(format!("IInitializeWithStream: {err}")),
                    },
                    Err(err) => errors.push(err),
                }
            }
            let wide = HSTRING::from(path);
            if let Ok(init) = handler.cast::<IInitializeWithFile>() {
                match init.Initialize(&wide, STGM_READ.0) {
                    Ok(()) => return Ok("file"),
                    Err(err) => errors.push(format!("IInitializeWithFile: {err}")),
                }
            }
            if let Ok(init) = handler.cast::<IInitializeWithItem>() {
                match SHCreateItemFromParsingName::<_, _, IShellItem>(&wide, None)
                    .and_then(|item| init.Initialize(&item, STGM_READ.0))
                {
                    Ok(()) => return Ok("item"),
                    Err(err) => errors.push(format!("IInitializeWithItem: {err}")),
                }
            }
        }
        if errors.is_empty() {
            errors.push("处理器不支持任何一种初始化接口".into());
        }
        Err(errors.join("; "))
    }

    /// 文件内容的一份内存拷贝,包成 `IStream`(处理器不握着磁盘上的文件)。
    unsafe fn memory_stream(bytes: &[u8]) -> Result<IStream, String> {
        // SAFETY: HGLOBAL 是这里新分配的;交给流之后由流释放(fDeleteOnRelease),
        // 交出去之前失败的自己释放
        unsafe {
            let global = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1))
                .map_err(|err| format!("GlobalAlloc: {err}"))?;
            let dst = GlobalLock(global);
            if dst.is_null() {
                let _ = GlobalFree(Some(global));
                return Err("GlobalLock 失败".into());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast::<u8>(), bytes.len());
            // 解到计数为 0 时它报的「错」是正常收尾
            let _ = GlobalUnlock(global);
            let stream = match CreateStreamOnHGlobal(global, true) {
                Ok(stream) => stream,
                Err(err) => {
                    let _ = GlobalFree(Some(global));
                    return Err(format!("CreateStreamOnHGlobal: {err}"));
                }
            };
            // 流的长度是 HGLOBAL 的块大小(分配时会向上取整),按文件长度截齐 ——
            // 尾巴上多出来的零字节会让 zip 格式的文档(docx / xlsx / pptx)解析出错
            stream
                .SetSize(bytes.len() as u64)
                .map_err(|err| format!("IStream::SetSize: {err}"))?;
            Ok(stream)
        }
    }

    /// 本线程的消息循环,直到收场时投的 WM_QUIT。
    fn pump() {
        let mut msg = MSG::default();
        // SAFETY: 标准消息循环
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    #[derive(Default)]
    enum Step {
        #[default]
        Idle,
        Resize,
        Quit,
    }

    /// 补做记下来的「改尺寸」「收场」。调处理器期间什么都不做,等调用返回之后再来。
    fn drain() {
        loop {
            let step = with_view(|v| {
                if v.busy || v.closed {
                    Step::Idle
                } else if v.pending_quit {
                    v.pending_quit = false;
                    Step::Quit
                } else if v.pending_resize {
                    v.pending_resize = false;
                    Step::Resize
                } else {
                    Step::Idle
                }
            });
            match step {
                Step::Idle => return,
                Step::Resize => resize(),
                Step::Quit => close(),
            }
        }
    }

    /// 等容器被摆好(有了非零大小)再建视图,最多等 [`PLACE_WAIT`],叫停了立刻不等。
    ///
    /// 容器建好时是 0×0,GPUI 下一帧才把它摆到位。按 0×0 建的视图在加载期间铺不开:加载时
    /// 预览线程卡在同步 COM 调用里,COM 默认的模态循环**不派发投来的消息**(默认消息过滤器
    /// 只放行激活类消息),容器发来的「改尺寸」要等加载完才轮得到 ——「加载中」看不见,处理器
    /// `SetWindow` 拿到空矩形(E2E 实测)。页签一打开就被切走、一直没被摆的,等满就照常往下走,
    /// 露面时的「改尺寸」在加载完之后补做。
    fn wait_until_placed(container: HWND, shared: &Shared) {
        let deadline = std::time::Instant::now() + PLACE_WAIT;
        loop {
            let mut rect = RECT::default();
            // SAFETY: 跨线程读容器的客户区不发消息
            let _ = unsafe { GetClientRect(container, &mut rect) };
            if (rect.right > rect.left && rect.bottom > rect.top)
                || shared.cancel.load(Ordering::SeqCst)
                || std::time::Instant::now() >= deadline
            {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// 视图铺满容器现在的大小,处理器跟着改。
    ///
    /// 视图是本线程的普通窗口,有机会就当场跟上容器;只有 `SetRect` 是调处理器:正在调处理器
    /// (`busy`)时记下来,调用返回后由 `drain` 补做。
    fn resize() {
        let Some((view, container, handler, busy)) =
            with_view(|v| Some((v.hwnd, v.container, v.handler.clone(), v.busy)))
        else {
            return;
        };
        let mut rect = RECT::default();
        // SAFETY: 跨线程读容器的客户区不发消息;视图是本线程的窗口
        unsafe {
            let _ = GetClientRect(container, &mut rect);
            let _ = SetWindowPos(
                view,
                None,
                0,
                0,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        if busy {
            with_view(|v| v.pending_resize = true);
            return;
        }
        if let Some(handler) = handler {
            with_view(|v| v.busy = true);
            // SAFETY: 本线程上的 COM 调用;矩形是视图自己的坐标
            let _ = unsafe { handler.SetRect(&rect) };
            with_view(|v| v.busy = false);
            // 处理器改完尺寸不一定自己重画(Word 的滚动条、两条滚动条交汇的角块会留着旧样子 /
            // 发黑;PowerToys Peek 同样在 SetRect 后补一次重画):整棵子树连同跨进程的窗口标脏
            // SAFETY: 本线程的窗口;子窗口跨进程时只是标脏,不同步等它画
            let _ =
                unsafe { RedrawWindow(Some(view), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN) };
        }
    }

    /// 收场:卸掉处理器、销毁视图、退出消息循环。
    fn close() {
        let Some((view, handler)) = with_view(|v| {
            if v.closed {
                return None;
            }
            v.closed = true;
            Some((v.hwnd, v.handler.take()))
        }) else {
            return;
        };
        if let Some(handler) = handler {
            with_view(|v| v.busy = true);
            // SAFETY: 本线程上的 COM 调用
            let _ = unsafe { handler.Unload() };
            drop(handler);
            with_view(|v| v.busy = false);
        }
        // SAFETY: 本线程的窗口
        unsafe {
            let _ = DestroyWindow(view);
            PostQuitMessage(0);
        }
    }

    /// 视图的窗口过程(预览线程)。
    unsafe extern "system" fn view_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_MT_RESIZE => {
                // 收场之后不再挪(视图可能已经在销毁途中)
                if !with_view(|v| v.closed) {
                    resize();
                }
                drain();
                LRESULT(0)
            }
            WM_MT_QUIT => {
                with_view(|v| v.pending_quit = true);
                drain();
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                // SAFETY: 正在处理本窗口的绘制消息
                unsafe { paint(hwnd) };
                LRESULT(0)
            }
            WM_PRINTCLIENT => {
                // SAFETY: wparam 是请求方给的 DC
                unsafe { paint_into(hwnd, HDC(wparam.0 as *mut _)) };
                LRESULT(0)
            }
            WM_DESTROY => {
                // 不是自己收场时销毁的(主窗口关掉,容器连同视图一起没了):退出消息循环,
                // 处理器在线程收尾时释放
                let external = with_view(|v| {
                    let external = !v.closed;
                    v.closed = true;
                    external
                });
                if external {
                    // SAFETY: 本线程的消息队列
                    unsafe { PostQuitMessage(0) };
                }
                LRESULT(0)
            }
            // SAFETY: 其余交给系统默认处理
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    /// WM_PAINT:在 BeginPaint 给的 DC 上画。
    unsafe fn paint(hwnd: HWND) {
        // SAFETY: BeginPaint / EndPaint 配对
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            paint_into(hwnd, hdc);
            let _ = EndPaint(hwnd, &ps);
        }
    }

    /// 铺底色;处理器还没画出来时正中写一行「加载中」。WM_PAINT 与 WM_PRINTCLIENT 共用 ——
    /// 后者是 PrintWindow / 缩略图这类「往给定 DC 里画一遍」的请求,没有合成的桌面上截图只走它。
    unsafe fn paint_into(hwnd: HWND, hdc: HDC) {
        let (background, text_color, mut text, ready) =
            with_view(|v| (v.background, v.text_color, v.text.clone(), v.ready));
        // SAFETY: 调用方给的是本窗口可画的 DC;字体与刷子用完即删、DC 原样还原
        unsafe {
            fill(hwnd, hdc, background);
            if !ready && !text.is_empty() {
                let dpi = GetDpiForWindow(hwnd).max(96) as i32;
                let height = -((PLACEHOLDER_FONT_PX * dpi + 48) / 96);
                let font = CreateFontW(
                    height,
                    0,
                    0,
                    0,
                    400,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    0,
                    w!("Segoe UI"),
                );
                let old = SelectObject(hdc, font.into());
                SetBkMode(hdc, TRANSPARENT);
                SetTextColor(hdc, COLORREF(text_color));
                let mut rect = RECT::default();
                let _ = GetClientRect(hwnd, &mut rect);
                DrawTextW(
                    hdc,
                    &mut text,
                    &mut rect,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                SelectObject(hdc, old);
                let _ = DeleteObject(font.into());
            }
        }
    }

    // ── 页签接线 ──────────────────────────────────────────

    /// GPUI 主窗口的 HWND。**必须显式走 `HasWindowHandle` trait**(理由见
    /// `tray::main_window_handle`)。
    fn main_window(window: &Window) -> Option<HWND> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return None;
        };
        Some(HWND(win32.hwnd.get() as *mut _))
    }

    impl FileViewer {
        /// 预览本体。返回 `None` = 走回落(没有处理器 / 加载失败)。
        pub(in crate::file_viewer) fn render_shell_preview(
            &self,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) -> Option<AnyElement> {
            let live = match &*self.shell_preview.borrow() {
                ShellPreview::Live(host) => Some(host.clone()),
                ShellPreview::Unavailable | ShellPreview::Failed => return None,
                ShellPreview::Idle | ShellPreview::Creating => None,
            };
            if let Some(host) = live {
                return Some(
                    div()
                        .size_full()
                        .child(Slot::new(host.hosted.clone()))
                        .into_any_element(),
                );
            }
            if matches!(*self.shell_preview.borrow(), ShellPreview::Idle) {
                *self.shell_preview.borrow_mut() = ShellPreview::Creating;
                cx.spawn_in(window, async move |this, cx| {
                    let _ = this.update_in(cx, |view: &mut FileViewer, window, cx| {
                        view.create_shell_preview(window, cx)
                    });
                })
                .detach();
            }
            Some(
                self.render_center(t("fileViewer", "loading").to_string(), ui::text_muted())
                    .into_any_element(),
            )
        }

        fn create_shell_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
            let state = self.start_shell_preview(window, cx);
            *self.shell_preview.borrow_mut() = state;
            cx.notify();
        }

        fn start_shell_preview(
            &mut self,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) -> ShellPreview {
            if !matches!(self.source, DocumentSource::Local { .. }) {
                return ShellPreview::Failed;
            }
            let path = self.current_path.clone();
            let Some(clsid) = handler_for(&path) else {
                tracing::info!("[office-preview] {} 没有注册预览处理器", path.display());
                return ShellPreview::Unavailable;
            };
            let Some(parent) = main_window(window) else {
                tracing::warn!("[office-preview] 取不到主窗口句柄");
                return ShellPreview::Failed;
            };
            let placeholder = Placeholder {
                background: colorref(ui::bg_document()),
                text_color: colorref(ui::text_muted()),
                text: t("fileViewer", "loading").to_string(),
            };
            let (host, outcome) = match PreviewHost::start(parent, clsid, path.clone(), placeholder)
            {
                Ok(started) => started,
                Err(err) => {
                    tracing::warn!(
                        "[office-preview] {} 建预览失败,改走回落: {err}",
                        path.display()
                    );
                    return ShellPreview::Failed;
                }
            };
            let host = Rc::new(host);
            let weak = Rc::downgrade(&host);
            cx.spawn(async move |this, cx| {
                // 被叫停的不交结局(发送端丢掉),那时页签已经不要这一份了
                let Ok(outcome) = outcome.await else {
                    return;
                };
                match outcome {
                    Ok(how) => tracing::info!(
                        "[office-preview] {} 已加载(初始化方式: {how})",
                        path.display()
                    ),
                    Err(err) => {
                        tracing::warn!(
                            "[office-preview] {} 加载失败,改走回落: {err}",
                            path.display()
                        );
                        let _ = this.update(cx, |view: &mut FileViewer, cx| {
                            let current = matches!(
                                &*view.shell_preview.borrow(),
                                ShellPreview::Live(host) if Rc::as_ptr(host) == weak.as_ptr()
                            );
                            if current {
                                *view.shell_preview.borrow_mut() = ShellPreview::Failed;
                                cx.notify();
                            }
                        });
                    }
                }
            })
            .detach();
            ShellPreview::Live(host)
        }
    }

    /// 真拉起本机的预览处理器走一遍「建处理器 → 初始化 → DoPreview → 改尺寸 → 收场」,
    /// 不经 GPUI:隐藏的顶层窗口当父窗口,本测试线程当 UI 线程。要装了 Office、要真文件,
    /// 所以默认忽略:
    ///
    /// ```text
    /// MT_OFFICE_PREVIEW_SMOKE="D:\a.docx;D:\b.xlsx" cargo test -p mt-app office_preview_smoke -- --ignored --nocapture
    /// ```
    #[cfg(test)]
    mod smoke {
        use std::time::{Duration, Instant};

        use windows::Win32::UI::WindowsAndMessaging::{
            FindWindowExW, GW_CHILD, GetClassNameW, GetWindow, IsWindow, PM_REMOVE, PeekMessageW,
            WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
        };

        use super::*;

        fn pump_for(duration: Duration) {
            let until = Instant::now() + duration;
            while Instant::now() < until {
                let mut msg = MSG::default();
                // SAFETY: 本线程的消息队列
                unsafe {
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        }

        /// 等于 native_view 摆放一次:给容器一个尺寸、露出来。
        fn place(container: HWND, width: i32, height: i32) {
            // SAFETY: 容器在本线程上
            unsafe {
                let _ = SetWindowPos(
                    container,
                    None,
                    0,
                    0,
                    width,
                    height,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                let _ = ShowWindow(container, SW_SHOWNOACTIVATE);
            }
        }

        fn class_of(hwnd: HWND) -> String {
            let mut buf = [0u16; 128];
            // SAFETY: 本地缓冲
            let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
            String::from_utf16_lossy(&buf[..len])
        }

        #[test]
        #[ignore = "要装了 Office 的机器与 MT_OFFICE_PREVIEW_SMOKE 指的文件"]
        fn office_preview_smoke() {
            let files = std::env::var("MT_OFFICE_PREVIEW_SMOKE")
                .expect("设 MT_OFFICE_PREVIEW_SMOKE=<文件;文件…>");
            for file in files.split(';').filter(|f| !f.is_empty()) {
                // `!` 开头 = 文件头对不上扩展名的坏文件:应当很快失败、不拉起处理器(不弹框)
                let (expect_reject, file) = match file.strip_prefix('!') {
                    Some(file) => (true, file),
                    None => (false, file),
                };
                let path = PathBuf::from(file);
                let clsid = handler_for(&path).expect("这个扩展名没有预览处理器");
                // SAFETY: 本线程建、本线程销毁的隐藏顶层窗口
                let parent = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("STATIC"),
                        w!("office-preview-smoke"),
                        WS_OVERLAPPEDWINDOW,
                        0,
                        0,
                        900,
                        700,
                        None,
                        None,
                        None,
                        None,
                    )
                }
                .expect("建父窗口");
                let started = Instant::now();
                let (host, mut outcome) = PreviewHost::start(
                    parent,
                    clsid,
                    path.clone(),
                    Placeholder {
                        background: 0x00FF_FFFF,
                        text_color: 0x0066_6666,
                        text: "加载中...".into(),
                    },
                )
                .expect("起预览");
                // SAFETY: 本线程的窗口
                let container =
                    unsafe { FindWindowExW(Some(parent), None, CONTAINER_CLASS, PCWSTR::null()) }
                        .expect("容器窗口");
                place(container, 800, 600);
                let result = loop {
                    pump_for(Duration::from_millis(30));
                    match outcome.try_recv() {
                        Ok(Some(result)) => break result,
                        Ok(None) => {}
                        Err(_) => panic!("预览线程没交结局就走了"),
                    }
                    assert!(
                        started.elapsed() < Duration::from_secs(90),
                        "{file}: 90 秒内没加载完"
                    );
                };
                let loaded = started.elapsed();
                if expect_reject {
                    let err = result.expect_err("坏文件不该加载成功");
                    println!("{file}: 拒绝 {loaded:?}: {err}");
                    assert!(
                        err.contains("文件头"),
                        "{file}: 应当在认文件头时拒绝: {err}"
                    );
                    assert!(
                        loaded < Duration::from_secs(5),
                        "{file}: 拒绝得太慢 {loaded:?}"
                    );
                    drop(host);
                    // SAFETY: 只查句柄是否还有效
                    while unsafe { IsWindow(Some(container)) }.as_bool() {
                        pump_for(Duration::from_millis(30));
                    }
                    // SAFETY: 本线程建的窗口
                    unsafe {
                        let _ = DestroyWindow(parent);
                    }
                    continue;
                }
                let how = result.unwrap_or_else(|err| panic!("{file}: 加载失败: {err}"));
                // 处理器自己的窗口应当挂在视图下面
                // SAFETY: 本线程只读窗口层级
                let (view, handler_window) = unsafe {
                    let view = FindWindowExW(Some(container), None, VIEW_CLASS, PCWSTR::null())
                        .expect("视图窗口");
                    (view, GetWindow(view, GW_CHILD).ok())
                };
                // 改尺寸走一遍 SetRect
                place(container, 640, 480);
                pump_for(Duration::from_millis(500));
                let mut rect = RECT::default();
                // SAFETY: 跨线程读客户区
                unsafe {
                    let _ = GetClientRect(view, &mut rect);
                }
                println!(
                    "{file}: 初始化方式 {how},加载 {loaded:?},处理器窗口 {:?},改尺寸后视图 {}x{}",
                    handler_window.map(class_of),
                    rect.right - rect.left,
                    rect.bottom - rect.top
                );
                assert!(handler_window.is_some(), "{file}: 视图下面没有处理器的窗口");
                // 预览开着时原文件不能被锁住:能写、能改名(文件树改名 / Word 里保存)
                let writable = std::fs::OpenOptions::new().append(true).open(&path);
                let renamed = path.with_extension("smoke-renamed");
                let rename = std::fs::rename(&path, &renamed);
                if rename.is_ok() {
                    std::fs::rename(&renamed, &path).expect("改回原名");
                }
                println!(
                    "{file}: 预览开着时 写入={:?} 改名={:?}",
                    writable.as_ref().map(|_| ()),
                    rename
                );
                drop(writable);
                assert_eq!(
                    (rect.right - rect.left, rect.bottom - rect.top),
                    (640, 480),
                    "视图跟着容器改尺寸"
                );
                // 收场:容器应当在预览线程走完之后被销毁
                let closing = Instant::now();
                drop(host);
                // SAFETY: 只查句柄是否还有效
                while unsafe { IsWindow(Some(container)) }.as_bool() {
                    pump_for(Duration::from_millis(30));
                    assert!(
                        closing.elapsed() < Duration::from_secs(30),
                        "{file}: 30 秒内没收完场"
                    );
                }
                println!("{file}: 收场 {:?}", closing.elapsed());
                // SAFETY: 本线程建的窗口
                unsafe {
                    let _ = DestroyWindow(parent);
                }
            }
        }
    }
}

impl FileViewer {
    /// Office 文档分支(只在 Windows 上走得到,见 `FileViewer::is_office`):本地的交给
    /// 系统预览处理器;远程的、没有处理器的、加载失败的给「使用默认工具打开 / 下载」。
    pub(super) fn render_office(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.source.is_remote() {
            return self
                .render_fallback(
                    "file-viewer-office-remote",
                    t("fileViewer", "binaryNotSupported").to_string(),
                    None,
                    cx,
                )
                .into_any_element();
        }
        #[cfg(windows)]
        if let Some(view) = self.render_shell_preview(window, cx) {
            return view;
        }
        #[cfg(not(windows))]
        let _ = window;
        let key = match &*self.shell_preview.borrow() {
            ShellPreview::Failed => "officePreviewFailed",
            _ => "officePreviewUnavailable",
        };
        self.render_fallback(
            "file-viewer-office-fallback",
            t("fileViewer", key).to_string(),
            None,
            cx,
        )
        .into_any_element()
    }

    /// 盘上改了(去抖之后)/ 换了路径:丢掉现在这份,下一帧整份重建。没有处理器的
    /// 那一态只在换路径时重来(扩展名可能变了)。
    pub(super) fn reset_shell_preview(&self, path_changed: bool) {
        let mut state = self.shell_preview.borrow_mut();
        if path_changed || !matches!(*state, ShellPreview::Unavailable) {
            *state = ShellPreview::Idle;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colorref_按_bbggrr_排() {
        assert_eq!(colorref(gpui::rgb(0x112233).into()), 0x0033_2211);
        assert_eq!(colorref(gpui::rgb(0xFFFFFF).into()), 0x00FF_FFFF);
        assert_eq!(colorref(gpui::rgb(0x000000).into()), 0);
    }

    const ZIP: &[u8] = b"PK\x03\x04\x14\x00\x06\x00";
    const OLE: &[u8] = &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

    #[test]
    fn 文件头按格式家族认() {
        for ext in ["docx", "XLSX", "pptx", "xlsb", "vsdx", "odt", "ods", "odp"] {
            assert!(header_matches(ext, ZIP), "{ext} 是 zip");
            assert!(!header_matches(ext, OLE), "{ext} 不认 OLE(加密文档走回落)");
        }
        for ext in ["doc", "xls", "ppt", "vsd", "dot", "xlt", "pps", "pot"] {
            assert!(header_matches(ext, OLE), "{ext} 是 OLE 复合文档");
            assert!(!header_matches(ext, ZIP), "{ext} 不认 zip");
        }
        assert!(
            header_matches("doc", b"{\\rtf1\\ansi"),
            "RTF 存成 .doc 放行"
        );
        assert!(
            !header_matches("xls", b"<html><bo"),
            "网页导出的 HTML「.xls」不交给 Excel"
        );
        assert!(!header_matches("xls", b"<?xml ve"), "SpreadsheetML 同上");
        assert!(
            !header_matches("doc", b"hello wo"),
            "改了扩展名的文本不交给 Word"
        );
    }

    #[test]
    fn 空文件与截断的文件头一律不认() {
        assert!(!header_matches("docx", b""));
        assert!(!header_matches("docx", b"PK"));
        assert!(!header_matches("xls", &OLE[..4]));
    }

    #[test]
    fn office_名单里的扩展名都有文件头规则() {
        for ext in super::super::file_kind::OFFICE_EXTENSIONS {
            assert!(
                !header_matches(ext, b"garbage!"),
                "{ext} 没有文件头规则,乱码文件会交给 Office 弹框"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn 没注册的扩展名找不到处理器() {
        assert!(imp::handler_for(std::path::Path::new("D:\\x\\a.mt-no-such-ext")).is_none());
        assert!(imp::handler_for(std::path::Path::new("D:\\x\\Makefile")).is_none());
    }
}
