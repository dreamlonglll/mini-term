//! Git diff 吸附栏:Git 抽屉那一串浮层**最左边**的一栏,只显示**一个文件**的 diff。
//!
//! ```text
//! │活动栏│          吸附栏(本模块)          │ 提交详情栏(选中提交时) │ Git 抽屉 │
//! ```
//!
//! 左缘对齐活动栏右缘,右缘贴着提交详情栏(没有详情栏时贴抽屉)露出来的左缘,宽度随窗口、
//! 抽屉宽、详情栏宽(含拖拽中)实时算 —— 盖住中间栏与终端 / 文件页签区是预期。外壳、几何、
//! 进出场与「什么时候被别处关掉」在 `workspace`(`render_diff_dock_layer` / `dock_layer_width` /
//! `dock_keeps`),这里管装什么、怎么画、怎么开、自己怎么关。
//!
//! # 两种形态
//!
//! - **更改列表里的文件**([`dock_file_diff`]):Git 面板「更改」列表双击 / Enter / 右键「查看
//!   diff」。正文就是单文件 diff 页签那一页(`pages::FilePage`)原样搬来 —— 按块 / 按行暂存、
//!   取消暂存、丢弃,F7 / Shift+F7 跳改动,Alt+← / Alt+→ 在分组里换文件(列表选中项跟着走,
//!   `on_switch`),操作后列表重载、文件序列跟着走(`reload_files`),Ctrl/Cmd+C / A 复制全选,
//!   Esc 先清行勾选,都与页签一字不差;
//! - **某个提交里的一个文件**([`dock_commit_file`]):提交详情栏里点文件。正文是贮藏弹窗 /
//!   单文件历史嵌的那块 [`CommitFileDiffPane`];↑ / ↓(以及 Alt+← / Alt+→)交给打开它的详情栏,
//!   按详情栏画出来的行序换上一个 / 下一个文件([`DockStep`]),详情栏里眼下这个文件高亮
//!   ([`docked_commit_path`])。点同一提交的别的文件 = 原地换内容。
//!
//! 同一时刻只有一个吸附栏,新打开的替换旧的:同一形态在原地换内容(视图模式、并排 / 行内都
//! 留着;更改列表那一形态照页签被再次打开那样接手,见 `FilePage::adopt`),换了形态换一页新的。
//! 标题栏是「页签标题 +『在页签中打开』+ ✕」:在页签中打开 = 拿眼下的仓库、文件序列与回调开
//! 等价的 diff 页签(提交文件开提交 diff 页签并选中这个文件),然后关栏。
//!
//! # 接线:为什么是一个全局的槽
//!
//! 入口在 Git 面板深处(更改列表、提交历史的详情区),多半在别的实体的更新里调;栏却画在
//! Workspace 的抽屉层旁边。与 diff 页签经 `workbench_area` 的全局句柄打开是同一个路数:Workspace
//! 建一个 [`DockSlot`] 实体登记成全局([`install_dock`]),入口经它换内容,Workspace 观察它维护
//! 进出场。打开一律 `window.defer` 到这一轮更新之后(理由同 `tab` 模块注释「打开一律延到这一轮
//! 更新之后」)。没走事件 —— 更改区 → Git 面板 → Workspace、历史区 → Git 面板 → Workspace 两条
//! 线都得层层转发,还要各自带着回调与文件序列;也没放进 store —— 这是一块纯界面态,不落盘、
//! 与数据无关。
//!
//! 谁来关:✕、焦点在栏里按 Esc、「在页签中打开」在这里;整个抽屉收起、抽屉换到「会话」、
//! 切换项目、提交文件那一形态的详情栏没了或换了提交 —— 这几条看的是抽屉与 Git 面板的状态,
//! 归 Workspace(`set_drawer` 与 `dock_keeps`)。另外工作区前台换页之前也先收起栏([`close`]):
//! 栏盖着整个页签区,不收的话换到的那一页在它底下,看着像什么都没发生 —— 前台切到 diff 页签
//! (详情栏标题条的「在提交 diff 中查看」、历史区右键「查看变更」……)、开文件页签(快速打开、搜索
//! 结果、更改列表的「打开文件」……)、终端页与页签之间换页(Ctrl+`、Ctrl+Tab、跳到待办……;
//! 原地给当前页还焦点不算)。Git 面板换仓库时也收(栏里那份属于旧仓库)。
//!
//! # 焦点
//!
//! 打开时焦点交给栏(与 diff 页签打开时同一套判据:没有弹窗、覆盖物栈不挡),F7、Alt+←/→、
//! ↑/↓ 立刻可用。key context:栏的根是 [`DOCK_CONTEXT`](Esc 关栏,以及提交文件形态的 F7 /
//! Alt+←/→),正文容器照旧是 `GitFileDiff` / `GitCommitDiff`,`hotkeys.rs` 里那几条绑定原样
//! 生效 —— Esc 在单文件 diff 里先清行勾选(更深的谓词),没有勾选才落到关栏那一条。
//!
//! ✕ / Esc 关栏时焦点还给打开前所在的地方(那个元素还在树上的话,比如更改列表;否则交给工作区
//! 眼前那一页)。被 Workspace 关掉时栏还要播退场,焦点要是还在里面就交给工作区眼前那一页,
//! 不跟着栏滑走。
//!
//! # 防陈旧
//!
//! 更改列表那一形态接 [`notify_repo_changed`](super::notify_repo_changed)(更改列表的取数落地:
//! 在抽屉里暂存 / 提交、终端里跑 git 之后),落在那个仓库里就当场静默重取 —— 栏开着就一定在
//! 眼前,与 diff 页签「眼前那一页」同一口径;工具栏的「刷新」同样是静默重取。提交的内容不会变,
//! 提交文件那一形态只在点「刷新」时重取。

