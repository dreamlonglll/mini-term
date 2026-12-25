//! 中栏:文件树。对应 `src/components/FileTree.tsx` 的主干。
//!
//! - 列目录走 [`mt_remote::list_directory_for`] —— 它是**唯一的本地/远程
//!   分流开关**:本地项目转 [`mt_project::fs::list_directory`](mt_project::fs::list_directory)
//!   (`.gitignore` 过滤与排序都在那边,这里不重复实现),SSH 远程项目走 SFTP
//!   readdir。两条路返回同一个 `FileEntry`,所以整棵树共用同一段加载代码,
//!   不会出现「树顶刷新走了本地、展开子目录走了远程」这类半截状态。
//!   两条都是**阻塞**函数,一律丢 background executor,不能在主线程上跑;
//!
//! # SSH 远程项目的四条差异(逐条对照 `FileTree.tsx:432-508`)
//!
//! 1. **不注册 notify watcher**(远端文件系统本机监听不到);
//! 2. **不拉 git 状态**(远程 Git 是二期);
//! 3. **不做单链目录压缩** —— 逐级 SFTP 往返太贵,原版原话「保持原样」;
//! 4. **不探子工程技术栈**(`ensure_dir_kinds` 是本机 `stat`)。
//!
//! 断链(连接被删)不去读本机同名路径:直接给
//! `fileTree.remote.broken` 那句明确错误(项目仍可见、可删)。
//! - 目录变化走 [`mt_project::watch::FsWatcher`](mt_project::watch::FsWatcher)
//!   (进程级监听单例的一个订阅者):sink 里往 channel 丢,主线程上的前台任务醒来后
//!   失效缓存并重列 —— 与 AI 状态、终端重绘是同一套跨线程唤醒模式。watch 只在主线程
//!   登记期望,校验与 notify 注册在单例的后台线程里做;列目录那一趟先等注册落定
//!   (有预算)再读目录,见 [`FileTree::load_dir_with`];
//! - 单击文件开[文件预览器](crate::file_viewer)(AA 批之前是双击调外部编辑器 ——
//!   预览器缺位时的临时替身,原版文件行上只有预览这一条路)。
//!
//! 文件拖进终端(把路径当文本写进 PTY)走 gpui 原生 drag:这边在行上挂
//! [`on_drag`](gpui::StatefulInteractiveElement::on_drag) 交出
//! [`crate::dnd::DragFilePath`],落点与写入在 `terminal_area.rs`。**同一份载荷落回
//! 树里就是移动**:目录行接进自身、文件行接进它的父目录、空白处接进项目根,
//! 松手先问一句再动(判据与面板见 [`move_to`],后端见 `mt_project::fs::move_entry` /
//! `mt_remote::move_entry`)。
//!
//! # git 状态着色(Y 批)
//!
//! Git IO 通过 `mt_remote::run_git_on` 在本地/远程独立配额线程执行，键为以 `/` 分隔的相对路径。
//! 远程授权关闭时，切项目、刷新、计划和菜单全部停在入口，不安排任何 Git IO。
//! 刷新时机照抄原版四条:切项目 / `fs-change`(500ms 去抖)/ 终端里跑过 git 命令
//! (同一个去抖)/ 头部刷新按钮。第三条走 [`crate::git::watch`] 的**输出旁路**,
//! 本模块是它的第二个订阅者([`git_watch::Subscriber::FileTree`])——
//! `isAiPty` 那道闸在旁路里,AI pane 刷屏带不起这边的刷新。
//!
//! 文件树是常驻面板,所以这两条都**按需唤醒**,不挂常驻节拍:旁路有新字节时由
//! reader 线程经唤醒口叫醒(见 `git_watch` 模块注释「唤醒」),去抖计时任务只在
//! 真排了一次刷新时才存在。没项目 / 未授权远程项目 / 终端没输出时不被叫醒。
//! 目录行的汇总字母在状态加载完成时一次性预算成表(见 [`GitLabels`]),render 只查表。
//! 仓库根同批在后台发现并缓存，菜单只查缓存，干净文件有历史、非仓库文件没有。
//!
//! 去抖期间攒的是一份**刷新计划**([`git_refresh`]):`.git` 内部的变化只记「比签名」、
//! 工作区文件的变化记下路径,到点在后台先比签名 / 过忽略规则,真有必要才跑全量 status
//! (理由与口径见那个模块)。Git 面板开着时还会点名:`.git` 判出变化叫它比签名;工作区
//! 监听命中把路径交过来(只认这边没在监听的 —— 折起来的目录的汇总字母靠它跟上),这一路
//! 抽屉收着时也不停(见 `git_panel.rs` 模块注释「抽屉与窗口」)。
//! 拉状态是**单飞**的([`crate::git::ui::flight`]):同一时刻一份,期间攒的计划跑完补一趟,
//! 迟到的旧结果不会盖掉新的;结果与眼下一样不重画(整树是拍平重建的)。
//!
//! # store 变化 → 重画的闸
//!
//! [`AppStore`] 任何改动都会 notify(AI 跑着时 OSC 标题约 4Hz/pane),而本面板
//! render 是整树拍平重建。observe 回调先比 [`store_render_signature`] —— render
//! 从 store 读的**全部**东西的指纹(清单在那个函数的注释里),变了才 notify。
//! ⚠️ render 里新读了 store 的什么,必须同步进那份清单,否则界面会不跟着刷。
//!
//! # 窗口化铺行
//!
//! 整树拍平成行之后**只给可视区附近的行建元素**,屏外连续的行折成一段等高空白
//! ([`FileTree::render_rows_windowed`],算法在 [`mt_app_core::row_window`])。展开态落盘、
//! 越积越多,上千行的树不窗口化时每一帧(折叠动画的每一帧、悬停换行、点行聚焦、滚轮)
//! 都要把全部行重建、排版、绘制一遍 —— 「点开文件夹卡 0.2s」就是 220ms 的展开动画被拖成
//! 每帧几十毫秒、只剩五六帧。前提是各行同高(建出来的第一行上挂探针量,见 [`RowProbe`])。
//! 列表子元素因此**不再与行号一一对应**:键盘移动、速搜与定位按「行顶 = 行号 × 行高」
//! 改滚动偏移([`FileTree::scroll_row_into_view`]),拿着焦点的行在屏外也照建。
//!
//! # 当前文件:高亮与定位
//!
//! 工作区停在文件页签上时,树里那个文件的行铺一层 `accent_subtle` 底、文件名转 accent 色
//! (与项目列表的活动项目行同一套;与悬停的中性底、拖放落点那层更实的 accent 底都分得开);
//! 停在终端页或 diff 页签上不高亮。当前文件不在
//! store 里而在工作区([`crate::workbench_area::active_file_path`]),所以另挂一条对工作区的
//! observe([`FileTree::observe_workbench`]):工作区每拍都 notify(编辑器里每敲一个字也算),
//! 回调只比「当前文件的比较键」变没变,变了才重画 —— 与上面那道 store 闸同一个做法。
//!
//! 文件页签右键「在文件树中定位」([`reveal_in_tree`]):中栏收着先展开,再从根往下逐层找
//! 通向它的那一行、展开它;某一层还没列过就排一趟列目录,列完的回调接着走
//! ([`FileTree::advance_reveal`]),最后一帧把那一行滚进可视区并交焦点。路径比较走
//! [`tree_path_key`](Windows 本地不分大小写、`\` 与 `/` 等价,与文件页签去重同一口径),
//! 搜索 / 快速打开拼出来的 `D:\proj\src/a.rs` 也认得出。不在项目根内、或某一层里找不到
//! 通向它的行(在不显示的目录里、已被移走)时,列表上方给一行就地提示,几秒后自己收。
//!
//! # 键盘
//!
//! 行拿到焦点后:Enter / Space 开文件或折叠展开;← / → 先折叠 / 展开,已折叠(或是文件)时
//! ← 回父目录行、已展开时 → 进第一个子行;↑ / ↓ / Home / End 按可见行序挪焦点并滚进可视区,
//! 到头停住(下标怎么算见 [`crate::focus_nav::row_nav_target`])。F2 / Delete 与右键菜单的
//! 「重命名」「删除」同一条路、同一份可用性判断([`menu::row_key_action_available`])。
//! **F2 不在行上绑**:它是全局 action,由 `main.rs` 按「谁拿着焦点」分流到
//! [`FileTree::rename_focused_row`](与项目列表同一个做法)。
//!
//! # 速搜(type-to-select)
//!
//! 行拿着焦点时直接敲字母 / 数字(还有 `.` `_` `-`;**中文走输入法**,组字中的那段带下划线
//! 画在速搜条上,上屏才算数)就开始速搜。字从文本输入处理器进(`impl EntityInputHandler
//! for FileTree`,焦点在树上才登记),行按键只管控制键 —— 理由见那个 impl 的注释。
//! 只搜**当前可见的行**(折叠着的目录不翻),大小写不敏感的子串命中,焦点跳到
//! 从当前行起第一个命中的行,各命中行的命中片段高亮;面板底部从下沿升起一条速搜条,
//! 显示敲进去的字与「第几个 / 共几个」,一个都不中时整条转红。查询与跳行的算法在
//! [`mt_app_core::speed_search`]。速搜开着时:
//!
//! - Backspace 退一个字,退空即收起;Esc 收起;↑ / ↓ 在命中行间跳(到头绕回),
//!   Home / End 跳第一个 / 最后一个命中的;
//! - Enter / Space 照常开文件 / 折叠展开,同时收起速搜;← / → 照常,速搜不收(展开出来的
//!   新行一并参与命中);
//! - 鼠标点进列表、切项目、定位当前文件、全部折叠都收起;**焦点离开文件树**(点终端、
//!   弹出重命名 / 删除确认框……)也收起 —— 行列表容器挂了一个焦点句柄当所有行的祖先,
//!   订阅它的 focus-out。
//!
//! 焦点怎么进文件树:点行(**单击文件只开预览、焦点留在树上**,双击 / Enter 才把焦点交给
//! 文件页,见 [`FileTree::open_file`]);或点列表空白处 —— 焦点落在列表容器上(不是 tab
//! 停靠点),这时敲字从顶上开始速搜,↓ / Home 进第一行、↑ / End 进最后一行
//! ([`FileTree::on_list_key`])。拿着焦点的行描一圈 accent 细边。

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    AnyElement, App, Context, DragMoveEvent, Entity, ExternalPaths, Global, Hsla,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Subscription, Task, Window,
    div, prelude::FluentBuilder, px,
};
use mt_config::{AppConfig, ProjectConfig};
use mt_core::path_key::collapse_separators;
use mt_project::fs::FileEntry;
use mt_project::project_kind::ProjectKind;
use mt_project::watch::FsWatcher;
use mt_ui::icons::FileIcon;
use mt_ui::icons::vector::{Geom, Ink, Shape, VectorIcon};
use mt_ui::tooltip::TooltipExt as _;
use mt_ui::wave::WaveExt as _;

use crate::dnd::DragFilePath;
use crate::file_ops::{FileBackendIdentity, FileClipboardEntry, FileOperationContext};
use crate::focus_nav::{self, RowNav};
use crate::fs_ops;
use crate::git::ui::flight::{Flight, Landing};
use crate::git::watch as git_watch;
use crate::i18n::{t, tr};
use crate::menu::MenuEntry;
use crate::store::AppStore;
use crate::ui;

mod menu;
mod move_to;
mod ops;
mod recycle;
#[cfg(test)]
mod tests;

use mt_app_core::file_tree_git_refresh as git_refresh;
use mt_app_core::row_window::{self, RowLayout, Slot};
use mt_app_core::speed_search::{self, Seek, SpeedSearch};

use git_refresh::{GitRefreshPlan, RepoSigs};

use menu::{FileMenuAction, background_menu, file_menu, row_key_action_available};
use move_to::MoveSource;
pub(crate) use ops::operation_summary;
use ops::{
    EntryTarget, confirm_delete_entry, confirm_move, rename_entry_prompt, start_download,
    start_external_drop,
};

/// 拖拽悬停命中的落点(高亮用)。资源管理器拖进来的导入/上传与树内拖拽移动共用:
/// 同一时刻只可能有一种拖拽在飞,`hit_id` 是行 / 空白处的标识。
#[derive(Debug, Clone, PartialEq, Eq)]
struct DropTarget {
    hit_id: String,
    target_dir: PathBuf,
}

struct GlobalFileTree(Entity<FileTree>);
impl Global for GlobalFileTree {}

/// 行列表容器的焦点句柄([`FileTree::list_focus`])单独存一份全局:问「焦点在不在文件树上」
/// 不必读实体 —— 问的一方可能正在文件树自己的 update 里(单击行 → 开文件 → 文件页判焦点),
/// 读实体会 double-lease。
struct GlobalFileTreeFocus(gpui::FocusHandle);
impl Global for GlobalFileTreeFocus {}

/// 安装文件管理器的统一操作入口。文件页中的远程二进制/超限提示通过它复用
/// 现有下载冲突检查、下载目录设置和 busy ownership，不另建一套下载流程。
pub fn install(tree: Entity<FileTree>, cx: &mut App) {
    let focus = tree.read(cx).list_focus.clone();
    cx.set_global(GlobalFileTreeFocus(focus));
    cx.set_global(GlobalFileTree(tree));
}

/// 键盘焦点此刻在文件树(某一行)上吗。文件树单击打开的文件页据此不抢焦点
/// (见 `FileViewer::on_activated_quietly`)。
pub fn has_focus(window: &Window, cx: &App) -> bool {
    cx.try_global::<GlobalFileTreeFocus>()
        .is_some_and(|global| global.0.contains_focused(window, cx))
}

fn show_download_context_changed(project_id: &str, cx: &mut App) {
    let project_name = AppStore::global(cx)
        .read(cx)
        .project(project_id)
        .map(|project| project.name.clone())
        .unwrap_or_else(|| project_id.to_string());
    crate::toast::push_message(
        crate::notify::ToastKind::PasteError,
        project_id.to_string(),
        project_name,
        t("fileTree", "download.contextChanged").to_string(),
        cx,
    );
}

fn remote_download_context_matches(
    context: &FileOperationContext,
    project_id: &str,
    project_root: &str,
    connection_id: &str,
    connection_fingerprint: u64,
) -> bool {
    context.project_id == project_id
        && context.root.as_path() == Path::new(project_root)
        && matches!(
            &context.backend,
            FileBackendIdentity::Remote {
                connection_id: current_id,
                connection_fingerprint: current_fingerprint,
            } if current_id == connection_id
                && *current_fingerprint == connection_fingerprint
        )
}

/// 从当前可见文件页下载一个远程文件。项目或连接上下文已经变化时拒绝并提示，
/// 避免旧页签借当前文件树的连接把同名路径下载自另一台主机。
pub fn download_remote_file(
    project_id: &str,
    project_root: &str,
    connection_id: &str,
    connection_fingerprint: u64,
    path: PathBuf,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(tree) = cx
        .try_global::<GlobalFileTree>()
        .map(|global| global.0.clone())
    else {
        show_download_context_changed(project_id, cx);
        return;
    };
    let context = {
        let tree = tree.read(cx);
        tree.operation_context(cx)
    };
    let Some(context) = context else {
        show_download_context_changed(project_id, cx);
        return;
    };
    if !remote_download_context_matches(
        &context,
        project_id,
        project_root,
        connection_id,
        connection_fingerprint,
    ) {
        show_download_context_changed(project_id, cx);
        return;
    }
    start_download(tree, context, vec![path], window, cx);
}

/// 文件页签右键「在文件树中定位」(见模块注释「当前文件:高亮与定位」)。
///
/// 中栏收着时文件树不在元素树里:先把它展开,逐层展开与滚动交给文件树自己走完 ——
/// 列目录是异步的,滚动与交焦点要等那一行真画出来的那一帧才兑现。
pub fn reveal_in_tree(project_id: &str, path: PathBuf, cx: &mut App) {
    let Some(tree) = cx
        .try_global::<GlobalFileTree>()
        .map(|global| global.0.clone())
    else {
        return;
    };
    let store = tree.read(cx).store.clone();
    if !store.read(cx).config().middle_column_visible {
        store.update(cx, |store, cx| store.toggle_middle_column(cx));
    }
    tree.update(cx, |tree, cx| tree.begin_reveal(project_id, path, cx));
}

/// 定位还在半路:等某一层目录列完再接着往下走(见 [`FileTree::advance_reveal`])。
#[derive(Clone, Debug)]
struct RevealRequest {
    project_id: String,
    /// 目标的比较键([`tree_path_key`])。
    target: String,
    /// 发起时的 source generation:中途换了项目 / 连接就作废。
    generation: u64,
    /// 这次定位里已经重列过的目录:缓存里找不到时每层最多重列一次再认定「没有」。
    relisted: HashSet<PathBuf>,
}

/// 定位落地后等着在下一帧滚进可视区、拿焦点的那一行。那一行多半是这一拍才展开出来的,
/// 焦点句柄也要等 render 补齐,所以不能当场滚、当场聚焦(键盘移动不走这里:行都在眼前)。
#[derive(Clone, Debug)]
struct PendingScroll {
    path: PathBuf,
    /// 这一帧把焦点交给它。第二帧的复核只滚不再聚焦。
    focus: bool,
    /// 下一帧再滚一次。gpui 用**上一帧**的视口矩形算这次滚动,中栏刚展开、列表刚长出
    /// 新行的那一帧它是旧的(与项目列表「揭示」兑现两帧同一个理由)。
    recheck: bool,
}

/// 定位失败的就地提示挂多久。一行灰字,看一眼就够,不必去点掉。
const NOTICE_TTL: Duration = Duration::from_secs(5);

/// 底部速搜条上画的那一份。速搜收起后查询词当场清掉(行上的高亮随之消失),退场那几帧
/// 速搜条照画最后这一份,不会缩回去的时候变成空条。
#[derive(Clone, Debug, Default)]
struct SpeedBarView {
    query: String,
    /// 输入法正在组的字(还没上屏),画在查询词后面、带下划线。
    preedit: String,
    /// 拿着焦点的行在命中行里排第几(从 1 数);它不命中时为 `None`。
    ordinal: Option<usize>,
    /// 当前可见行里命中的总数。0 = 一个都不中,整条转红。
    total: usize,
}

/// 文件块标题栏的固定高度（像素）：26px 控件 + 上下各 6px 呼吸空间 + 1px 底边线。
/// 与展开 / 折叠静止态及中栏竖向折叠动画共用唯一真相源，无项目 / 有项目高度严格一致。
pub(crate) const HEADER_HEIGHT: f32 = 39.0;

pub struct FileTree {
    store: Entity<AppStore>,
    /// 目录行的折叠箭头:只让刚点的那一行转(见 `fold_motion`),按目录路径索引。
    chevrons: crate::fold_motion::FlipTweens,
    /// 文件块标题栏的折叠箭头（独立于目录 `chevrons`，换项目不清空）。
    header_chevron: crate::fold_motion::FlipTweens,
    /// 上一帧看到的文件块折叠态；首帧只记下不播，后续无论点击标题还是外部定位自动展开都同步转箭头。
    last_panel_collapsed: Option<bool>,
    /// 中栏竖向收起动画进行中：为 `true` 时暂留正文供裁剪滑出，播完即卸载正文并清空行焦点。
    keep_body_for_collapse: bool,
    /// 目录展开 / 收起的高度裁剪动画(仅在飞期间存活，静止时保持行列表 1:1 扁平)。
    folds: crate::height_reveal::FoldReveals,
    /// 首次点开还没缓存内容的目录：等异步 `load_dir` 回填那一帧再从 0 起播展开动画。
    pending_expand_anim: HashSet<PathBuf>,
    /// 已列出的目录 → 子项。
    entries: HashMap<PathBuf, Vec<FileEntry>>,
    /// 正在列的目录(防重复排队)。
    loading: HashSet<PathBuf>,
    /// 每个目录当前有效的请求号；删除/切换时移除即可丢弃迟到结果。
    dir_request_ids: HashMap<PathBuf, u64>,
    next_dir_request_id: u64,
    /// 文件操作或 watcher 命中正在加载的目录时，当前请求完成后必须再列一次。
    /// bool 表示那次补列是否需要强制刷新远程根 `.gitignore`。
    pending_reload: HashMap<PathBuf, bool>,
    watcher: Arc<FsWatcher>,
    watched: HashSet<PathBuf>,
    /// 当前挂着的项目;换项目时整表作废。
    current_project: Option<String>,
    /// 项目 + 根路径 + 后端/连接配置的身份签名。连接配置原地修改时也会变化。
    source_signature: Option<String>,
    /// 每次 source signature 变化递增，后台结果回写前必须对号。
    source_generation: u64,
    /// 应用内文件复制剪贴板；显式绑定项目和后端，不与系统文本剪贴板混用。
    file_clipboard: Option<FileClipboardEntry>,
    /// 当前 FileTree 同时只允许一个 mutation/transfer。
    operation_busy: bool,
    operation_label: Option<String>,
    /// 在途操作开始时的来源身份。切项目不会清空它；任务结束时只允许原操作
    /// 释放全局闸，并仅在项目/根/后端仍一致时刷新视图。
    active_operation_context: Option<FileOperationContext>,
    active_operation_suppressed_path: Option<PathBuf>,
    /// 正在被删除、重命名或批量改写的子树。操作结束前禁止 watcher / 展开态补列
    /// 重新挂载它，避免大目录删除时 watcher 事件洪泛和半成品缓存回写。
    /// 监听注册虽在后台线程做，unwatch 却是当场改期望表、摘路由：脱挂前还在排队的
    /// 注册回来认领不到就作废，不会把子树「复活」；新的 watch 由各入口查本表挡住。
    suppressed_subtrees: HashSet<PathBuf>,
    /// 拖放当前命中的目标目录(外部文件拖入 / 树内移动)。
    drop_target: Option<DropTarget>,
    /// git 状态表 + 目录汇总表(相对项目根的 `/` 分隔路径 → 状态字母)。
    git: GitLabels,
    /// 后台发现的仓库根；菜单只读，干净文件也能按归属显示历史。
    git_repos: Vec<PathBuf>,
    git_enabled: bool,
    /// 排着的 git 状态刷新(去抖到点时刻);`None` = 没排。
    git_refresh_at: Option<Instant>,
    /// 去抖计时任务在不在睡。只在排了刷新时才起一个,见 [`Self::schedule_git_refresh`]。
    git_refresh_armed: bool,
    /// 去抖期间攒下的刷新理由(见模块注释「git 状态着色」)。
    git_plan: GitRefreshPlan,
    /// 拉 git 状态的单飞调度;换项目时作废在途的那趟。
    git_flight: Flight,
    /// 上次拉状态之前读的签名表:`.git` 变了时与它比。
    git_sigs: Option<RepoSigs>,
    /// 上一次 render 看到的 [`store_render_signature`]。store notify 时与它比,
    /// 相同就不重画。
    rendered_store_signature: u64,
    /// 压缩链的每一段 → 「产出这条链的那次列目录」。中段变化要重列它、重新压缩。
    chain_owner: HashMap<PathBuf, PathBuf>,
    /// 根目录还在列、且一份内容都还没有 —— 三态占位里的 loading 那一档。
    root_loading: bool,
    /// 上一次列根目录的错误原文。
    root_error: Option<String>,
    /// 当前项目是「断链的 SSH 远程项目」——连接被删,什么都列不出来。
    /// 与 `root_error` 分开存是因为它**不是一次加载失败**,而是一个静态状态:
    /// 不发请求、不重试,直接画那句提示。
    remote_broken: bool,
    /// 每行一个焦点句柄(原版每行 `tabIndex={0}`)。行拿到焦点后 Enter/Space
    /// 与 ←→ 才有落点,见 [`Self::on_row_key`]。
    row_focus: HashMap<PathBuf, gpui::FocusHandle>,
    /// 行列表的滚动句柄。列表是窗口化铺的(见 [`Self::render_rows_windowed`]):子元素是
    /// 可视区附近的行与屏外折成的空白段(最后多一块空白落点),**下标不是行号**;键盘移动
    /// 与定位按「行顶 = 行号 × 行高」改它的偏移([`Self::scroll_row_into_view`])。
    list_scroll: ScrollHandle,
    /// 上一帧量到的行高(px;0 = 还没量过)。各行同高,窗口化铺行靠它把屏外的行折成等高
    /// 空白;由建出来的第一行上的探针在 prepaint 时写(见 [`RowProbe`])。
    row_height: Rc<Cell<f32>>,
    /// 走到一半的「在文件树中定位」。
    reveal: Option<RevealRequest>,
    /// 等着在下一帧兑现的滚动(与交焦点),见 render 里兑现那一段。
    pending_scroll: Option<PendingScroll>,
    /// 定位失败的就地提示(列表上方一行),[`NOTICE_TTL`] 后自己收。
    notice: Option<SharedString>,
    /// 收提示的计时。换一条提示时旧的随之作废。
    _notice_task: Option<Task<()>>,
    /// 上一帧画的「工作区当前文件」的比较键([`tree_path_key`]);停在终端页 / diff 页签上
    /// 为 `None`。工作区通知时拿现值与它比,变了才重画(见模块注释「当前文件」)。
    active_file: Option<String>,
    /// 速搜的查询词(见模块注释「速搜」)。
    speed: SpeedSearch,
    /// 输入法正在组、还没上屏的字(见 `impl EntityInputHandler for FileTree`)。组字期间
    /// 速搜条就升起来、把它画在查询词后面;上屏才并进查询词、才跳行。
    speed_preedit: Option<String>,
    /// 底部速搜条的进退场(高度裁剪,从面板下沿升起 / 沉回)。
    speed_bar: crate::height_reveal::HeightReveal,
    /// 速搜条上画的那一份,见 [`SpeedBarView`]。
    speed_bar_view: SpeedBarView,
    /// 速搜条升起播完后还要再补滚几帧(见 render 里「速搜条这一帧」那段)。
    speed_scroll_settle: u8,
    /// 行列表容器的焦点句柄:所有行句柄的祖先。点列表空白处焦点落在它上面(敲字从顶上
    /// 开始速搜,见 [`Self::on_list_key`]);订阅它的 focus-in / out 收起速搜、重画焦点描边。
    /// 不是 tab 停靠点。
    list_focus: gpui::FocusHandle,
    /// 对 [`Self::list_focus`] 的 focus-in / out 订阅。要 `Window` 才订得上,首帧 render 时补。
    _list_focus_subs: Vec<Subscription>,
    /// 这一帧拿着焦点的行(画焦点描边用),render 开头按行焦点句柄现取。
    focused_row: Option<PathBuf>,
    _workbench_sub: Option<Subscription>,
    _fs_task: Task<()>,
    _git_task: Task<()>,
}

fn git_io_allowed(remote: bool, remote_enabled: bool, broken: bool) -> bool {
    !broken && (!remote || remote_enabled)
}

fn cached_repo_contains_file(repos: &[PathBuf], path: &Path, remote: bool) -> bool {
    repos.iter().any(|root| {
        if remote {
            let path = path.to_string_lossy();
            let root = root.to_string_lossy();
            let root = root.trim_end_matches('/');
            path.strip_prefix(root)
                .is_some_and(|rest| rest.starts_with('/') && rest.len() > 1)
        } else if cfg!(windows) {
            let path = mt_core::path_key::windows_eq_key(&path.to_string_lossy());
            let root = mt_core::path_key::windows_eq_key(&root.to_string_lossy());
            path.strip_prefix(&root)
                .is_some_and(|rest| rest.starts_with('/') && rest.len() > 1)
        } else {
            path != root && path.starts_with(root)
        }
    })
}

impl FileTree {
    /// `on_drag_move` 的落点记录。见 [`crate::dnd`] 模块注释第 2 条:这个回调会打给
    /// **每一个**注册者,`hit`(命中矩形 + 落点有效)由调用方算好;不命中时只收
    /// 自己那一份高亮,别人的留给别人清。
    fn note_drop_target(&mut self, hit_id: &str, target: &Path, hit: bool, cx: &mut Context<Self>) {
        if hit {
            if self
                .drop_target
                .as_ref()
                .is_none_or(|active| active.hit_id != hit_id || active.target_dir != target)
            {
                self.drop_target = Some(DropTarget {
                    hit_id: hit_id.to_string(),
                    target_dir: target.to_path_buf(),
                });
                cx.notify();
            }
        } else if self
            .drop_target
            .as_ref()
            .is_some_and(|active| active.hit_id == hit_id)
        {
            self.drop_target = None;
            cx.notify();
        }
    }

    fn note_external_drop_target(
        &mut self,
        hit_id: &str,
        target: &Path,
        event: &DragMoveEvent<ExternalPaths>,
        cx: &mut Context<Self>,
    ) {
        let hit = event.bounds.contains(&event.event.position);
        self.note_drop_target(hit_id, target, hit, cx);
    }

    /// 树内拖拽悬停:命中矩形**且**这个目录接得住(见 [`MoveSource::accepts_target`])
    /// 才亮 —— 拖着 `src` 划过它自己的子目录时不该亮。
    fn note_move_drag_over(
        &mut self,
        hit_id: &str,
        target: &Path,
        event: &DragMoveEvent<DragFilePath>,
        cx: &mut Context<Self>,
    ) {
        let hit = event.bounds.contains(&event.event.position)
            && self.move_source(event.drag(cx), cx).accepts_target(target);
        self.note_drop_target(hit_id, target, hit, cx);
    }

    /// 拖拽载荷 → 移动判据用的源描述。父目录按后端切分(远程 POSIX / 本地平台)。
    fn move_source(&self, item: &DragFilePath, cx: &App) -> MoveSource {
        let remote = self.is_remote(cx);
        let parent = if remote {
            mt_remote::parent_posix(&item.path.to_string_lossy()).map(PathBuf::from)
        } else {
            item.path.parent().map(Path::to_path_buf)
        }
        .or_else(|| self.project_root(cx))
        .unwrap_or_default();
        MoveSource {
            path: item.path.clone(),
            name: item.name.clone(),
            is_dir: item.is_dir,
            parent,
            remote,
        }
    }

    /// 树内拖拽松手:高亮先收,再(延后一拍)弹确认。
    ///
    /// listener 里 FileTree 正被 update,`confirm_move` 一进门就 `tree.read` 会
    /// double-lease panic —— 与外部文件上传那两处落点同一条理由,defer 到租约释放后。
    fn drop_move(
        &mut self,
        item: &DragFilePath,
        target: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_target = None;
        cx.notify();
        let Some(context) = self.operation_context(cx) else {
            return;
        };
        if matches!(&context.backend, FileBackendIdentity::BrokenRemote) {
            return;
        }
        let source = self.move_source(item, cx);
        if !source.accepts_target(&target) {
            return;
        }
        let connection = self.remote_conn(cx);
        let tree = cx.entity();
        window.defer(cx, move |window, cx| {
            confirm_move(tree, context, connection, source, target, window, cx);
        });
    }

    pub fn new(store: Entity<AppStore>, cx: &mut Context<Self>) -> Self {
        // 先经 `touches_file_tree` 过滤掉全部终端/AI 高频事件(OSC 标题、AI 状态、焦点、布局……),
        // 放行后再比一遍 render 真正从 store 读的五项指纹,变了才重画(见模块注释「store 变化 → 重画的闸」)。
        cx.subscribe(
            &store,
            |this: &mut Self, _, event: &crate::store::StoreEvent, cx| {
                if !event.touches_file_tree() {
                    return;
                }
                let source_changed = this.sync_project(cx);
                if source_changed || this.store_signature(cx) != this.rendered_store_signature {
                    cx.notify();
                }
            },
        )
        .detach();

        // 丢过去的是**变动文件的完整路径**:重列只要它的父目录,但技术栈缓存的
        // 失效判据要看文件名本身(`Cargo.toml` / `package.json` 之类)。另带一位
        // 「这一项本身出现 / 消失了」(见 `FsChange::structural`)
        let (tx, mut rx) = mpsc::unbounded::<(PathBuf, bool)>();
        let watcher = Arc::new(FsWatcher::with_label("files", move |change| {
            // notify 自己的线程:只把「什么变了」丢过去,重列在主线程排。
            let _ = tx.unbounded_send((change.path, change.structural));
        }));

        let fs_task = cx.spawn(async move |this, cx| {
            while let Some((path, structural)) = rx.next().await {
                let dir = match path.parent() {
                    Some(parent) => parent.to_path_buf(),
                    None => path.clone(),
                };
                if this
                    .update(cx, |tree: &mut FileTree, cx| {
                        tree.on_fs_change(path, structural, &dir, cx)
                    })
                    .is_err()
                {
                    return;
                }
            }
        });

        // git 输出旁路:reader 线程往窗口里塞了新字节才叫醒这里,扫一遍、命中就排
        // 一次去抖刷新。与 Git 面板同一条旁路,各自一个游标(见 git_watch)。
        //
        // 此前是 100ms 常驻节拍,无项目 / 远程项目 / 窗口最小化时主线程也每秒被
        // 空唤醒 10 次。现在没输出就不醒(订阅关着时连叫都不叫);两次扫描之间
        // 至少隔 POLL_MS —— 刷屏时最多每秒醒 10 次,与原先的上限相同。
        let mut git_wake = git_watch::wake_channel_for(git_watch::Subscriber::FileTree);
        let git_task = cx.spawn(async move |this, cx| {
            while git_wake.next().await.is_some() {
                if this
                    .update(cx, |tree: &mut FileTree, cx| tree.on_git_output(cx))
                    .is_err()
                {
                    return;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(git_watch::POLL_MS))
                    .await;
            }
        });

        let mut this = Self {
            store,
            entries: HashMap::new(),
            loading: HashSet::new(),
            dir_request_ids: HashMap::new(),
            next_dir_request_id: 0,
            pending_reload: HashMap::new(),
            watcher,
            watched: HashSet::new(),
            chevrons: crate::fold_motion::FlipTweens::new(mt_ui::motion::CHEVRON_ROTATE),
            header_chevron: crate::fold_motion::FlipTweens::new(mt_ui::motion::CHEVRON_ROTATE),
            last_panel_collapsed: None,
            keep_body_for_collapse: false,
            folds: crate::height_reveal::FoldReveals::new(mt_ui::motion::SECTION_TOGGLE)
                .with_max_height(640.0),
            pending_expand_anim: HashSet::new(),
            current_project: None,
            source_signature: None,
            source_generation: 0,
            file_clipboard: None,
            operation_busy: false,
            operation_label: None,
            active_operation_context: None,
            active_operation_suppressed_path: None,
            suppressed_subtrees: HashSet::new(),
            drop_target: None,
            git: GitLabels::default(),
            git_repos: Vec::new(),
            git_enabled: false,
            git_refresh_at: None,
            git_refresh_armed: false,
            git_plan: GitRefreshPlan::default(),
            git_flight: Flight::default(),
            git_sigs: None,
            rendered_store_signature: 0,
            chain_owner: HashMap::new(),
            root_loading: false,
            root_error: None,
            remote_broken: false,
            row_focus: HashMap::new(),
            list_scroll: ScrollHandle::new(),
            row_height: Rc::new(Cell::new(0.0)),
            reveal: None,
            pending_scroll: None,
            notice: None,
            _notice_task: None,
            active_file: None,
            speed: SpeedSearch::default(),
            speed_preedit: None,
            speed_bar: crate::height_reveal::HeightReveal::new(false),
            speed_bar_view: SpeedBarView::default(),
            speed_scroll_settle: 0,
            list_focus: cx.focus_handle(),
            _list_focus_subs: Vec::new(),
            focused_row: None,
            _workbench_sub: None,
            _fs_task: fs_task,
            _git_task: git_task,
        };
        this.sync_project(cx);
        this
    }

    /// 排一次去抖刷新(原版 `debouncedRefresh`,500ms)。重复排只推后到点时刻。
    ///
    /// 计时任务**只在排着刷新时才存在**:已经有一个在睡就只改到点时刻,它醒来
    /// 发现被顺延了会按剩余时长再睡一觉([`Self::fire_git_refresh`]);
    /// 没排的时候什么都不跑。
    fn schedule_git_refresh(&mut self, cx: &mut Context<Self>) {
        if !self.git_io_allowed(cx) {
            return;
        }
        let delay = Duration::from_millis(git_watch::DEBOUNCE_MS);
        self.git_refresh_at = Some(Instant::now() + delay);
        if self.git_refresh_armed {
            return;
        }
        self.git_refresh_armed = true;
        cx.spawn(async move |this, cx| {
            let mut wait = delay;
            loop {
                cx.background_executor().timer(wait).await;
                match this.update(cx, |tree: &mut FileTree, cx| tree.fire_git_refresh(cx)) {
                    Ok(Some(rest)) => wait = rest,
                    _ => return,
                }
            }
        })
        .detach();
    }

    /// 去抖计时任务醒了:到点就真去跑攒下的计划并收摊;被顺延过就回报还要再睡多久;
    /// 排的那次已被撤掉(换项目)就直接收摊。
    fn fire_git_refresh(&mut self, cx: &mut Context<Self>) -> Option<Duration> {
        let now = Instant::now();
        match self.git_refresh_at {
            Some(at) if now < at => Some(at - now),
            Some(_) => {
                self.git_refresh_at = None;
                self.git_refresh_armed = false;
                self.run_git_plan(cx);
                None
            }
            None => {
                self.git_refresh_armed = false;
                None
            }
        }
    }

    /// 旁路叫醒了:扫一遍新字节(命中 / 被点名无条件刷 = 无条件拉),顺带领走 Git 面板的
    /// 点名(比签名 / 一批工作区路径),攒进计划排一次去抖。
    fn on_git_output(&mut self, cx: &mut Context<Self>) {
        let hit = git_watch::drain_hit_for(git_watch::Subscriber::FileTree);
        let requests = git_watch::take_requests(git_watch::Subscriber::FileTree);
        if !self.git_io_allowed(cx) {
            return;
        }
        let mut queued = false;
        if hit || requests.overflow {
            self.git_plan.force = true;
            queued = true;
        }
        if requests.check {
            self.git_plan.check = true;
            queued = true;
        }
        if !requests.paths.is_empty()
            && let Some(root) = self.project_root(cx)
        {
            // 只认这边**没在监听**的(折起来的目录):听得到的那些自己的 fs 事件已经排过了
            for path in requests.paths {
                let watched = path.parent().is_some_and(|dir| self.watched.contains(dir));
                if !watched && path.starts_with(&root) {
                    self.git_plan.add_path(path);
                    queued = true;
                }
            }
        }
        if queued {
            self.schedule_git_refresh(cx);
        }
    }

    /// 目录监听报上来一条变化(notify 线程丢过来,主线程上处理)。
    fn on_fs_change(
        &mut self,
        path: PathBuf,
        structural: bool,
        dir: &Path,
        cx: &mut Context<Self>,
    ) {
        // 有文件 / 目录出现或消失:快速打开的文件索引标脏,下次打开面板时重建。排在下面那道
        // 「自己的操作」抑制之前 —— 抑制的只是树的重列,文件集合确实变了
        crate::quick_open::note_fs_change(&path, structural, cx);
        if self.path_is_suppressed(&path) {
            return;
        }
        let git_internal = self
            .project_root(cx)
            .is_some_and(|root| git_refresh::is_git_internal(&root, &path));
        if git_internal && !structural && self.git_io_allowed(cx) {
            // `.git` 里的东西被改写(Windows 的非递归监听会报一条「.git 被修改」):`.git`
            // 永远隐藏,目录列表不会变,不重列;git 标记只按签名核一遍(见 `git_refresh`)
            self.git_plan.check = true;
            self.schedule_git_refresh(cx);
            return;
        }
        if structural {
            self.forget_reshaped_dir(&path, cx);
        }
        self.invalidate(dir, cx);
        // 原版第二条:`fs-change` 且属于当前项目 → 500ms 去抖刷 git 状态。
        // watcher 是按项目根注册的,能走到这儿的必然属于当前项目。
        if self.git_io_allowed(cx) {
            if git_internal {
                mt_project::git::invalidate_repo_cache();
                self.git_plan.force = true;
            } else {
                self.git_plan.add_path(path.clone());
            }
            self.schedule_git_refresh(cx);
        }
        self.invalidate_dir_kind(&path, dir, cx);
    }

    /// 无条件拉一次 git 状态(切项目 / 手动刷新),不等去抖。
    fn load_git_status(&mut self, cx: &mut Context<Self>) {
        if !self.git_io_allowed(cx) {
            return;
        }
        self.git_plan.force = true;
        self.run_git_plan(cx);
    }