use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Div, Entity, EntityId, FocusHandle,
    FontWeight, Global, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, WeakEntity, WeakFocusHandle, Window, div, px,
};
use mt_remote::GitContext;
use mt_ui::icons::Shape;
use mt_ui::tooltip::TooltipExt as _;

use super::pages::{FilePage, body_frame, toolbar_row};
use super::tab::{
    commit_tab_tip, commit_tab_title, file_follows_repo, file_tab_tip_on, file_tab_title_on,
};
use super::{
    COMMIT_DIFF_CONTEXT, CommitFileDiffPane, DiffFile, DiffState, FileDiffHooks,
    GitCommitDiffNextFile, GitCommitDiffPrevFile, GitDiffNextChange, GitDiffNextFile,
    GitDiffPrevChange, GitDiffPrevFile, ToolbarTail, file_heading, open_commit_diff_loading,
    open_file_diff_with, refresh_button,
};
use crate::git::ui::{
    self as git_ui, ICON_CLOSE, ICON_COMMIT, ICON_DIFF, ICON_OPEN_TAB, icon_button,
};
use crate::i18n::t;
use crate::store::AppStore;
use crate::{overlay, ui};

gpui::actions!(
    mini_term,
    [
        /// Git diff 吸附栏:关上(Esc;单文件 diff 先清行勾选,没有勾选才落到这一条)
        GitDiffDockClose,
    ]
);

/// 吸附栏根上的 key context(Esc 关栏,以及提交文件形态的 F7 / Alt+←/→;键位见 `hotkeys.rs`)。
pub const DOCK_CONTEXT: &str = "GitDiffDock";

/// 标题栏的高:与抽屉、提交详情栏的标题条同高,几栏并排时下边框接成一条线。
const HEADER_H: f32 = 36.0;

/// 提交文件形态里 ↑ / ↓(以及 Alt+← / Alt+→)换文件:交给打开它的那份文件列表(提交详情栏)
/// 按它眼下画出来的行序找上一个 / 下一个,再照点击那条路重开。参数是眼下这个文件的路径与
/// 方向(±1)。
pub type DockStep = Rc<dyn Fn(&str, isize, &mut Window, &mut App)>;

/// 提交里的一个文件(提交文件形态要的东西)。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockCommitFile {
    pub hash: String,
    /// 提交信息。标题只取第一行(与提交 diff 页签同口径),「在页签中打开」原样交过去
    pub message: String,
    pub path: String,
    /// 重命名前的路径:父提交里按它取旧内容,否则整份显示成新增
    pub old_path: Option<String>,
    /// `CommitFileInfo::status`(`added` / `modified` / `deleted` / `renamed`)
    pub status: String,
}

// ─── 槽 ───────────────────────────────────────────────────────

/// 吸附栏的槽:眼下开着的是哪一个(见模块注释「接线」)。Workspace 建一个、登记成全局并观察它;
/// 退场中的那一个不在这里,由 Workspace 自己留着画完最后几帧。
#[derive(Default)]
pub struct DockSlot {
    current: Option<Entity<DiffDock>>,
}