    /// 跑攒下的刷新计划。`get_git_status` 要跑 libgit2 的全量 status,**必须丢后台**;
    /// 计划(比签名 / 过忽略规则)也在后台判,没必要就不拉。单飞:在途时计划留着继续攒,
    /// 那趟落地后当场补跑。
    ///
    /// 失败一律清空(原版 `.catch(() => setGitStatusMap(new Map()))`):
    /// 不是 git 仓库 / 仓库坏了的时候,留着上一个项目的状态字母比没有更糟。
    fn run_git_plan(&mut self, cx: &mut Context<Self>) {
        if !self.git_io_allowed(cx) {
            self.git_plan = GitRefreshPlan::default();
            return;
        }
        if self.git_plan.is_empty() {
            return;
        }
        let Some(context) = self.operation_context(cx) else {
            self.git_plan = GitRefreshPlan::default();
            self.git.clear();
            return;
        };
        let Some(token) = self.git_flight.begin(Instant::now()) else {
            return;
        };
        let plan = std::mem::take(&mut self.git_plan);
        let known = self.git_sigs.clone();
        let root = context.root.clone();
        let backend =
            crate::git::backend::project_context(self.store.read(cx), &context.project_id);
        cx.spawn(async move |this, cx| {
            let execution = backend.clone();
            // 目录汇总表也在后台一次性算好(变更数 × 深度),render 逐行只查表
            let outcome = mt_remote::run_git_on(&execution, move || {
                if backend.local_path().is_none() {
                    let repos = backend
                        .discover_git_repos()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|repo| repo.path)
                        .collect();
                    let labels = backend
                        .get_git_status()
                        .map(|files| GitLabels::new(git_status_table(files)))
                        .unwrap_or_default();
                    return Some((Vec::new(), labels, repos));
                }
                git_refresh::run_plan(&root, &plan, known.as_ref()).map(|(sigs, files)| {
                    let labels = files
                        .map(|files| GitLabels::new(git_status_table(files)))
                        .unwrap_or_default();
                    let repos = sigs.iter().map(|(path, _)| path.clone()).collect();
                    (sigs, labels, repos)
                })
            })
            .await;
            let _ = this.update(cx, |tree: &mut FileTree, cx| {
                // 换项目时令牌已作废;另外回来时项目、连接或 source generation 都可能已经
                // 变化:完整上下文不相等就丢弃,避免同路径项目之间串入迟到的 git 状态。
                let rerun = match tree.git_flight.finish(token) {
                    Landing::Stale => return,
                    Landing::Done { rerun } => rerun,
                };
                if !tree.git_io_allowed(cx) || tree.operation_context(cx).as_ref() != Some(&context)
                {
                    return;
                }
                if let Some((sigs, labels, repos)) = outcome {
                    tree.git_sigs = Some(sigs);
                    // 菜单能力变化同样需要重画，不能只比较脏文件状态。
                    if tree.git != labels || tree.git_repos != repos {
                        tree.git = labels;
                        tree.git_repos = repos;
                        cx.notify();
                    }
                }
                if rerun {
                    tree.run_git_plan(cx);
                }
            });
        })
        .detach();
    }

    /// 活动项目变了:清空缓存与监听,重列根目录。返回是否真换了(调用方据此重画)。
    fn sync_project(&mut self, cx: &mut Context<Self>) -> bool {
        let (project_id, root, broken, signature) = {
            let store = self.store.read(cx);
            match store.active_project() {
                Some(p) => {
                    let is_remote = store.is_remote_project(&p.id);
                    let conn = store.remote_connection_of(&p.id);
                    let signature = match &conn {
                        Some(conn) => format!(
                            "{}|{}|ssh:{:016x}",
                            p.id,
                            p.path,
                            mt_remote::connection_fingerprint(conn)
                        ),
                        None if is_remote => format!("{}|{}|ssh:broken", p.id, p.path),
                        None => format!("{}|{}|local", p.id, p.path),
                    };
                    (
                        Some(p.id.clone()),
                        Some(PathBuf::from(&p.path)),
                        // 断链 = 是远程项目但连接查不到
                        is_remote && conn.is_none(),
                        Some(signature),
                    )
                }
                None => (None, None, false, None),
            }
        };
        let git_enabled = self.git_io_allowed(cx);
        if signature == self.source_signature {
            if self.git_enabled == git_enabled {
                return false;
            }
            self.git_enabled = git_enabled;
            self.git.clear();
            self.git_repos.clear();
            self.git_refresh_at = None;
            self.git_plan = GitRefreshPlan::default();
            self.git_flight.reset();
            self.git_sigs = None;
            git_watch::set_enabled_for(git_watch::Subscriber::FileTree, git_enabled);
            if git_enabled {
                self.load_git_status(cx);
            }
            return true;
        }
        self.git_enabled = git_enabled;
        for dir in std::mem::take(&mut self.watched) {
            self.watcher.unwatch(&dir);
        }
        self.entries.clear();
        self.chevrons.clear();
        self.folds.clear();
        self.pending_expand_anim.clear();
        self.loading.clear();
        self.dir_request_ids.clear();
        self.pending_reload.clear();
        self.chain_owner.clear();
        self.git.clear();
        self.git_repos.clear();
        // 排着的去抖刷新作废;在睡的计时任务醒来看到 `None` 自己收摊。攒的计划、在途的
        // 那趟、记下的签名都属于上一个项目
        self.git_refresh_at = None;
        self.git_plan = GitRefreshPlan::default();
        self.git_flight.reset();
        self.git_sigs = None;
        self.root_error = None;
        self.current_project = project_id;
        self.source_signature = signature;
        self.source_generation = self.source_generation.wrapping_add(1);
        self.suppressed_subtrees.clear();
        if self.operation_busy
            && let (Some(active), Some(current), Some(path)) = (
                self.active_operation_context.as_ref(),
                self.operation_context(cx),
                self.active_operation_suppressed_path.as_ref(),
            )
            && same_file_source(active, &current)
        {
            self.suppressed_subtrees.insert(path.clone());
        }
        self.drop_target = None;
        // 定位、等着兑现的滚动与提示都说的是上一个项目里的行
        self.reveal = None;
        self.pending_scroll = None;
        self.notice = None;
        // 速搜同理。换了一整块上下文,条直接收掉不播(`HeightReveal` 的口径)
        self.speed.clear();
        self.speed_preedit = None;
        self.speed_bar.jump(false);
        self.remote_broken = broken;
        // 授权关闭的远程项目完全不订阅 Git 输出旁路。
        git_watch::set_enabled_for(git_watch::Subscriber::FileTree, git_enabled);
        if broken {
            // 断链:不发任何请求,直接给那句明确提示(项目仍可见、可删)
            self.root_loading = false;
            self.root_error = Some(t("fileTree", "remote.broken").to_string());
            return true;
        }
        if let Some(root) = root {
            self.root_loading = true;
            self.load_dir(root.clone(), root, cx);
            // 原版第一条:切项目时与 `list_directory` 并发拉一次。
            self.load_git_status(cx);
        } else {
            self.root_loading = false;
        }
        true
    }

    /// 本次 store 状态下的 [`store_render_signature`]。observe 回调与 render 各算一次:
    /// render 记下「画的时候看到的」,回调拿现值去比。
    fn store_signature(&self, cx: &App) -> u64 {
        let store = self.store.read(cx);
        let project = store.active_project();
        let fingerprint = project
            .and_then(|p| crate::ssh_conn::remote_connection(p, &store.config().ssh_connections))
            .map(mt_remote::connection_fingerprint);
        let project_id = project.map(|p| p.id.as_str()).unwrap_or_default();
        store_render_signature(
            StoreSignatureInput {
                active_project_id: store.active_project_id.as_deref(),
                project,
                connection_fingerprint: fingerprint,
                config: store.config(),
                file_tree_collapsed: store.file_tree_collapsed(),
            },
            &self.entries,
            &|key| store.is_dir_expanded(project_id, key),
            &|key| store.dir_kind(key),
        )
    }

    pub(crate) fn keep_body_for_collapse(&self) -> bool {
        self.keep_body_for_collapse
    }

    pub(crate) fn set_keep_body_for_collapse(&mut self, keep: bool, cx: &mut Context<Self>) {
        if self.keep_body_for_collapse == keep {
            return;
        }
        self.keep_body_for_collapse = keep;
        cx.notify();
    }

    fn toggle_panel_collapsed(&mut self, cx: &mut Context<Self>) {
        let next = !self.store.read(cx).file_tree_collapsed();
        if next {
            self.reveal = None;
            self.pending_scroll = None;
            self.close_speed_search(cx);
        }
        self.store
            .update(cx, |store, cx| store.set_file_tree_collapsed(next, cx));
    }

    fn git_io_allowed(&self, cx: &App) -> bool {
        let store = self.store.read(cx);
        let Some(project) = store.active_project() else {
            return false;
        };
        let remote = store.is_remote_project(&project.id);
        git_io_allowed(
            remote,
            crate::git::backend::remote_git_enabled(store, &project.id),
            remote && store.remote_connection_of(&project.id).is_none(),
        )
    }

    /// 当前项目的远程连接(`None` = 本地项目 **或** 断链)。
    ///
    /// 返回克隆:它要被丢进 background executor(`mt_remote` 的入口全是阻塞函数)。
    fn remote_conn(&self, cx: &App) -> Option<mt_config::SshConnection> {
        let store = self.store.read(cx);
        let id = store.active_project_id.as_deref()?;
        store.remote_connection_of(id)
    }

    fn project_root(&self, cx: &App) -> Option<PathBuf> {
        self.store
            .read(cx)
            .active_project()
            .map(|p| PathBuf::from(&p.path))
    }

    fn operation_context(&self, cx: &App) -> Option<FileOperationContext> {
        let store = self.store.read(cx);
        let project = store.active_project()?;
        let backend = if store.is_remote_project(&project.id) {
            match store.remote_connection_of(&project.id) {
                Some(connection) => FileBackendIdentity::Remote {
                    connection_id: connection.id.clone(),
                    connection_fingerprint: mt_remote::connection_fingerprint(&connection),
                },
                None => FileBackendIdentity::BrokenRemote,
            }
        } else {
            FileBackendIdentity::Local
        };
        Some(FileOperationContext {
            project_id: project.id.clone(),
            root: PathBuf::from(&project.path),
            backend,
            generation: self.source_generation,
        })
    }

    fn path_is_suppressed(&self, path: &Path) -> bool {
        self.suppressed_subtrees
            .iter()
            .any(|suppressed| path.starts_with(suppressed))
    }

    /// 列一个目录(后台线程)+ 挂监听。
    ///
    /// `refresh_ignore` **只对远程有效**:强制后端重读远程根 `.gitignore`
    /// (头部刷新按钮那一路,原版 `loadRootEntries(true)`)。
    fn load_dir(&mut self, root: PathBuf, dir: PathBuf, cx: &mut Context<Self>) {
        self.load_dir_with(root, dir, false, false, cx);
    }

    fn load_dir_with(
        &mut self,
        root: PathBuf,
        dir: PathBuf,
        refresh_ignore: bool,
        queue_if_loading: bool,
        cx: &mut Context<Self>,
    ) {
        if self.path_is_suppressed(&dir) {
            return;
        }
        if self.loading.contains(&dir) {
            if queue_if_loading {
                self.pending_reload
                    .entry(dir)
                    .and_modify(|pending| *pending |= refresh_ignore)
                    .or_insert(refresh_ignore);
            }
            return;
        }
        self.loading.insert(dir.clone());
        self.next_dir_request_id = self.next_dir_request_id.wrapping_add(1);
        let request_id = self.next_dir_request_id;
        self.dir_request_ids.insert(dir.clone(), request_id);

        // 远程项目**不注册 watcher**:远端文件系统本机监听不到
        let remote = self.remote_conn(cx);
        // 这里只登记期望:校验(canonicalize)与 notify 注册在监听单例的后台线程里做,
        // WSL/网络盘上也不卡主线程。失败由单例打 `[files] 监听 X 失败` 日志,目录照样
        // 留在 `watched` 里(与同步时代一致:折叠再展开才重试)
        let watch_ready = (remote.is_none() && self.watched.insert(dir.clone()))
            .then(|| self.watcher.watch(&dir, root.to_string_lossy().as_ref()));

        let task_dir = dir.clone();
        let task_root = root.clone();
        let request_project = self.current_project.clone();
        let request_signature = self.source_signature.clone();
        let request_generation = self.source_generation;
        // 根目录那一趟额外承担三态占位(loading / 加载失败 / 刷新失败)
        let is_root = dir == root;
        cx.spawn(async move |this, cx| {
            // 两条路都是阻塞 IO(本地要逐级读 .gitignore,远程是 SFTP 往返),
            // 必须离开主线程;单链压缩最多再串行列 7 层,**整段都在后台**跑完再回来。
            // 远程**不压缩单链**:逐级 SFTP 往返太贵(原版原话)
            let result = cx
                .background_executor()
                .spawn(async move {
                    // 先等这个目录的监听挂上(有预算)再读目录:次序与同步时代「先挂
                    // 监听、再列目录」一致,列完之后的变化一定有事件,不用多列一遍。
                    // 预算用完(注册线程被慢盘拖住)就照常往下列
                    if let Some(ready) = watch_ready {
                        ready.wait(mt_project::watch::WATCH_READY_BUDGET);
                    }
                    let entries = mt_remote::list_directory_for(
                        remote.as_ref(),
                        &task_root,
                        &task_dir,
                        refresh_ignore,
                    )
                    .map_err(|e| anyhow::anyhow!(e))?;
                    if remote.is_some() {
                        return anyhow::Ok(entries.into_iter().map(|e| (e, Vec::new())).collect());
                    }
                    let chains = compact_dir_chains(entries, |d| {
                        mt_project::fs::list_directory(&task_root, d).unwrap_or_default()
                    });
                    anyhow::Ok(chains)
                })
                .await;
            let _ = this.update(cx, |tree: &mut FileTree, cx| {
                if tree.current_project != request_project
                    || tree.source_signature != request_signature
                    || tree.source_generation != request_generation
                    || tree.dir_request_ids.get(&dir) != Some(&request_id)
                {
                    return;
                }
                tree.loading.remove(&dir);
                tree.dir_request_ids.remove(&dir);
                if let Some(pending_refresh_ignore) = tree.pending_reload.remove(&dir) {
                    tree.load_dir_with(
                        root.clone(),
                        dir.clone(),
                        pending_refresh_ignore,
                        false,
                        cx,
                    );
                    return;
                }
                if is_root {
                    tree.root_loading = false;
                }
                match result {
                    Ok(rows) => {
                        if is_root {
                            tree.root_error = None;
                        }
                        // 上一趟还在、这一趟没了的子目录(被删 / 改名 / 换成同名文件):
                        // 它名下的监听与缓存一并作废。事件那一路([`Self::forget_reshaped_dir`])
                        // 漏了的(notify 缓冲溢出、事件被合并)在这里兜住,否则同名目录
                        // 再建回来时旧子项还挂着、新文件也没人监听
                        let vanished = tree
                            .entries
                            .get(&dir)
                            .map(|old| vanished_child_dirs(&dir, old, &rows))
                            .unwrap_or_default();
                        for child in vanished {
                            tree.detach_subtree(&child);
                        }
                        // 这一趟列出来的压缩链先整份作废,再按新结果登记 ——
                        // 链缩短/消失时旧的中段登记不能留着
                        tree.chain_owner.retain(|_, owner| owner != &dir);
                        let mut entries = Vec::with_capacity(rows.len());
                        for (entry, chain) in rows {
                            if chain.len() > 1 {
                                for segment in &chain {
                                    tree.chain_owner.insert(segment.clone(), dir.clone());
                                    // 链上**每一段**都要监听:后端 watcher 是
                                    // NonRecursive,中段新增文件否则无人上报,
                                    // 压缩前提破了也不知道。正在被删/改名的子树
                                    // 不挂(`suppressed_subtrees`);失败日志由监听
                                    // 单例打,同上
                                    if !tree.path_is_suppressed(segment)
                                        && tree.watched.insert(segment.clone())
                                    {
                                        tree.watcher
                                            .watch(segment, root.to_string_lossy().as_ref());
                                    }
                                }
                            }
                            entries.push(entry);
                        }
                        // 根目录一级子目录的子工程探测(原版 `FileTree.tsx:488-491`
                        // 那个 effect):不必展开就能在树里看到技术栈图标。
                        // 忽略项不探 —— 图标那一路也只在 `!entry.ignored` 时才换。
                        // **远程项目跳过**:`ensure_dir_kinds` 是本机 `stat`,
                        // 拿远端 POSIX 路径去探等于探一个不存在的本机目录
                        if is_root && !tree.is_remote(cx) {
                            let probe: Vec<String> = entries
                                .iter()
                                .filter(|e| e.is_dir && !e.ignored)
                                .map(|e| e.path.to_string_lossy().to_string())
                                .collect();
                            tree.store
                                .update(cx, |store, cx| store.ensure_dir_kinds(probe, cx));
                        }
                        let non_empty = !entries.is_empty();
                        let dir_key = dir.to_string_lossy().to_string();
                        let animate_now = tree.pending_expand_anim.remove(&dir)
                            && non_empty
                            && tree.current_project.as_deref().is_some_and(|pid| {
                                tree.store.read(cx).is_dir_expanded(pid, &dir_key)
                            });
                        tree.entries.insert(dir, entries);
                        if animate_now {
                            tree.folds.flip_open(dir_key, true);
                        }
                    }
                    Err(err) => {
                        tree.pending_expand_anim.remove(&dir);
                        tracing::warn!("[files] 列目录失败: {err:#}");
                        if is_root {
                            tree.root_error = Some(format!("{err:#}"));
                        } else {
                            // 子目录列失败也要在 `entries` 里留下这一条(空的)——
                            // 展开态补列(`missing_expanded_dirs`)的判据就是
                            // 「`entries` 里有没有这一项」,不落这条的话
                            // render → 补列 → 失败 → notify → render 会绕成死循环。
                            // `or_default` 不动已有内容:刷新失败时旧内容照旧留着,
                            // 与根目录那条「有旧内容就静默保留」同一口径
                            tree.entries.entry(dir).or_default();
                        }
                    }
                }
                // 定位停在等这一层列完:接着往下走(没有在走的定位就是空操作)
                tree.advance_reveal(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// 头部刷新按钮 / 加载失败后的「重试」:重列根目录 + 重拉 git 状态
    /// (原版 `loadRootEntries() + loadGitStatus()` 那一对)。
    fn refresh_root(&mut self, cx: &mut Context<Self>) {
        // 断链:没什么可刷的(连接都没了),提示留着
        if self.remote_broken {
            return;
        }
        let Some(root) = self.project_root(cx) else {
            return;
        };
        // 没有内容可显示时才亮 loading —— 有旧内容就静默重列(原版同一条口径)
        if !self.entries.contains_key(&root) {
            self.root_loading = true;
        }
        let remote = self.is_remote(cx);
        // 手动刷新时强制重读远程根 `.gitignore`(原版 `loadRootEntries(true)`);
        // 本地那一路后端不认这个参数,传什么都一样
        self.load_dir_with(root.clone(), root, remote, true, cx);
        self.load_git_status(cx);
        cx.notify();
    }

    /// 当前项目是 SSH 远程项目吗(**断链也算** —— 那仍是个远程项目)。
    fn is_remote(&self, cx: &App) -> bool {
        let store = self.store.read(cx);
        store
            .active_project_id
            .as_deref()
            .is_some_and(|id| store.is_remote_project(id))
    }

    /// 目录内容变了:已列过的重列一次。
    ///
    /// 压缩链的**任何一段**变了也算 —— 重列产出这条链的那次列目录,让它按
    /// 新内容重新压缩(原版 `midChainHit` 那段的等价物,这里连链尾一起管:
    /// 链尾多出一个子目录同样能把链接长,重列一次比漏一次划算)。
    fn invalidate(&mut self, dir: &Path, cx: &mut Context<Self>) {
        let target = if self.entries.contains_key(dir) {
            dir.to_path_buf()
        } else if let Some(owner) = self.chain_owner.get(dir) {
            owner.clone()
        } else {
            return;
        };
        let Some(root) = self.project_root(cx) else {
            return;
        };
        self.load_dir_with(root, target, false, true, cx);
    }

    /// 技术栈缓存的失效(`useProjectKinds.ts:88-103` 的 `fs-change` 监听)。
    ///
    /// 判据逐条照抄:变动的**文件名**在标记文件表里,且它的**父目录正好是某个
    /// 本地项目的根**。原版注释点明了为什么只认项目根 —— 只有活跃项目的根目录
    /// 被 watch,那正是唯一能在应用内改到这些文件的场景。
    fn invalidate_dir_kind(&mut self, path: &Path, dir: &Path, cx: &mut Context<Self>) {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return;
        };
        if !mt_project::project_kind::is_marker_file(name) {
            return;
        }
        // 失效比对用规范化路径(分隔符统一、去尾,原版 `normPath`);缓存键仍是路径原文
        let parent = collapse_separators(&dir.to_string_lossy());
        let target = self
            .store
            .read(cx)
            .projects()
            .iter()
            .find(|p| p.ssh_connection_id.is_none() && collapse_separators(&p.path) == parent)
            .map(|p| p.path.clone());
        if let Some(target) = target {
            self.store
                .update(cx, |store, cx| store.remove_dir_kind(&target, cx));
        }
    }

    // ─── 键盘导航(`FileTree.tsx:197-209`) ─────────────────────

    /// 行的焦点句柄(按需建、跨帧稳定)。
    fn row_focus(&mut self, path: &Path, cx: &mut Context<Self>) -> gpui::FocusHandle {
        self.row_focus
            .entry(path.to_path_buf())
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    /// 行按键。前三条逐条照抄原版:目录 Enter/Space/→ 展开、← 折叠;文件 Enter/Space 开预览。
    ///
    /// ⚠️ **→ 只在折叠时生效、← 只在展开时生效**(原版那两个 `&& !expanded` /
    /// `&& expanded`),否则方向键会变成 toggle,在展开的目录上按 → 反而折叠。
    ///
    /// 其余是树控件的通行语义(原版没有):← 在已折叠的目录 / 文件上回父目录行,→ 在已展开
    /// 的目录上进第一个子行;↑ / ↓ / Home / End 按可见行序挪焦点;Delete 删除(先确认)。
    /// 这几条只认不带修饰键的按法 —— Alt+← / → 是全局的「切 pane 焦点」,Shift+↑ 之类留给
    /// 将来的多选,不在这里抢。
    fn on_row_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        path: &Path,
        is_dir: bool,
        expanded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.on_speed_key(event, Some(path), window, cx) {
            return;
        }
        let key = event.keystroke.key.as_str();
        let plain = !event.keystroke.modifiers.modified();
        match key {
            "enter" | "space" => {
                cx.stop_propagation();
                if is_dir {
                    self.toggle_dir(path.to_path_buf(), cx);
                } else {
                    self.open_file(path.to_path_buf(), window, cx);
                }
            }
            "right" if is_dir && !expanded => {
                cx.stop_propagation();
                self.toggle_dir(path.to_path_buf(), cx);
            }
            "left" if is_dir && expanded => {
                cx.stop_propagation();
                self.toggle_dir(path.to_path_buf(), cx);
            }
            "right" if plain && is_dir => {
                cx.stop_propagation();
                self.move_row_focus(path, RowNav::FirstChild, window, cx);
            }
            "left" if plain => {
                cx.stop_propagation();
                self.move_row_focus(path, RowNav::Parent, window, cx);
            }
            "delete" if plain => {
                cx.stop_propagation();
                self.run_row_key_action(path, FileMenuAction::Delete, window, cx);
            }
            _ if plain => {
                if let Some(nav) = focus_nav::row_nav_for_key(key) {
                    cx.stop_propagation();
                    self.move_row_focus(path, nav, window, cx);
                }
            }
            _ => {}
        }
    }

    /// 当前可见的行(与 render 拍平的是同一份)。没有项目时为空。
    fn visible_rows(&self, cx: &App) -> Vec<Row> {
        let mut rows = Vec::new();
        if let (Some(project_id), Some(root)) =
            (self.current_project.as_deref(), self.project_root(cx))
        {
            self.rows(project_id, &root, &root, 0, cx, &mut rows);
        }
        rows
    }

    /// 键盘挪焦点:按可见行序算出目标行([`focus_nav::row_nav_target`]),焦点当场挪过去,
    /// 滚动排到下一帧(列表套着 view 级缓存,不 notify 的话 prepaint 不跑、滚动没人兑现)。
    /// 到头 / 没有父行或子行时什么都不做。
    fn move_row_focus(
        &mut self,
        from: &Path,
        nav: RowNav,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.visible_rows(cx);
        let Some(current) = rows.iter().position(|row| row.path == from) else {
            return;
        };
        let depths: Vec<usize> = rows.iter().map(|row| row.depth).collect();
        let Some(target) = focus_nav::row_nav_target(&depths, current, nav) else {
            return;
        };
        self.focus_row_at(&rows, target, window, cx);
    }

    /// 把焦点当场交给第 `target` 行并把它滚进可视区(键盘移动与速搜共用)。
    ///
    /// 行顶 = 行号 × 行高只在静止时成立,所以先清掉在飞的折叠动画。那一行这一拍才出现、
    /// 还没画过(没有焦点句柄)时,交给下一帧兑现(`pending_scroll`,与定位同一条路)。
    fn focus_row_at(
        &mut self,
        rows: &[Row],
        target: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = rows.get(target).map(|row| row.path.clone()) else {
            return;
        };
        self.folds.clear();
        if let Some(focus) = self.row_focus.get(&path) {
            window.focus(focus, cx);
            self.scroll_row_into_view(target);
        } else {
            self.pending_scroll = Some(PendingScroll {
                path,
                focus: true,
                recheck: true,
            });
        }
        cx.notify();
    }

    // ─── 速搜(见模块注释「速搜」) ─────────────────────────────

    /// 行按键先过这一道。返回 `true` = 这一键由速搜吃掉了,[`Self::on_row_key`] 不再往下走。
    /// `path` 是拿着焦点的行;`None` = 焦点在列表容器本身(点了空白处),从顶上找起。
    ///
    /// 只认不带 Ctrl / Alt / Win(macOS 的 Cmd)/ Fn 的按法 —— Shift 放行(大写字母、`_`);
    /// Alt+← / → 这类全局键、Ctrl+C 之类的组合键原样放过去。
    fn on_speed_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        path: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let keystroke = &event.keystroke;
        let modifiers = &keystroke.modifiers;
        let typing =
            !modifiers.control && !modifiers.alt && !modifiers.platform && !modifiers.function;
        let plain = !modifiers.modified();
        let active = self.speed.is_active();
        let seek = match keystroke.key.as_str() {
            "escape" if active => {
                cx.stop_propagation();
                self.close_speed_search(cx);
                return true;
            }
            "backspace" if active && typing => {
                cx.stop_propagation();
                if self.speed.pop() {
                    self.speed_seek(path, Seek::From, window, cx);
                } else {
                    self.sync_speed_bar();
                    cx.notify();
                }
                return true;
            }
            // 照常开文件 / 折叠展开,只是顺手收起速搜
            "enter" | "space" if active => {
                self.close_speed_search(cx);
                return false;
            }
            "up" if active && plain => Seek::Prev,
            "down" if active && plain => Seek::Next,
            "home" if active && plain => Seek::First,
            "end" if active && plain => Seek::Last,
            // 可打印的字**不在这里取**:它们随后经文本输入处理器进来(WM_CHAR / 输入法上屏,
            // 见 `impl EntityInputHandler for FileTree`),这里也取就记两遍
            _ => return false,
        };
        cx.stop_propagation();
        self.speed_seek(path, seek, window, cx);
        true
    }

    /// 按查询词在当前可见行里找该跳到的那一行([`speed_search::seek`]),跳过去。
    /// 一个都不中就原地不动(速搜条转红);总要重画一次:条上的字与行上的高亮都变了。
    fn speed_seek(
        &mut self,
        from: Option<&Path>,
        seek: Seek,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.visible_rows(cx);
        let hits = speed_search::hits(
            rows.iter().map(|row| row.name.as_str()),
            self.speed.query_lower(),
        );
        let current = from.and_then(|from| rows.iter().position(|row| row.path == from));
        match speed_search::seek(&hits, current, seek) {
            Some(target) if Some(target) != current => self.focus_row_at(&rows, target, window, cx),
            _ => cx.notify(),
        }
    }

    /// 焦点在列表容器本身(点了空白处,还没落到哪一行)时的按键。行上的键冒泡上来的
    /// 不管 —— 那由 [`Self::on_row_key`] 处理过了。敲字从顶上开始速搜;↓ / Home 进第一行、
    /// ↑ / End 进最后一行,之后就是行上的那一套。
    fn on_list_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.list_focus.is_focused(window) || self.operation_context(cx).is_none() {
            return;
        }
        if self.on_speed_key(event, None, window, cx) {
            return;
        }
        if event.keystroke.modifiers.modified() {
            return;
        }
        let rows = self.visible_rows(cx);
        let Some(last) = rows.len().checked_sub(1) else {
            return;
        };
        let target = match event.keystroke.key.as_str() {
            "down" | "home" => 0,
            "up" | "end" => last,
            _ => return,
        };
        cx.stop_propagation();
        self.focus_row_at(&rows, target, window, cx);
    }

    /// 收起速搜(播沉回去的退场),连同没上屏的组字。没在速搜时什么都不做。
    fn close_speed_search(&mut self, cx: &mut Context<Self>) {
        let had_preedit = self.speed_preedit.take().is_some();
        if self.speed.clear() || had_preedit {
            self.speed_bar.set_open(false);
            cx.notify();
        }
    }

    /// 速搜条的开合跟着「有查询词或正在组字」走。
    fn sync_speed_bar(&mut self) {
        self.speed_bar
            .set_open(self.speed.is_active() || self.speed_preedit.is_some());
    }

    /// 眼下拿着焦点的行(焦点在列表容器本身或不在文件树上时为 `None`)。
    fn focused_row_path(&self, window: &Window) -> Option<PathBuf> {
        self.row_focus
            .iter()
            .find(|(_, focus)| focus.is_focused(window))
            .map(|(path, _)| path.clone())
    }

    /// 行上的 F2 / Delete:与右键菜单「重命名」「删除」同一个函数(含确认框与
    /// `spawn_tree_op`)。菜单里没有这一项的(见 [`row_key_action_available`]),键盘同样不触发;
    /// 断链的远程项目没有行,也走不到这里。
    fn run_row_key_action(
        &mut self,
        path: &Path,
        action: FileMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(context) = self.operation_context(cx) else {
            return;
        };
        let remote = match &context.backend {
            FileBackendIdentity::Local => false,
            FileBackendIdentity::Remote { .. } => true,
            FileBackendIdentity::BrokenRemote => return,
        };
        let Some(row) = self
            .visible_rows(cx)
            .into_iter()
            .find(|row| row.path == path)
        else {
            return;
        };
        if !row_key_action_available(row.is_dir, remote, action) {
            return;
        }
        let target = EntryTarget::of_row(&row, &context.root, remote);
        let connection = self.remote_conn(cx);
        let tree = cx.entity();
        match action {
            FileMenuAction::Rename => {
                rename_entry_prompt(tree, context, connection, target, window, cx);
            }
            FileMenuAction::Delete => {
                confirm_delete_entry(tree, context, connection, target, window, cx);
            }
            _ => {}
        }
    }

    /// 全局 F2 落到文件树时的分流(与 `ProjectList::rename_focused_row` 同一个做法):
    /// **有行拿着焦点就改那一行的名字**,返回 `true` 表示这次 F2 由文件树消费掉了(否则
    /// `main.rs` 接着去改终端页签)。行拿着焦点但重命名不可用时同样返回 `true` —— 焦点在
    /// 文件树里按 F2,不该落到眼前看不见的终端页签上。
    pub fn rename_focused_row(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // 同一时刻最多只有一个句柄是聚焦的,HashMap 的遍历序不影响结果
        let Some(path) = self
            .row_focus
            .iter()
            .find(|(_, focus)| focus.is_focused(window))
            .map(|(path, _)| path.clone())
        else {
            return false;
        };
        self.run_row_key_action(&path, FileMenuAction::Rename, window, cx);
        true
    }

    // ─── 当前文件:高亮与定位(见模块注释) ──────────────────────

    /// 订阅工作区:换了活动页签(或切项目 / 关页签)时,当前文件那一行的高亮要跟着变。
    /// `Workspace` 建完工作区调一次(文件树先建,建它时工作区还不存在)。
    pub fn observe_workbench(
        &mut self,
        area: &Entity<crate::workbench_area::WorkbenchArea>,
        cx: &mut Context<Self>,
    ) {
        self._workbench_sub = Some(cx.observe(area, |this: &mut Self, _, cx| {
            if this.current_active_file(cx) != this.active_file {
                cx.notify();
            }
        }));
        cx.notify();
    }

    /// 工作区眼下停着的文件页签的比较键(活动项目的;终端页 / diff 页签为 `None`)。
    fn current_active_file(&self, cx: &App) -> Option<String> {
        let store = self.store.read(cx);
        let project_id = store.active_project_id.as_deref()?;
        let remote = store.is_remote_project(project_id);
        crate::workbench_area::active_file_path(project_id, cx)
            .map(|path| tree_path_key(&path, remote))
    }

    /// 头部「定位当前文件」钮:取工作区此刻停着的文件页签,走与页签右键同一条定位。
    /// 路径在点击这一刻现取 —— 不用 render 时记下的比较键(那是归一化过的,不是原路径)。
    fn reveal_active_file(&mut self, cx: &mut Context<Self>) {
        let Some(project_id) = self.store.read(cx).active_project_id.clone() else {
            return;
        };
        let Some(path) = crate::workbench_area::active_file_path(&project_id, cx) else {
            return;
        };
        self.begin_reveal(&project_id, path, cx);
    }

    /// 开始一次定位。目标不在项目根内的当场就地提示;否则从根往下走,走不动的地方
    /// 等列目录回来再走(见 [`Self::advance_reveal`])。
    fn begin_reveal(&mut self, project_id: &str, path: PathBuf, cx: &mut Context<Self>) {
        self.reveal = None;
        self.pending_scroll = None;
        self.close_speed_search(cx);
        // 文件块折着时先自动展开，保证定位到的行或就地提示看得见
        if self.store.read(cx).file_tree_collapsed() {
            self.store
                .update(cx, |store, cx| store.set_file_tree_collapsed(false, cx));
        }
        let Some(root) = self.project_root(cx) else {
            return;
        };
        let remote = self.is_remote(cx);
        let target = tree_path_key(&path, remote);
        // 文件页签只开在活动项目上,树也只挂活动项目 —— 对不上只可能是这一拍里刚切走
        if self.current_project.as_deref() != Some(project_id) || self.remote_broken {
            self.show_notice(t("fileTree", "reveal.notFound"), cx);
            return;
        }
        if !key_is_under(&tree_path_key(&root, remote), &target) {
            self.show_notice(t("fileTree", "reveal.outsideRoot"), cx);
            return;
        }
        self.reveal = Some(RevealRequest {
            project_id: project_id.to_string(),
            target,
            generation: self.source_generation,
            relisted: HashSet::new(),
        });
        self.advance_reveal(cx);
    }

    /// 定位往下走:从根开始,每一层找通向目标的那一行([`reveal_step`]),是目录就展开它
    /// (落盘的展开态,与手点一样)再往里走;找到目标就排一次滚动 + 交焦点。
    ///
    /// 某一层还没列过就排一趟列目录、先停下,列完 [`Self::load_dir_with`] 的回调会再叫
    /// 回来。展开态只给**真画在树上的行**置位(压缩链置的是链尾那一行),不会往落盘的
    /// 展开表里塞看不见的中间段。
    ///
    /// 缓存可能是旧的:折叠着的目录不监听(见 [`Self::toggle_dir`]),刚建的文件 notify 也
    /// 可能还在路上。所以这里展开一个原本折着的目录时与手点一样重列一趟(顺带重挂监听),
    /// 某一层里找不到时先看它是不是正在重列、这次定位里重列过没有 —— 拿新结果再找一遍,
    /// 仍找不到才算真没有。每层最多重列一次([`RevealRequest::relisted`]),绕不成圈。
    fn advance_reveal(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.reveal.clone() else {
            return;
        };
        // 中途换了项目 / 连接:作废,不提示 —— 用户已经在看别处了
        if self.current_project.as_deref() != Some(request.project_id.as_str())
            || self.source_generation != request.generation
        {
            self.reveal = None;
            return;
        }
        let Some(root) = self.project_root(cx) else {
            self.reveal = None;
            return;
        };
        let remote = self.is_remote(cx);
        let mut dir = root.clone();
        loop {
            // 正被删 / 改名的子树不列也不挂(`suppressed_subtrees`),在这里等就等不到了
            if self.path_is_suppressed(&dir) {
                self.fail_reveal(cx);
                return;
            }
            let Some(entries) = self.entries.get(&dir) else {
                // 在列就等它;这次定位里已经列过一趟还没有内容(根目录列失败时不往
                // `entries` 里落空表,见 `load_dir_with`)就到此为止,免得再排、再失败、
                // 再叫回来绕成死循环
                if self.loading.contains(&dir) {
                    return;
                }
                if !self.mark_relisted(&dir) {
                    self.fail_reveal(cx);
                    return;
                }
                self.load_dir(root.clone(), dir, cx);
                return;
            };
            match reveal_step(entries, &request.target, remote) {
                RevealStep::Found(path) => {
                    self.reveal = None;
                    self.pending_scroll = Some(PendingScroll {
                        path,
                        focus: true,
                        recheck: true,
                    });
                    cx.notify();
                    return;
                }
                RevealStep::Descend(next) => {
                    let key = next.to_string_lossy().to_string();
                    if !self
                        .store
                        .read(cx)
                        .is_dir_expanded(&request.project_id, &key)
                    {
                        self.store.update(cx, |store, cx| {
                            store.set_dir_expanded(&request.project_id, &key, true, cx)
                        });
                        // 与 `toggle_dir` 展开时同一步:重列并重挂监听
                        self.mark_relisted(&next);
                        self.load_dir(root.clone(), next.clone(), cx);
                    }
                    dir = next;
                }
                RevealStep::Missing => {
                    if self.loading.contains(&dir) {
                        return;
                    }
                    if self.mark_relisted(&dir) {
                        self.load_dir(root.clone(), dir, cx);
                        return;
                    }
                    self.fail_reveal(cx);
                    return;
                }
            }
        }
    }

    /// 记下这次定位重列过 `dir`。返回 `true` = 头一回(该去重列),`false` = 已经重列过。
    fn mark_relisted(&mut self, dir: &Path) -> bool {
        self.reveal
            .as_mut()
            .is_some_and(|reveal| reveal.relisted.insert(dir.to_path_buf()))
    }

    fn fail_reveal(&mut self, cx: &mut Context<Self>) {
        self.reveal = None;
        self.show_notice(t("fileTree", "reveal.notFound"), cx);
    }

    /// 列表上方的一行就地提示,[`NOTICE_TTL`] 后自己收(不是 toast:定位是在树里发生的事,
    /// 提示就该出在树上;也不弹框打断)。
    fn show_notice(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notice = Some(text.into());
        // 换掉旧的计时(丢掉句柄即取消),新提示从头计
        self._notice_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_TTL).await;
            let _ = this.update(cx, |tree: &mut FileTree, cx| {
                tree.notice = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// 头部「全部折叠」:清掉当前项目的展开态(落盘,见 `AppStore::collapse_all_dirs`),
    /// 被折掉的目录与逐个折叠一样摘掉监听(压缩链上的照旧留着,理由见 [`Self::toggle_dir`])。
    /// 列过的内容缓存不清 —— 再展开时 `toggle_dir` 会重列并重挂监听。
    fn collapse_all(&mut self, cx: &mut Context<Self>) {
        let Some(project_id) = self.current_project.clone() else {
            return;
        };
        self.close_speed_search(cx);
        let root = self.project_root(cx);
        let collapsed = self
            .store
            .update(cx, |store, cx| store.collapse_all_dirs(&project_id, cx));
        self.pending_expand_anim.clear();
        for key in collapsed {
            let path = PathBuf::from(&key);
            self.chevrons
                .flip_open(key.clone(), false, crate::fold_motion::OPEN_TURNS);
            if self.entries.get(&path).is_some_and(|v| !v.is_empty()) {
                self.folds.flip_open(key, false);
            }
            if root.as_deref() == Some(path.as_path()) || self.chain_owner.contains_key(&path) {
                continue;
            }
            if self.watched.remove(&path) {
                self.watcher.unwatch(&path);
            }
        }
        self.reveal = None;
        self.pending_scroll = None;
        cx.notify();
    }

    fn toggle_dir(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(project_id) = self.current_project.clone() else {
            return;
        };
        let key = path.to_string_lossy().to_string();
        let expanded = self.store.read(cx).is_dir_expanded(&project_id, &key);
        let next_open = !expanded;
        self.chevrons
            .flip_open(key.clone(), next_open, crate::fold_motion::OPEN_TURNS);
        self.store.update(cx, |store, cx| {
            store.set_dir_expanded(&project_id, &key, next_open, cx)
        });
        if next_open {
            if let Some(cached) = self.entries.get(&path) {
                self.pending_expand_anim.remove(&path);
                if !cached.is_empty() {
                    self.folds.flip_open(key, true);
                }
            } else {
                // 首次点开冷目录：等 `load_dir` 回填后再起播，避免远程/慢盘在空内容上空跑动画
                self.pending_expand_anim.insert(path.clone());
            }
            if let Some(root) = self.project_root(cx) {
                self.load_dir(root, path.clone(), cx);
            }
        } else {
            self.pending_expand_anim.remove(&path);
            if self.entries.get(&path).is_some_and(|v| !v.is_empty()) {
                self.folds.flip_open(key, false);
            }
            if self.chain_owner.contains_key(&path) {
                // 压缩链上的目录**折叠了也要继续监听**:链的成立与否只看内容,
                // 不看展开状态(原版 `watchActive = expanded || chainPaths !== undefined`)
            } else {
                self.watched.remove(&path);
                self.watcher.unwatch(&path);
            }
        }
        cx.notify();
    }

    /// 单击文件行 = 开文件预览器(`FileTree.tsx:151-155` 的 `handleToggle`:
    /// `!entry.isDir → onViewFile(entry.path)`)。
    ///
    /// **原版没有「双击调外部编辑器」这条路** —— 文件行上只有预览一条,
    /// 外部编辑器在原版只出现在项目级(头部按钮)与右键「使用默认工具打开」。
    /// AA 批之前 GPUI 侧的双击调编辑器是预览器缺位时的临时替身,现在撤掉:
    /// 留着的话双击会先开预览器再拉起编辑器(gpui 的双击是两个 click 事件,
    /// click_count 依次为 1、2),两个窗口一起冒出来。
    ///
    /// 焦点:**单击**走 [`Self::open_file_quietly`],焦点留在树上;行上按 Enter / Space 与
    /// 双击的第二下走这里,焦点交给文件页(IDE 里同一套:单击看、双击 / 回车进去改)。
    fn open_file(&self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        crate::workbench_area::open_active_file(self.store.clone(), path, None, window, cx);
    }

    /// 单击文件行:开 / 切到文件页签,但不抢焦点(见 [`Self::open_file`])。
    fn open_file_quietly(&self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        crate::workbench_area::open_active_file_quietly(self.store.clone(), path, window, cx);
    }

    /// 展开某个目录并(重)列它。新建文件/文件夹之后要用:原版是
    /// `if (!expanded) handleToggle(); else loadChildren();`。
    fn ensure_expanded(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let Some(project_id) = self.current_project.clone() else {
            return;
        };
        // 项目根不是树里的一行,没有「展开」这回事 —— 真去置位的话
        // `expandedDirs` 里会多出一条根路径落进 config.json(装机版没有这一条)
        if self.project_root(cx).as_deref() != Some(dir.as_path()) {
            let key = dir.to_string_lossy().to_string();
            if !self.store.read(cx).is_dir_expanded(&project_id, &key) {
                self.store.update(cx, |store, cx| {
                    store.set_dir_expanded(&project_id, &key, true, cx)
                });
            }
        }
        self.reload_dir(dir, cx);
    }

    /// 重列一个目录(文件操作跑完之后)。
    ///
    /// 监听那一路(`FsWatcher`)也会来一次,这里多列一遍是为了**立刻**看到结果 ——
    /// notify 在 Windows 上有几十到几百毫秒的抖动窗口。`load_dir` 自带
    /// 「同一目录不重复排队」的闸门,两条路撞上也只列一次。
    fn reload_dir(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if let Some(root) = self.project_root(cx) {
            self.load_dir_with(root, dir, false, true, cx);
        }
        cx.notify();
    }

    /// 被监听 / 已列过的目录**自身**被建、删或改名了(结构变化落在它身上,见
    /// `FsChange::structural`):整棵子树的监听与缓存作废,父目录(压缩链则是产出
    /// 这条链的那次列目录)里指向它的那一行先摘掉。随后调用方照常重列父目录,按磁盘
    /// 实况把行补回来;它若仍是展开态,下一帧的展开态补列(`missing_expanded_dirs`)
    /// 会重新挂监听、重新列内容。
    ///
    /// 不作废会怎样(第四轮 E2E C12):展开着的目录被外部删掉,它在监听单例那边重挂
    /// 失败、落「失败」态且不会自愈,这边 `watched` 却还记着它、`entries` 还缓存着旧子项。
    /// 同名目录建回来后父目录重列让它以展开态重新出现 —— `entries` 有内容就不补列,
    /// `watched` 有记录就不重挂,旧子项一直挂着,新文件也再没有事件,只能折叠再展开。
    ///
    /// 只认「本来就在跟踪」的目录(挂着监听或列过内容);文件与没展开过的目录上的
    /// 建 / 删交给父目录重列就够了。项目根不在此列(它没有父目录那一行可摘,
    /// 被删了由根目录的加载失败态接手)。
    fn forget_reshaped_dir(&mut self, path: &Path, cx: &App) {
        if self.project_root(cx).as_deref() == Some(path) {
            return;
        }
        if !self.watched.contains(path) && !self.entries.contains_key(path) {
            return;
        }
        // 先摘行再脱挂:`detach_subtree` 会把这条路径的链登记一并清掉
        let owner = self
            .chain_owner
            .get(path)
            .cloned()
            .or_else(|| path.parent().map(Path::to_path_buf));
        if let Some(rows) = owner.and_then(|owner| self.entries.get_mut(&owner)) {
            rows.retain(|row| !row.path.starts_with(path));
        }
        self.detach_subtree(path);
    }

    /// 删除前解除目标子树 watcher 并清掉缓存，避免大目录逐文件事件洪泛；远程树虽
    /// 没 watcher，也共用缓存清理。失败后父目录重列会按展开状态逐层恢复。
    /// unwatch 当场摘掉事件路由（此后不再有事件进来），notify 句柄随即由监听单例的
    /// 注册线程放掉——它每轮先摘后挂、一轮只解析一个待决注册，排队再长也最多等
    /// 手上那一个。
    fn detach_subtree(&mut self, target: &Path) {
        let watched: Vec<PathBuf> = self
            .watched
            .iter()
            .filter(|path| path.starts_with(target))
            .cloned()
            .collect();
        for path in watched {
            self.watched.remove(&path);
            self.watcher.unwatch(&path);
        }
        self.entries.retain(|path, _| !path.starts_with(target));
        self.loading.retain(|path| !path.starts_with(target));
        self.dir_request_ids
            .retain(|path, _| !path.starts_with(target));
        self.pending_reload
            .retain(|path, _| !path.starts_with(target));
        self.chain_owner
            .retain(|path, owner| !path.starts_with(target) && !owner.starts_with(target));
        self.row_focus.retain(|path, _| !path.starts_with(target));
    }

    /// 把树按展开状态拍平成可渲染的行。
    ///
    /// ⚠️ 这里从 store 读的(展开态、一级子目录的技术栈)要与
    /// [`hash_visible_tree`] 走同一条路,改一边必须同步另一边。
    #[allow(clippy::too_many_arguments)]
    fn rows(
        &self,
        project_id: &str,
        root: &Path,
        dir: &Path,
        depth: usize,
        cx: &App,
        out: &mut Vec<Row>,
    ) {
        self.rows_with_closing(project_id, root, dir, depth, None, cx, out);
    }

    /// 同 [`Self::rows`],`closing_at` 给了时把那一刻还在「收起最后一程」的目录子树也拍进来
    /// (折叠动画要挂着它们收完)。
    #[allow(clippy::too_many_arguments)]
    fn rows_with_closing(
        &self,
        project_id: &str,
        root: &Path,
        dir: &Path,
        depth: usize,
        closing_at: Option<Instant>,
        cx: &App,
        out: &mut Vec<Row>,
    ) {
        let Some(entries) = self.entries.get(dir) else {
            return;
        };
        let store = self.store.read(cx);
        let root_str = root.to_string_lossy().to_string();
        for entry in entries {
            let key = entry.path.to_string_lossy().to_string();
            let expanded = entry.is_dir && store.is_dir_expanded(project_id, &key);
            let rel = row_rel(&key, &root_str);
            let git = self.git.label_for(&rel, entry.is_dir);
            out.push(Row {
                name: entry.name.clone(),
                path: entry.path.clone(),
                is_dir: entry.is_dir,
                ignored: entry.ignored,
                depth,
                expanded,
                rel,
                git,
                // 一级子目录被识别为子工程时领位换技术栈徽标(`FileTree.tsx:346-351`)。
                // 条件一字不差:目录、depth == 0、非远程、未被 gitignore
                kind: (entry.is_dir && depth == 0 && !entry.ignored)
                    .then(|| store.dir_kind(&key))
                    .flatten()
                    .flatten(),
            });
            let descend = expanded
                || closing_at
                    .is_some_and(|now| entry.is_dir && self.folds.is_closing_at(&key, now));
            if descend {
                self.rows_with_closing(
                    project_id,
                    root,
                    &entry.path,
                    depth + 1,
                    closing_at,
                    cx,
                    out,
                );
            }
        }
    }

    /// 把含收起最后一程在内的行切片**逐行全建**成元素：仅正在播折叠动画的目录子切片
    /// 包进 [`crate::height_reveal::HeightReveal`]，其余保持扁平。几何还不知道、没法
    /// 窗口化的那一帧才走这里(见 [`Self::render_rows_windowed`])。`probe` 挂在建出来的
    /// 第一行上。
    fn render_row_slice(
        &self,
        rows: &[Row],
        probe: &mut Option<RowProbe>,
        now: Instant,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < rows.len() {
            let row = &rows[i];
            out.push(self.render_row(row.clone(), probe.take(), cx));
            if row.is_dir {
                let key = row.path.to_string_lossy();
                if let Some(fold) = self.folds.get_at(key.as_ref(), now) {
                    let depth = row.depth;
                    let mut j = i + 1;
                    while j < rows.len() && rows[j].depth > depth {
                        j += 1;
                    }
                    if j > i + 1 {
                        let children =
                            self.render_row_slice(&rows[i + 1..j], probe, now, window, cx);
                        let col = div().flex().flex_col().children(children);
                        out.push(fold.render_at(col, window, now));
                    }
                    i = j;
                    continue;
                }
            }
            i += 1;
        }
        out
    }

    // ─── 窗口化铺行(见 `mt_app_core::row_window`) ─────────────────

    /// 窗口化铺行要的几何(都是上一帧量到的):行高、滚过去的距离、视口高。任一项还不知道
    /// 就是 `None` —— 这一帧逐行全建(首帧、列表还没排过版、中栏刚打开)。
    fn row_geometry(&self) -> Option<RowGeometry> {
        let row_height = self.row_height.get();
        let viewport = f32::from(self.list_scroll.bounds().size.height);
        (row_height > 0.0 && viewport > 0.0).then(|| RowGeometry {
            row_height,
            scroll_top: -f32::from(self.list_scroll.offset().y),
            viewport,
        })
    }

    /// 把**静止**列表(没有在飞的折叠动画:调用方先清掉)的第 `ix` 行滚进可视区,滚动量取
    /// 最少的那一边。窗口化之后列表子元素不再与行号一一对应(屏外是空白段),所以不走
    /// `scroll_to_item`,按「行顶 = 行号 × 行高」直接改偏移;几何还不知道的那一帧是逐行
    /// 全建的,照旧交给 `scroll_to_item`。
    fn scroll_row_into_view(&self, ix: usize) {
        let Some(geometry) = self.row_geometry() else {
            self.list_scroll.scroll_to_item(ix);
            return;
        };
        if let Some(top) = row_window::reveal_scroll_top(
            ix,
            geometry.row_height,
            geometry.scroll_top,
            geometry.viewport,
        ) {
            let offset = self.list_scroll.offset();
            self.list_scroll.set_offset(gpui::point(offset.x, px(-top)));
        }
    }

    /// 窗口化铺行:只给可视区(上下各多带一段)里的行建元素,屏外连续的行折成一段等高空白,
    /// 整块在屏外的折叠窗同样只占一段空白。总高与逐行全建时一致,滚动范围、各行位置都不变。
    ///
    /// 不窗口化时任何一帧都要把**全部**行重建、排版、绘制一遍:展开态落盘、越积越多,
    /// 几百上千行的树在折叠动画的每一帧、悬停换行、点行聚焦时都按总行数付钱。
    fn render_rows_windowed(
        &self,
        rows: &[Row],
        geometry: RowGeometry,
        now: Instant,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let depths: Vec<usize> = rows.iter().map(|row| row.depth).collect();
        let mut folds = TreeFolds {
            rows,
            folds: &self.folds,
            now,
        };
        let layout = RowLayout::measure(&depths, geometry.row_height, &mut folds);
        // gpui 会在 prepaint 里把越界的偏移钳回来(内容变矮:收起、删行):按钳过的位置铺,
        // 免得这一帧铺的区间落在内容外面、整屏空白
        let max_top = (layout.height() + LIST_TAIL_MIN_HEIGHT - geometry.viewport).max(0.0);
        let scroll_top = geometry.scroll_top.clamp(0.0, max_top);
        let overscan = (geometry.viewport * 0.5).max(MIN_OVERSCAN);
        let top = scroll_top - overscan;
        let bottom = scroll_top + geometry.viewport + overscan;
        // 拿着焦点的行在屏外也照建:不建的话焦点路径断掉,列表会收到一次失焦(速搜随之收起)
        let keep = self
            .focused_row
            .as_ref()
            .and_then(|path| rows.iter().position(|row| &row.path == path));
        let slots = layout.slots(top, bottom, keep);
        let mut probe = Some(RowProbe::new(self, Some((top, bottom, layout.height()))));
        self.render_slots(rows, &slots, &mut probe, now, window, cx)
    }

    fn render_slots(
        &self,
        rows: &[Row],
        slots: &[Slot],
        probe: &mut Option<RowProbe>,
        now: Instant,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut out = Vec::with_capacity(slots.len());
        for slot in slots {
            match slot {
                // 空白段不许被 flex 压扁(没有内容,min-content 是 0)
                Slot::Gap(height) => out.push(div().flex_none().h(px(*height)).into_any_element()),
                Slot::Row(ix) => out.push(self.render_row(rows[*ix].clone(), probe.take(), cx)),
                Slot::Fold {
                    header,
                    clip,
                    slots,
                } => {
                    let key = rows[*header].path.to_string_lossy();
                    match self.folds.get_at(key.as_ref(), now) {
                        Some(fold) => {
                            let children = self.render_slots(rows, slots, probe, now, window, cx);
                            let col = div().flex().flex_col().children(children);
                            out.push(fold.render_at(col, window, now));
                        }
                        // 量高时还在、这会儿查不到:同一个时刻不会发生,真碰上也按窗高留白
                        None => out.push(div().flex_none().h(px(*clip)).into_any_element()),
                    }
                }
            }
        }
        out
    }
}

/// 窗口化铺行要的几何,见 [`FileTree::row_geometry`]。
#[derive(Clone, Copy, Debug)]
struct RowGeometry {
    row_height: f32,
    /// 内容滚过去的距离(≥ 0,gpui 偏移的相反数)。
    scroll_top: f32,
    viewport: f32,
}

/// 列表末尾那块空白落点(拖拽移到项目根、空白处右键)的最小高度。
const LIST_TAIL_MIN_HEIGHT: f32 = 24.0;

/// 窗口化铺行时可视区上下各多铺的最少高度(px;另取视口高的一半,取大者)。挡住「视口这一帧
/// 变大 / 偏移被钳回来、而铺行用的还是上一帧几何」那一下露白。
const MIN_OVERSCAN: f32 = 160.0;

/// [`row_window::Folds`] 的文件树实现:哪些目录行带着在飞的折叠动画、窗高多少。
struct TreeFolds<'a> {
    rows: &'a [Row],
    folds: &'a crate::height_reveal::FoldReveals,
    now: Instant,
}

impl TreeFolds<'_> {
    fn fold(&self, ix: usize) -> Option<&crate::height_reveal::HeightReveal> {
        let row = &self.rows[ix];
        if !row.is_dir {
            return None;
        }
        self.folds
            .get_at(row.path.to_string_lossy().as_ref(), self.now)
    }
}

impl row_window::Folds for TreeFolds<'_> {
    fn is_folding(&self, ix: usize) -> bool {
        self.fold(ix).is_some()
    }

    fn clip(&mut self, ix: usize, natural: f32) -> f32 {
        match self.fold(ix) {
            Some(fold) => {
                // 子树自然高按行数算得出来;整块在屏外时不建元素,动画自己的探针量不到
                fold.set_natural_height(natural);
                fold.shown_height_at(natural, self.now)
            }
            None => natural,
        }
    }
}

/// 挂在建出来的第一行上的探针(prepaint 时跑,那时滚动句柄里已是这一帧的视口与偏移):
/// 量行高;核对这一帧按上一帧几何铺的区间盖没盖住真实可视区(视口变大、偏移被 gpui
/// 钳回来时可能盖不住)。行高变了或没盖住就再要一帧,按新几何重铺。
struct RowProbe {
    row_height: Rc<Cell<f32>>,
    scroll: ScrollHandle,
    /// 这一帧真建了元素的区间 `[top, bottom)` 与行的总高(内容坐标);`None` = 逐行全建。
    band: Option<(f32, f32, f32)>,
}

impl RowProbe {
    fn new(tree: &FileTree, band: Option<(f32, f32, f32)>) -> Self {
        Self {
            row_height: tree.row_height.clone(),
            scroll: tree.list_scroll.clone(),
            band,
        }
    }

    fn into_element(self) -> impl IntoElement {
        let Self {
            row_height,
            scroll,
            band,
        } = self;
        gpui::canvas(
            move |bounds, window, _cx| {
                let measured = f32::from(bounds.size.height);
                let mut stale = (row_height.get() - measured).abs() > 0.01;
                if stale {
                    row_height.set(measured);
                }
                if let Some((top, bottom, rows_height)) = band {
                    let view_top = -f32::from(scroll.offset().y);
                    let view_bottom =
                        (view_top + f32::from(scroll.bounds().size.height)).min(rows_height);
                    stale |= view_top < top - 0.5 || view_bottom > bottom + 0.5;
                }
                if stale {
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

fn same_file_source(left: &FileOperationContext, right: &FileOperationContext) -> bool {
    left.project_id == right.project_id && left.root == right.root && left.backend == right.backend
}

/// 「展开着、却一份内容都没列过」的目录 —— 要补列的那些。
///
/// 展开状态存在 [`AppStore`] 里并**落盘**(`ProjectConfig::expanded_dirs`),
/// 而 [`FileTree::entries`] 是纯内存缓存,[`FileTree::sync_project`] 换项目时整表清掉、
/// 只重列根目录(面板重建、冷启动同理)。两者一留一清,回到该项目时目录行还是
/// 展开态(`▾`),但 [`FileTree::rows`] 在 `entries` 里查不到内容 → 那一层一行不画,
/// 就成了「展开着,里头空的」。补列把两边接回去。
///
/// 只顺着**祖先全已列出**的那条链往下走:陈旧的深层展开记录(祖先早折叠了的)
/// 翻不到,不会白列一趟 —— 远程项目一次列目录是一趟 SFTP 往返,这笔不是小钱。
/// 一轮只补一层,列回来 notify 触发下一帧再补下一层,逐层收敛。
fn missing_expanded_dirs(
    entries: &HashMap<PathBuf, Vec<FileEntry>>,
    dir: &Path,
    is_expanded: &dyn Fn(&Path) -> bool,
    out: &mut Vec<PathBuf>,
) {
    let Some(rows) = entries.get(dir) else {
        return;
    };
    for entry in rows {
        if !entry.is_dir || !is_expanded(&entry.path) {
            continue;
        }
        if entries.contains_key(&entry.path) {
            missing_expanded_dirs(entries, &entry.path, is_expanded, out);
        } else {
            out.push(entry.path.clone());
        }
    }
}

/// 重列 `dir` 前后对账:上一趟列出来、这一趟不再是目录的**直接子目录**(被删、改名,
/// 或换成了同名文件)。它们名下的监听与缓存要作废(见 [`FileTree::load_dir_with`])。
///
/// 按 `dir` 的直接子项比,不按行路径比:压缩链的行路径是链尾(`src/main/java`),链变长
/// 变短时行路径会变,而直接子项(链头 `src`)没变 —— 按行路径比会把仍在的链误判成
/// 消失。旧行的链头从行路径往上找(父目录正是 `dir` 的那一级),新行的链头就是链的第一段。
fn vanished_child_dirs(
    dir: &Path,
    old: &[FileEntry],
    fresh: &[(FileEntry, Vec<PathBuf>)],
) -> Vec<PathBuf> {
    let alive: HashSet<&Path> = fresh
        .iter()
        .filter(|(entry, _)| entry.is_dir)
        .map(|(entry, chain)| chain.first().unwrap_or(&entry.path).as_path())
        .collect();
    let mut out: Vec<PathBuf> = Vec::new();
    for entry in old.iter().filter(|entry| entry.is_dir) {
        let head = entry
            .path
            .ancestors()
            .find(|ancestor| ancestor.parent() == Some(dir))
            .unwrap_or(&entry.path);
        if !alive.contains(head) && !out.iter().any(|seen| seen == head) {
            out.push(head.to_path_buf());
        }
    }
    out
}

// ─── 当前文件的路径比较(见模块注释「当前文件:高亮与定位」) ───

/// 树上的行与文件页签的路径拿来比的键。本地按平台语义:Windows 上不分大小写、`\` 与 `/`
/// 等价(与文件页签去重 `normalize_local_document_path` 同一口径 —— 搜索拼出来的
/// `D:\proj\src/a.rs` 与树上的 `D:\proj\src\a.rs` 是同一个文件);远程是 POSIX 原文
/// (文件名里的 `\` 是合法字符,大小写也有意义)。两边都去掉尾随分隔符。
fn tree_path_key(path: &Path, remote: bool) -> String {
    let text = path.to_string_lossy();
    if !remote && cfg!(windows) {
        mt_core::path_key::windows_eq_key(&text)
    } else {
        mt_core::path_key::posix_trim_trailing(&text).to_string()
    }
}

/// `key` 在 `ancestor` 之下(严格的后代,不含自身)。两个都是 [`tree_path_key`] 的键,
/// 分隔符一律是 `/`;按整段比,`/a/bc` 不算 `/a/b` 的后代。
fn key_is_under(ancestor: &str, key: &str) -> bool {
    match key.strip_prefix(ancestor) {
        Some(rest) if ancestor.ends_with('/') => !rest.is_empty(),
        Some(rest) => rest.len() > 1 && rest.starts_with('/'),
        None => false,
    }
}

/// 定位在某一层目录里的走法(见 [`FileTree::advance_reveal`])。
#[derive(Debug, PartialEq, Eq)]
enum RevealStep {
    /// 这一层里就是它。
    Found(PathBuf),
    /// 往这一行里钻(目录;压缩链则是链尾那个真实目录,链上的中间段不算行)。
    Descend(PathBuf),
    /// 这一层里没有通向它的行:在不显示的目录里(`ALWAYS_IGNORE`)、已被移走……
    Missing,
}

/// 在一层的条目里找通向 `target`(比较键)的那一行。
fn reveal_step(entries: &[FileEntry], target: &str, remote: bool) -> RevealStep {
    for entry in entries {
        let key = tree_path_key(&entry.path, remote);
        if key == target {
            return RevealStep::Found(entry.path.clone());
        }
        if entry.is_dir && key_is_under(&key, target) {
            return RevealStep::Descend(entry.path.clone());
        }
    }
    RevealStep::Missing
}

#[derive(Clone)]
struct Row {
    name: String,
    path: PathBuf,
    is_dir: bool,
    ignored: bool,
    depth: usize,
    expanded: bool,
    /// 相对项目根、`/` 分隔的路径(git 状态表的键,「查看变更」也拿它当参数)。
    rel: String,
    /// git 状态字母 + **是不是汇总来的**(汇总的那枚画淡一档)。
    git: Option<(String, bool)>,
    /// 一级子目录的技术栈徽标(`None` = 用普通文件夹图标)。
    kind: Option<ProjectKind>,
}

// ─── 单链目录压缩(`FileTree.tsx:50-86` 的 `compactDirChains`) ──

/// 链深上限。每深一层多一次**串行** `list_directory`(后端还要跑 gitignore 匹配),
/// 8 层足够覆盖 Java 式深包名(`src/main/java/com/foo/bar`)。
const MAX_CHAIN: usize = 8;

/// IDE 的 "compact middle packages":目录**一路只有唯一子目录、没有文件**时,
/// 折成一行 `main/java/com/…`。
///
/// `list` 是「列一个目录」的闭包(真跑时是阻塞的 `list_directory`,单测里喂假表),
/// 返回值与入参一一对应:`(展示用的条目, 链上每一段的路径)`。
/// **没压缩的条目 `chain` 长度为 1**,调用方据此判断要不要登记链。
///
/// 三条规则照抄原版:非目录 / 被 gitignore 的条目不参与;继续的条件是
/// 「唯一子项且它是未被忽略的目录」;拼名字用 `/` 而**不是**平台分隔符。
fn compact_dir_chains(
    entries: Vec<FileEntry>,
    mut list: impl FnMut(&Path) -> Vec<FileEntry>,
) -> Vec<(FileEntry, Vec<PathBuf>)> {
    entries
        .into_iter()
        .map(|mut entry| {
            if !entry.is_dir || entry.ignored {
                let chain = vec![entry.path.clone()];
                return (entry, chain);
            }
            let mut chain = vec![entry.path.clone()];
            let mut name = entry.name.clone();
            while chain.len() < MAX_CHAIN {
                let kids = list(chain.last().expect("链至少有一段"));
                let [only] = kids.as_slice() else {
                    break;
                };
                if !only.is_dir || only.ignored {
                    break;
                }
                name.push('/');
                name.push_str(&only.name);
                chain.push(only.path.clone());
            }
            if chain.len() > 1 {
                entry.name = name;
                // 展示的是链尾那个**真实**目录:展开它列的就是链尾的子项
                entry.path = chain.last().cloned().expect("链至少有一段");
            }
            (entry, chain)
        })
        .collect()
}

// ─── git 状态着色(`FileTree.tsx:359-400`) ───────────────────

/// 状态字母 → 颜色。认不出的字母退 `--text-muted`(原版的 `?? text-muted`)。
fn git_color(label: &str) -> Hsla {
    match label {
        "M" => ui::color_warning(),
        "A" | "?" => ui::color_success(),
        "D" | "C" => ui::color_error(),
        "R" => ui::color_info(),
        _ => ui::text_muted(),
    }
}

/// 目录汇总的优先级(原版 `PRIORITY`,数越大越优先)。0 = 不参与汇总。
fn git_priority(label: &str) -> u8 {
    match label {
        "C" => 6,
        "D" => 5,
        "M" => 4,
        "A" => 3,
        "R" => 2,
        "?" => 1,
        _ => 0,
    }
}

/// 行的相对路径:git 状态表的键口径(`/` 分隔、相对项目根),
/// 与 `getRelativePath().replace(/\\/g,'/')` 同构。「查看变更」也拿它当参数。
fn row_rel(key: &str, root: &str) -> String {
    fs_ops::relative_path(key, root).replace('\\', "/")
}

/// 后端给的状态列表 → 状态表。键统一成 `/` 分隔(后端已经换过一道,这里再兜一次,
/// 与 [`row_rel`] 同一口径)。
fn git_status_table(files: Vec<mt_project::git::GitFileStatus>) -> HashMap<String, String> {
    files
        .into_iter()
        .map(|f| (f.path.replace('\\', "/"), f.status_label))
        .collect()
}

/// git 状态表 + 目录汇总表。汇总表是状态表的派生物,**只能一起换**
/// (构造只有 [`GitLabels::new`] 一条路),render 时逐行只查表。
#[derive(Default, PartialEq)]
struct GitLabels {
    /// 相对项目根的 `/` 分隔路径 → 状态字母(M/A/D/R/?/C)。
    files: HashMap<String, String>,
    /// 目录(同一口径)→ 子树里优先级最高的状态字母。子树里没有可汇总条目的
    /// 目录不在表里。见 [`rollup_dirs`]。
    dirs: HashMap<String, String>,
}

impl GitLabels {
    fn new(files: HashMap<String, String>) -> Self {
        let dirs = rollup_dirs(&files);
        Self { files, dirs }
    }

    fn clear(&mut self) {
        self.files.clear();
        self.dirs.clear();
    }

    /// 一行的状态徽标:`(字母, 是不是汇总来的)`。`rel` 见 [`row_rel`]。
    ///
    /// 目录自身有状态时用自身的,没有才汇总子树(原版就是这个 if/else 的顺序);
    /// 文件没有状态就是没有。
    fn label_for(&self, rel: &str, is_dir: bool) -> Option<(String, bool)> {
        match self.files.get(rel) {
            Some(label) => Some((label.clone(), false)),
            None if is_dir => self.dir_rollup(rel).map(|l| (l.to_string(), true)),
            None => None,
        }
    }

    /// 目录行的汇总字母。口径与原版「扫状态表里所有以 `rel/` 开头的条目,取优先级
    /// 最高的那个」逐条等价:汇总表的键是每条路径里**每个 `/` 之前的那一截**,
    /// 「以 `键/` 开头」的条目恰好全登记在这个键下。`rel` 自带结尾 `/` 时原版不再补
    /// 一个,这里相应去掉一个再查。
    ///
    /// `rel` 传空串(理论上的项目根)时前缀是 `"/"`,与原版一样谁也匹配不上 ——
    /// 根不是树里的一行,不会真的走到这一支。
    fn dir_rollup(&self, rel: &str) -> Option<&str> {
        self.dirs
            .get(rel.strip_suffix('/').unwrap_or(rel))
            .map(String::as_str)
    }
}

/// 预算「目录 → 汇总字母」:每条变更路径向上逐级登记到各祖先目录,同一目录取
/// 优先级最高的那个([`git_priority`];0 = 不参与)。复杂度约为「变更数 × 深度」,
/// 只在 git 状态加载完成时跑一次 —— 此前是 render 时**每个目录行**都线性扫一遍
/// 整张状态表(目录数 × 变更数)。
///
/// 从最深的祖先往上走,碰到已经不低于本条的祖先就停:每条路径都登记到它的全部
/// 祖先,所以表里任何目录的字母都不低于它子目录的,再往上只会更高。
/// 优先级与字母一一对应,「同优先级」就是同一个字母,停下不会换掉结果。
fn rollup_dirs(files: &HashMap<String, String>) -> HashMap<String, String> {
    let mut dirs: HashMap<String, String> = HashMap::new();
    for (path, label) in files {
        let priority = git_priority(label);
        if priority == 0 {
            continue;
        }
        for (slash, _) in path.rmatch_indices('/') {
            let dir = &path[..slash];
            match dirs.get_mut(dir) {
                Some(best) if git_priority(best) >= priority => break,
                Some(best) => best.clone_from(label),
                None => {
                    dirs.insert(dir.to_string(), label.clone());
                }
            }
        }
    }
    dirs
}

// ─── store → 重画的闸 ─────────────────────────────────────────

/// 文件树 render 从 [`AppStore`] 读到的**全部**数据的指纹。store notify 时只有它
/// 变了才重画(见模块注释「store 变化 → 重画的闸」)。
///
/// 依赖清单(逐条对应 render / `rows` / `render_row` / `render_editor_picker` 的读取点,
/// 漏一条那一项就不会跟着刷):
///
/// 1. `active_project_id` 与活动项目的 id / 名字(头部「文件 · 项目名」)/
///    根路径 / `ssh_connection_id`(本地 or 远程:搜索钮、编辑器钮、上传钮、
///    拖放落点的父目录切法)/ 连接指纹(`None` = 本地或断链;头部动作的可用性与
///    行上的操作上下文都认它);
/// 2. `config.editors` 的名字与 `config.default_editor`(头部编辑器分裂按钮);
/// 3. 可见树上每个目录的展开态(拍平成行 + 展开着却没列过的补列);
/// 4. 一级子目录的技术栈缓存 `dir_kind`(徽标换图标);
/// 5. 界面字号 / 字族、主题(`theme` + `custom_theme_id`)、界面语言。这几样经
///    进程级快照(`ui::font_px`、`ui::*` 取色、`t()`)进 render,改的时候另有
///    `refresh_windows` / `Theme::change` 让所有 cached 视图失效;这里再记一笔,
///    那条路哪天漏了也不至于不刷。
///
/// 不在里面的:终端 / pane / AI 状态 / 布局尺寸 / 其它项目的一切 —— render 不读。
/// FileTree 自己的状态(`entries`、git 状态、拖放高亮、剪贴板……)变化时它自己 notify。
///
/// 只做哈希,不克隆、不序列化配置;展开态只走可见的那几层(与 `rows` 同一条路)。
struct StoreSignatureInput<'a> {
    active_project_id: Option<&'a str>,
    project: Option<&'a ProjectConfig>,
    connection_fingerprint: Option<u64>,
    config: &'a AppConfig,
    file_tree_collapsed: bool,
}

fn store_render_signature(
    input: StoreSignatureInput<'_>,
    entries: &HashMap<PathBuf, Vec<FileEntry>>,
    is_expanded: &dyn Fn(&str) -> bool,
    dir_kind: &dyn Fn(&str) -> Option<Option<ProjectKind>>,
) -> u64 {
    let mut h = DefaultHasher::new();
    // ①
    input.active_project_id.hash(&mut h);
    input.file_tree_collapsed.hash(&mut h);
    match input.project {
        Some(p) => {
            true.hash(&mut h);
            p.id.hash(&mut h);
            p.name.hash(&mut h);
            p.path.hash(&mut h);
            p.ssh_connection_id.hash(&mut h);
            input.connection_fingerprint.hash(&mut h);
        }
        None => false.hash(&mut h),
    }
    // ②
    input.config.editors.len().hash(&mut h);
    for editor in &input.config.editors {
        editor.name.hash(&mut h);
    }
    input.config.default_editor.hash(&mut h);
    // ⑤
    input.config.ui_font_size.to_bits().hash(&mut h);
    input.config.ui_font_family.hash(&mut h);
    input.config.theme.hash(&mut h);
    input.config.custom_theme_id.hash(&mut h);
    input.config.locale.hash(&mut h);
    // ③④
    if let Some(p) = input.project {
        hash_visible_tree(
            entries,
            Path::new(&p.path),
            0,
            is_expanded,
            dir_kind,
            &mut h,
        );
    }
    h.finish()
}

/// 顺着可见树(与 [`FileTree::rows`] 同一条路:只进展开着的目录)把每个目录的
/// 展开态、一级子目录的技术栈缓存喂进哈希。文件行不读 store,跳过。
fn hash_visible_tree(
    entries: &HashMap<PathBuf, Vec<FileEntry>>,
    dir: &Path,
    depth: usize,
    is_expanded: &dyn Fn(&str) -> bool,
    dir_kind: &dyn Fn(&str) -> Option<Option<ProjectKind>>,
    h: &mut DefaultHasher,
) {
    let Some(rows) = entries.get(dir) else {
        return;
    };
    for entry in rows.iter().filter(|e| e.is_dir) {
        let key = entry.path.to_string_lossy();
        let expanded = is_expanded(&key);
        expanded.hash(h);
        // 与 `rows` 的 `kind` 同一条件、同一展平:「还没探」与「探过但识别不出」
        // 画出来都是普通文件夹,不算变化
        if depth == 0 && !entry.ignored {
            dir_kind(&key).flatten().hash(h);
        }
        if expanded {
            hash_visible_tree(entries, &entry.path, depth + 1, is_expanded, dir_kind, h);
        }
    }
}

/// 头部 26×26 图标钮共用的外观(`FileTree.tsx:734`)。
fn header_button(id: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .w(px(26.0))
        .h(px(26.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.0))
        .text_color(ui::text_muted())
        .cursor_pointer()
        .hover(|el| el.text_color(ui::text_primary()).bg(ui::border_subtle()))
        .wave_rounded(px(3.0))
}

/// 放大镜。原版是 `viewBox="0 0 16 16"` 的 `circle(7,7,r=4.2)` + `M10.2 10.2L14 14`
/// (`FileTree.tsx:736-739`),这里按 VectorIcon 的单位方框除以 16;
/// 线宽同样是比例:`1.4 / 16 = 0.0875`。
const SEARCH_SHAPES: &[Shape] = &[
    Shape::line(
        Ink::Current,
        0.0875,
        Geom::Circle {
            c: (0.4375, 0.4375),
            r: 0.2625,
        },
    ),
    Shape::line(
        Ink::Current,
        0.0875,
        Geom::Polyline(&[(0.6375, 0.6375), (0.875, 0.875)]),
    ),
];

/// 刷新:`M13.5 8a5.5 5.5 0 1 1-1.7-3.97`(圆心 (8,8) 半径 5.5,从 3 点钟顺时针
/// 扫到 -46.2°,即 313.8°)+ 右上角那个箭头钩 `M13.6 2.6v3.2h-3.2`。
const REFRESH_SHAPES: &[Shape] = &[
    Shape::line(
        Ink::Current,
        0.0875,
        Geom::Arc {
            c: (0.5, 0.5),
            r: 0.34375,
            from: 0.0,
            sweep: 313.8,
        },
    ),
    Shape::line(
        Ink::Current,
        0.0875,
        Geom::Polyline(&[(0.85, 0.1625), (0.85, 0.3625), (0.65, 0.3625)]),
    ),
];

/// 全部折叠:前后两个方框叠着(后面那个只露出右上一角),前框里一道减号 —— VS Code
/// 资源管理器「折叠文件夹」那枚的同一个意象。按 16 格画、除以 16 归一,线宽与放大镜一致。
const COLLAPSE_ALL_SHAPES: &[Shape] = &[
    Shape::line(
        Ink::Current,
        0.0875,
        Geom::Rect {
            x: 0.09375,
            y: 0.28125,
            w: 0.625,
            h: 0.625,
            round: 0.0625,
        },
    ),
    Shape::line(
        Ink::Current,
        0.0875,
        Geom::Polyline(&[
            (0.28125, 0.28125),
            (0.28125, 0.09375),
            (0.90625, 0.09375),
            (0.90625, 0.71875),
            (0.71875, 0.71875),
        ]),
    ),
    Shape::line(
        Ink::Current,
        0.0875,
        Geom::Polyline(&[(0.25, 0.59375), (0.5625, 0.59375)]),
    ),
];

/// 定位当前文件:准星 —— 圆环 + 四向短刻度 + 实心圆心(JetBrains「Select Opened File」
/// 那枚的同一个意象)。按 16 格画:圆心 (8,8) 半径 4.5,刻度从 1.5 伸到圆环上,
/// 圆心点半径 1.3;线宽与放大镜一致。
const LOCATE_SHAPES: &[Shape] = &[
    Shape::line(
        Ink::Current,
        0.0875,
        Geom::Circle {
            c: (0.5, 0.5),
            r: 0.28125,
        },
    ),
    Shape::line(
        Ink::Current,
        0.0875,
        Geom::Polyline(&[(0.5, 0.09375), (0.5, 0.21875)]),
    ),
    Shape::line(
        Ink::Current,
        0.0875,
        Geom::Polyline(&[(0.5, 0.78125), (0.5, 0.90625)]),
    ),
    Shape::line(
        Ink::Current,
        0.0875,
        Geom::Polyline(&[(0.09375, 0.5), (0.21875, 0.5)]),
    ),
    Shape::line(
        Ink::Current,
        0.0875,
        Geom::Polyline(&[(0.78125, 0.5), (0.90625, 0.5)]),
    ),
    Shape::fill(
        Ink::Current,
        Geom::Circle {
            c: (0.5, 0.5),
            r: 0.08125,
        },
    ),
];

/// 编辑器选择器的下拉箭头(原版 8×8 的 `M1.5 3L4 5.5L6.5 3`)。
const CARET_SHAPES: &[Shape] = &[Shape::line(
    Ink::Current,
    0.15,
    Geom::Polyline(&[(0.1875, 0.375), (0.5, 0.6875), (0.8125, 0.375)]),
)];

impl Render for FileTree {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 记下这一帧看到的 store(下面各处的读取点都在这份指纹里,见 store_render_signature)
        self.rendered_store_signature = self.store_signature(cx);
        self.chevrons.drive(window);
        // 工作区的当前文件同理:画的是哪一份就记哪一份,工作区通知时拿现值来比
        self.active_file = self.current_active_file(cx);
        if !cx.has_active_drag() {
            self.drop_target = None;
        }
        // 焦点离开文件树(行列表容器及其所有行)即收起速搜;进出都重画一次(焦点行的描边
        // 要跟着亮灭)。订阅要 `Window`,首帧补上
        if self._list_focus_subs.is_empty() {
            self._list_focus_subs = vec![
                cx.on_focus_out(
                    &self.list_focus,
                    window,
                    |this: &mut Self, _event, _window, cx| {
                        this.close_speed_search(cx);
                        cx.notify();
                    },
                ),
                cx.on_focus_in(&self.list_focus, window, |_this: &mut Self, _window, cx| {
                    cx.notify();
                }),
            ];
        }
        let project_name = self.store.read(cx).active_project().map(|p| p.name.clone());
        let editors: Vec<String> = self
            .store
            .read(cx)
            .config()
            .editors
            .iter()
            .map(|e| e.name.clone())
            .collect();
        let default_editor = self
            .store
            .read(cx)
            .config()
            .default_editor
            .clone()
            .filter(|name| editors.iter().any(|e| e == name))
            .or_else(|| editors.first().cloned());

        let collapsed = self.store.read(cx).file_tree_collapsed();
        if let Some(was) = self.last_panel_collapsed
            && was != collapsed
        {
            self.header_chevron
                .flip_open("panel", !collapsed, crate::fold_motion::OPEN_TURNS);
        }
        self.last_panel_collapsed = Some(collapsed);
        self.header_chevron.drive(window);
        let hide_body = collapsed && !self.keep_body_for_collapse;

        let is_remote = self.is_remote(cx);
        let title_text = match &project_name {
            Some(name) => tr!("panels", "filesOf", project = name.clone()),
            None => t("panels", "files").to_string(),
        };
        let header_chevron_turns =
            self.header_chevron
                .value_open("panel", !collapsed, crate::fold_motion::OPEN_TURNS);
        // 标题区单独作为可点控件（带折叠箭头与项目名）：点击折叠 / 展开整个文件块；
        // 右侧工具按钮是它的兄弟节点，点按钮不会误触折叠。
        let title_toggle = div()
            .id("file-tree-title-toggle")
            .debug_selector(|| "file-tree-title-toggle".into())
            .flex_1()
            .min_w(px(60.0))
            .h(px(26.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .px(px(4.0))
            .rounded(px(3.0))
            .cursor_pointer()
            .text_size(ui::font_px(11.0))
            .text_color(ui::text_muted())
            .hover(|el| el.text_color(ui::text_primary()).bg(ui::border_subtle()))
            .wave_rounded(px(3.0))
            .tip(if collapsed {
                t("fileTree", "header.expandPanel")
            } else {
                t("fileTree", "header.collapsePanel")
            })
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.toggle_panel_collapsed(cx);
            }))
            .child(
                div()
                    .flex_none()
                    .w(px(10.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(ui::font_px(9.75))
                    .child(crate::fold_motion::fold_glyph(header_chevron_turns)),
            )
            .child(div().flex_1().min_w(px(0.0)).truncate().child(title_text));

        let mut header = div()
            .id("file-tree-header")
            .debug_selector(|| "file-tree-header".into())
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .flex_none()
            .h(px(HEADER_HEIGHT))
            // 180px 窄栏可能装不下固定 26px 图标。保持按钮尺寸并允许
            // 整条头部横向滚动，所有动作仍可达；宽栏内容未溢出时行为不变。
            .overflow_x_scroll()
            .pl(px(6.0))
            .pr(px(10.0))
            .when(!hide_body, |el| {
                el.border_b_1().border_color(ui::border_subtle())
            })
            .child(title_toggle);

        if project_name.is_some() {
            let store_for_search = self.store.clone();
            // 定位当前文件:与文件页签右键「在文件树中定位」同一条路(`begin_reveal`)。
            // 只在工作区停在文件页签上时出现(终端页 / diff 页签上不画)。`active_file`
            // 在 render 开头刚刷新过,换页签时 `observe_workbench` 会 notify,显隐跟得上。
            // 远程项目也给:定位只走文件树自己的缓存与列目录,本地 / 远程同一条路
            let has_active_file = self.active_file.is_some();
            header = header.child(
                div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .gap(px(4.0))
                    .when(has_active_file, |el| {
                        el.child(
                            header_button("file-tree-locate")
                                .tip(t("fileTree", "header.locateActive"))
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.reveal_active_file(cx);
                                }))
                                .child(
                                    VectorIcon::new(LOCATE_SHAPES, px(13.0)).ink(ui::text_muted()),
                                ),
                        )
                    })
                    .when(!is_remote, |el| {
                        el.child(
                            // 搜索 = 全局 SearchModal(不是文件名过滤),与 Ctrl+Shift+F 同一个入口
                            header_button("file-tree-search")
                                // 键位取自键位表此刻生效的那份(用户改键 / 解绑跟着变)
                                .tip(tr!(
                                    "fileTree",
                                    "header.searchTitle",
                                    shortcut = crate::hotkeys::hotkey_tip("globalSearch")
                                ))
                                .on_click(move |_event, window, cx| {
                                    crate::search_modal::open(store_for_search.clone(), window, cx);
                                })
                                .child(
                                    VectorIcon::new(SEARCH_SHAPES, px(13.0)).ink(ui::text_muted()),
                                ),
                        )
                    })
                    .child(
                        header_button("file-tree-refresh")
                            .debug_selector(|| "file-tree-refresh".into())
                            // 远程项目多一句:刷新会重读远程根 `.gitignore`
                            // (原版 `FileTree.tsx` 的 `remote.refreshTitle`)
                            .tip(if is_remote {
                                t("fileTree", "remote.refreshTitle")
                            } else {
                                t("fileTree", "header.refresh")
                            })
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.refresh_root(cx);
                            }))
                            .child(VectorIcon::new(REFRESH_SHAPES, px(13.0)).ink(ui::text_muted())),
                    )
                    // 全部折叠:展开态是落盘的,点开过的深层目录越积越多,一键收回到只剩根下一层
                    .child(
                        header_button("file-tree-collapse-all")
                            .tip(t("fileTree", "header.collapseAll"))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.collapse_all(cx);
                            }))
                            .child(
                                VectorIcon::new(COLLAPSE_ALL_SHAPES, px(13.0))
                                    .ink(ui::text_muted()),
                            ),
                    )
                    // 粘贴/新建/上传不放头部:空白处右键菜单(background_menu)已有
                    .when(!is_remote, |el| {
                        el.when_some(default_editor.clone(), |el, current| {
                            el.child(self.render_editor_picker(current, editors.clone(), cx))
                        })
                    }),
            );
        }

        if hide_body {
            self.row_focus.clear();
            self.focused_row = None;
            return div()
                .size_full()
                .flex()
                .flex_col()
                .bg(ui::bg_surface())
                .child(header);
        }

        let Some(project_id) = self.current_project.clone() else {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .bg(ui::bg_surface())
                .child(header)
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(ui::font_px(11.4))
                        .text_color(ui::text_muted())
                        .child(t("fileTree", "empty.selectProject")),
                );
        };
        let Some(root) = self.project_root(cx) else {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .bg(ui::bg_surface())
                .child(header);
        };

        // 展开态与 `entries` 缓存的对账:展开着却没列过的目录在这儿补列回来
        // (换项目/面板重建/冷启动都会把缓存清掉,展开状态却是落盘的)。
        // `load_dir` 自带「同目录不重复排队」的闸门 —— 排队的那几帧重复走到这儿
        // 只多查一次 HashSet。收起退场动画途中不新发起列目录。
        if !self.keep_body_for_collapse {
            let mut missing = Vec::new();
            {
                let store = self.store.read(cx);
                let is_expanded = |path: &Path| {
                    store.is_dir_expanded(&project_id, path.to_string_lossy().as_ref())
                };
                missing_expanded_dirs(&self.entries, &root, &is_expanded, &mut missing);
            }
            missing.retain(|dir| !self.path_is_suppressed(dir));
            for dir in missing {
                self.load_dir(root.clone(), dir, cx);
            }
        }

        // 同步目录在飞折叠动画：播完、缓存没了或被外部强行改展开态即摘除恢复扁平
        {
            let store = self.store.read(cx);
            let entries = &self.entries;
            self.folds.sync(|key| {
                entries
                    .get(Path::new(key))
                    .is_some_and(|v| !v.is_empty())
                    .then(|| store.is_dir_expanded(&project_id, key))
            });
        }
        if self.pending_scroll.is_some() {
            // 定位/键盘滚动要求列表直接子元素与行号 1:1 对应，清掉在飞动画
            self.folds.clear();
        }

        let mut rows = Vec::new();
        self.rows(&project_id, &root, &root, 0, cx, &mut rows);
        // 行焦点句柄按**当前可见行**补齐并回收(折叠掉的行不必留着句柄)。
        // 句柄要跨帧稳定 —— 每帧新建的话 Tab 过去的焦点每帧都会丢
        {
            let visible: HashSet<&PathBuf> = rows.iter().map(|r| &r.path).collect();
            self.row_focus.retain(|path, _| visible.contains(path));
            let missing: Vec<PathBuf> = rows
                .iter()
                .filter(|r| !self.row_focus.contains_key(&r.path))
                .map(|r| r.path.clone())
                .collect();
            for path in missing {
                self.row_focus(&path, cx);
            }
        }
        // 兑现等着的滚动(键盘移动 / 定位落地)。在飞的折叠动画上面已经清掉,行顶 = 行号 × 行高;
        // 那一行已经不在了(这期间被折叠 / 删掉)就作罢。先滚再铺行:下面窗口化按滚过去的位置铺
        if !self.keep_body_for_collapse
            && let Some(pending) = self.pending_scroll.take()
            && let Some(ix) = rows.iter().position(|row| row.path == pending.path)
        {
            self.scroll_row_into_view(ix);
            if pending.focus
                && let Some(focus) = self.row_focus.get(&pending.path)
            {
                window.focus(focus, cx);
            }
            if pending.recheck {
                self.pending_scroll = Some(PendingScroll {
                    focus: false,
                    recheck: false,
                    ..pending
                });
                window.request_animation_frame();
            }
        }

        // 断链的远程项目:静态提示,**没有重试按钮**(连接都没了,重试也是白试)
        if self.remote_broken {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .bg(ui::bg_surface())
                .child(header)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .py(px(32.0))
                        .px(px(12.0))
                        .text_size(ui::font_px(11.4))
                        .text_color(ui::color_error())
                        .child(t("fileTree", "remote.broken")),
                );
        }

        // 三态占位:**都以「一行都没有」为前置** —— 有缓存内容时不整块盖掉
        if rows.is_empty() && (self.root_loading || self.root_error.is_some()) {
            let body = if self.root_loading {
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .py(px(32.0))
                    .text_size(ui::font_px(11.4))
                    .text_color(ui::text_muted())
                    .child(t("fileTree", "empty.loading"))
            } else {
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .py(px(32.0))
                    .px(px(12.0))
                    .text_size(ui::font_px(11.4))
                    .child(
                        div()
                            .truncate()
                            .text_color(ui::text_muted())
                            .child(t("fileTree", "empty.loadFailed")),
                    )
                    .child(
                        div()
                            .id("file-tree-retry")
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(3.0))
                            .cursor_pointer()
                            .text_color(ui::accent())
                            .hover(|el| el.bg(ui::border_subtle()))
                            .wave_rounded(px(3.0))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.refresh_root(cx);
                            }))
                            .child(t("fileTree", "empty.retry")),
                    )
            };
            return div()
                .size_full()
                .flex()
                .flex_col()
                .bg(ui::bg_surface())
                .child(header)
                .child(body);
        }

        // 拿着焦点的那一行(焦点描边;速搜条的「第几个」)
        let focused = rows.iter().position(|row| {
            self.row_focus
                .get(&row.path)
                .is_some_and(|focus| focus.is_focused(window))
        });
        self.focused_row = focused.map(|ix| rows[ix].path.clone());

        // 速搜条这一帧画的那一份:命中总数与拿着焦点的行排第几。收起后不再刷新,
        // 退场那几帧照画最后一份(见 `SpeedBarView`)
        if self.speed.is_active() || self.speed_preedit.is_some() {
            let hits = speed_search::hits(
                rows.iter().map(|row| row.name.as_str()),
                self.speed.query_lower(),
            );
            let (ordinal, total) = speed_search::ordinal(&hits, focused);
            self.speed_bar_view = SpeedBarView {
                query: self.speed.query().to_string(),
                preedit: self.speed_preedit.clone().unwrap_or_default(),
                ordinal,
                total,
            };
            // 条升起时列表视口逐帧变矮,而滚进可视区按的是**上一帧**的视口:
            // 刚跳到、贴着底边的那一行会被升起的条挤出可视区。所以升起期间每帧把拿着焦点的
            // 行再滚一次(已在视口内就不动),播完再补两帧(第二帧拿到的才是最终视口)。
            // 在飞的折叠动画期间行顶不是「行号 × 行高」,不滚
            if self.speed_bar.is_running() {
                self.speed_scroll_settle = 2;
            }
            if self.speed_scroll_settle > 0 && !self.folds.is_animating() {
                if !self.speed_bar.is_running() {
                    self.speed_scroll_settle -= 1;
                    window.request_animation_frame();
                }
                if let Some(ix) = focused {
                    self.scroll_row_into_view(ix);
                }
            }
        } else {
            self.speed_scroll_settle = 0;
        }

        let mut list = div()
            .id("file-tree-list")
            // 所有行焦点句柄的祖先(见模块注释「速搜」)。不设 tab_index,不是 tab 停靠点。
            // 点列表空白处焦点落在它上面(gpui 给可聚焦元素自动挂的「按下即聚焦」;点在行上
            // 时行自己先聚焦并 prevent 过,轮不到它),这时敲字从顶上开始速搜
            .track_focus(&self.list_focus)
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                this.on_list_key(event, window, cx);
            }))
            // 鼠标点进来 = 换了一种走法,速搜收起(点在行上时行自己也收过一次,无妨)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, _window, cx| {
                    this.close_speed_search(cx);
                }),
            )
            .flex()
            .flex_col()
            .flex_1()
            .overflow_y_scroll()
            // 窗口化铺行按它的偏移与视口挑行;键盘移动与定位也靠它把目标行滚进可视区
            .track_scroll(&self.list_scroll);
        // 这一帧拍平、量高、画折叠窗都取同一个时刻:动画恰好在中途播完时,各取各的
        // 时钟会一处按「还在裁」、一处按「已展开」,窗高对不上
        let now = Instant::now();
        let animating = self.folds.is_animating_at(now);
        // 收起中的目录子树要挂着收完,得另拍一份含它们的行序;只在展开时与静止行序一样
        let rows = if self.folds.any_closing_at(now) {
            let mut anim_rows = Vec::new();
            self.rows_with_closing(&project_id, &root, &root, 0, Some(now), cx, &mut anim_rows);
            anim_rows
        } else {
            rows
        };
        list = match self.row_geometry() {
            Some(geometry) => {
                list.children(self.render_rows_windowed(&rows, geometry, now, window, cx))
            }
            // 几何还不知道(首帧 / 列表还没排过版 / 中栏刚打开):逐行全建,第一行上的探针
            // 量出行高,下一帧起窗口化
            None => {
                let mut probe = Some(RowProbe::new(self, None));
                list.children(self.render_row_slice(&rows, &mut probe, now, window, cx))
            }
        };
        if animating {
            // 整块落在屏外的折叠窗不建元素,它自己要帧那一步跑不到 —— 在这里替它要
            window.request_animation_frame();
        }
        let background_target = root.clone();
        let background_drop_id = "background".to_string();
        let background_context = self.operation_context(cx);
        let background_highlight = self
            .drop_target
            .as_ref()
            .is_some_and(|active| active.hit_id == background_drop_id);
        let move_target = background_target.clone();
        let move_drop_target = background_target.clone();
        let move_id = background_drop_id.clone();
        list = list.child(
            div()
                .id("file-tree-background")
                .debug_selector(|| "file-tree-background".into())
                .flex_1()
                .min_h(px(LIST_TAIL_MIN_HEIGHT))
                .when(background_highlight, |el| {
                    el.bg(ui::with_alpha(ui::accent(), 0.12))
                })
                // 树内拖拽落在空白处 = 移到项目根(本地/远程都有)
                .on_drag_move(cx.listener(
                    move |this, event: &DragMoveEvent<DragFilePath>, _window, cx| {
                        this.note_move_drag_over(&move_id, &move_target, event, cx);
                    },
                ))
                .on_drop(cx.listener(move |this, item: &DragFilePath, window, cx| {
                    this.drop_move(item, move_drop_target.clone(), window, cx);
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        let Some(context) = this.operation_context(cx) else {
                            return;
                        };
                        let can_paste = this
                            .file_clipboard
                            .as_ref()
                            .is_some_and(|clipboard| clipboard.can_paste_into(&context));
                        let store = this.store.clone();
                        let entries = background_menu(
                            &cx.entity(),
                            &store,
                            context,
                            this.remote_conn(cx),
                            can_paste,
                        );
                        crate::menu::show(event.position, entries, window, cx);
                    }),
                )
                // 外部文件/文件夹拖入空白处 = 导入项目根(本地复制 / 远程 SFTP 上传)
                .on_drag_move({
                    let move_target = background_target.clone();
                    let move_id = background_drop_id.clone();
                    cx.listener(
                        move |this, event: &DragMoveEvent<ExternalPaths>, _window, cx| {
                            this.note_external_drop_target(&move_id, &move_target, event, cx);
                        },
                    )
                })
                .on_drop({
                    let drop_target = background_target.clone();
                    let drop_context = background_context.clone();
                    cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                        this.drop_target = None;
                        cx.notify();
                        let Some(context) = drop_context.clone() else {
                            return;
                        };
                        // listener 里 FileTree 正被 update,start_external_drop 一进门就
                        // tree.read 会 double-lease panic;且此刻栈在 OLE Drop 的
                        // COM 回调上,panic 不可展开、整个进程直接 abort。defer 到
                        // 租约释放后再跑。
                        let tree = cx.entity();
                        let target = drop_target.clone();
                        let paths = paths.paths().to_vec();
                        window.defer(cx, move |window, cx| {
                            start_external_drop(tree, context, target, paths, window, cx);
                        });
                    })
                }),
        );

        // 文本输入处理器(速搜的字从这里进,见 `impl EntityInputHandler for FileTree`):
        // 焦点在文件树上(某一行或列表容器)才登记。`handle_input` 只认传进去的句柄正是
        // 当前焦点,所以句柄在 paint 阶段现取。登记了它,焦点在树上时输入法才开得起来
        // (gpui 没有输入处理器就把 IME 摘掉)。
        //
        // 「焦点在不在树上」按句柄认,**不用** `list_focus.contains_focused`:后者查的是
        // **上一帧**画出来的分派树。速搜 / 键盘把焦点挪到一行上一帧还在屏外、没建元素的
        // 行(窗口化铺行,见 `render_rows_windowed`)时,这一帧它就判「不在树上」、不登记,
        // 平台那边没有输入处理器,紧跟着敲的字整个被丢掉(E2E:敲 `pricing` 只收到 `prng`)
        let tree_focused = self.list_focus.is_focused(window)
            || self
                .row_focus
                .values()
                .any(|focus| focus.is_focused(window));
        let input_handler = {
            let entity = cx.entity();
            gpui::canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    if tree_focused && let Some(focused) = window.focused(cx) {
                        window.handle_input(
                            &focused,
                            gpui::ElementInputHandler::new(bounds, entity),
                            cx,
                        );
                    }
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        };

        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(ui::bg_surface())
            .child(input_handler)
            .child(header)
            // 有旧内容时的刷新失败:一条细提示挂在列表**上方**,内容照旧留着
            .when_some(self.root_error.clone(), |el, _err| {
                el.child(
                    div()
                        .px(px(8.0))
                        .py(px(4.0))
                        .truncate()
                        .text_size(ui::font_px(9.75))
                        .text_color(ui::text_muted())
                        .child(t("fileTree", "empty.refreshFailed")),
                )
            })
            .when_some(self.operation_label.clone(), |el, label| {
                el.child(
                    div()
                        .px(px(8.0))
                        .py(px(4.0))
                        .truncate()
                        .text_size(ui::font_px(10.5))
                        .text_color(ui::accent())
                        .child(label),
                )
            })
            // 定位没找到的就地提示(几秒后自己收,见 `show_notice`)。可能比栏宽,折行不截断
            .when_some(self.notice.clone(), |el, notice| {
                el.child(
                    div()
                        .px(px(8.0))
                        .py(px(4.0))
                        .text_size(ui::font_px(10.5))
                        .text_color(ui::text_secondary())
                        .child(notice),
                )
            })
            .child(list)
            // 速搜条:贴在面板底部,高度裁剪从下沿升起 / 沉回(退场期间也挂着)
            .when(self.speed_bar.is_mounted(), |el| {
                el.child(self.speed_bar.render(self.render_speed_bar(), window))
            })
    }
}