impl DockSlot {
    /// 眼下开着的吸附栏(正在退场的不算)。
    pub fn current(&self) -> Option<&Entity<DiffDock>> {
        self.current.as_ref()
    }

    /// 关上眼下这一个。本来就空着返回 `false`。
    pub fn close(&mut self, cx: &mut Context<Self>) -> bool {
        let had = self.current.take().is_some();
        if had {
            cx.notify();
        }
        had
    }

    fn open(&mut self, dock: Entity<DiffDock>, cx: &mut Context<Self>) {
        self.current = Some(dock);
        cx.notify();
    }

    /// 只在眼下开着的正是 `dock` 时关:退场中的旧栏迟到的 ✕ / Esc 不误关新开的。
    fn close_if(&mut self, dock: EntityId, cx: &mut Context<Self>) {
        if self
            .current
            .as_ref()
            .is_some_and(|current| current.entity_id() == dock)
        {
            self.close(cx);
        }
    }
}

struct GlobalDockSlot(Entity<DockSlot>);
impl Global for GlobalDockSlot {}

/// 建吸附栏的槽并登记成全局(Workspace 建好时调一次,返回的实体由它观察)。
pub fn install_dock(cx: &mut App) -> Entity<DockSlot> {
    let slot = cx.new(|_| DockSlot::default());
    cx.set_global(GlobalDockSlot(slot.clone()));
    slot
}

fn slot(cx: &App) -> Option<Entity<DockSlot>> {
    cx.try_global::<GlobalDockSlot>()
        .map(|global| global.0.clone())
}

fn current_dock(cx: &App) -> Option<Entity<DiffDock>> {
    slot(cx)?.read(cx).current.clone()
}

/// 吸附栏眼下显示的是提交 `hash` 里的哪个文件(提交详情栏据此高亮那一行)。栏没开、开着
/// 别的提交或更改列表的文件时为 `None`。
pub fn docked_commit_path(hash: &str, cx: &App) -> Option<String> {
    let dock = current_dock(cx)?;
    match &dock.read(cx).page {
        DockPage::Commit(page) if page.file.hash == hash => Some(page.file.path.clone()),
        _ => None,
    }
}

/// 仓库 `repo` 变了(见 [`notify_repo_changed`](super::notify_repo_changed)):开着的吸附栏是
/// 那个仓库里的更改文件就当场静默重取。
pub(super) fn notify_repo_changed(repo: &GitContext, cx: &mut App) {
    if let Some(dock) = current_dock(cx) {
        dock.update(cx, |dock, cx| dock.on_repo_changed(repo, cx));
    }
}

/// 收起吸附栏(开着才收):工作区前台换页之前调 —— 栏从活动栏一直盖到详情栏,页签区换到
/// 哪一页都在它底下,不收等于没换。调用方:前台切到某个 diff 页签(`tab::open_tab_in` /
/// `begin_files_tab`)、开文件页签、终端页与页签之间换页(`workbench_area`,只在前台那一页
/// 真换了时;原地给当前页还焦点不收)、Git 面板换仓库(栏里那份属于旧仓库)。栏里的焦点由
/// 切过去的那一页接走(没人接就由 `render` 交给工作区眼前那一页)。
pub(crate) fn close(cx: &mut App) {
    if let Some(slot) = slot(cx) {
        slot.update(cx, |slot, cx| {
            slot.close(cx);
        });
    }
}

// ─── 打开 ─────────────────────────────────────────────────────

/// 在吸附栏里看更改列表的一个文件(参数同 [`open_file_diff_with`]:`files` 是它所在分组的
/// 显示顺序,`current` 是点开的那一个)。栏已经开着就原地换内容。没装吸附栏(单测里没有
/// Workspace)时退回开页签。
pub fn dock_file_diff(
    store: Entity<AppStore>,
    repo: GitContext,
    files: Vec<DiffFile>,
    current: usize,
    hooks: FileDiffHooks,
    window: &mut Window,
    cx: &mut App,
) {
    if repo.path().is_empty() || files.is_empty() {
        return;
    }
    if slot(cx).is_none() {
        open_file_diff_with(store, repo, files, current, hooks, window, cx);
        return;
    }
    let current = current.min(files.len() - 1);
    let request = DockRequest::File {
        repo,
        files,
        current,
        hooks,
    };
    open_dock(store, request, window, cx);
}

/// 在吸附栏里看某个提交里的一个文件(提交详情栏里点文件)。`step` 是栏里 ↑ / ↓ 换文件时
/// 回头找打开方要的钩子(见 [`DockStep`])。栏已经开着就原地换内容。没装吸附栏时退回开提交
/// diff 页签、选中这个文件。
pub fn dock_commit_file(
    store: Entity<AppStore>,
    repo: GitContext,
    file: DockCommitFile,
    step: Option<DockStep>,
    window: &mut Window,
    cx: &mut App,
) {
    if repo.path().is_empty() {
        return;
    }
    if slot(cx).is_none() {
        let DockCommitFile {
            hash,
            message,
            path,
            ..
        } = file;
        open_commit_diff_loading(store, repo, hash, message, Some(path), window, cx).detach();
        return;
    }
    open_dock(store, DockRequest::Commit { repo, file, step }, window, cx);
}

/// 一次打开要装进栏里的东西。
enum DockRequest {
    File {
        repo: GitContext,
        files: Vec<DiffFile>,
        current: usize,
        hooks: FileDiffHooks,
    },
    Commit {
        repo: GitContext,
        file: DockCommitFile,
        step: Option<DockStep>,
    },
}

impl DockRequest {
    fn repo(&self) -> &GitContext {
        match self {
            DockRequest::File { repo, .. } | DockRequest::Commit { repo, .. } => repo,
        }
    }
}

/// 打开(或原地换掉)吸附栏的内容,焦点交过去。归属的项目在入口同步记下;延到这一轮更新
/// 之后真正动手时活动项目已经不是它了(这中间切走了),就不开 —— 栏只挂在眼前那个项目的
/// Git 抽屉上。
fn open_dock(store: Entity<AppStore>, request: DockRequest, window: &mut Window, cx: &mut App) {
    let home = git_ui::repo_project_id(&store, request.repo(), cx)
        .or_else(|| store.read(cx).active_project_id.clone());
    window.defer(cx, move |window, cx| {
        let Some(slot) = slot(cx) else {
            return;
        };
        if store.read(cx).active_project_id != home {
            return;
        }
        let previous = window.focused(cx);
        let dock = match slot.read(cx).current.clone() {
            Some(dock) => {
                dock.update(cx, |dock, cx| dock.show(request, cx));
                dock
            }
            None => {
                let dock = cx.new(|cx| DiffDock::new(store.clone(), request, cx));
                slot.update(cx, |slot, cx| slot.open(dock.clone(), cx));
                dock
            }
        };
        dock.update(cx, |dock, cx| {
            dock.project_id = home;
            dock.take_focus(previous, window, cx);
        });
    });
}

// ─── 栏 ───────────────────────────────────────────────────────

/// 栏里装的是哪一种正文(见模块注释「两种形态」)。
enum DockPage {
    File(FilePage),
    Commit(CommitDock),
}

impl DockPage {
    fn build(store: &Entity<AppStore>, request: DockRequest, cx: &mut App) -> Self {
        match request {
            DockRequest::File {
                repo,
                files,
                current,
                hooks,
            } => DockPage::File(FilePage::new(store, repo, files, current, hooks, cx)),
            DockRequest::Commit { repo, file, step } => {
                DockPage::Commit(CommitDock::new(store, repo, file, step, cx))
            }
        }
    }
}

/// 提交文件形态的正文:提交 diff 右栏那一套(状态 + 取数 + 正文 + 工具组),外加换文件的钩子。
struct CommitDock {
    repo: GitContext,
    file: DockCommitFile,
    pane: CommitFileDiffPane,
    step: Option<DockStep>,
}

impl CommitDock {
    fn new(
        store: &Entity<AppStore>,
        repo: GitContext,
        file: DockCommitFile,
        step: Option<DockStep>,
        cx: &mut App,
    ) -> Self {
        let pane = CommitFileDiffPane::new(store, cx);
        pane.load(&repo, &file.hash, &file.path, file.old_path.clone(), cx);
        Self {
            repo,
            file,
            pane,
            step,
        }
    }

    /// 换成另一个(提交, 文件):在同一块正文里从头取(并排 / 行内留着);还是这一个就原地
    /// 静默重取。
    fn retarget(
        &mut self,
        repo: GitContext,
        file: DockCommitFile,
        step: Option<DockStep>,
        cx: &mut App,
    ) {
        self.step = step;
        if self.repo == repo && self.file == file {
            self.refresh(cx);
            return;
        }
        self.repo = repo;
        self.file = file;
        let file = &self.file;
        self.pane.load(
            &self.repo,
            &file.hash,
            &file.path,
            file.old_path.clone(),
            cx,
        );
    }