impl FileTree {
    /// 头部的编辑器分裂按钮:左半边用默认编辑器打开项目根,右半边(多于一个
    /// 编辑器时才有)弹出选择菜单 —— 选中项**先把 `defaultEditor` 改掉并落盘,
    /// 再打开**(原版 `handleSwitchAndOpen`,`FileTree.tsx:462-467`)。
    fn render_editor_picker(
        &self,
        current: String,
        editors: Vec<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open_default = cx.listener(|this, _event, _window, cx| {
            let Some(root) = this.project_root(cx) else {
                return;
            };
            let editor = fs_ops::configured_editor(this.store.read(cx).config());
            fs_ops::open_external(fs_ops::ExternalOpen::Editor(editor), root, cx);
        });

        let mut picker = div()
            .flex()
            .items_center()
            .ml(px(2.0))
            .pl(px(4.0))
            .border_l_1()
            .border_color(ui::border_subtle())
            .child(
                div()
                    .id("file-tree-editor")
                    .h(px(26.0))
                    .px(px(6.0))
                    .flex()
                    .items_center()
                    .rounded(px(3.0))
                    .cursor_pointer()
                    .text_size(ui::font_px(9.75))
                    .text_color(ui::text_muted())
                    .hover(|el| el.text_color(ui::text_primary()).bg(ui::border_subtle()))
                    .wave_rounded(px(3.0))
                    .tip({
                        let editor = current.clone();
                        tr!("fileTree", "header.openWithEditor", editor = editor)
                    })
                    .on_click(open_default)
                    .child(current.clone()),
            );

        if editors.len() > 1 {
            let this = cx.entity();
            picker = picker.child(
                div()
                    .id("file-tree-editor-more")
                    .h(px(26.0))
                    .pl(px(4.0))
                    .pr(px(6.0))
                    .flex()
                    .items_center()
                    .rounded(px(3.0))
                    .border_l_1()
                    .border_color(ui::border_subtle())
                    .cursor_pointer()
                    .text_color(ui::text_muted())
                    .hover(|el| el.text_color(ui::text_primary()).bg(ui::border_subtle()))
                    .wave_rounded(px(3.0))
                    .tip(t("fileTree", "menu.chooseOtherEditor"))
                    .on_mouse_down(
                        MouseButton::Left,
                        move |event: &MouseDownEvent, window, cx| {
                            let entries: Vec<MenuEntry> = editors
                                .iter()
                                .map(|name| {
                                    // 当前默认项尾部加 ` (*)`(原版就是这个字面量)
                                    let label = if *name == current {
                                        format!("{name} (*)")
                                    } else {
                                        name.clone()
                                    };
                                    let this = this.clone();
                                    let pick = name.clone();
                                    crate::menu::item(label, move |_window, cx| {
                                        this.update(cx, |tree: &mut FileTree, cx| {
                                            let name = pick.clone();
                                            tree.store.update(cx, |store, cx| {
                                                store.patch_config(
                                                    |config| config.default_editor = Some(name),
                                                    cx,
                                                );
                                            });
                                            let Some(root) = tree.project_root(cx) else {
                                                return;
                                            };
                                            let editor = fs_ops::configured_editor(
                                                tree.store.read(cx).config(),
                                            );
                                            fs_ops::open_external(
                                                fs_ops::ExternalOpen::Editor(editor),
                                                root,
                                                cx,
                                            );
                                        });
                                    })
                                })
                                .collect();
                            crate::menu::show(event.position, entries, window, cx);
                        },
                    )
                    .child(VectorIcon::new(CARET_SHAPES, px(8.0)).ink(ui::text_muted())),
            );
        }
        picker.into_any_element()
    }

    /// 底部速搜条:放大镜 + 敲进去的字(输入法组字中的那段带下划线接在后面)+ 操作提示 +
    /// 「第几个 / 共几个」。一个都不中时整条转红、计数换成「无匹配」;只在组字、还没有
    /// 查询词时不计数也不转红。窄栏里提示先让位(它 `flex_1` 从 0 起算),查询词其次
    /// (截断带省略号),计数始终在。
    fn render_speed_bar(&self) -> gpui::Div {
        let view = &self.speed_bar_view;
        let has_query = !view.query.is_empty();
        let miss = has_query && view.total == 0;
        let tone = if miss {
            ui::color_error()
        } else {
            ui::accent()
        };
        let count: Option<SharedString> = if !has_query {
            None
        } else if miss {
            Some(t("fileTree", "speedSearch.noMatch").into())
        } else {
            Some(match view.ordinal {
                Some(n) => format!("{n}/{}", view.total).into(),
                None => format!("–/{}", view.total).into(),
            })
        };
        // 查询词 + 组字串拼成一段文字,组字那段画下划线(一段 StyledText,截断才有省略号)
        let typed = format!("{}{}", view.query, view.preedit);
        let preedit_style = gpui::HighlightStyle {
            color: Some(ui::text_secondary()),
            underline: Some(gpui::UnderlineStyle {
                thickness: px(1.0),
                color: Some(ui::text_secondary()),
                wavy: false,
            }),
            ..Default::default()
        };
        let preedit_range = (!view.preedit.is_empty()).then_some(view.query.len()..typed.len());
        div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .h(px(34.0))
            .px(px(12.0))
            .border_t_1()
            .border_color(ui::with_alpha(tone, 0.45))
            .bg(ui::with_alpha(tone, 0.10))
            .child(VectorIcon::new(SEARCH_SHAPES, px(14.0)).ink(tone))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(ui::font_px(13.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(if miss {
                        ui::color_error()
                    } else {
                        ui::text_primary()
                    })
                    .child(
                        gpui::StyledText::new(typed)
                            .with_highlights(preedit_range.map(|range| (range, preedit_style))),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(ui::font_px(10.5))
                    .text_color(ui::text_muted())
                    .child(t("fileTree", "speedSearch.hint")),
            )
            .when_some(count, |el, count| {
                el.child(
                    div()
                        .flex_none()
                        .text_size(ui::font_px(11.5))
                        .text_color(if miss {
                            ui::color_error()
                        } else {
                            ui::text_secondary()
                        })
                        .child(count),
                )
            })
    }

    /// 行名。速搜开着且这一行命中时,命中那一段涂 accent 粗体 + 淡 accent 底;**一段**
    /// 文字带高亮区间,不逐段发元素 —— 逐段的话长名字只能被硬裁,截断处没有省略号
    /// (与分支列表的命中高亮同一个做法)。
    fn render_row_name(&self, name: String) -> AnyElement {
        let label = div().flex_1().truncate();
        let range = self
            .speed
            .is_active()
            .then(|| speed_search::match_range(&name, self.speed.query_lower()))
            .flatten()
            .and_then(|(start, end)| crate::git::branches::char_range_to_bytes(&name, start, end));
        let Some(range) = range else {
            return label.child(name).into_any_element();
        };
        let style = gpui::HighlightStyle {
            color: Some(ui::accent()),
            font_weight: Some(gpui::FontWeight::BOLD),
            background_color: Some(ui::with_alpha(ui::accent(), 0.18)),
            ..Default::default()
        };
        label
            .child(gpui::StyledText::new(name).with_highlights([(range, style)]))
            .into_any_element()
    }

    /// 建一行。`probe` 给了就挂在这一行上(量行高、核对窗口化铺行的区间,见 [`RowProbe`])。
    fn render_row(&self, row: Row, probe: Option<RowProbe>, cx: &mut Context<Self>) -> AnyElement {
        let path = row.path.clone();
        let is_dir = row.is_dir;
        let row_for_menu = row.clone();
        let drag_path = row.path.clone();
        let drag_name = row.name.clone();
        let drag_is_dir = row.is_dir;
        let indent = px(6.0 + row.depth as f32 * 12.0);
        let color = if row.ignored {
            ui::text_muted()
        } else if row.is_dir {
            ui::color_folder()
        } else {
            ui::color_file()
        };
        // 图标按文件名/是否目录/是否展开取类别(`FileIcon` 内含 53 类映射,
        // 「特殊文件名压扩展名」的语义也在那边:Cargo.lock 是锁文件不是 toml)。
        //
        // `.gitignore` 掉的条目统一压成 muted,与文字同色;其余用类别自带的
        // 语言色。**git 状态着的是行尾那枚状态字母,不是文件名本身的颜色**
        // (`FileTree.tsx:565` 的注释专门点了这条)。
        let git_badge = row.git.clone();
        // 一级子工程目录优先显示技术栈徽标(原版那段 IIFE 的第一条分支)
        let icon: AnyElement = match row.kind {
            Some(kind) => mt_ui::icons::TechIcon::new(kind.as_str())
                .size(px(14.0))
                .into_any_element(),
            None => {
                let icon = FileIcon::new(&row.name, row.is_dir, row.expanded).size(px(14.0));
                if row.ignored {
                    icon.color(ui::text_muted()).into_any_element()
                } else {
                    icon.into_any_element()
                }
            }
        };
        let focus = self.row_focus.get(&row.path).cloned();
        let key_path = row.path.clone();
        let key_expanded = row.expanded;
        let remote = self.is_remote(cx);
        // 工作区眼下开着的就是这个文件(见模块注释「当前文件」)。只比文件行,
        // 没有当前文件时连键都不算
        let is_active_file = !row.is_dir
            && self
                .active_file
                .as_deref()
                .is_some_and(|active| active == tree_path_key(&row.path, remote));
        let row_context = self.operation_context(cx);
        let key_context = row_context.clone();
        let click_context = row_context.clone();
        let drop_context = row_context.clone();
        // 这一行当落点时收进哪个目录:目录行是自身,文件行是它的父目录。
        // 远程行按 POSIX 切父目录,本地按平台切(外部拖入与树内移动本地/远程都有)
        let entry_target = if row.is_dir {
            row.path.clone()
        } else if remote {
            mt_remote::parent_posix(&row.path.to_string_lossy())
                .map(PathBuf::from)
                .unwrap_or_else(|| self.project_root(cx).unwrap_or_else(|| row.path.clone()))
        } else {
            row.path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.project_root(cx).unwrap_or_else(|| row.path.clone()))
        };
        let external_drop_target = entry_target.clone();
        let row_drop_id = format!("row:{}", row.path.display());
        let drop_highlight = self
            .drop_target
            .as_ref()
            .is_some_and(|active| active.hit_id == row_drop_id);
        let move_id = row_drop_id.clone();
        let move_target = entry_target.clone();
        let move_drop_target = entry_target;
        // 键盘焦点在这一行:描一圈 accent 细边(与项目列表的焦点行同一套语言)。画在绝对定位的
        // 叠层上,不占行的尺寸 —— 焦点挪来挪去,行不跟着胖瘦
        let is_focused = self.focused_row.as_ref() == Some(&row.path);

        let debug_row_name = row.name.clone();
        div()
            .id(SharedString::from(format!("fs-{}", row.path.display())))
            .debug_selector(move || format!("file-tree-row:{debug_row_name}"))
            .relative()
            // 行级焦点 + tab 停靠点(原版每行 `tabIndex={0}` + `role=treeitem`)
            .when_some(focus, |el, focus| el.track_focus(&focus).tab_index(0))
            .on_key_down(
                cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                    if this.operation_context(cx).as_ref() != key_context.as_ref() {
                        return;
                    }
                    this.on_row_key(event, &key_path, is_dir, key_expanded, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener({
                    let path = row.path.clone();
                    move |this, _event: &MouseDownEvent, window, cx| {
                        // 鼠标点行 = 换了一种走法,速搜收起(IDE 里同一口径)
                        this.close_speed_search(cx);
                        // 浏览器点 `tabIndex=0` 的行就会聚焦,←→ 折叠展开靠这一条才够得着
                        if let Some(focus) = this.row_focus.get(&path) {
                            window.focus(focus, cx);
                        }
                        // 焦点描边跟到这一行(行间换焦点不触发列表的 focus-in / out)
                        cx.notify();
                    }
                }),
            )
            .flex()
            .items_center()
            .gap(px(4.0))
            .pl(indent)
            .pr(px(6.0))
            .py(px(2.0))
            .cursor_pointer()
            .text_size(ui::font_px(12.0))
            .text_color(color)
            // 当前文件:`accent_subtle` 底 + accent 字,与项目列表里活动项目那一行同一套
            // 「当前」语言(上下紧挨着,一眼对得上);悬停时也不换成中性的悬停底(与 Git 面板
            // 列表的选中行同一口径)。拖放落点那层更实的 accent 底排在后面、照样盖得住它
            .when(is_active_file, |el| {
                el.bg(ui::accent_subtle()).text_color(ui::accent())
            })
            .when(!is_active_file, |el| el.hover(|el| el.bg(ui::bg_overlay())))
            .wave_rounded(px(3.0))
            .when(drop_highlight, |el| {
                el.bg(ui::with_alpha(ui::accent(), 0.18))
            })
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    if this.operation_context(cx).as_ref() != click_context.as_ref() {
                        return;
                    }
                    // gpui 给拿着焦点的元素在 Enter / Space 的 KeyUp 上合成一次 click(「键盘激活」)。
                    // 这两个键 KeyDown 时已经在 `on_row_key` 里处理过了,再认这一下目录就被
                    // 折叠又展开(E2E 抓到的:目录行按 Enter / Space 看着没反应),所以只认鼠标
                    if event.is_keyboard() {
                        return;
                    }
                    if is_dir {
                        this.toggle_dir(path.clone(), cx);
                    } else if event.click_count() <= 1 {
                        // 单击开预览器,焦点留在树上(↑↓ / 速搜接着用);
                        // 双击的第二个事件(click_count == 2)把焦点交给文件页,与行上按 Enter
                        // 同一条路(见 `open_file` 的注释)
                        this.open_file_quietly(path.clone(), window, cx);
                    } else if event.click_count() == 2 {
                        this.open_file(path.clone(), window, cx);
                    }
                }),
            )
            // 拖进终端 = 把路径当文本写进 PTY(不是上传文件)。目录同样可拖,
            // 与原版一致(`FileTree.tsx:326-328` 的 `initFileDrag(entry.path)`
            // 不区分文件/目录)。落点在 `terminal_area.rs` 的 pane 主体。
            //
            // 原版为此自研了一整套 pointer 跟踪 + `body.file-dragging` 的
            // `pointer-events:none` 穿透规则(要让鼠标穿过 xterm 的子 DOM 打到
            // drop-zone 上);gpui 侧终端是自绘 Element、drop 目标就是它的容器,
            // 那条穿透规则一行都不必移植。
            .on_drag(
                DragFilePath {
                    path: drag_path,
                    name: drag_name.clone(),
                    is_dir: drag_is_dir,
                },
                move |_item, _offset, _window, cx| {
                    crate::dnd::preview(
                        drag_name.clone(),
                        crate::dnd::PreviewIcon::File {
                            name: drag_name.clone(),
                            is_dir: drag_is_dir,
                        },
                        cx,
                    )
                },
            )
            // 同一份载荷落回树里 = 移动(本地/远程都有)。拖到自己身上 / 自己的父目录
            // 行上判为无效落点,不亮也不动 —— 手抖那 2px 的拖拽就此无害
            .on_drag_move(cx.listener(
                move |this, event: &DragMoveEvent<DragFilePath>, _window, cx| {
                    this.note_move_drag_over(&move_id, &move_target, event, cx);
                },
            ))
            .on_drop(cx.listener(move |this, item: &DragFilePath, window, cx| {
                this.drop_move(item, move_drop_target.clone(), window, cx);
            }))
            .on_drag_move({
                let move_target = external_drop_target.clone();
                let move_id = row_drop_id.clone();
                cx.listener(
                    move |this, event: &DragMoveEvent<ExternalPaths>, _window, cx| {
                        this.note_external_drop_target(&move_id, &move_target, event, cx);
                    },
                )
            })
            .on_drop({
                let drop_target = external_drop_target;
                cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                    this.drop_target = None;
                    cx.notify();
                    let Some(context) = drop_context.clone() else {
                        return;
                    };
                    // 同背景落点:实体租约未释放前不能进 start_external_drop(double-lease
                    // 会在 COM 拖放栈上 abort),defer 一拍。
                    let tree = cx.entity();
                    let target = drop_target.clone();
                    let paths = paths.paths().to_vec();
                    window.defer(cx, move |window, cx| {
                        start_external_drop(tree, context, target, paths, window, cx);
                    });
                })
            })
            // 行的右键菜单。**必须 stop_propagation** —— 否则会连带触发列表容器
            // 那个「空白处右键 = 新建」的菜单(原版靠 `e.stopPropagation()` 同理)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    let Some(context) = row_context.clone() else {
                        return;
                    };
                    if this.operation_context(cx).as_ref() != Some(&context) {
                        return;
                    }
                    let store = this.store.clone();
                    let connection = this.remote_conn(cx);
                    let can_paste = this.file_clipboard.as_ref().is_some_and(|clipboard| {
                        clipboard.can_paste_into(&context)
                            && !clipboard.would_copy_into_itself(&row_for_menu.path)
                    });
                    let git_enabled = this.git_io_allowed(cx);
                    let in_git_repo = git_enabled
                        && !row_for_menu.is_dir
                        && if this.is_remote(cx) {
                            cached_repo_contains_file(&this.git_repos, &row_for_menu.path, true)
                        } else {
                            mt_project::git::is_inside_git_repo(&context.root, &row_for_menu.path)
                        };
                    let editor = fs_ops::configured_editor(store.read(cx).config());
                    let entries = file_menu(
                        &cx.entity(),
                        &store,
                        &row_for_menu,
                        context,
                        connection,
                        can_paste,
                        (git_enabled, in_git_repo),
                        editor,
                    );
                    crate::menu::show(event.position, entries, window, cx);
                }),
            )
            // 折叠箭头:同大小同位置的矢量三角(原先是 ▸ / ▾ 两个字形硬换),只让刚点的
            // 那一行转过去(见 `fold_motion`)
            .child(
                div()
                    .w(px(10.0))
                    .text_color(ui::text_muted())
                    .when(row.is_dir, |el| {
                        el.child(crate::fold_motion::fold_glyph(self.chevrons.value_open(
                            &row.path.to_string_lossy(),
                            row.expanded,
                            crate::fold_motion::OPEN_TURNS,
                        )))
                    }),
            )
            .child(icon)
            .child(self.render_row_name(row.name))
            // git 状态字母。目录那枚是**汇总**来的,画淡一档以示区别(原版 opacity-70)
            .when_some(git_badge, |el, (label, rolled_up)| {
                el.child(
                    div()
                        .flex_none()
                        .ml(px(6.0))
                        .text_size(ui::font_px(9.75))
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(if rolled_up {
                            ui::with_alpha(git_color(&label), 0.7)
                        } else {
                            git_color(&label)
                        })
                        .child(label),
                )
            })
            .when(is_focused, |el| {
                el.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .rounded(px(3.0))
                        .border_1()
                        .border_color(ui::with_alpha(ui::accent(), 0.75)),
                )
            })
            .when_some(probe, |el, probe| el.child(probe.into_element()))
            .into_any_element()
    }
}