    fn refresh(&self, cx: &mut App) {
        let file = &self.file;
        self.pane.refresh(
            &self.repo,
            &file.hash,
            &file.path,
            file.old_path.clone(),
            cx,
        );
    }

    /// 工具栏(文件抬头 + 改动跳转 / 并排·行内 / 刷新)+ 正文。焦点容器挂提交 diff 页签那个
    /// context(↑ / ↓ 换文件、Ctrl/Cmd+C / A),F7 / Alt+←/→ 由栏根上的绑定落到这里。
    fn render(
        &self,
        dock: &WeakEntity<DiffDock>,
        focus: &FocusHandle,
        refresh: AnyElement,
        window: &Window,
        cx: &mut App,
    ) -> Div {
        let status = git_ui::commit_file_status(&self.file.status);
        let toolbar = toolbar_row()
            .child(file_heading(&self.file.path, Some(status)))
            .child(
                self.pane
                    .toolbar("git-dock-commit", ToolbarTail::Refresh(refresh), cx),
            );
        let body = self.pane.body(window, cx);
        let (next, prev) = (dock.clone(), dock.clone());
        let (alt_next, alt_prev) = (dock.clone(), dock.clone());
        let (next_change, prev_change) = (self.pane.state.clone(), self.pane.state.clone());
        self.pane
            .text_actions(div())
            .track_focus(focus)
            .key_context(COMMIT_DIFF_CONTEXT)
            .on_action(move |_: &GitCommitDiffNextFile, window, cx| {
                step_commit_file(&next, 1, window, cx)
            })
            .on_action(move |_: &GitCommitDiffPrevFile, window, cx| {
                step_commit_file(&prev, -1, window, cx)
            })
            .on_action(move |_: &GitDiffNextFile, window, cx| {
                step_commit_file(&alt_next, 1, window, cx)
            })
            .on_action(move |_: &GitDiffPrevFile, window, cx| {
                step_commit_file(&alt_prev, -1, window, cx)
            })
            .on_action(move |_: &GitDiffNextChange, _window, cx| jump_change(&next_change, 1, cx))
            .on_action(move |_: &GitDiffPrevChange, _window, cx| jump_change(&prev_change, -1, cx))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(toolbar)
            .child(body_frame(body))
    }
}

/// 提交文件形态的 ↑ / ↓ / Alt+←/→:按下那一刻栏里是哪个文件就从哪个起步(交给打开方的钩子,
/// 见 [`DockStep`])。钩子在栏的更新之外调 —— 它回头会经 [`dock_commit_file`] 改这个栏。
fn step_commit_file(dock: &WeakEntity<DiffDock>, delta: isize, window: &mut Window, cx: &mut App) {
    let Some(dock) = dock.upgrade() else {
        return;
    };
    let target = match &dock.read(cx).page {
        DockPage::Commit(page) => page.step.clone().map(|step| (step, page.file.path.clone())),
        DockPage::File(_) => None,
    };
    if let Some((step, path)) = target {
        step(&path, delta, window, cx);
    }
}

/// F7 / Shift+F7:跳到下一处 / 上一处改动(到头绕回,与单文件 diff 同一口径)。
fn jump_change(state: &Entity<DiffState>, delta: isize, cx: &mut App) {
    state.update(cx, |s, cx| {
        s.jump_by(delta);
        cx.notify();
    });
}

/// Git diff 吸附栏(见模块注释)。
pub struct DiffDock {
    store: Entity<AppStore>,
    /// 打开它的项目(入口那一刻记下):活动项目换了就关(见 Workspace 的 `dock_keeps`)
    project_id: Option<String>,
    page: DockPage,
    /// 正文的焦点:F7 / Alt+←/→ / ↑↓ / Ctrl+C/A / Esc 的 key context 都挂在它的容器上
    focus: FocusHandle,
    /// 打开前焦点在哪:✕ / Esc 关栏时还回去(那个元素此刻还在树上才还)
    return_focus: Option<WeakFocusHandle>,
    /// 被别处关上、退场时已经把焦点交出去了(见 `render`),别每帧再排一次
    focus_handed: bool,
}

impl DiffDock {
    fn new(store: Entity<AppStore>, request: DockRequest, cx: &mut Context<Self>) -> Self {
        let page = DockPage::build(&store, request, cx);
        Self {
            store,
            project_id: None,
            page,
            focus: cx.focus_handle(),
            return_focus: None,
            focus_handed: false,
        }
    }

    /// 是不是属于活动项目 `active`(入口没记下项目时不拦)。
    pub fn belongs_to(&self, active: Option<&str>) -> bool {
        self.project_id
            .as_deref()
            .is_none_or(|project| Some(project) == active)
    }

    /// 显示的是不是某个提交里的文件:是就给那个提交(详情栏换了提交 / 没了时据此关栏)。
    pub fn commit_hash(&self) -> Option<&str> {
        match &self.page {
            DockPage::Commit(page) => Some(&page.file.hash),
            DockPage::File(_) => None,
        }
    }

    /// 栏已经开着时再打开(见模块注释「两种形态」):同一形态原地换内容,换了形态换一页新的。
    fn show(&mut self, request: DockRequest, cx: &mut Context<Self>) {
        let rebuild = match (&mut self.page, request) {
            (
                DockPage::File(page),
                DockRequest::File {
                    repo,
                    files,
                    current,
                    hooks,
                },
            ) => {
                page.adopt(repo, files, current, hooks, cx);
                None
            }
            (DockPage::Commit(page), DockRequest::Commit { repo, file, step }) => {
                page.retarget(repo, file, step, cx);
                None
            }
            (_, request) => Some(request),
        };
        if let Some(request) = rebuild {
            self.page = DockPage::build(&self.store, request, cx);
        }
        // 标题、详情栏里高亮的那一行都跟着换
        cx.notify();
    }

    /// 打开之后交焦点。打开前焦点在别处就记下来(关栏时还回去);焦点本来就在栏里(原地换
    /// 内容)就留着上一回记的。弹窗 / 菜单这类覆盖物压着时不抢(与 diff 页签同一套判据)。
    fn take_focus(
        &mut self,
        previous: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(previous) = previous.filter(|handle| *handle != self.focus) {
            self.return_focus = Some(previous.downgrade());
        }
        if !crate::dialog_host::has_open(window, cx) && overlay::allows(overlay::Yield::ToOverlay) {
            window.focus(&self.focus, cx);
        }
    }

    /// 还是不是槽里眼下开着的那一个(退场中的为 `false`)。
    fn is_live(&self, cx: &Context<Self>) -> bool {
        let me = cx.entity_id();
        slot(cx).is_some_and(|slot| {
            slot.read(cx)
                .current
                .as_ref()
                .is_some_and(|dock| dock.entity_id() == me)
        })
    }

    /// 工具栏的「刷新」:静默重取眼下这一份。
    fn refresh(&self, cx: &mut App) {
        match &self.page {
            DockPage::File(page) => page.refresh(cx),
            DockPage::Commit(page) => page.refresh(cx),
        }
    }

    /// 仓库 `repo` 变了:更改列表那一形态落在这个仓库里就静默重取(块操作在途时 `refresh`
    /// 自己会让开)。
    fn on_repo_changed(&self, repo: &GitContext, cx: &mut App) {
        let DockPage::File(page) = &self.page else {
            return;
        };
        let (context, file) = page.current(cx);
        let project = self.project_id.as_deref().unwrap_or_default();
        if file_follows_repo(project, &context, &file.path, file.side, repo) {
            page.refresh(cx);
        }
    }