/// 速搜的文本入口。文件树没有可编辑的文档,照终端的做法(`mt_ui::terminal::ime`)把
/// **输入法正在组的那段**当作文档:长度就是它的 UTF-16 长度,marked range 永远是整段,
/// 光标停在段尾;上屏(`replace_text_in_range`)才并进查询词。
///
/// 英文直敲同样走这里:Windows 的消息循环对每个按键都先 `TranslateMessage`,行上的
/// key-down 处理完之后照样来一条 WM_CHAR,落到 `replace_text_in_range` —— 所以行按键
/// 只管控制键,可打印的字一律在这里收([`SpeedSearch::push_text`] 只收字母 / 数字 /
/// `. _ -`,空格这类由 WM_CHAR 带进来的会被丢掉)。组字期间 Windows 把按键整个让给
/// 输入法(问的就是 `marked_text_range`),Backspace / Esc 不会漏到行上。
impl gpui::EntityInputHandler for FileTree {
    fn text_for_range(
        &mut self,
        range: std::ops::Range<usize>,
        adjusted_range: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let units: Vec<u16> = self
            .speed_preedit
            .as_deref()
            .unwrap_or_default()
            .encode_utf16()
            .collect();
        let start = range.start.min(units.len());
        let end = range.end.clamp(start, units.len());
        if (start..end) != range {
            *adjusted_range = Some(start..end);
        }
        Some(String::from_utf16_lossy(&units[start..end]))
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<gpui::UTF16Selection> {
        // 没在组字时也给 `Some(0..0)`:给 None 有的输入法会认定这里不收字,连候选框都不弹
        let len = preedit_len_utf16(self.speed_preedit.as_deref());
        Some(gpui::UTF16Selection {
            range: len..len,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        self.speed_preedit
            .as_deref()
            .map(|preedit| 0..preedit_len_utf16(Some(preedit)))
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.speed_preedit.take().is_some() {
            self.sync_speed_bar();
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<std::ops::Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let had_preedit = self.speed_preedit.take().is_some();
        if self.speed.push_text(text) {
            self.sync_speed_bar();
            let from = self.focused_row_path(window);
            self.speed_seek(from.as_deref(), Seek::From, window, cx);
        } else if had_preedit {
            // 组字被取消 / 上屏的全是不收的字(标点):收回组字那段
            self.sync_speed_bar();
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<std::ops::Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.speed_preedit = (!new_text.is_empty()).then(|| new_text.to_string());
        self.sync_speed_bar();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: std::ops::Range<usize>,
        element_bounds: gpui::Bounds<gpui::Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<gpui::Bounds<gpui::Pixels>> {
        // 候选框贴着速搜条里那段字的起点:条在面板最底下、高 34,左内边距 12 + 放大镜 14 +
        // 间距 8。组字一开始条就在升起,按升到位的位置给(元素边界是整个面板)
        Some(gpui::Bounds::new(
            gpui::point(
                element_bounds.left() + px(34.0),
                element_bounds.bottom() - px(27.0),
            ),
            gpui::size(px(1.0), px(20.0)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: gpui::Point<gpui::Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

fn preedit_len_utf16(preedit: Option<&str>) -> usize {
    preedit.map_or(0, |text| text.encode_utf16().count())
}