    /// 「在页签中打开」:拿眼下的仓库、文件序列与回调(更改列表那一形态)或提交与文件(提交
    /// 文件那一形态)开等价的 diff 页签,然后关栏。焦点由页签自己接(提交 diff 要先取文件列表,
    /// 这中间焦点由 `render` 里那条交给工作区眼前那一页)。
    fn open_in_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.clone();
        match &self.page {
            DockPage::File(page) => {
                let (repo, files, current, hooks) = {
                    let c = page.ctl.read(cx);
                    let hooks = FileDiffHooks {
                        on_changed: c.on_changed.clone(),
                        on_switch: c.on_switch.clone(),
                        reload_files: c.reload_files.clone(),
                    };
                    (c.context.clone(), c.files.clone(), c.current, hooks)
                };
                open_file_diff_with(store, repo, files, current, hooks, window, cx);
            }
            DockPage::Commit(page) => {
                let file = &page.file;
                open_commit_diff_loading(
                    store,
                    page.repo.clone(),
                    file.hash.clone(),
                    file.message.clone(),
                    Some(file.path.clone()),
                    window,
                    cx,
                )
                .detach();
            }
        }
        self.dismiss(cx);
    }

    /// ✕ / Esc:关栏。焦点在栏里就还回打开前所在的地方(那个元素此刻还在树上才还,否则交给
    /// 工作区眼前那一页)。
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus.contains_focused(window, cx) {
            let back = self
                .return_focus
                .as_ref()
                .and_then(WeakFocusHandle::upgrade)
                .filter(|handle| handle.is_rendered(window));
            match back {
                Some(handle) => window.focus(&handle, cx),
                None => crate::workbench_area::refocus_current_page(window, cx),
            }
            self.focus_handed = true;
        }
        self.dismiss(cx);
    }

    /// 从槽里摘掉自己(退场动画归 Workspace)。
    fn dismiss(&self, cx: &mut Context<Self>) {
        let me = cx.entity_id();
        if let Some(slot) = slot(cx) {
            slot.update(cx, |slot, cx| slot.close_if(me, cx));
        }
    }

    /// 标题、悬停提示与图标:与对应的 diff 页签同一套(见 `tab`)。
    fn heading(&self, cx: &App) -> (String, String, &'static [Shape]) {
        match &self.page {
            DockPage::File(page) => {
                let (repo, file) = page.current(cx);
                (
                    file_tab_title_on(&repo, &file.path, file.side),
                    file_tab_tip_on(&repo, &file.path, file.side),
                    ICON_DIFF,
                )
            }
            DockPage::Commit(page) => (
                commit_tab_title(&page.file.hash, &page.file.message),
                commit_tab_tip(&page.file.hash, &page.file.message),
                ICON_COMMIT,
            ),
        }
    }

    /// 标题栏:图标 + 页签标题(放不下就截断,悬停看完整的)+「在页签中打开」+ ✕。两颗按钮
    /// 不随标题收缩,栏被挤得很窄时也点得着。
    fn render_header(&self, cx: &mut Context<Self>) -> Div {
        let (title, tip, shape) = self.heading(cx);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.0))
            .h(px(HEADER_H))
            .pl(px(16.0))
            .pr(px(6.0))
            .border_b_1()
            .border_color(ui::border_subtle())
            .child(git_ui::icon(shape, git_ui::ICON_SIZE, ui::text_muted()))
            .child(
                div()
                    .id("git-dock-title")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(ui::font_px(13.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ui::text_primary())
                    .tip(tip)
                    .child(title),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(2.0))
                    .child(
                        icon_button(
                            "git-dock-open-tab",
                            ICON_OPEN_TAB,
                            t("diffModal", "dockOpenInTab"),
                            true,
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| this.open_in_tab(window, cx),
                        )),
                    )
                    .child(
                        icon_button(
                            "git-dock-close",
                            ICON_CLOSE,
                            t("diffModal", "dockClose"),
                            true,
                        )
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| this.close(window, cx)),
                        ),
                    ),
            )
    }
}

impl Render for DiffDock {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.is_live(cx) {
            self.focus_handed = false;
        } else if !self.focus_handed && self.focus.contains_focused(window, cx) {
            // 被 Workspace 关上(抽屉收起 / 换面板 / 换项目 / 换了提交)时焦点还在栏里:交给工作区
            // 眼前那一页,不跟着栏滑走(✕ / Esc / 在页签中打开各自交过了,走不到这里)。绘制期间
            // 改焦点不排下一帧(见 Workspace 的 `on_focus_lost`),延到这一轮之后
            self.focus_handed = true;
            window.defer(cx, |window, cx| {
                crate::workbench_area::refocus_current_page(window, cx)
            });
        }
        let this = cx.entity().downgrade();
        let refresh = {
            let this = this.clone();
            refresh_button("git-dock-refresh", move |cx| {
                let _ = this.update(cx, |dock, cx| dock.refresh(cx));
            })
        };
        let header = self.render_header(cx);
        let page = match &self.page {
            DockPage::File(page) => page.render(&self.focus, refresh, window, cx),
            DockPage::Commit(page) => page.render(&this, &self.focus, refresh, window, cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .key_context(DOCK_CONTEXT)
            .on_action(cx.listener(|this, _: &GitDiffDockClose, window, cx| this.close(window, cx)))
            .child(header)
            .child(page.flex_1().min_h(px(0.0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::diff::DiffSide;

    fn commit_file(hash: &str, path: &str) -> DockCommitFile {
        DockCommitFile {
            hash: hash.into(),
            message: "subject".into(),
            path: path.into(),
            old_path: None,
            status: "modified".into(),
        }
    }

    fn changed_file(path: &str) -> DiffFile {
        DiffFile {
            path: path.into(),
            old_path: None,
            side: DiffSide::Unstaged,
            status_label: "M".into(),
            hunk_actions: true,
        }
    }

    /// 同一时刻只有一个吸附栏:再打开在原地换内容(同一个实体)—— 同一提交换文件只换文件,
    /// 换成更改列表的文件换一页;详情栏高亮跟着走。关上之后槽空了,高亮也没了。入口记下的
    /// 项目在真正打开前就不是活动项目了(切走了)时不开。
    #[gpui::test]
    fn 再打开原地换内容且只认入口那一刻的项目(cx: &mut gpui::TestAppContext) {
        cx.skip_drawing();
        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        let root = std::env::temp_dir().join(format!(
            "mini-term-dock-missing-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let root = root.to_string_lossy().into_owned();
        let config = mt_config::AppConfig {
            projects: vec![
                mt_config::ProjectConfig::new("a", "a", &root),
                mt_config::ProjectConfig::new("b", "b", "/source-b"),
            ],
            last_active_project_id: Some("a".into()),
            ..Default::default()
        };
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let slot = cx.update(install_dock);
        let window = cx.add_window(|window, cx| {
            let empty = cx.new(|_| gpui::Empty);
            gpui_component::Root::new(empty, window, cx)
        });
        let repo = cx.update(|cx| crate::git::backend::project_context(store.read(cx), "a"));
        let open_commit = |path: &'static str, cx: &mut gpui::TestAppContext| {
            let (store, repo) = (store.clone(), repo.clone());
            cx.update_window(window.into(), move |_, window, cx| {
                dock_commit_file(store, repo, commit_file("h1", path), None, window, cx);
            })
            .unwrap();
            cx.run_until_parked();
        };

        open_commit("a.rs", cx);
        let first = cx
            .update(|cx| slot.read(cx).current().cloned())
            .expect("开了");
        cx.update(|cx| {
            assert_eq!(first.read(cx).commit_hash(), Some("h1"));
            assert_eq!(docked_commit_path("h1", cx).as_deref(), Some("a.rs"));
            assert_eq!(docked_commit_path("h2", cx), None, "别的提交不高亮");
            assert!(first.read(cx).belongs_to(Some("a")));
            assert!(!first.read(cx).belongs_to(Some("b")));
        });

        // 同一提交点另一个文件:还是那个栏,只换文件
        open_commit("b.rs", cx);
        cx.update(|cx| {
            let now = slot.read(cx).current().cloned().unwrap();
            assert_eq!(now.entity_id(), first.entity_id());
            assert_eq!(docked_commit_path("h1", cx).as_deref(), Some("b.rs"));
        });

        // 换成更改列表的文件:还是那个栏,换了一页
        {
            let (store, repo) = (store.clone(), repo.clone());
            cx.update_window(window.into(), move |_, window, cx| {
                dock_file_diff(
                    store,
                    repo,
                    vec![changed_file("c.rs")],
                    0,
                    FileDiffHooks::default(),
                    window,
                    cx,
                );
            })
            .unwrap();
            cx.run_until_parked();
        }
        cx.update(|cx| {
            let now = slot.read(cx).current().cloned().unwrap();
            assert_eq!(now.entity_id(), first.entity_id());
            assert_eq!(now.read(cx).commit_hash(), None);
            assert_eq!(docked_commit_path("h1", cx), None);
        });

        // 关上:槽空了
        cx.update(|cx| assert!(slot.update(cx, |slot, cx| slot.close(cx))));
        cx.update(|cx| {
            assert!(slot.read(cx).current().is_none());
            assert!(
                !slot.update(cx, |slot, cx| slot.close(cx)),
                "空着再关是 false"
            );
        });

        // 入口之后、真正打开之前切走了项目:不开
        {
            let (store, repo) = (store.clone(), repo.clone());
            cx.update_window(window.into(), move |_, window, cx| {
                dock_commit_file(
                    store.clone(),
                    repo,
                    commit_file("h1", "a.rs"),
                    None,
                    window,
                    cx,
                );
                store.update(cx, |store, _| store.active_project_id = Some("b".into()));
            })
            .unwrap();
            cx.run_until_parked();
        }
        cx.update(|cx| assert!(slot.read(cx).current().is_none()));
    }
}
