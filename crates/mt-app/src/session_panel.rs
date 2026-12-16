//! AI 历史面板(右侧抽屉)。对应 `src/components/SessionList.tsx`。
//!
//! ```text
//! 项目切换 ─→ refresh(force=false)
//!              ├─ background: mt_ai::sessions::get_ai_sessions(宿主,秒出)
//!              ├─ background: mt_ai::sessions::scan_session_lineage(分支边,树视图用)
//!              └─ background: mt_ai::sessions::get_wsl_ai_sessions(9P + 可能的 VM 冷启动)
//!                     ↓ 各自回主线程 setState,按时间戳降序混排
//! 右键一行 ─→ 查看 / 在当前终端恢复 / 新标签恢复 / 复制命令 / 删除
//! 树模式点一行 ─→ 已在跑就跳过去,没在跑就新终端 resume
//! 平铺模式点一行 ─→ 查看(与右键菜单第一项同一个动作)
//! ```
//!
//! # 过滤与分页
//!
//! 头部的过滤框按会话标题(树模式下连分支标题)子串与 agent 名(`claude` 或「Claude Code」)
//! 过滤,不分大小写([`session_matches_filter`])。三路来源本来就是**整表**拉进内存的,
//! 「每页 20 条」([`PAGE_SIZE`])只限制铺出去多少行 —— 所以过滤作用在全部已加载的会话上,
//! 结果照旧分页渲染。树模式下命中的子会话连同祖先链留下([`prune_session_tree`]),没命中
//! 的祖先画淡一档:树形不散,分支标题与连线前缀都与不过滤时同一套算法。过滤框里 Esc 先清空,
//! 已空则把焦点还给工作区;切项目时清空(另一个项目的会话里搜同一个词多半不是本意)。
//!
//! **三个慢函数必须丢后台**(看板技术债清单明示):`get_ai_session_content`、
//! `get_wsl_ai_sessions` 与 `scan_session_lineage` 原本靠 Tauri 命令层挪出主线程;
//! 现在是普通同步函数,WSL 冷启动秒级,落在 GPUI 主线程上就是整个窗口卡住。
//!
//! **惰性加载那道闸不许绕过**:`visible` / `stale` 双标记(收起时项目切换不去扫)
//! 是 GPUI 侧补的防线 —— 旧版收起时组件根本没挂载。分支边扫描同样挂在这道闸后面。
//!
//! # 来源三选一(唯一分流开关)
//!
//! [`crate::ssh_conn::session_source`] 是**唯一**判据(BB-b 接上):
//!
//! ```text
//! Remote(conn)  → 只走 mt_remote::ai_sessions([后台]);宿主 / lineage / WSL
//!                 三路一条都不发 —— 本地 `get_ai_sessions` 对远程 POSIX 路径
//!                 会去本机 `~/.claude/projects` 找同名编码目录,命中的是
//!                 **另一台机器**上同路径的会话
//! BrokenRemote  → 空表 + 断链提示。**绝不退回 Local**(同上,会把本机会话
//!                 贴到远程项目上)
//! Local         → 宿主 + lineage + 可选 WSL,三路并发,照旧
//! ```
//!
//! # 与旧版的偏差
//!
//! - 会话正文查看是**面板内预览**而不是独立弹窗(形态不同,动作齐全);
//! - **断链时多一句提示**(原版是静默空列表:它的 `ssh_remote_ai_sessions`
//!   在后端把断链吞成空表,前端看不出区别)。空列表配「一条会话都没有」会让人
//!   以为远端真没会话,而实情是连接被删了 —— 记为改良。
//!
//! # 与 [`crate::branch_family`] 的分工
//!
//! pane 右键「查看会话分支」的悬停家族面板是**另一个组件**:它挂在菜单的自绘
//! 子菜单挂载点上、取数口是 pane 自己的 `ai_session`、只画那一支家族。两边共用
//! 的是纯逻辑([`crate::session_branch`])与节点点击行为([`jump_to_session`])
//! —— 点同一种节点必须有同一种行为。
//!
//! # 删除会话
//!
//! ```text
//! 右键「删除会话」→ 在跑就拒绝 → [后台] 找全文件(plan)→ 确认框列出路径
//!   → 确定 → 再查一遍在跑 → [后台] 复核并删除(execute)→ 就地摘掉这一行
//! ```
//!
//! 直接删原始文件,不进回收站(与文件树的删除同一口径)。删完**就地摘行,不走
//! [`SessionPanel::refresh`]**:连删好几条短会话时,整表重拉会把滚动位置和
//! 「加载更多」翻出来的页数全丢掉。缓存由 `execute` 作废,重开面板读到的是新的。
//!
//! # git worktree 子项目的会话
//!
//! 各家 AI CLI 按启动目录归档会话,在 worktree 里跑的会话按项目根列不出来。本机来源
//! 因此对 `[项目自己] + 它的全部本机 worktree 后代项目` 逐路径并行查
//! `get_ai_sessions`,再由 [`merge_session_lists`] 合成一张表(按 `(agent, id)` 去重,
//! 重复时留 worktree / 更深那一层的,详见该函数):
//!
//! ```text
//! 活动项目 P ──→ session_query_paths → [P, W1, W2 …](worktree 子项目,不含 SSH 远程的)
//!                  └─ [后台] 逐路径 get_ai_sessions ──→ merge_session_lists ──→ host
//! ```
//!
//! - 每行带自己的查询路径(`AiSession::project_path`):预览 / 删除按它定位文件,
//!   续接(终端 / GUI)起在它那里,但 pane 仍归活动项目 P;
//! - 来自 worktree 的行在时间那一行尾部画一个 worktree 标记(名字 + 悬停看完整路径);
//! - 查询路径集合变了(切项目,或 worktree 子项目被加 / 删)就重拉,不只看 P 的路径;
//! - **只扩本机列表**:WSL 来源、SSH 远程来源与分支边扫描仍只按 P 自己的路径查
//!   (worktree 里的 CLI 原生 fork 在树视图里显示为独立的根;mini-term 自记账的 fork 边
//!   不受影响)。

use gpui::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, ParentElement, Pixels, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement, Styled, Subscription, Task, Window, div,
    prelude::FluentBuilder, px,
};
use gpui_component::ActiveTheme as _;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::{Scrollbar, ScrollbarMode};
use gpui_component::text::{TextView, TextViewStyle};
use mt_ai::sessions::{AiSession, AiSessionMessage, LineageEdge, SessionDeleteError};
use mt_app_core::worktree_sessions::{
    SessionQueryPath, merge_session_lists, session_query_paths, worktree_query_of, worktree_source,
};
use mt_config::SshConnection;
use mt_ui::icons::vector::VectorIcon;
use mt_ui::icons::{AiVendor, BrandIcon, StatusDot};
use mt_ui::tooltip::TooltipExt as _;
use mt_ui::wave::WaveExt as _;

use crate::file_viewer::{CodeCopyFeedback, code_copy_actions};
use crate::i18n::{t, tr};
use crate::menu;
use crate::motion_kit::{KeyedSwap, PushAxis, push_pair};
use crate::notify::ToastKind;
use crate::prompt::{Confirm, show_alert};
use crate::session_branch::{
    TreeNode, build_session_tree, flatten_session_tree, merge_lineage_edges, prune_session_tree,
    single_line_title,
};
use crate::store::{AppStore, StoreEvent};
use crate::toast;
use crate::tree::{AiSessionRef, StatusLight};
use crate::ui;

/// 一页多少条(与旧版 `PAGE_SIZE` 同值)。
const PAGE_SIZE: usize = 20;

/// 会话正文一屏渲染多少条消息。
///
/// **不是观感取舍,是硬约束**:每条消息的正文是一个 [`TextView`],首帧那次
/// markdown 解析(含代码块高亮)是**同步**跑在主线程上的(组件只把后续更新
/// 丢后台),且每个 TextView 常驻一前一后两个 task。一个长会话上千条消息全铺
/// 出去就是开面板即卡窗口 —— 所以按页给,底下留「加载更多」。
const PREVIEW_PAGE_SIZE: usize = 40;

/// 溢出多少才算「真溢出」(值来自 `ScrollHandle::max_offset`)。
///
/// 同 `menu.rs::SCROLLBAR_EPSILON`:内容高与容器高分两路算,小数取整可能差出零点几像素,
/// 按 0 判会在刚好一屏时误留右侧空槽与轨道。
const SCROLLBAR_EPSILON: Pixels = px(1.0);

/// 常显纵向滚动条的轨道宽(`gpui_component::scroll::Scrollbar` 整宽为
/// `THUMB_ACTIVE_INSET * 2 + THUMB_ACTIVE_WIDTH = 16px`,同 `menu.rs::SCROLLBAR_GUTTER`)。
const SCROLLBAR_GUTTER_PX: f32 = 16.0;

/// 对话明细左右默认内边距,以及滚动条出现时右侧让位边距(16px 轨道 + 4px 呼吸缝隙,
/// 避免轨道压住消息卡片圆角与右上角「复制」按钮)。
const PREVIEW_PAD_X: Pixels = px(10.0);
const PREVIEW_SCROLLBAR_PAD_RIGHT: Pixels = px(SCROLLBAR_GUTTER_PX + 4.0);

/// 会话列表左右默认内边距,以及滚动条出现时右侧让位边距(16px 轨道 + 2px 缝隙)。
const LIST_PAD_X: Pixels = px(6.0);
const LIST_SCROLLBAR_PAD_RIGHT: Pixels = px(SCROLLBAR_GUTTER_PX + 2.0);

fn is_overflow_y(max_offset_y: Pixels) -> bool {
    max_offset_y > SCROLLBAR_EPSILON
}

fn is_scroll_overflowing(handle: &ScrollHandle) -> bool {
    is_overflow_y(handle.max_offset().y)
}

fn preview_body_id(scroll_key: u64) -> SharedString {
    SharedString::from(format!("session-preview-body-{scroll_key}"))
}

fn preview_scrollbar_id(scroll_key: u64) -> SharedString {
    SharedString::from(format!("session-preview-scrollbar-{scroll_key}"))
}

/// 把可纵向滚动的内容容器包进带常显可拖动滚动条的壳。
///
/// - 外层必须 `.flex_1().min_h(px(0.0))`:缺少 `min_h(0)` 时 flex 子项会按内容撑高,
///   把顶栏挤扁并废掉内部滚动;
/// - 只有真实溢出(`max_offset().y > SCROLLBAR_EPSILON`)时才叠加 `Scrollbar` 并把右侧
///   边距让给轨道,不满一屏时不画轨道也不留空槽;
/// - `max_offset()` 来自上一帧的排版结果:交互层(`interactive = true`)在内容之后挂
///   一片零开销 `canvas` 探针,本帧 prepaint 后若溢出态相对本帧翻转(加载完成、点「加载
///   更多」、过滤词变化或窗口缩放),约下一帧补刷一次即同步;退场动画层不挂探针;
/// - 显式 `.mode(ScrollbarMode::Always)`:长对话打开即可直接看到并按住拖动,不依赖系统
///   「自动隐藏滚动条」或先滚一下滚轮才现身。
#[allow(clippy::too_many_arguments)]
fn scroll_body_with_bar(
    content: gpui::Stateful<gpui::Div>,
    handle: &ScrollHandle,
    scrollbar_id: impl Into<ElementId>,
    base_pad_left: Pixels,
    base_pad_right: Pixels,
    overflow_pad_right: Pixels,
    interactive: bool,
    cx: &Context<SessionPanel>,
) -> gpui::Div {
    let overflowing = is_scroll_overflowing(handle);
    let body = content
        .size_full()
        .overflow_y_scroll()
        .track_scroll(handle)
        .pl(base_pad_left)
        .pr(if overflowing {
            overflow_pad_right
        } else {
            base_pad_right
        });
    let mut shell = div().relative().flex_1().min_h(px(0.0)).child(body);
    if interactive {
        let probe_handle = handle.clone();
        let panel = cx.entity();
        shell = shell.child(
            gpui::canvas(
                move |_bounds, _window, cx| {
                    if is_scroll_overflowing(&probe_handle) != overflowing {
                        let panel = panel.clone();
                        cx.defer(move |cx| {
                            panel.update(cx, |_, cx| cx.notify());
                        });
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .w_0()
            .h_0(),
        );
    }
    if overflowing {
        let scrollbar_id: ElementId = scrollbar_id.into();
        let debug_tag = scrollbar_id.to_string();
        shell = shell.child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .bottom_0()
                .debug_selector(move || debug_tag.clone())
                .child(
                    Scrollbar::vertical(handle)
                        .id(scrollbar_id)
                        .mode(ScrollbarMode::Always)
                        .viewport_from_layout(),
                ),
        );
    }
    shell
}

/// 该会话对应的 resume 命令;不支持续接的 agent / id 形态异常返回 `None`。
///
/// 模板、识别口径与 id 白名单都在 [`mt_ai::agent`](与启动自动续接共用一套):
/// sessionId 会被原样拼进写进 PTY 的命令行,两个来源 —— 持久化布局与会话记录
/// 文件内容 —— 都不是可信输入。
fn session_resume_command(session: &AiSession) -> Option<String> {
    mt_ai::agent::resume_command(Some(&session.session_type), &session.id)
}

/// 点一个会话节点该发生什么。对应 `src/utils/sessionJump.ts::jumpToSession`。
///
/// ```text
/// live 存在   → 切项目 + 激活那个 pane
/// live 不存在 →
///   ├─ 会话来自 WSL / 远程 → 提示「无法在本机恢复」,不做任何事
///   ├─ agent 无 resume 能力 → 静默不做
///   └─ 否则 → 新开终端 + 写 resume 命令 + 回写会话身份
/// ```
///
/// **自由函数**而不是 [`SessionPanel`] 的方法:分支树视图(本面板)与
/// pane 右键的悬停家族面板([`crate::branch_family`])是两个组件、点同一种节点,
/// 行为必须逐字相同。返回的 `Task` 由调用方持有 —— 丢掉就等于取消。
pub(crate) fn jump_to_session(
    store: &Entity<AppStore>,
    session: AiSession,
    window: &mut Window,
    cx: &mut App,
) -> Task<()> {
    // 优先检查是否已在某个 GUI Agent Session 标签中活跃
    if let Some((project_id, sid, _)) = store.read(cx).find_live_agent_session(&session.id) {
        store.update(cx, |store, cx| {
            store.open_agent_pane(&project_id, sid, None, window, cx);
        });
        crate::workbench_area::activate_terminal_page(window, cx);
        crate::project_list::reveal(&project_id, cx);
        return Task::ready(());
    }
    if let Some((project_id, pane_id, _)) = store.read(cx).find_live_session_pane(&session.id) {
        store.update(cx, |store, cx| {
            store.set_active_project(&project_id, cx);
            store.activate_pane(&project_id, &pane_id, window, cx);
        });
        crate::workbench_area::activate_terminal_page(window, cx);
        // 会话可能活在别的项目里,跳过去之后「项目」块要看得见它
        crate::project_list::reveal(&project_id, cx);
        return Task::ready(());
    }

    // WSL / SSH 远程来源的会话记录在别的机器/发行版里,本地 resume 恢复不了。
    // 走 toast(原版 `pushNotification`,kind `wsl-info`)—— Q 批写这段时
    // mt-app 还没有 toast 体系,退而用通用提示框;Z 批的 `toast.rs` 到位后回换,
    // 与原版同形(不打断、右下角自动消失)。
    if session.wsl_distro.is_some() || session.ssh_connection_id.is_some() {
        let (project_id, project_name) = store
            .read(cx)
            .active_project()
            .map(|p| (p.id.clone(), p.name.clone()))
            .unwrap_or_default();
        toast::push_message(
            ToastKind::WslInfo,
            project_id,
            project_name,
            t("sessionList", "branchTree.remoteResumeUnsupported").to_string(),
            cx,
        );
        return Task::ready(());
    }

    let Some(command) = session_resume_command(&session) else {
        // opencode 之类没有 resume 能力的 agent:静默不做
        return Task::ready(());
    };
    // 会话面板里来自 worktree 子项目的行:按 worktree 目录续接(pane 仍归活动项目)
    let worktree_dir = store
        .read(cx)
        .active_project()
        .and_then(|p| worktree_source(&session, Some(&p.path)))
        .map(str::to_string);
    resume_in_new_terminal(store, session, command, worktree_dir, window, cx)
}

/// 新开一个终端、写入 resume 命令、把会话身份当场回写到 pane。pane 落在**活动项目**里。
///
/// 终端起在哪:要反查 cwd 的 agent(claude)先按会话 id 反查记录里的启动目录,反查不到
/// (以及别家)用 `fallback_cwd`;`fallback_cwd` 为 `None` = 项目根(新终端的缺省目录)。
/// 会话面板里来自 git worktree 子项目的行把 worktree 路径作 `fallback_cwd` 传进来 ——
/// grok / pi / omp 按 cwd 分桶,不在那个目录里起就续接不上。
fn resume_in_new_terminal(
    store: &Entity<AppStore>,
    session: AiSession,
    command: String,
    fallback_cwd: Option<String>,
    window: &mut Window,
    cx: &mut App,
) -> Task<()> {
    let Some(project_id) = store.read(cx).active_project_id.clone() else {
        return Task::ready(());
    };
    let anchor = store.read(cx).active_pane_id(&project_id);
    // `claude --resume` 只认「启动目录」对应的会话桶:子目录里起的会话在项目根
    // 恢复会报 `No conversation found`,先反查记录的 cwd。codex 不按目录分桶;
    // grok 虽按 cwd 分桶,但列表只捞「解码目录名全等于查询路径」的会话
    // (各家口径见 `mt_ai::CwdBucket`)。
    // 反查是**同步磁盘遍历**,跳转路径上照样丢后台。
    let needs_cwd =
        mt_ai::AgentKind::parse(&session.session_type).is_some_and(|k| k.looks_up_session_cwd());
    let session_id = session.id.clone();
    let store = store.clone();
    window.spawn(cx, async move |cx| {
        let looked_up = if needs_cwd {
            cx.background_executor()
                .spawn(async move { mt_ai::sessions::lookup_ai_session_cwd(session_id) })
                .await
        } else {
            None
        };
        let cwd = looked_up.or(fallback_cwd);
        let _ = cx.update(|window, cx| {
            store.update(cx, |store, cx| {
                // 用**返回的那个 pane**,不能事后再取活动 pane:焦点还没落下去
                let Some(pane_id) =
                    store.new_terminal_with_cwd(&project_id, None, anchor, cwd.clone(), window, cx)
                else {
                    return;
                };
                store.write_to_pane(&project_id, &pane_id, &format!("{command}\r"), cx);
                // 恢复出的会话身份**当场**写回 pane,不等 hook ——
                // codex resume 不会重新上报 SessionStart
                store.set_pane_ai_session(
                    &project_id,
                    &pane_id,
                    AiSessionRef {
                        agent: Some(session.session_type.clone()),
                        session_id: session.id.clone(),
                        cwd,
                    },
                    cx,
                );
                store.focus_pane(&project_id, &pane_id, window, cx);
            });
            crate::workbench_area::activate_terminal_page(window, cx);
        });
    })
}

/// 项目是否有 WSL 会话来源:UNC 形态的 WSL 根项目,或显式配置了发行版。
///
/// (`mt_ai` 的 `parse_wsl_unc` 目前是 crate 私有,这里按前缀判一道;
/// 见交付说明的「接线需求」。)
fn has_wsl_source(path: &str, distro: Option<&str>) -> bool {
    if distro.is_some_and(|d| !d.is_empty()) {
        return true;
    }
    let lower = path.to_ascii_lowercase().replace('/', "\\");
    lower.starts_with("\\\\wsl$\\") || lower.starts_with("\\\\wsl.localhost\\")
}

/// 活动项目这一次要查的路径(见模块注释「git worktree 子项目的会话」);没有活动项目
/// 为空表。
fn query_plan(store: &AppStore) -> Vec<SessionQueryPath> {
    store
        .active_project()
        .map(|p| session_query_paths(store.projects(), &p.id))
        .unwrap_or_default()
}

/// 两次查询的**路径**是否一样(名字不算:worktree 子项目改个名不必重扫磁盘)。
fn same_query_paths(a: &[SessionQueryPath], b: &[SessionQueryPath]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.path == y.path)
}

/// 过滤框里的词规整成匹配用的形态:去首尾空白、转小写;空 = 不过滤。
fn filter_needle(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_lowercase())
}

/// 一条会话过不过得了过滤(`needle` 已经过 [`filter_needle`] 小写化):标题、树模式下的
/// 分支标题、agent 名任一含有过滤词就算命中。agent 认规范标识(`claude`)与展示名
/// (`Claude Code`)两种写法 —— 行上画的是品牌图标,用户记得的多半是展示名。
fn session_matches_filter(
    needle: &str,
    title: &str,
    branch_title: Option<&str>,
    session_type: &str,
) -> bool {
    let contains = |text: &str| text.to_lowercase().contains(needle);
    if contains(title) || branch_title.is_some_and(contains) || contains(session_type) {
        return true;
    }
    mt_ai::AgentKind::parse(session_type).is_some_and(|kind| contains(kind.spec().label))
}

/// ISO 8601 → 「刚刚 / n 分钟前 / n 小时前 / n 天前 / 月-日」。
fn format_time(iso: &str) -> String {
    let Ok(ts) = chrono::DateTime::parse_from_rfc3339(iso) else {
        return String::new();
    };
    let now = chrono::Local::now();
    let minutes = (now.timestamp() - ts.timestamp()) / 60;
    if minutes < 1 {
        return t("sessionList", "time.justNow").to_string();
    }
    if minutes < 60 {
        return tr!("sessionList", "time.minutesAgo", n = minutes);
    }
    let hours = minutes / 60;
    if hours < 24 {
        return tr!("sessionList", "time.hoursAgo", n = hours);
    }
    let days = hours / 24;
    if days < 7 {
        return tr!("sessionList", "time.daysAgo", n = days);
    }
    let local = ts.with_timezone(&chrono::Local);
    use chrono::Datelike;
    if local.year() == now.year() {
        tr!(
            "sessionList",
            "time.monthDay",
            m = local.month(),
            d = local.day()
        )
    } else {
        format!("{}/{}/{}", local.year(), local.month(), local.day())
    }
}

/// 消息头那一行的时间(ISO 8601 → 本地时钟 `月-日 时:分:秒`)。
///
/// 会话列表那边给的是「几分钟前」(找会话用),正文里要的是**绝对时刻** ——
/// 看一段对话是什么时候发生的、两条之间隔了多久,相对时间答不了。带秒是因为
/// 相邻消息常落在同一分钟内。
///
/// 时间戳解析不出来(远古记录 / 字段缺失)返回 `None`,那条就不显示时间 ——
/// 宁可少一行灰字,也不显示 `1970-01-01`。
fn format_message_time(iso: &str) -> Option<String> {
    let ts = chrono::DateTime::parse_from_rfc3339(iso.trim()).ok()?;
    Some(
        ts.with_timezone(&chrono::Local)
            .format("%m-%d %H:%M:%S")
            .to_string(),
    )
}

/// 会话正文的富文本排版。取自 [`crate::file_viewer`] 的 markdown 预览那份,
/// 按抽屉里的 12px 正文重新定基准(那边是 14px 的文档视图)。
fn preview_text_style(cx: &mut App) -> TextViewStyle {
    let mut code_block = gpui::StyleRefinement::default();
    {
        let text = &mut code_block.text;
        text.font_size = Some(ui::font_px(11.0).into());
        text.line_height = Some(gpui::relative(1.5).into());
    }
    // 代码块右上角常驻复制按钮(与 md 预览同一颗),正文让出那一行
    let code_block = crate::file_viewer::reserve_code_actions_space(code_block);
    TextViewStyle {
        highlight_theme: cx.theme().highlight_theme.clone(),
        is_dark: cx.theme().mode.is_dark(),
        heading_base_font_size: ui::font_px(12.0),
        // 抽屉窄,段距按文档视图的 1rem 给会把一条消息撑得很散
        paragraph_gap: gpui::rems(0.5),
        code_block,
        // 行内 code 与 md 预览同一口径(--accent 橙字 + --bg-elevated 底),
        // 走 0.6.2 的 inline_code 钩子而不是改全局 accent
        inline_code: gpui::HighlightStyle {
            color: Some(ui::accent()),
            background_color: Some(ui::bg_elevated()),
            ..Default::default()
        },
        ..Default::default()
    }
    .heading_font_size(|level, base| match level {
        1 => base * 1.4,
        2 => base * 1.2,
        3 => base * 1.1,
        _ => base,
    })
}

/// 会话正文预览的一次加载。
struct Preview {
    /// 会话 id。只用于给每条消息的 [`TextView`] 拼稳定且**跨会话不撞**的
    /// element id —— 光按序号编的话,换一个会话看会命中上一个会话同序号那条
    /// 的缓存状态,首帧显示的是别人的正文。
    session_id: String,
    /// 单调递增的预览实例序号:给正文滚动容器与滚动条拼跨次打开不撞的 element id,
    /// 防止复用上一次的 `ScrollbarState`(拖动 / 悬停 / last_scroll_offset)。
    scroll_key: u64,
    /// 预览正文的滚动位置句柄。挂在单次 `Preview` 上:
    /// - 新开会话 / 重开同一会话时新建句柄,天然从顶部起看;
    /// - 点「加载更多」或切抽屉页签(`会话` ↔ `Git`)后仍归同一份预览,进度不丢失;
    /// - 返回动画里 `preview_exit` 带着原句柄平滑退场,不会闪回顶部。
    scroll: ScrollHandle,
    title: String,
    loading: bool,
    error: Option<String>,
    messages: Vec<AiSessionMessage>,
    /// 与 `messages` 同下标的安全渲染副本；复制动作仍使用原始正文。
    rendered_messages: Vec<String>,
    /// 已铺出去的条数(见 [`PREVIEW_PAGE_SIZE`])。
    shown: usize,
    /// 可复制的 resume 命令(拼不出来则为 None)。
    command: Option<String>,
}

impl Preview {
    /// 收下这一次加载的结果。成败互斥:成功要把错误清掉,失败留着已有的正文不动。
    fn apply_loaded(&mut self, result: Result<(Vec<AiSessionMessage>, Vec<String>), String>) {
        self.loading = false;
        match result {
            Ok((messages, rendered_messages)) => {
                self.error = None;
                self.messages = messages;
                self.rendered_messages = rendered_messages;
            }
            Err(err) => self.error = Some(err),
        }
    }

    /// 「复制全文」的文本:整份对话按 `角色 · 时间` + 正文平铺。
    ///
    /// 逐条选中复制是 [`TextView`] 的能力,但它的选区**只在单个 TextView 内**
    /// (选区坐标是相对自己 bounds 算的),跨消息拖不出来 —— 整份对话只能由
    /// 这里拼。
    fn all_text(&self) -> String {
        self.messages
            .iter()
            .map(|m| {
                let role = if m.role == "user" { "User" } else { "Assistant" };
                match format_message_time(&m.timestamp) {
                    Some(time) => format!("{role} · {time}\n{}", m.content),
                    None => format!("{role}\n{}", m.content),
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

/// 确认框里的会话标题最多显示多少个字符。
const DELETE_TITLE_MAX_CHARS: usize = 60;

/// 确认框里的会话标题:第一个非空行,过长截断。标题取自用户消息,可能是一大段多行文字,
/// 原样塞进去会把确认语挤没(确认框的正文按 `\n` 分行)。
fn delete_title_preview(title: &str) -> String {
    let line = title
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    if line.chars().count() <= DELETE_TITLE_MAX_CHARS {
        return line.to_string();
    }
    let mut preview: String = line.chars().take(DELETE_TITLE_MAX_CHARS).collect();
    preview.push('…');
    preview
}

/// 确认框正文:删的是什么、范围多大,以及「可能还有 AI 在用」的提醒。
fn delete_confirm_message(
    session: &AiSession,
    remote_name: Option<&str>,
    recently_written: bool,
    unidentified_panes: usize,
) -> String {
    let title = delete_title_preview(&session.title);
    let mut message = match remote_name {
        Some(name) => tr!(
            "sessionList",
            "deleteSession.messageRemote",
            title = title,
            name = name
        ),
        None => tr!("sessionList", "deleteSession.message", title = title),
    };
    if recently_written {
        message.push('\n');
        message.push_str(t("sessionList", "deleteSession.recentWrite"));
    }
    if unidentified_panes > 0 {
        let agent = mt_ai::AgentKind::parse(&session.session_type)
            .map_or(session.session_type.as_str(), |kind| kind.spec().label);
        message.push('\n');
        message.push_str(&tr!(
            "sessionList",
            "deleteSession.unidentifiedAi",
            count = unidentified_panes,
            agent = agent
        ));
    }
    message
}

/// 确认框的补充行:要删的路径,以及哪些东西连带着没 / 不会没。
fn delete_confirm_details(
    session: &AiSession,
    paths: &[(String, bool)],
    forks: usize,
) -> Vec<String> {
    let mut lines = vec![t("sessionList", "deleteSession.pathsHeader").to_string()];
    for (path, is_dir) in paths {
        let suffix = if *is_dir {
            t("sessionList", "deleteSession.dirSuffix")
        } else {
            ""
        };
        lines.push(format!("• {path}{suffix}"));
    }
    if mt_ai::AgentKind::parse(&session.session_type) == Some(mt_ai::AgentKind::Pi) {
        lines.push(t("sessionList", "deleteSession.piBranches").to_string());
    }
    if forks > 0 {
        lines.push(tr!("sessionList", "deleteSession.forksKept", count = forks));
    }
    lines.push(t("sessionList", "deleteSession.usageKept").to_string());
    lines
}

fn delete_error_message(err: &SessionDeleteError) -> String {
    match err {
        SessionDeleteError::InvalidId => t("sessionList", "deleteSession.errInvalidId").to_string(),
        SessionDeleteError::Unsupported => {
            t("sessionList", "deleteSession.errUnsupported").to_string()
        }
        SessionDeleteError::NotFound => t("sessionList", "deleteSession.errNotFound").to_string(),
        SessionDeleteError::Unsafe(path) => {
            tr!("sessionList", "deleteSession.errUnsafe", path = path)
        }
        SessionDeleteError::Changed(path) => {
            tr!("sessionList", "deleteSession.errChanged", path = path)
        }
        SessionDeleteError::Io { path, message } => format!("{path}\n{message}"),
        SessionDeleteError::Remote(message) => message.clone(),
    }
}

/// 一次删除的计划。本机 / WSL 走 `mt_ai`,SSH 远程走 `mt_remote`;确认框与执行共用。
#[derive(Clone)]
enum DeletePlan {
    Local(mt_ai::sessions::SessionDeletePlan),
    Remote(Box<SshConnection>, mt_remote::RemoteSessionDeletePlan),
}

impl DeletePlan {
    /// 要删的路径 + 是否整个目录。
    fn paths(&self) -> Vec<(String, bool)> {
        match self {
            Self::Local(plan) => plan
                .targets
                .iter()
                .map(|t| (t.path.to_string_lossy().into_owned(), t.is_dir))
                .collect(),
            Self::Remote(_, plan) => plan
                .targets
                .iter()
                .map(|t| (t.path.clone(), t.is_dir))
                .collect(),
        }
    }

    fn recently_written(&self) -> bool {
        match self {
            Self::Local(plan) => plan.recently_written,
            Self::Remote(_, plan) => plan.recently_written,
        }
    }

    fn remote_name(&self) -> Option<&str> {
        match self {
            Self::Local(_) => None,
            Self::Remote(conn, _) => Some(&conn.name),
        }
    }

    /// **阻塞**,丢后台。
    fn execute(&self) -> Result<(), SessionDeleteError> {
        match self {
            Self::Local(plan) => mt_ai::sessions::execute_session_delete(plan),
            Self::Remote(conn, plan) => mt_remote::execute_remote_session_delete(conn, plan),
        }
    }
}

/// 平铺 / 分支树两种视图。取值与 `AppConfig::session_list_view` 的字面量同。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ViewMode {
    Flat,
    Tree,
}

impl ViewMode {
    fn key(self) -> &'static str {
        match self {
            Self::Flat => "flat",
            Self::Tree => "tree",
        }
    }

    fn toggled(self) -> Self {
        match self {
            Self::Flat => Self::Tree,
            Self::Tree => Self::Flat,
        }
    }
}

/// 列表里的一行。**两模式共用同一套行渲染**,见 [`SessionPanel::rows`]。
struct ListRow {
    session: AiSession,
    /// 树连线前缀;平铺为空串。
    prefix: String,
    /// 显示标题:树模式下的分支取分支标题,其余是会话标题。
    title: String,
    /// 过滤时为了保住树形才留下的祖先(自己没命中),画淡一档。
    context_only: bool,
}

pub struct SessionPanel {
    store: Entity<AppStore>,
    /// 上次拉取用的项目路径(活动项目自己的)。会话行没带查询路径时按它定位。
    project_path: Option<String>,
    /// 上次拉取用的全部查询路径:活动项目自己 + 它的本机 worktree 后代
    /// (见模块注释「git worktree 子项目的会话」)。路径集合一变就重拉;行尾的
    /// worktree 标记也按它查名字。SSH 远程项目只有它自己一项。
    query_paths: Vec<SessionQueryPath>,
    /// 头部的过滤框(见模块注释「过滤与分页」)。
    filter: Entity<InputState>,
    host: Vec<AiSession>,
    wsl: Vec<AiSession>,
    /// 磁盘扫描出来的分支边。树视图的数据面,平铺不消费。
    lineage: Vec<LineageEdge>,
    /// 自记账边(`AppConfig::session_lineage`)。本面板**只读**;
    /// 写入端是 pane 右键的「分支会话到新分屏」
    /// (`pane_actions::fork_pane_session` → `AppStore::consume_pending_fork`)。
    bookkept: Vec<LineageEdge>,
    loading: bool,
    wsl_loading: bool,
    display_count: usize,
    /// 平铺 / 树。**存本地态而不是每次 render 去读 config** ——
    /// 面板已经 `cx.observe(&store)`,读 config 会让每次 store 变化都重算。
    view: ViewMode,
    /// 请求序号:项目切换后旧请求(尤其是慢的 WSL)返回时不得覆盖新项目的列表。
    request_id: u64,
    /// 抽屉是否展开。旧版 `SessionList` 挂在 `RightDrawer` 里,收起时压根不挂载,
    /// 自然也不会去扫会话 —— 这里是常驻实体,只能自己记一份可见性。
    visible: bool,
    /// 关着的时候项目切过 → 打开时补拉一次。
    stale: bool,
    /// 抽屉关闭期间收到过仅影响渲染的 store 事件 → 重新打开时补一次 `cx.notify()`。
    dirty_while_hidden: bool,
    /// 当前项目是 SSH 远程项目(转圈提示要区分 WSL 与远程两种来源)。
    remote: bool,
    /// 断链的远程项目:列表恒空,头部给一句断链提示。
    remote_broken: bool,
    preview: Option<Preview>,
    /// 每次打开预览递增,传给 [`Preview::scroll_key`]。
    preview_seq: u64,
    /// 正文代码块「复制」按钮刚复制过哪一块(见 `file_viewer::code_copy`)。
    code_copy: Entity<CodeCopyFeedback>,
    /// 「列表 ↔ 详情」下钻的横向 push:进详情内容向左推,返回向右推(`motion_kit`,
    /// [`mt_ui::motion::PANEL_SWAP`])。键 = 详情开着没有。
    drill: KeyedSwap<bool>,
    /// 刚返回时那一份详情:返回动画里它还要作为出场层画最后一程,播完即丢。
    preview_exit: Option<Preview>,
    /// 列表的滚动位置。放句柄里:看详情时列表不在树上,元素自带的滚动状态会随之丢掉,
    /// 返回之后得回到原来那一屏。
    list_scroll: ScrollHandle,
    /// 正文加载。不放 `_tasks`:那边只进不换,旧任务迟到时回写的是**当前**那份预览
    /// (打开 A → 返回 → 打开 B,A 晚回来就是 B 的标题配 A 的正文)。这里每次打开
    /// 覆盖、返回与刷新置空,丢掉句柄即取消回写。已经在跑的同步读取停不下来,
    /// 读完结果也没有人收。
    preview_task: Option<Task<()>>,
    _tasks: Vec<Task<()>>,
    /// 删除流程在途(找文件 / 真删)。同一时间只走一单,头部转圈。
    delete_busy: bool,
    /// 不放 `_tasks`:那边刷新时整个清掉,用户点过确定的删除不能被一次刷新取消。
    _delete_task: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl SessionPanel {
    pub fn new(store: Entity<AppStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // 仅订阅本面板渲染真正依赖的 store 事件;抽屉收起时不触发空重绘,等展开再补刷
        cx.subscribe(&store, |this: &mut Self, _, event: &StoreEvent, cx| {
            // 扫描范围变了(设置里停用 / 启用某家):列表要按新范围重拉。mt-ai 那边的
            // 缓存已随范围作废,这里不必 force;收着的时候照旧只记一笔,打开时补拉
            if event.touches_session_scan() {
                if this.visible {
                    this.refresh(false, cx);
                    cx.notify();
                } else {
                    this.stale = true;
                }
                return;
            }
            if !event.touches_session_panel() {
                return;
            }
            if this.visible {
                cx.notify();
            } else {
                this.dirty_while_hidden = true;
            }
        })
        .detach();
        let filter = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t("sessionList", "filterPlaceholder"))
        });
        // 过滤词一变,分页从头算(上一个词「加载更多」翻出来的页数对新结果没有意义)
        let filter_sub = cx.subscribe(&filter, |this: &mut Self, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.display_count = PAGE_SIZE;
                cx.notify();
            }
        });
        // 项目切了、或它的 worktree 子项目增减了(查询路径集合变了)才重拉。比对只在
        // 活动项目 / 项目表可能变了时做(`StoreEvent::touches_active_project`),不再被
        // OSC 标题 / AI 状态叫醒。
        // 走 `subscribe_in`:切项目时要清空过滤框,`set_value` 要 `&mut Window`
        let store_sub = cx.subscribe_in(
            &store,
            window,
            |this: &mut Self, _, event: &StoreEvent, window, cx| {
                if !event.touches_active_project() {
                    return;
                }
                let plan = query_plan(this.store.read(cx));
                if same_query_paths(&plan, &this.query_paths) {
                    // 路径没变、只是 worktree 子项目改了名:换上新名字,不必重拉
                    if plan != this.query_paths {
                        this.query_paths = plan;
                        if this.visible {
                            cx.notify();
                        } else {
                            this.dirty_while_hidden = true;
                        }
                    }
                    return;
                }
                // 换了项目才清过滤框;同一个项目只是多 / 少了 worktree 时过滤词照留
                let path = plan.first().map(|q| q.path.as_str());
                if path != this.project_path.as_deref() && !this.filter.read(cx).value().is_empty()
                {
                    this.filter
                        .update(cx, |state, cx| state.set_value("", window, cx));
                }
                if this.visible {
                    this.refresh(false, cx);
                    cx.notify();
                } else {
                    // 收着的时候不去扫:WSL 那一路要冷启动整台 VM,不该由「切了个
                    // 项目」触发(旧版收起时组件根本没挂载)
                    this.stale = true;
                    this.dirty_while_hidden = true;
                }
            },
        );
        let view = match store.read(cx).session_list_view() {
            "tree" => ViewMode::Tree,
            _ => ViewMode::Flat,
        };
        Self {
            store,
            project_path: None,
            query_paths: Vec::new(),
            filter,
            host: Vec::new(),
            wsl: Vec::new(),
            lineage: Vec::new(),
            bookkept: Vec::new(),
            loading: false,
            wsl_loading: false,
            display_count: PAGE_SIZE,
            view,
            request_id: 0,
            visible: false,
            stale: true,
            dirty_while_hidden: false,
            remote: false,
            remote_broken: false,
            preview: None,
            preview_seq: 0,
            code_copy: cx.new(|_| CodeCopyFeedback::default()),
            drill: KeyedSwap::new(mt_ui::motion::PANEL_SWAP),
            preview_exit: None,
            list_scroll: ScrollHandle::new(),
            preview_task: None,
            _tasks: Vec::new(),
            delete_busy: false,
            _delete_task: None,
            _subs: vec![filter_sub, store_sub],
        }
    }

    /// 过滤框当前的匹配词;空 = 不过滤。
    fn filter_needle(&self, cx: &App) -> Option<String> {
        filter_needle(&self.filter.read(cx).value())
    }

    /// 过滤框里的 Esc:有词先清空(清空会发 `Change`,分页随之复位),已空则把焦点还给
    /// 工作区当前那一页 —— 焦点不该停在一个没有下文的输入框上。
    fn on_filter_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.filter.read(cx).value().is_empty() {
            crate::workbench_area::refocus_current_page(window, cx);
        } else {
            self.filter.update(cx, |state, cx| state.clean(window, cx));
        }
    }

    fn toggle_view(&mut self, cx: &mut Context<Self>) {
        self.view = self.view.toggled();
        let key = self.view.key();
        self.store
            .update(cx, |store, cx| store.set_session_list_view(key, cx));
        cx.notify();
    }

    /// 抽屉开合。第一次展开(或关着的时候项目切过)在这里补拉;
    /// 关着期间攒下的渲染脏标记在这里补一次 `cx.notify()`。
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if visible {
            let dirty = std::mem::take(&mut self.dirty_while_hidden);
            if self.stale {
                self.refresh(false, cx);
            } else if dirty {
                cx.notify();
            }
        }
    }

    /// 重拉两个来源 + 分支边。`force` 绕过 `mt_ai` 的会话缓存(手动刷新用)。
    ///
    /// **只在 `visible` 为真时被调用**(见 `new` 里的 observe 与 [`set_visible`])——
    /// 新增的分支边扫描同样挂在这道闸后面,不许绕过去直接拉。
    ///
    /// [`set_visible`]: Self::set_visible
    pub fn refresh(&mut self, force: bool, cx: &mut Context<Self>) {
        let (project, source, plan) = {
            let store = self.store.read(cx);
            let project = store
                .active_project()
                .map(|p| (p.path.clone(), p.wsl_sessions_distro.clone()));
            // **唯一的来源分流开关**(见模块注释):三条并发请求与远程那一条
            // 不会同时发出
            let source = store.active_project().map(|p| {
                crate::ssh_conn::session_source(p, store.ssh_connections())
            });
            (project, source, query_plan(store))
        };
        self.query_paths = plan;
        // 自记账边:mini-term 自己发起的 fork 当场记下的 child→parent。
        // **必须传** —— Claude 的 CLI fork 不写磁盘指针,这些边的「分叉后第一问」
        // 标题只能由 mt-ai 拿父子文件比对补出。两个 crate 各持一份同构结构,
        // 转换是上层的活(`sessions.rs:1480-1484` 的设计)。
        let saved = self.store.read(cx).config().session_lineage.clone();
        let bookkept: Vec<mt_ai::sessions::BookkeptLineageEdge> = saved
            .iter()
            .map(|e| mt_ai::sessions::BookkeptLineageEdge {
                agent: e.agent.clone(),
                session_id: e.session_id.clone(),
                parent_session_id: e.parent_session_id.clone(),
                fork_point_uuid: e.fork_point_uuid.clone(),
            })
            .collect();
        // 同一批边留一份 `LineageEdge` 形态,给「扫描失败」时的兜底合并用
        self.bookkept = saved
            .iter()
            .map(|e| LineageEdge {
                agent: e.agent.clone(),
                session_id: e.session_id.clone(),
                parent_session_id: e.parent_session_id.clone(),
                fork_point_uuid: e.fork_point_uuid.clone(),
                branch_title: None,
            })
            .collect();
        self.request_id += 1;
        let req = self.request_id;
        self.stale = false;
        self.host.clear();
        self.wsl.clear();
        self.lineage.clear();
        self.display_count = PAGE_SIZE;
        self.preview = None;
        // 换了一整块上下文(项目):直接回列表,不把上一个项目的正文推出来
        self.drill.jump(&false);
        self.preview_exit = None;
        self.preview_task = None;
        self._tasks.clear();

        let Some((path, distro)) = project else {
            self.project_path = None;
            self.loading = false;
            self.wsl_loading = false;
            self.remote = false;
            self.remote_broken = false;
            cx.notify();
            return;
        };
        self.project_path = Some(path.clone());
        self.loading = true;

        // ── SSH 远程项目:**只**取远程来源 ────────────────────────
        match source {
            Some(crate::ssh_conn::SessionSource::BrokenRemote) => {
                // 连接被删:什么都取不到。**绝不退回本地扫描** —— 那会把本机
                // 同路径的会话贴到这个远程项目上(见 `ssh_conn::SessionSource`)
                self.remote = true;
                self.remote_broken = true;
                self.loading = false;
                self.wsl_loading = false;
                cx.notify();
                return;
            }
            Some(crate::ssh_conn::SessionSource::Remote(conn)) => {
                self.remote = true;
                self.remote_broken = false;
                self.wsl_loading = false;
                let remote_path = path.clone();
                self._tasks.push(cx.spawn(async move |this, cx| {
                    // [后台] SFTP 往返,秒级;`ai_sessions` 永不返 Err
                    // (失败静默降级为空表,与原版同)
                    let result = cx
                        .background_executor()
                        .spawn(async move { mt_remote::ai_sessions(&conn, &remote_path, force) })
                        .await;
                    let _ = this.update(cx, |this: &mut Self, cx| {
                        if this.request_id != req {
                            return;
                        }
                        this.host = result.unwrap_or_default();
                        this.loading = false;
                        cx.notify();
                    });
                }));
                cx.notify();
                return;
            }
            _ => {
                self.remote = false;
                self.remote_broken = false;
            }
        }

        // 宿主来源:秒出,先显示。项目自己 + 它的本机 worktree 子项目逐路径**并行**查
        // (每个路径一个后台任务,`get_ai_sessions` 各自按路径缓存),全部回来后合成一张表
        // (见模块注释「git worktree 子项目的会话」)。没有 worktree 时就是原来那一次查询
        let host_paths: Vec<String> = self.query_paths.iter().map(|q| q.path.clone()).collect();
        self._tasks.push(cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let pending: Vec<_> = host_paths
                .into_iter()
                .map(|path| {
                    executor.spawn(async move {
                        let sessions = mt_ai::sessions::get_ai_sessions(path.clone());
                        (path, sessions.unwrap_or_default())
                    })
                })
                .collect();
            let mut lists = Vec::with_capacity(pending.len());
            for task in pending {
                lists.push(task.await);
            }
            let merged = merge_session_lists(lists, mt_ai::sessions::MAX_TOTAL_SESSIONS);
            let _ = this.update(cx, |this: &mut Self, cx| {
                if this.request_id != req {
                    return;
                }
                this.host = merged;
                this.loading = false;
                cx.notify();
            });
        }));

        // 分支边:与会话列表**并行**拉取(只读文件头,同量级),同一个请求序号守卫;
        // 失败按无分支处理,不影响会话列表
        let lineage_path = path.clone();
        self._tasks.push(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    mt_ai::sessions::scan_session_lineage(lineage_path, Some(bookkept))
                })
                .await;
            let _ = this.update(cx, |this: &mut Self, cx| {
                if this.request_id != req {
                    return;
                }
                // 扫描永远返回 Vec(内部逐文件容错),失败 = 空表 = 按无分支处理
                this.lineage = result;
                cx.notify();
            });
        }));

        // WSL 来源:并行请求,到达后合并(不阻塞宿主显示)
        if has_wsl_source(&path, distro.as_deref()) {
            self.wsl_loading = true;
            self._tasks.push(cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        mt_ai::sessions::get_wsl_ai_sessions(path, distro, Some(force))
                    })
                    .await;
                let _ = this.update(cx, |this: &mut Self, cx| {
                    if this.request_id != req {
                        return;
                    }
                    this.wsl = result.unwrap_or_default();
                    this.wsl_loading = false;
                    cx.notify();
                });
            }));
        } else {
            self.wsl_loading = false;
        }
        cx.notify();
    }

    /// 两个来源按时间戳降序混排(与后端排序口径一致:ISO 8601 字符串比较)。
    fn merged(&self) -> Vec<&AiSession> {
        let mut all: Vec<&AiSession> = self.host.iter().chain(self.wsl.iter()).collect();
        if !self.wsl.is_empty() {
            all.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
        }
        all
    }

    /// 这一页要渲染的行,连同过滤之后一共有多少行(「加载更多」据此算剩几条)。
    ///
    /// **两模式共用同一套行渲染** —— 平铺模式 `prefix` 为空串、标题就是会话标题,
    /// 树只是列表长出了结构。`needle` 是过滤词([`filter_needle`]),`None` = 不过滤。
    ///
    /// ⚠️ 树模式的分页 `take(display_count)` 在**拍平之后**做 —— 反过来会把父
    /// 截掉、子全变成孤儿根。过滤的剪枝同理排在建树之后、拍平之前。
    fn rows(&self, needle: Option<&str>) -> (Vec<ListRow>, usize) {
        let all = self.merged();
        if self.view == ViewMode::Flat {
            let matched: Vec<&AiSession> = all
                .into_iter()
                .filter(|s| {
                    needle
                        .is_none_or(|n| session_matches_filter(n, &s.title, None, &s.session_type))
                })
                .collect();
            let total = matched.len();
            let rows = matched
                .into_iter()
                .take(self.display_count)
                .map(|s| ListRow {
                    session: s.clone(),
                    prefix: String::new(),
                    title: s.title.clone(),
                    context_only: false,
                })
                .collect();
            return (rows, total);
        }
        // 磁盘边 + 自记账边(**磁盘优先**)。自记账那份在扫描时已被 mt-ai 补过
        // 标题并入返回值,这里再合一次是为了兜住「扫描整个失败但自记账还在」的窗口
        // (原版 `SessionList.tsx:260` 同样合两次)。
        let edges = merge_lineage_edges(self.lineage.clone(), self.bookkept.clone());
        let ids: Vec<String> = all.iter().map(|s| s.id.clone()).collect();
        let timestamps: Vec<String> = all.iter().map(|s| s.timestamp.clone()).collect();
        let roots = build_session_tree(&ids, &timestamps, &edges);
        // fork 是**整份复制**,标题字段连同首条消息一起继承自根会话,
        // 分支之间全同名 —— 真正区分一条分支的是它岔开后干了什么
        let branch_title = |edge: Option<usize>| {
            edge.and_then(|i| edges.get(i))
                .and_then(|e| e.branch_title.as_deref())
        };
        let hit = |index: usize, edge: Option<usize>| match needle {
            None => true,
            Some(needle) => all.get(index).is_some_and(|s| {
                session_matches_filter(needle, &s.title, branch_title(edge), &s.session_type)
            }),
        };
        let roots = match needle {
            Some(_) => prune_session_tree(roots, &|node: &TreeNode| hit(node.index, node.edge)),
            None => roots,
        };
        let flat = flatten_session_tree(&roots);
        let total = flat.len();
        let rows = flat
            .into_iter()
            .take(self.display_count)
            .filter_map(|row| {
                let session = all.get(row.index)?;
                let title = branch_title(row.edge)
                    .map(str::to_string)
                    .unwrap_or_else(|| session.title.clone());
                Some(ListRow {
                    session: (*session).clone(),
                    context_only: !hit(row.index, row.edge),
                    prefix: row.prefix,
                    title,
                })
            })
            .collect();
        (rows, total)
    }

    /// 在当前活动 pane 里恢复会话。没有终端或当前活动 tab 是 GUI 会话时退化成「开一个新的再恢复」。
    ///
    /// 来自 git worktree 子项目的会话一律新开一个起在 worktree 目录里的终端(pane 仍归活动
    /// 项目):各家按启动目录归档会话,当前终端多半停在项目根,把命令敲进去续接不上。
    fn resume(
        &mut self,
        session: AiSession,
        command: String,
        new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dir) = worktree_source(&session, self.project_path.as_deref()) {
            let dir = dir.to_string();
            let task = resume_in_new_terminal(&self.store, session, command, Some(dir), window, cx);
            self._tasks.push(task);
            return;
        }
        let Some(project_id) = self.store.read(cx).active_project_id.clone() else {
            return;
        };
        let (existing, existing_is_agent) = {
            let store = self.store.read(cx);
            let existing = store.active_pane_id(&project_id);
            let is_agent = existing
                .as_deref()
                .and_then(|id| store.project_state(&project_id)?.pane(id))
                .is_some_and(|p| p.is_agent());
            (existing, is_agent)
        };
        self.store.update(cx, |store, cx| {
            let target = if new_tab || existing.is_none() || existing_is_agent {
                // 不能事后再 resolveActivePane:新终端的焦点还没落下去,
                // 拿到的会是用户原本待着的那个 —— 命令就敲进别人的会话了
                store.new_terminal(&project_id, None, existing.clone(), window, cx)
            } else {
                existing.clone()
            };
            let Some(pane_id) = target else { return };
            store.write_to_pane(&project_id, &pane_id, &format!("{command}\r"), cx);
            store.focus_pane(&project_id, &pane_id, window, cx);
        });
        crate::workbench_area::activate_terminal_page(window, cx);
    }

    /// 在 GUI 页签中续接或 Fork 一条本地 Claude / Codex / Antigravity (`agy`) 历史会话。
    fn resume_in_gui(
        &mut self,
        session: AiSession,
        driver: mt_app_core::agent_session::AgentDriverKind,
        fork: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (project_id, fallback_cwd) = {
            let store = self.store.read(cx);
            let Some(pid) = store.active_project_id.clone() else {
                return;
            };
            let Some(proj) = store.project(&pid) else {
                return;
            };
            // 来自 git worktree 子项目的会话起在 worktree 目录里,会话页签仍归活动项目
            let dir = worktree_source(&session, Some(&proj.path)).unwrap_or(&proj.path);
            (pid, std::path::PathBuf::from(dir))
        };
        let needs_cwd = mt_ai::AgentKind::parse(&session.session_type)
            .is_some_and(|k| k.looks_up_session_cwd());
        let cli_id = session.id.clone();
        let title = (!session.title.trim().is_empty()).then(|| session.title.clone());
        let store = self.store.clone();
        let task = window.spawn(cx, async move |cx| {
            let cwd = if needs_cwd {
                let id_for_bg = cli_id.clone();
                cx.background_executor()
                    .spawn(async move { mt_ai::sessions::lookup_ai_session_cwd(id_for_bg) })
                    .await
                    .map(std::path::PathBuf::from)
                    .unwrap_or(fallback_cwd)
            } else {
                fallback_cwd
            };
            let _ = cx.update(|window, cx| {
                let mgr = store.read(cx).agent_manager();
                let state =
                    mgr.resume_external_session(mt_service::agent_session::ResumeSessionRequest {
                        project_id: project_id.clone(),
                        driver,
                        cli_session_id: cli_id,
                        cwd,
                        title,
                        fork,
                    });
                store.update(cx, |store, cx| {
                    store.open_agent_pane(&project_id, state.id, None, window, cx);
                });
                crate::workbench_area::activate_terminal_page(window, cx);
            });
        });
        self._tasks.push(task);
    }

    /// 会话行的右键菜单(`SessionList.tsx:378-401`,顺序照抄):
    ///
    /// ```text
    /// 查看                        ← 恒在
    /// ──────────                  ← 仅当 canResumeHere
    /// 在当前终端恢复
    /// 在新终端标签恢复
    /// ──────────                  ← 仅当 cmd 拼得出
    /// 复制恢复命令
    /// ──────────                  ← 仅当这个来源能删(GPUI 版新增,原版没有)
    /// 删除会话
    /// ```
    ///
    /// `canResumeHere = cmd.is_some() && wsl_distro.is_none() && ssh_connection_id.is_none()`
    /// —— 会话来自别处时把命令敲进本机终端跑不通,只留「查看 / 复制命令」。
    fn row_menu(&self, session: &AiSession, cx: &mut Context<Self>) -> Vec<menu::MenuEntry> {
        let entity = cx.entity();
        let command = session_resume_command(session);
        let can_resume_here = command.is_some()
            && session.wsl_distro.is_none()
            && session.ssh_connection_id.is_none();

        let mut entries = vec![menu::item(t("sessionList", "view"), {
            let entity = entity.clone();
            let session = session.clone();
            move |_window, cx: &mut App| {
                let session = session.clone();
                entity.update(cx, |this, cx| this.open_preview(&session, cx));
            }
        })];
        if can_resume_here && let Some(cmd) = command.clone() {
            entries.push(menu::separator());
            for (label, new_tab) in [
                (t("sessionList", "resumeHere"), false),
                (t("sessionList", "resumeInNewTab"), true),
            ] {
                let entity = entity.clone();
                let cmd = cmd.clone();
                let session = session.clone();
                entries.push(menu::item(label, move |window, cx: &mut App| {
                    let (session, cmd) = (session.clone(), cmd.clone());
                    entity.update(cx, |this, cx| {
                        this.resume(session, cmd, new_tab, window, cx)
                    });
                }));
            }
            if let Some(driver) =
                mt_app_core::agent_session::AgentDriverKind::from_agent_key(&session.session_type)
            {
                for (label, fork) in [
                    (t("sessionList", "resumeInGui"), false),
                    (t("sessionList", "forkInGui"), true),
                ] {
                    let entity = entity.clone();
                    let session = session.clone();
                    entries.push(menu::item(label, move |window, cx: &mut App| {
                        let session = session.clone();
                        entity.update(cx, |this, cx| {
                            this.resume_in_gui(session, driver, fork, window, cx);
                        });
                    }));
                }
            }
        }
        if let Some(cmd) = command {
            entries.push(menu::separator());
            entries.push(menu::item(
                t("sessionList", "copyResumeCommand"),
                move |_window, cx: &mut App| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(cmd.clone()));
                },
            ));
        }
        if mt_ai::sessions::session_delete_supported(
            &session.session_type,
            session.wsl_distro.as_deref(),
            session.ssh_connection_id.as_deref(),
        ) {
            let session = session.clone();
            entries.push(menu::separator());
            entries.push(
                menu::MenuItem::new(t("sessionList", "deleteSession.menu"))
                    .danger()
                    .on_click(move |window, cx: &mut App| {
                        let session = session.clone();
                        entity.update(cx, |this, cx| this.request_delete(session, window, cx));
                    })
                    .into(),
            );
        }
        entries
    }

    /// 这个会话正跑在某个 pane 里的话,给出拒绝删除的说明。AI 还在往文件里写的时候删掉,
    /// 下一次追加就会把它重新建出来,只剩半截。
    fn running_message(&self, session_id: &str, cx: &App) -> Option<String> {
        let store = self.store.read(cx);
        let project_id = store
            .find_live_session_pane(session_id)
            .map(|(pid, _, _)| pid)
            .or_else(|| {
                store
                    .find_live_agent_session(session_id)
                    .map(|(pid, _, _)| pid)
            })?;
        let project = store
            .projects()
            .iter()
            .find(|p| p.id == project_id)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        Some(tr!(
            "sessionList",
            "deleteSession.running",
            project = project
        ))
    }

    /// 这个会话有几条分支。fork 是独立副本,删它们的父不连带,确认框交代一句。
    fn fork_children(&self, session_id: &str) -> usize {
        merge_lineage_edges(self.lineage.clone(), self.bookkept.clone())
            .iter()
            .filter(|edge| edge.parent_session_id == session_id)
            .count()
    }

    /// 右键「删除会话」:拦下在跑的 → 后台找全文件 → 开确认框。
    fn request_delete(&mut self, session: AiSession, window: &mut Window, cx: &mut Context<Self>) {
        if self.delete_busy {
            show_alert(
                t("sessionList", "deleteSession.blockedTitle"),
                t("sessionList", "deleteSession.busy"),
                window,
                cx,
            );
            return;
        }
        if let Some(message) = self.running_message(&session.id, cx) {
            show_alert(
                t("sessionList", "deleteSession.blockedTitle"),
                message,
                window,
                cx,
            );
            return;
        }
        // 按会话自己的查询路径找文件(worktree 子项目里的会话在 worktree 路径的桶里)
        let Some(project_path) = self.session_path(&session) else {
            return;
        };
        let (conn, unidentified_panes) = {
            let store = self.store.read(cx);
            let project_id = store.active_project_id.as_deref().unwrap_or_default();
            // 远程会话的文件在**这条连接**指向的机器上:连接从主线程取好再传进后台
            // (`mt_remote` 的线程口径),对不上就别去碰
            let conn = store
                .remote_connection_of(project_id)
                .filter(|conn| session.ssh_connection_id.as_deref() == Some(conn.id.as_str()));
            (
                conn,
                store.unidentified_ai_panes(project_id, &session.session_type),
            )
        };
        if session.ssh_connection_id.is_some() && conn.is_none() {
            self.delete_failed(&SessionDeleteError::Unsupported, window, cx);
            return;
        }
        let forks = self.fork_children(&session.id);
        self.delete_busy = true;
        cx.notify();

        let session_type = session.session_type.clone();
        let session_id = session.id.clone();
        let distro = session.wsl_distro.clone();
        // Codex 要扫全部 rollout 头部,WSL 走 9P,远程走 SFTP:雷打不动丢后台
        let task = cx.background_executor().spawn(async move {
            match conn {
                Some(conn) => mt_remote::plan_remote_session_delete(
                    &conn,
                    &session_type,
                    &session_id,
                    &project_path,
                )
                .map(|plan| DeletePlan::Remote(Box::new(conn), plan)),
                None => mt_ai::sessions::plan_session_delete(
                    &session_type,
                    &session_id,
                    &project_path,
                    distro.as_deref(),
                )
                .map(DeletePlan::Local),
            }
        });
        self._delete_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this: &mut Self, window, cx| {
                this.delete_busy = false;
                cx.notify();
                match result {
                    Ok(plan) => {
                        this.confirm_delete(session, plan, forks, unidentified_panes, window, cx)
                    }
                    Err(err) => this.delete_failed(&err, window, cx),
                }
            });
        }));
    }

    fn confirm_delete(
        &mut self,
        session: AiSession,
        plan: DeletePlan,
        forks: usize,
        unidentified_panes: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let message = delete_confirm_message(
            &session,
            plan.remote_name(),
            plan.recently_written(),
            unidentified_panes,
        );
        let details = delete_confirm_details(&session, &plan.paths(), forks);
        let entity = cx.entity();
        Confirm::new(t("sessionList", "deleteSession.title"), message)
            .detail(details)
            .danger()
            .ok_text(t("sessionList", "deleteSession.ok"))
            .cancel_text(t("sessionList", "deleteSession.cancel"))
            .open(
                move |window, cx| {
                    let (session, plan) = (session.clone(), plan.clone());
                    entity.update(cx, |this, cx| this.run_delete(session, plan, window, cx));
                },
                window,
                cx,
            );
    }

    /// 确认框点了确定。
    fn run_delete(
        &mut self,
        session: AiSession,
        plan: DeletePlan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 确认框开着的这段时间,可能有人(移动端发起、自动续接)把它恢复起来了
        if let Some(message) = self.running_message(&session.id, cx) {
            // 这里还在确认框的 on_ok 里,它返回后组件库才弹栈:现在开提示框,被弹掉的
            // 就是提示框,所以挪到这一轮 effect 之后
            window.defer(cx, move |window, cx| {
                show_alert(
                    t("sessionList", "deleteSession.blockedTitle"),
                    message,
                    window,
                    cx,
                );
            });
            return;
        }
        self.delete_busy = true;
        cx.notify();
        let task = cx
            .background_executor()
            .spawn(async move { plan.execute() });
        self._delete_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this: &mut Self, window, cx| {
                this.delete_busy = false;
                cx.notify();
                match result {
                    Ok(()) => this.after_deleted(&session, cx),
                    Err(err) => this.delete_failed(&err, window, cx),
                }
            });
        }));
    }

    /// 走到这里确认框已经关了,toast 也看得见,但这是用户刚点确定的操作:失败要拦一下。
    fn delete_failed(
        &mut self,
        err: &SessionDeleteError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        show_alert(
            t("sessionList", "deleteSession.failedTitle"),
            delete_error_message(err),
            window,
            cx,
        );
        // 列表和磁盘对不上了才重拉。远程错误不重拉:连接抖一下时,重拉的结果是空表
        // (`mt_remote::ai_sessions` 失败静默降级),整张列表都会不见
        if matches!(
            err,
            SessionDeleteError::NotFound | SessionDeleteError::Io { .. }
        ) {
            self.refresh(true, cx);
        }
    }

    /// 删完就地摘行(理由见模块注释)。
    fn after_deleted(&mut self, session: &AiSession, cx: &mut Context<Self>) {
        let keep = |s: &AiSession| {
            s.id != session.id
                || s.session_type != session.session_type
                || s.wsl_distro != session.wsl_distro
                || s.ssh_connection_id != session.ssh_connection_id
        };
        self.host.retain(keep);
        self.wsl.retain(keep);
        // 只摘它作为孩子的边。孩子还在的那些边留着,悬空父按根处理(见 `session_branch`)
        self.lineage.retain(|edge| edge.session_id != session.id);
        self.bookkept
            .retain(|edge| edge.session_id != session.id && edge.parent_session_id != session.id);
        self.store.update(cx, |store, cx| {
            store.forget_deleted_session(&session.id, cx)
        });
        // 在途扫描读到的可能是删除前的文件,它们的结果回来会把这一行带回去:作废重拉
        if self.loading || self.wsl_loading {
            self.refresh(true, cx);
        }
        cx.notify();
    }

    /// 定位这条会话的文件用哪个项目路径:会话自己的查询路径(worktree 子项目里的会话
    /// 要按 worktree 路径找),没带就用面板的项目路径。
    fn session_path(&self, session: &AiSession) -> Option<String> {
        session
            .project_path
            .clone()
            .or_else(|| self.project_path.clone())
    }

    fn open_preview(&mut self, session: &AiSession, cx: &mut Context<Self>) {
        let Some(project_path) = self.session_path(session) else {
            return;
        };
        self.preview_seq += 1;
        self.preview = Some(Preview {
            session_id: session.id.clone(),
            scroll_key: self.preview_seq,
            scroll: ScrollHandle::new(),
            title: session.title.clone(),
            loading: true,
            error: None,
            messages: Vec::new(),
            rendered_messages: Vec::new(),
            shown: PREVIEW_PAGE_SIZE,
            command: session_resume_command(session),
        });
        let session_type = session.session_type.clone();
        let session_id = session.id.clone();
        let distro = session.wsl_distro.clone();
        // 远程会话的正文在**另一台机器**上,只能走 SFTP 读(`ai_session_content`);
        // 连接从主线程取好再传进后台(`mt_remote` 的线程口径)
        let remote = {
            let store = self.store.read(cx);
            store
                .active_project_id
                .as_deref()
                .and_then(|id| store.remote_connection_of(id))
        };
        self.preview_task = Some(cx.spawn(async move |this, cx| {
            // 正文可能几 MB + WSL 9P / SFTP 往返,雷打不动丢后台
            let result = cx
                .background_executor()
                .spawn(async move {
                    let result = match remote {
                        // 循环续读到文件末尾:单次 SFTP 读封顶 8 MB,只读一段的话
                        // 大会话后半截会被静默丢掉(前进保证与总量护栏在 all 里)
                        Some(conn) => mt_remote::ai_session_content_all(
                            &conn,
                            &session_type,
                            &session_id,
                            &project_path,
                        ),
                        None => mt_ai::sessions::get_ai_session_content(
                            session_type,
                            session_id,
                            project_path,
                            distro,
                        ),
                    };
                    result.map(|messages| {
                        let rendered_messages = messages
                            .iter()
                            .map(|message| {
                                crate::file_viewer::sanitize_session_markdown(&message.content)
                            })
                            .collect::<Vec<_>>();
                        (messages, rendered_messages)
                    })
                })
                .await;
            let _ = this.update(cx, |this: &mut Self, cx| {
                let Some(preview) = this.preview.as_mut() else {
                    return;
                };
                preview.apply_loaded(result);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// 会话正文预览。
    ///
    /// **正文走 [`TextView`] 而不是静态文本**:GPUI 的 `div().child(文本)` 画出来
    /// 的字一个都选不中,而 gpui-component 里唯一带选区的文本渲染器就是它
    /// (`selectable(true)` + `Ctrl/Cmd+C`,与文件查看器的 markdown 预览同一个)。
    /// 顺带把会话正文按 markdown 排出来 —— 三家 agent 的回复本来就是 markdown。
    ///
    /// 选区**跨不了消息**(组件的选区坐标相对单个 TextView 自己的 bounds),
    /// 所以每条消息头上留一颗「复制」、顶上留一颗「复制全文」把整条/整份兜住。
    ///
    /// `preview` 通常就是 `self.preview`;返回动画里是刚退出的那一份(`preview_exit`)。
    fn render_preview(
        &self,
        preview: &Preview,
        interactive: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let preview_title = single_line_title(&preview.title);
        let preview_title_tip = preview.title.clone();
        let loading = preview.loading;
        let error = preview.error.clone();
        let command = preview.command.clone();
        let session_key = preview.session_id.clone();
        let total = preview.messages.len();
        let shown = preview.shown.min(total);
        let has_messages = total > 0;
        let text_style = preview_text_style(cx);

        let mut body = div()
            .id(preview_body_id(preview.scroll_key))
            .flex()
            .flex_col()
            .gap(px(8.0));

        if loading {
            body = body.child(
                div()
                    .py(px(12.0))
                    .text_size(ui::font_px(12.0))
                    .text_color(ui::text_muted())
                    .child(t("sessionViewer", "loading")),
            );
        }
        if let Some(err) = error {
            body = body.child(
                div()
                    .py(px(12.0))
                    .text_size(ui::font_px(12.0))
                    .text_color(ui::color_error())
                    .child(err),
            );
        }
        if !loading && !has_messages {
            body = body.child(
                div()
                    .py(px(12.0))
                    .text_size(ui::font_px(12.0))
                    .text_color(ui::text_muted())
                    .child(t("sessionViewer", "emptyContent")),
            );
        }

        // 逐条引用着画,不整页 clone:终端一跑起来整窗每帧重绘(GPUI 的
        // notify 是整窗口口径),一页几十条正文每帧复制一遍就是白烧内存带宽
        for (ix, msg) in preview.messages.iter().take(shown).enumerate() {
            let is_user = msg.role == "user";
            let time = format_message_time(&msg.timestamp);
            let content = msg.content.clone();
            let rendered_content = preview.rendered_messages[ix].clone();
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .p(px(8.0))
                    .rounded(px(4.0))
                    .bg(if is_user {
                        ui::bg_overlay()
                    } else {
                        ui::bg_base()
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(ui::font_px(10.0))
                            .text_color(ui::text_muted())
                            // 旧版 `SessionViewerModal.tsx` 这两个角色名就是硬编码的
                            // 英文字面量(不进字典),照抄
                            .child(if is_user { "User" } else { "Assistant" })
                            .child(div().flex_1().when_some(time, |el, time| el.child(time)))
                            .child(
                                div()
                                    .id(SharedString::from(format!("session-msg-copy-{ix}")))
                                    .debug_selector(move || format!("session-msg-copy-{ix}"))
                                    .px(px(4.0))
                                    .rounded(px(3.0))
                                    .cursor_pointer()
                                    .hover(|el| el.text_color(ui::accent()))
                                    .wave_rounded(px(3.0))
                                    .child(t("sessionViewer", "copyMessage"))
                                    .on_click(move |_, _window, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            content.clone(),
                                        ));
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .text_size(ui::font_px(12.0))
                            .text_color(ui::text_secondary())
                            .child(
                                TextView::markdown(
                                    // id 带会话 id:换会话看时不复用上一份的解析缓存
                                    SharedString::from(format!("session-msg-{session_key}-{ix}")),
                                    rendered_content,
                                )
                                .style(text_style.clone())
                                .selectable(true)
                                .code_block_actions(code_copy_actions(&self.code_copy, ix)),
                            ),
                    ),
            );
        }

        if shown < total {
            let remaining = total - shown;
            body = body.child(
                div()
                    .id("session-preview-more")
                    .py(px(8.0))
                    .px(px(6.0))
                    .rounded(px(4.0))
                    .text_size(ui::font_px(11.0))
                    .text_color(ui::text_muted())
                    .cursor_pointer()
                    .hover(|el| el.text_color(ui::accent()))
                    .wave_rounded(px(4.0))
                    .child(tr!("sessionList", "loadMore", n = remaining))
                    .on_click(cx.listener(|this: &mut Self, _, _window, cx| {
                        if let Some(preview) = this.preview.as_mut() {
                            preview.shown += PREVIEW_PAGE_SIZE;
                        }
                        cx.notify();
                    })),
            );
        }

        let body = scroll_body_with_bar(
            body,
            &preview.scroll,
            preview_scrollbar_id(preview.scroll_key),
            PREVIEW_PAD_X,
            PREVIEW_PAD_X,
            PREVIEW_SCROLLBAR_PAD_RIGHT,
            interactive,
            cx,
        );

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(10.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(ui::border_subtle())
                    .child(
                        ui::ghost_button(
                            "session-preview-back",
                            format!("‹ {}", t("fileViewer", "back")),
                        )
                        .on_click(cx.listener(
                            |this: &mut Self, _, _window, cx| {
                                // 留一份给返回动画当出场层(见 `drill`)
                                this.preview_exit = this.preview.take();
                                this.preview_task = None;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        div()
                            .id("session-preview-title")
                            .debug_selector(|| "session-preview-title".into())
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(ui::font_px(12.0))
                            .text_color(ui::text_primary())
                            .tip(preview_title_tip)
                            .child(preview_title),
                    )
                    .when(has_messages, |el| {
                        el.child(
                            ui::ghost_button("session-copy-all", t("sessionViewer", "copyAll"))
                                .tip(tr!("sessionViewer", "messageCount", count = total))
                                .on_click(cx.listener(|this: &mut Self, _, _window, cx| {
                                    let Some(preview) = this.preview.as_ref() else {
                                        return;
                                    };
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        preview.all_text(),
                                    ));
                                })),
                        )
                    })
                    .when_some(command, |el, command| {
                        el.child(
                            ui::ghost_button(
                                "session-copy-cmd",
                                t("sessionList", "copyResumeCommand"),
                            )
                            .on_click(move |_, _window, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    command.clone(),
                                ));
                            }),
                        )
                    }),
            )
            .child(body)
            .into_any_element()
    }
}

impl Render for SessionPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let container = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(ui::bg_surface())
            .border_l_1()
            .border_color(ui::border_default());

        // 「列表 ↔ 详情」下钻(见 `drill`):往详情走新内容从右进、列表向左出,返回镜像
        let detail = self.preview.is_some();
        self.drill
            .observe(&detail, |_, to_detail| if *to_detail { 1.0 } else { -1.0 });
        let swap = self.drill.frame(window);
        if swap.is_none() {
            self.preview_exit = None;
        }
        let current = match self.preview.as_ref() {
            Some(preview) => self.render_preview(preview, true, cx),
            None => self.render_list(window, true, cx),
        };
        let Some((was_detail, progress, dir)) = swap else {
            return container.child(current);
        };
        let leaving = if was_detail {
            self.preview_exit
                .as_ref()
                .map(|preview| self.render_preview(preview, false, cx))
        } else {
            Some(self.render_list(window, false, cx))
        };
        container.child(push_pair(
            current,
            leaving,
            progress,
            PushAxis::Horizontal,
            dir,
        ))
    }
}

impl SessionPanel {
    /// 会话列表(标题行 + 过滤框 + 列表)。下钻动画里它与详情同帧各画一份(一边进场、
    /// 一边出场),列表本身一帧至多一份 —— 过滤框的输入框实体不会被挂两次。
    fn render_list(
        &mut self,
        _window: &mut Window,
        interactive: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let needle = self.filter_needle(cx);
        let filtering = needle.is_some();
        let (rows, total) = self.rows(needle.as_deref());
        let sessions: Vec<AiSession> = rows.iter().map(|row| row.session.clone()).collect();
        let has_sessions = !self.host.is_empty() || !self.wsl.is_empty();
        let has_more = self.display_count < total;
        let loading = self.loading;
        let wsl_loading = self.wsl_loading;
        let has_project = self.project_path.is_some();
        let tree = self.view == ViewMode::Tree;
        let remote = self.remote;
        let remote_broken = self.remote_broken;
        let delete_busy = self.delete_busy;
        // 行尾的远程来源标识:连接名(连接被删时回退 'SSH')。
        // 逐行现查连接表,规模是连接条数
        let remote_name_of = |session: &AiSession| -> Option<String> {
            let id = session.ssh_connection_id.as_deref()?;
            Some(
                self.store
                    .read(cx)
                    .ssh_connections()
                    .iter()
                    .find(|c| c.id == id)
                    .map(|c| c.name.clone())
                    .unwrap_or_else(|| "SSH".to_string()),
            )
        };
        // 树模式的在跑徽章要对 pane 状态保持反应性 —— 面板已经 observe 了 store,
        // 这里逐行现查即可(跨项目遍历,规模是 pane 数)
        // 档位带 attention:等授权的会话画第五档叹号,不是绿勾 / 转圈
        let live_of: Vec<Option<(String, StatusLight)>> = if tree {
            sessions
                .iter()
                .map(|s| {
                    self.store
                        .read(cx)
                        .find_live_session_pane(&s.id)
                        .map(|(project_id, _, light)| (project_id, light))
                })
                .collect()
        } else {
            vec![None; sessions.len()]
        };
        let project_name_of = |project_id: &str| -> String {
            self.store
                .read(cx)
                .projects()
                .iter()
                .find(|p| p.id == project_id)
                .map(|p| p.name.clone())
                .unwrap_or_default()
        };

        let mut list = div().id("session-list").flex().flex_col();

        if remote_broken {
            // 断链:列表恒空 + 一句明确提示(原版是静默空表,见模块注释)
            list = list.child(
                div()
                    .py(px(12.0))
                    .text_size(ui::font_px(12.0))
                    .text_color(ui::color_error())
                    .child(t("projectList", "remoteBrokenTitle")),
            );
        } else if loading && sessions.is_empty() {
            list = list.child(
                div()
                    .py(px(12.0))
                    .text_size(ui::font_px(12.0))
                    .text_color(ui::text_muted())
                    .child(t("sessionList", "loading")),
            );
        } else if sessions.is_empty() && filtering && has_sessions {
            // 有会话、只是一条都没过滤中:别说「暂无会话记录」,那会让人以为列表丢了
            let query = self.filter.read(cx).value().trim().to_string();
            list = list.child(
                div()
                    .py(px(12.0))
                    .text_size(ui::font_px(12.0))
                    .text_color(ui::text_muted())
                    .child(tr!("sessionList", "filterEmpty", query = query)),
            );
        } else if sessions.is_empty() {
            list = list.child(
                div()
                    .py(px(12.0))
                    .text_size(ui::font_px(12.0))
                    .text_color(ui::text_muted())
                    .child(if has_project {
                        t("sessionList", "empty")
                    } else {
                        t("sessionList", "selectProject")
                    }),
            );
        }

        for (i, row) in rows.into_iter().enumerate() {
            let ListRow {
                session,
                prefix,
                title: display_title,
                context_only,
            } = row;
            let key = format!(
                "{}-{}-{}",
                session.session_type,
                session
                    .wsl_distro
                    .as_deref()
                    .or(session.ssh_connection_id.as_deref())
                    .unwrap_or("host"),
                session.id
            );
            let remote_badge = remote_name_of(&session);
            // 来自 git worktree 子项目的行:(子项目名, 完整路径),画在时间那一行尾部
            let worktree_badge =
                worktree_query_of(&self.query_paths, session.project_path.as_deref())
                    .map(|q| (q.worktree.clone().unwrap_or_default(), q.path.clone()));
            let time = format_time(&session.timestamp);
            // 行图标**两套口径**(`SessionList.tsx:339-342`):
            // 树模式按最新模型推厂商(claude CLI 挂 GLM / DeepSeek 中转是常见用法,
            // CLI ≠ 模型厂商);平铺模式沿用 CLI 图标。
            let vendor = if tree {
                AiVendor::for_session(&session.session_type, session.model.as_deref())
            } else {
                // 平铺的缺省是 claude(原版 `TYPE_VENDOR[...] ?? 'claude'`)
                AiVendor::from_session_type(&session.session_type)
                    .or(Some(AiVendor::Claude))
            };
            let wsl_badge = session.wsl_distro.clone();
            let live = live_of.get(i).cloned().flatten();
            let live_project = live
                .as_ref()
                .map(|(project_id, _)| project_name_of(project_id));
            // tooltip:树模式区分 live / 非 live,平铺是会话标题;末尾一律补一句右键菜单的
            // 提示 —— 恢复 / 复制命令 / 删除都只在右键里,不说的话没人知道
            let tip = if tree {
                match &live_project {
                    Some(name) => tr!(
                        "sessionList",
                        "branchTree.runningIn",
                        project = name.clone()
                    ),
                    None => format!(
                        "{display_title}\n{}",
                        t("sessionList", "branchTree.clickToResume")
                    ),
                }
            } else {
                session.title.clone()
            };
            // worktree 来源也写进整行的 tooltip(标记本身另有一份,悬停哪儿都看得到路径)
            let tip = match &worktree_badge {
                Some((name, path)) => format!(
                    "{tip}\n{}",
                    tr!(
                        "sessionList",
                        "worktreeBadgeTitle",
                        name = name.clone(),
                        path = path.clone()
                    )
                ),
                None => tip,
            };
            let tip: SharedString = format!("{tip}\n{}", t("sessionList", "rowMenuHint")).into();
            let session_for_menu = session.clone();
            let session_for_click = session.clone();

            list = list.child(
                div()
                    .id(SharedString::from(format!("session-row-{key}")))
                    .debug_selector(|| format!("session-row-{key}"))
                    .flex()
                    .items_start()
                    .gap(px(8.0))
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(4.0))
                    .text_size(ui::font_px(12.0))
                    .hover(|el| el.bg(ui::border_subtle()))
                    .cursor_pointer()
                    .wave_rounded(px(4.0))
                    .tip(tip)
                    // 整行可点:树模式跳转 / 恢复,平铺模式「查看」(右键菜单第一项)
                    .on_click(cx.listener(move |this: &mut Self, _, window, cx| {
                        if tree {
                            let task =
                                jump_to_session(&this.store, session_for_click.clone(), window, cx);
                            this._tasks.push(task);
                        } else {
                            this.open_preview(&session_for_click, cx);
                        }
                    }))
                    // 四项右键菜单(N 批的 `menu.rs` 已就位,行内按钮随之收回)
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this: &mut Self, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            let entries = this.row_menu(&session_for_menu, cx);
                            menu::show(event.position, entries, window, cx);
                        }),
                    )
                    // 树连线前缀:**等宽字体 + 不换行 + 不截断**,`│├└` 才对得齐。
                    // 等宽走 `ui::mono`(DirectWrite 不认 `"monospace"` 通用族名)
                    .when(!prefix.is_empty(), |el| {
                        el.child(
                            ui::mono(div())
                                .flex_none()
                                .mt(px(1.0))
                                .whitespace_nowrap()
                                .text_color(ui::text_muted())
                                .child(prefix.clone()),
                        )
                    })
                    .child(
                        div()
                            .flex_none()
                            .w(px(16.0))
                            .h(px(16.0))
                            .mt(px(1.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                BrandIcon::new(vendor)
                                    .size(px(14.0))
                                    // VectorIcon 自己画,不继承 text_color
                                    .color(ui::text_secondary()),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    // 在跑状态点
                                    .when_some(live.as_ref(), |el, (_, light)| {
                                        el.child(
                                            StatusDot::new(ui::status_kind(*light))
                                                .size(px(11.0))
                                                .color(ui::status_color(*light))
                                                .contrast(ui::bg_surface()),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .truncate()
                                            // 过滤时只为保住树形留下的祖先淡一档
                                            .text_color(if context_only {
                                                ui::text_muted()
                                            } else {
                                                ui::text_secondary()
                                            })
                                            .child(single_line_title(&display_title)),
                                    ),
                            )
                            .child(
                                div()
                                    // 时间/徽章行不覆盖字号 —— 原版
                                    // (`SessionList.tsx:423`)与行同为 `text-xs`,
                                    // 靠 `--text-muted` 拉开层次
                                    .mt(px(2.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .min_w(px(0.0))
                                    .text_color(ui::text_muted())
                                    .child(div().flex_none().child(
                                        match (wsl_badge, remote_badge) {
                                            (Some(distro), _) => format!(
                                                "{time} · {}·{distro}",
                                                t("sessionList", "wslBadge")
                                            ),
                                            // 远程会话标识:显示来源连接名
                                            (None, Some(name)) => format!("{time} · {name}"),
                                            (None, None) => time,
                                        },
                                    ))
                                    // worktree 来源标记:worktree 图标 + 子项目名,与时间同色同字号,
                                    // 名字过长截断;悬停给出完整路径
                                    .when_some(worktree_badge, |el, (name, path)| {
                                        let tip = tr!(
                                            "sessionList",
                                            "worktreeBadgeTitle",
                                            name = name.clone(),
                                            path = path
                                        );
                                        el.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "session-worktree-{key}"
                                                )))
                                                .flex()
                                                .items_center()
                                                .gap(px(3.0))
                                                .min_w(px(0.0))
                                                .overflow_hidden()
                                                .tip(tip)
                                                .child(
                                                    VectorIcon::new(
                                                        crate::git::ui::ICON_WORKTREE,
                                                        px(10.0),
                                                    )
                                                    .ink(ui::text_muted()),
                                                )
                                                .child(div().min_w(px(0.0)).truncate().child(name)),
                                        )
                                    }),
                            ),
                    ),
            );
        }

        if has_more {
            let remaining = total.saturating_sub(self.display_count);
            list = list.child(
                div()
                    .id("session-load-more")
                    .py(px(6.0))
                    .px(px(6.0))
                    .rounded(px(4.0))
                    .text_size(ui::font_px(11.0))
                    .text_color(ui::text_muted())
                    .cursor_pointer()
                    .hover(|el| el.text_color(ui::accent()))
                    .wave_rounded(px(4.0))
                    .on_click(cx.listener(|this: &mut Self, _, _window, cx| {
                        this.display_count += PAGE_SIZE;
                        cx.notify();
                    }))
                    .child(tr!("sessionList", "loadMore", n = remaining)),
            );
        }

        let list = scroll_body_with_bar(
            list,
            &self.list_scroll,
            "session-list-scrollbar",
            LIST_PAD_X,
            LIST_PAD_X,
            LIST_SCROLLBAR_PAD_RIGHT,
            interactive,
            cx,
        );

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(10.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(ui::border_subtle())
                    .child(
                        div()
                            .flex()
                            .gap(px(6.0))
                            .items_center()
                            .child(
                                div()
                                    .text_size(ui::font_px(11.0))
                                    .text_color(ui::text_muted())
                                    .child(t("panels", "sessions")),
                            )
                            // WSL 加载中的转圈。`wsl_loading` 落回 false 时整个
                            // 元素从树上消失,保底泵随之自停
                            .when(wsl_loading, |el| {
                                el.child(
                                    div()
                                        .id("session-wsl-spinner")
                                        .flex()
                                        .items_center()
                                        .tip(t("sessionList", "wslLoading"))
                                        .child(ui::spinner(px(12.0), ui::text_muted())),
                                )
                            })
                            // 远程来源加载中的转圈(原版 `loading && sshConnectionId`)
                            .when(loading && remote, |el| {
                                el.child(
                                    div()
                                        .id("session-remote-spinner")
                                        .flex()
                                        .items_center()
                                        .tip(t("sessionList", "remoteLoading"))
                                        .child(ui::spinner(px(12.0), ui::text_muted())),
                                )
                            })
                            // 删除进行中(WSL / 远程要几秒,确认框关了之后得有个交代)
                            .when(delete_busy, |el| {
                                el.child(
                                    div()
                                        .id("session-delete-spinner")
                                        .flex()
                                        .items_center()
                                        .tip(t("sessionList", "deleteSession.deleting"))
                                        .child(ui::spinner(px(12.0), ui::text_muted())),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            // 平铺 | 树 切换。仅在有活动项目时渲染(原版 `:295`)。
                            // 显示的字符与 tooltip **相反** —— 文案是「切到 X 视图」。
                            .when(has_project, |el| {
                                el.child(
                                    ui::mono(div())
                                        .id("session-view-toggle")
                                        .px(px(4.0))
                                        .rounded(px(3.0))
                                        .text_size(ui::font_px(12.0))
                                        .text_color(ui::text_muted())
                                        .cursor_pointer()
                                        .hover(|el| el.text_color(ui::text_primary()))
                                        .wave_rounded(px(3.0))
                                        .tip(if tree {
                                            t("sessionList", "viewFlat")
                                        } else {
                                            t("sessionList", "viewTree")
                                        })
                                        .on_click(cx.listener(|this: &mut Self, _, _window, cx| {
                                            this.toggle_view(cx);
                                        }))
                                        .child(if tree { "≡" } else { "⑂" }),
                                )
                            })
                            .child(
                                div()
                                    .id("session-refresh")
                                    .px(px(4.0))
                                    .rounded(px(3.0))
                                    .text_size(ui::font_px(12.0))
                                    .text_color(ui::text_muted())
                                    .cursor_pointer()
                                    .hover(|el| el.text_color(ui::accent()))
                                    .wave_rounded(px(3.0))
                                    .tip(t("sessionList", "refresh"))
                                    .on_click(cx.listener(|this: &mut Self, _, _window, cx| {
                                        this.refresh(true, cx);
                                    }))
                                    .child("↻"),
                            ),
                    ),
            )
            // 过滤框(见模块注释「过滤与分页」)。断链的远程项目没有可过滤的东西,不画
            .when(has_project && !remote_broken, |el| {
                el.child(
                    div()
                        .flex_none()
                        .px(px(10.0))
                        .py(px(6.0))
                        .border_b_1()
                        .border_color(ui::border_subtle())
                        // 输入框自己不吃 Esc(`clean_on_escape` 没开,它 `cx.propagate()`),
                        // 在承载它的这一层收(与项目列表重命名框同一个做法)
                        .on_key_down(cx.listener(
                            |this: &mut Self, event: &KeyDownEvent, window, cx| {
                                if event.keystroke.key == "escape" {
                                    cx.stop_propagation();
                                    this.on_filter_escape(window, cx);
                                }
                            },
                        ))
                        .child(Input::new(&self.filter).cleanable(true)),
                )
            })
            .child(list)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ai_session(session_type: &str, id: &str) -> AiSession {
        AiSession {
            id: id.to_string(),
            session_type: session_type.to_string(),
            title: String::new(),
            timestamp: String::new(),
            model: None,
            wsl_distro: None,
            ssh_connection_id: None,
            project_path: None,
        }
    }

    /// resume 命令按 agent 分派,id 过白名单(模板与白名单本身的逐条用例在 `mt_ai::agent`)。
    #[test]
    fn resume_命令按_agent_分派() {
        for (session_type, id, expected) in [
            ("claude", "abc-123", "claude --resume abc-123"),
            ("codex", "rollout_9", "codex resume rollout_9"),
            ("grok", "0199-x", "grok --resume 0199-x"),
            ("omp", "1f9d2a6b9c0d1234", "omp --resume 1f9d2a6b9c0d1234"),
            (
                "pi",
                "01a17c02-730e-74db-ab0c-337bb007000f",
                "pi --session 01a17c02-730e-74db-ab0c-337bb007000f",
            ),
            (
                "agy",
                "7e54f704-1278-4123-8ad4-11e8f6922c82",
                "agy --conversation 7e54f704-1278-4123-8ad4-11e8f6922c82",
            ),
        ] {
            assert_eq!(
                session_resume_command(&ai_session(session_type, id)).as_deref(),
                Some(expected)
            );
        }
    }

    /// agy 有列表、能续接、能复制命令,但右键菜单不出「删除会话」(要动 agy 自己的
    /// SQLite 索引,见 `mt_ai::sessions::session_delete_supported`);它只有宿主来源,
    /// 恢复不需要反查启动目录(会话按 id 全局存放)。
    #[test]
    fn agy_会话可续接不可删() {
        let s = ai_session("agy", "7e54f704-1278-4123-8ad4-11e8f6922c82");
        assert!(session_resume_command(&s).is_some());
        assert!(!mt_ai::sessions::session_delete_supported(
            &s.session_type,
            s.wsl_distro.as_deref(),
            s.ssh_connection_id.as_deref(),
        ));
        assert!(
            !mt_ai::AgentKind::parse(&s.session_type)
                .unwrap()
                .looks_up_session_cwd()
        );
    }

    /// 认不出 / 不支持续接的 agent 不再落到 `claude --resume`(旧口径的 bug:
    /// 历史面板的「恢复」「复制恢复命令」会给出一条对不上号的命令)。
    #[test]
    fn 不支持续接的_agent_不出命令() {
        for session_type in ["gemini", "whatever"] {
            assert_eq!(
                session_resume_command(&ai_session(session_type, "id1")),
                None,
                "{session_type:?}"
            );
        }
    }

    /// shell 元字符一律拦下 —— 这条命令是要原样写进 PTY 的。
    #[test]
    fn 非法会话_id_拒绝拼命令() {
        for bad in [
            "a b",
            "a;rm -rf /",
            "a|b",
            "a\nb",
            "a$(x)",
            "a`x`",
            "a\"b",
            "a'b",
            "../../etc",
            "",
            "--dangerously-skip-permissions",
        ] {
            assert!(
                session_resume_command(&ai_session("claude", bad)).is_none(),
                "应拒绝: {bad:?}"
            );
        }
        assert!(session_resume_command(&ai_session("claude", &"a".repeat(129))).is_none());
        assert!(session_resume_command(&ai_session("claude", &"a".repeat(128))).is_some());
    }

    /// 过滤词:去首尾空白、转小写,空白串等于不过滤。
    #[test]
    fn 过滤词规整() {
        assert_eq!(filter_needle(""), None);
        assert_eq!(filter_needle("   "), None);
        assert_eq!(filter_needle("  Fix Bug "), Some("fix bug".to_string()));
        assert_eq!(filter_needle("重构"), Some("重构".to_string()));
    }

    /// 过滤匹配:标题子串不分大小写;分支标题也算;agent 认规范标识与展示名两种写法。
    #[test]
    fn 过滤按标题与_agent_匹配() {
        let hit = |needle: &str, title: &str, branch: Option<&str>, agent: &str| {
            session_matches_filter(&filter_needle(needle).unwrap(), title, branch, agent)
        };
        assert!(hit("bug", "Fix the BUG in parser", None, "codex"));
        assert!(hit("解析器", "修一下解析器", None, "claude"));
        assert!(!hit("deploy", "Fix the bug", None, "codex"));
        // 树模式:分支标题命中也算(分支继承根会话的标题,真正区分它的是分支标题)
        assert!(hit(
            "rewrite",
            "同一个根标题",
            Some("rewrite in rust"),
            "claude"
        ));
        assert!(!hit("rewrite", "同一个根标题", None, "claude"));
        // agent:标识与展示名都认
        assert!(hit("CODEX", "随便", None, "codex"));
        assert!(hit("claude code", "随便", None, "claude"));
        assert!(hit("oh-my", "随便", None, "omp"));
        assert!(!hit("grok", "随便", None, "claude"));
        // agy:命令名与展示名「Antigravity CLI」都认
        assert!(hit("agy", "随便", None, "agy"));
        assert!(hit("antigravity", "随便", None, "agy"));
        assert!(!hit("antigravity", "随便", None, "claude"));
    }

    /// 重拉只看路径集合:worktree 子项目改名不重扫,增减 / 换项目才重拉。
    #[test]
    fn 查询路径集合变了才重拉() {
        let q = |path: &str, name: Option<&str>| SessionQueryPath {
            path: path.to_string(),
            worktree: name.map(str::to_string),
        };
        let before = vec![q(r"D:\x", None), q(r"D:\x\.worktrees\a", Some("a"))];
        let renamed = vec![q(r"D:\x", None), q(r"D:\x\.worktrees\a", Some("feat-a"))];
        assert!(same_query_paths(&before, &renamed));
        assert_ne!(before, renamed, "名字变了要换上新名字");
        let added = vec![
            q(r"D:\x", None),
            q(r"D:\x\.worktrees\a", Some("a")),
            q(r"D:\x\.worktrees\b", Some("b")),
        ];
        assert!(!same_query_paths(&before, &added));
        assert!(!same_query_paths(&before, &before[..1]));
        assert!(!same_query_paths(&before, &[q(r"D:\y", None)]));
        assert!(same_query_paths(&[], &[]));
    }

    #[test]
    fn wsl_来源判定() {
        assert!(has_wsl_source("\\\\wsl$\\Ubuntu\\home\\u", None));
        assert!(has_wsl_source("\\\\wsl.localhost\\Debian\\srv", None));
        assert!(has_wsl_source("D:\\Git\\x", Some("Ubuntu")));
        assert!(!has_wsl_source("D:\\Git\\x", None));
        assert!(!has_wsl_source("D:\\Git\\x", Some("")));
    }

    #[test]
    fn 时间戳解析不出来时不显示() {
        assert_eq!(format_time("不是时间"), "");
        assert_eq!(format_time(""), "");
    }

    /// 消息头的时间是绝对时刻(本地时区),解析不出来就整个不显示。
    #[test]
    fn 消息时间按本地时钟成串() {
        // 固定偏移写死时区,断言与运行机器的时区无关:UTC+8 的 00:30
        let got = format_message_time("2026-08-24T00:30:05+08:00").expect("应能解析");
        let expect = chrono::DateTime::parse_from_rfc3339("2026-08-24T00:30:05+08:00")
            .unwrap()
            .with_timezone(&chrono::Local)
            .format("%m-%d %H:%M:%S")
            .to_string();
        assert_eq!(got, expect);
        // 带毫秒与 Z 的形态(三家 agent 的记录里都出现过)照样认
        assert!(format_message_time("2026-08-24T00:30:05.123Z").is_some());
        assert!(format_message_time("").is_none());
        assert!(format_message_time("不是时间").is_none());
    }

    /// 回写:成功清掉错误,失败留着已有正文,两条都收掉「加载中」。
    ///
    /// 「旧请求不回写」本身靠丢 `Task` 取消,要 gpui 的 test-support 才测得到
    /// (本 crate 不开,见 `main.rs` 那条测试的说明),这里只钉回写的状态转移。
    #[test]
    fn 预览回写成功清错误失败留正文() {
        let msg = AiSessionMessage {
            role: "user".to_string(),
            content: "正文".to_string(),
            timestamp: String::new(),
        };
        let mut preview = Preview {
            session_id: "s1".into(),
            scroll_key: 1,
            scroll: ScrollHandle::new(),
            title: "t".into(),
            loading: true,
            error: Some("旧错误".into()),
            messages: Vec::new(),
            rendered_messages: Vec::new(),
            shown: PREVIEW_PAGE_SIZE,
            command: None,
        };

        preview.apply_loaded(Ok((vec![msg], vec!["正文".into()])));
        assert!(!preview.loading);
        assert_eq!(preview.error, None, "成功不能和错误提示同屏");
        assert_eq!(preview.messages.len(), 1);

        preview.loading = true;
        preview.apply_loaded(Err("读不到".into()));
        assert!(!preview.loading);
        assert_eq!(preview.error.as_deref(), Some("读不到"));
        assert_eq!(preview.messages.len(), 1, "失败不清已有正文");
        assert_eq!(preview.rendered_messages.len(), 1);
    }

    /// 「复制全文」拼的是 `角色 · 时间` + 正文,时间戳缺失时只留角色。
    #[test]
    fn 复制全文按角色与时间平铺() {
        let msg = |role: &str, content: &str, ts: &str| AiSessionMessage {
            role: role.to_string(),
            content: content.to_string(),
            timestamp: ts.to_string(),
        };
        let preview = Preview {
            session_id: "s1".into(),
            scroll_key: 1,
            scroll: ScrollHandle::new(),
            title: "t".into(),
            loading: false,
            error: None,
            messages: vec![
                msg("user", "问题", "2026-08-24T00:30:05+08:00"),
                msg("assistant", "回答", ""),
            ],
            rendered_messages: vec!["问题".into(), "回答".into()],
            shown: PREVIEW_PAGE_SIZE,
            command: None,
        };
        let text = preview.all_text();
        assert!(text.contains("User · "), "{text}");
        assert!(text.contains("\n问题"));
        // 时间戳缺失的那条不留悬空的分隔符
        assert!(text.contains("Assistant\n回答"), "{text}");
        // 两条之间空一行
        assert!(text.contains("问题\n\nAssistant"));
    }

    /// 分页只影响铺出去多少条,「复制全文」始终是整份。
    #[test]
    fn 复制全文不受分页影响() {
        let messages: Vec<AiSessionMessage> = (0..PREVIEW_PAGE_SIZE + 5)
            .map(|i| AiSessionMessage {
                role: "user".into(),
                content: format!("第{i}条"),
                timestamp: String::new(),
            })
            .collect();
        let preview = Preview {
            session_id: "s1".into(),
            scroll_key: 1,
            scroll: ScrollHandle::new(),
            title: "t".into(),
            loading: false,
            error: None,
            rendered_messages: messages
                .iter()
                .map(|message| message.content.clone())
                .collect(),
            messages,
            shown: PREVIEW_PAGE_SIZE,
            command: None,
        };
        let text = preview.all_text();
        assert!(text.contains(&format!("第{}条", PREVIEW_PAGE_SIZE + 4)));
    }

    /// 标题取自用户消息:多行只留第一个非空行,过长截断。
    #[test]
    fn 确认框标题收成一行() {
        assert_eq!(delete_title_preview("hi"), "hi");
        assert_eq!(delete_title_preview("\n  第一行  \n第二行"), "第一行");
        assert_eq!(delete_title_preview(""), "");
        let long = "长".repeat(DELETE_TITLE_MAX_CHARS + 1);
        let preview = delete_title_preview(&long);
        assert_eq!(preview.chars().count(), DELETE_TITLE_MAX_CHARS + 1);
        assert!(preview.ends_with('…'));
        // 恰好到上限的不截
        let exact = "长".repeat(DELETE_TITLE_MAX_CHARS);
        assert_eq!(delete_title_preview(&exact), exact);
    }

    /// 正文点明标题;提醒只在有理由时才多出一行(正文按 `\n` 分行)。
    #[test]
    fn 确认框正文按情况多出提醒() {
        let mut session = ai_session("claude", "s1");
        session.title = "只有 hi 的短会话".into();
        let lines = |recent, panes| {
            delete_confirm_message(&session, None, recent, panes)
                .split('\n')
                .count()
        };
        let plain = delete_confirm_message(&session, None, false, 0);
        assert!(plain.contains("只有 hi 的短会话"), "{plain}");
        assert_eq!(lines(false, 0), 2);
        assert_eq!(lines(true, 0), 3);
        assert_eq!(lines(false, 2), 3);
        assert_eq!(lines(true, 2), 4);
        // 远程那句要点名是哪台机器
        let remote = delete_confirm_message(&session, Some("prod-1"), false, 0);
        assert!(remote.contains("prod-1"), "{remote}");
        assert!(!plain.contains("prod-1"));
        // 未上报身份的提醒要说出是哪家(展示名,不是 session_type)
        let warned = delete_confirm_message(&session, None, false, 2);
        assert!(warned.contains("Claude Code"), "{warned}");
    }

    /// 补充行列出每条路径;pi 与有分支的会话多交代一句;用量那句恒在。
    #[test]
    fn 确认框补充行列出路径与连带范围() {
        let paths = [
            ("/a/s1.jsonl".to_string(), false),
            ("/a/s1".to_string(), true),
        ];
        let claude = delete_confirm_details(&ai_session("claude", "s1"), &paths, 0);
        // 标题行 + 2 条路径 + 用量
        assert_eq!(claude.len(), 4, "{claude:?}");
        assert_eq!(claude[1], "• /a/s1.jsonl");
        // 目录那条多一段「整个目录」的后缀
        assert!(claude[2].starts_with("• /a/s1") && claude[2] != "• /a/s1");

        let forked = delete_confirm_details(&ai_session("claude", "s1"), &paths, 3);
        assert_eq!(forked.len(), 5);
        assert!(forked[3].contains('3'), "{forked:?}");

        let pi = delete_confirm_details(&ai_session("pi", "s1"), &paths, 0);
        assert_eq!(pi.len(), 5, "pi 多一行说明文件内的分支一并删除");
    }

    #[test]
    fn 删除错误带上路径与原始信息() {
        for err in [
            SessionDeleteError::Unsafe("/a/link".into()),
            SessionDeleteError::Changed("/a/link".into()),
            SessionDeleteError::Io {
                path: "/a/link".into(),
                message: "denied".into(),
            },
        ] {
            assert!(delete_error_message(&err).contains("/a/link"), "{err:?}");
        }
        assert_eq!(
            delete_error_message(&SessionDeleteError::Remote("连接断了".into())),
            "连接断了"
        );
        for err in [
            SessionDeleteError::InvalidId,
            SessionDeleteError::Unsupported,
            SessionDeleteError::NotFound,
        ] {
            assert!(!delete_error_message(&err).is_empty(), "{err:?}");
        }
    }

    #[test]
    fn 溢出阈值过滤零点几像素误差() {
        assert!(!is_overflow_y(px(0.0)));
        assert!(!is_overflow_y(px(0.5)));
        assert!(!is_overflow_y(SCROLLBAR_EPSILON));
        assert!(is_overflow_y(px(1.5)));
        assert!(is_overflow_y(px(500.0)));
    }

    #[test]
    fn 预览滚动容器与滚动条_id_跨次打开互不碰撞() {
        assert_ne!(preview_body_id(1), preview_body_id(2));
        assert_ne!(preview_scrollbar_id(1), preview_scrollbar_id(2));
        assert_ne!(preview_body_id(1), preview_scrollbar_id(1));
    }

    fn open_session_panel_e2e(
        cx: &mut gpui::TestAppContext,
    ) -> (Entity<SessionPanel>, &mut gpui::VisualTestContext) {
        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(crate::toast::init);
        cx.update(crate::menu::init);
        cx.update(crate::hotkeys::bind_keys);
        let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let store_for_panel = store.clone();
        let (panel, vcx) =
            cx.add_window_view(|window, cx| SessionPanel::new(store_for_panel, window, cx));
        vcx.simulate_resize(gpui::size(px(420.0), px(520.0)));
        draw_session_panel_frames(vcx, 3);
        (panel, vcx)
    }

    fn draw_session_panel_frames(vcx: &mut gpui::VisualTestContext, n: usize) {
        for _ in 0..n {
            vcx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            vcx.run_until_parked();
        }
    }

    fn make_long_messages(count: usize) -> (Vec<AiSessionMessage>, Vec<String>) {
        let mut messages = Vec::with_capacity(count);
        let mut rendered = Vec::with_capacity(count);
        for i in 0..count {
            let text = format!(
                "第 {i} 条对话内容：\n\n- 关键检查项 A\n- 关键检查项 B\n- 详细说明文字用于撑高消息卡片高度，确保超过一屏视口高度。"
            );
            messages.push(AiSessionMessage {
                role: if i % 2 == 0 { "user" } else { "assistant" }.to_string(),
                content: text.clone(),
                timestamp: "2026-12-16T09:00:00+08:00".to_string(),
            });
            rendered.push(text);
        }
        (messages, rendered)
    }

    /// 端到端回归（issue #118）：长对话明细自动显现常显纵向滚动条，
    /// 鼠标拖动滑块与点击轨道都能平滑上下滚动，点击「加载更多」保持滚动位置，
    /// 切到短对话时不显示滚动条且重置回顶部。
    #[gpui::test]
    fn 视图e2e_对话明细长内容可拖动滚动条并支持点轨道与加载更多保位(
        cx: &mut gpui::TestAppContext,
    ) {
        let (panel, vcx) = open_session_panel_e2e(cx);
        let (messages, rendered) = make_long_messages(PREVIEW_PAGE_SIZE + 10);

        // 1. 先进入加载态（此时仅一行「加载中」，不满一屏，不应渲染滚动条），
        //    再经 `apply_loaded` 灌入长消息：不依赖任何滚轮/悬停，探针应自动显现常显滚动条
        panel.update(vcx, |p, cx| {
            p.preview_seq += 1;
            p.preview = Some(Preview {
                session_id: "long-session".into(),
                scroll_key: p.preview_seq,
                scroll: ScrollHandle::new(),
                title: "长对话".into(),
                loading: true,
                error: None,
                messages: Vec::new(),
                rendered_messages: Vec::new(),
                shown: PREVIEW_PAGE_SIZE,
                command: None,
            });
            p.drill.jump(&true);
            cx.notify();
        });
        draw_session_panel_frames(vcx, 2);
        assert!(
            vcx.debug_bounds("session-preview-scrollbar-1").is_none(),
            "加载态仅一行提示，不应提前画出滚动条"
        );

        panel.update(vcx, |p, cx| {
            p.preview
                .as_mut()
                .unwrap()
                .apply_loaded(Ok((messages, rendered)));
            cx.notify();
        });
        // 首帧排版后探针约下一帧补上滚动条与让位，画 3 帧稳定
        draw_session_panel_frames(vcx, 3);

        let bar_bounds = vcx
            .debug_bounds("session-preview-scrollbar-1")
            .expect("长对话明细应自动渲染常显纵向滚动条");
        assert!(
            bar_bounds.right() <= px(420.5) && bar_bounds.size.height > px(300.0),
            "稳态下滚动条应落在视口内并铺满正文区高度，实际={bar_bounds:?}"
        );
        let copy_bounds = vcx
            .debug_bounds("session-msg-copy-0")
            .expect("首条消息的复制按钮应已渲染");
        let track_left = bar_bounds.right() - px(SCROLLBAR_GUTTER_PX);
        assert!(
            copy_bounds.right() <= track_left,
            "右侧让位应避免滚动条轨道压住消息复制按钮：copy_right={:?}, track_left={:?}",
            copy_bounds.right(),
            track_left
        );

        let max_y_initial = panel.read_with(&*vcx, |p, _| {
            f32::from(p.preview.as_ref().unwrap().scroll.max_offset().y)
        });
        assert!(
            max_y_initial > 200.0,
            "长对话应明显超出视口，实际 max_offset.y = {max_y_initial}"
        );

        // 2. 鼠标按住顶部滑块向下拖动：滚动偏移应明显下移
        let thumb_x = bar_bounds.right() - px(6.0);
        let thumb_start_y = bar_bounds.top() + px(16.0);
        let drag_mid_y = bar_bounds.top() + bar_bounds.size.height * 0.45;
        let drag_bottom_y = bar_bounds.bottom() - px(8.0);

        vcx.simulate_mouse_move(
            gpui::point(thumb_x, thumb_start_y),
            None,
            gpui::Modifiers::none(),
        );
        vcx.simulate_mouse_down(
            gpui::point(thumb_x, thumb_start_y),
            MouseButton::Left,
            gpui::Modifiers::none(),
        );
        draw_session_panel_frames(vcx, 2);
        vcx.simulate_mouse_move(
            gpui::point(thumb_x, drag_mid_y),
            Some(MouseButton::Left),
            gpui::Modifiers::none(),
        );
        draw_session_panel_frames(vcx, 2);

        let mid_scroll_y = panel.read_with(&*vcx, |p, _| {
            -f32::from(p.preview.as_ref().unwrap().scroll.offset().y)
        });
        assert!(
            mid_scroll_y > 100.0,
            "向下拖动滚动条滑块后应向下滚动，实际 scroll_y = {mid_scroll_y}"
        );

        // 继续拖到接近底部再松开
        vcx.simulate_mouse_move(
            gpui::point(thumb_x, drag_bottom_y),
            Some(MouseButton::Left),
            gpui::Modifiers::none(),
        );
        vcx.simulate_mouse_up(
            gpui::point(thumb_x, drag_bottom_y),
            MouseButton::Left,
            gpui::Modifiers::none(),
        );
        draw_session_panel_frames(vcx, 2);

        let bottom_scroll_y = panel.read_with(&*vcx, |p, _| {
            -f32::from(p.preview.as_ref().unwrap().scroll.offset().y)
        });
        assert!(
            bottom_scroll_y > mid_scroll_y,
            "拖至底部时滚动位置应进一步增大：mid={mid_scroll_y}, bottom={bottom_scroll_y}"
        );

        // 3. 点击轨道上部空白处：应向上跳转
        let track_upper_y = bar_bounds.top() + px(24.0);
        vcx.simulate_mouse_move(
            gpui::point(thumb_x, track_upper_y),
            None,
            gpui::Modifiers::none(),
        );
        vcx.simulate_mouse_down(
            gpui::point(thumb_x, track_upper_y),
            MouseButton::Left,
            gpui::Modifiers::none(),
        );
        vcx.simulate_mouse_up(
            gpui::point(thumb_x, track_upper_y),
            MouseButton::Left,
            gpui::Modifiers::none(),
        );
        draw_session_panel_frames(vcx, 2);

        let jumped_scroll_y = panel.read_with(&*vcx, |p, _| {
            -f32::from(p.preview.as_ref().unwrap().scroll.offset().y)
        });
        assert!(
            jumped_scroll_y < bottom_scroll_y - 100.0,
            "点击滚动条轨道上部应跳回较靠前位置：before={bottom_scroll_y}, after={jumped_scroll_y}"
        );

        // 4. 扩页（等价于点击「加载更多」）：max_offset 增长，当前滚动位置不跳回顶部
        let before_more_y = panel.read_with(&*vcx, |p, _| {
            let s = &p.preview.as_ref().unwrap().scroll;
            s.set_offset(gpui::point(px(0.0), px(-300.0)));
            -f32::from(s.offset().y)
        });
        draw_session_panel_frames(vcx, 2);
        panel.update(vcx, |p, cx| {
            p.preview.as_mut().unwrap().shown += PREVIEW_PAGE_SIZE;
            cx.notify();
        });
        draw_session_panel_frames(vcx, 3);

        let (after_more_y, max_y_after_more) = panel.read_with(&*vcx, |p, _| {
            let s = &p.preview.as_ref().unwrap().scroll;
            (-f32::from(s.offset().y), f32::from(s.max_offset().y))
        });
        assert!(
            max_y_after_more > max_y_initial + 50.0,
            "加载更多后内容总滚动范围应变大：before={max_y_initial}, after={max_y_after_more}"
        );
        assert!(
            (after_more_y - before_more_y).abs() < 1.0,
            "加载更多不应丢失当前滚动位置：before={before_more_y}, after={after_more_y}"
        );

        // 5. 切到一条不满一屏的短对话（约 140px 高，520px 视口远不满一屏）：
        //    滚动回顶部且不显示滚动条
        let short_text = "简短提问第一行\n\n简短提问第二行\n\n简短提问第三行\n\n简短提问第四行";
        let short_msg = AiSessionMessage {
            role: "user".into(),
            content: short_text.into(),
            timestamp: String::new(),
        };
        panel.update(vcx, |p, cx| {
            p.preview_seq += 1;
            p.preview = Some(Preview {
                session_id: "short-session".into(),
                scroll_key: p.preview_seq,
                scroll: ScrollHandle::new(),
                title: "短对话".into(),
                loading: false,
                error: None,
                messages: vec![short_msg],
                rendered_messages: vec![short_text.into()],
                shown: PREVIEW_PAGE_SIZE,
                command: None,
            });
            cx.notify();
        });
        draw_session_panel_frames(vcx, 3);

        assert!(
            vcx.debug_bounds("session-preview-scrollbar-2").is_none(),
            "不满一屏的短对话不应画滚动条"
        );
        let short_offset_y = panel.read_with(&*vcx, |p, _| {
            f32::from(p.preview.as_ref().unwrap().scroll.offset().y)
        });
        assert!(
            short_offset_y.abs() < 0.5,
            "切换新会话后滚动位置应归零，实际={short_offset_y}"
        );

        // 6. 窗口缩放翻转溢出态：短会话压矮到溢出 -> 自动显出滚动条；再拉高回不满一屏 -> 自动收起
        vcx.simulate_resize(gpui::size(px(420.0), px(120.0)));
        draw_session_panel_frames(vcx, 3);
        let resized_max_y = panel.read_with(&*vcx, |p, _| {
            f32::from(p.preview.as_ref().unwrap().scroll.max_offset().y)
        });
        assert!(
            vcx.debug_bounds("session-preview-scrollbar-2").is_some(),
            "视口压矮导致溢出后应自动显现滚动条，实际 max_offset.y={resized_max_y}"
        );
        vcx.simulate_resize(gpui::size(px(420.0), px(520.0)));
        draw_session_panel_frames(vcx, 3);
        assert!(
            vcx.debug_bounds("session-preview-scrollbar-2").is_none(),
            "视口拉高恢复不满一屏后应自动收起滚动条"
        );
    }

    /// 回归：会话首条消息带换行时，标题折成一行显示，不再把详情顶栏与列表行撑高。
    #[gpui::test]
    fn 视图e2e_多行标题不撑高顶栏与列表行(cx: &mut gpui::TestAppContext) {
        const MULTI_LINE: &str = "@docs/plan.md\n\n按这个改\n1. 第一步\n2. 第二步\n3. 第三步";
        let (panel, vcx) = open_session_panel_e2e(cx);
        let session = |id: &str, title: &str| AiSession {
            id: id.into(),
            session_type: "claude".into(),
            title: title.into(),
            timestamp: "2026-12-16T09:00:00+08:00".into(),
            model: None,
            wsl_distro: None,
            ssh_connection_id: None,
            project_path: None,
        };

        panel.update(vcx, |p, cx| {
            p.project_path = Some("D:/test".into());
            p.host = vec![session("one", "单行标题"), session("multi", MULTI_LINE)];
            cx.notify();
        });
        draw_session_panel_frames(vcx, 3);
        let one = vcx.debug_bounds("session-row-claude-host-one").unwrap();
        let multi = vcx.debug_bounds("session-row-claude-host-multi").unwrap();
        assert_eq!(
            multi.size.height, one.size.height,
            "多行标题的列表行应与单行标题等高"
        );

        let mut title_height = |title: &str| {
            let title = title.to_string();
            panel.update(vcx, |p, cx| {
                p.preview_seq += 1;
                p.preview = Some(Preview {
                    session_id: "s".into(),
                    scroll_key: p.preview_seq,
                    scroll: ScrollHandle::new(),
                    title,
                    loading: true,
                    error: None,
                    messages: Vec::new(),
                    rendered_messages: Vec::new(),
                    shown: PREVIEW_PAGE_SIZE,
                    command: None,
                });
                p.drill.jump(&true);
                cx.notify();
            });
            draw_session_panel_frames(vcx, 2);
            vcx.debug_bounds("session-preview-title")
                .unwrap()
                .size
                .height
        };
        let one = title_height("单行标题");
        assert_eq!(title_height(MULTI_LINE), one, "多行标题不应撑高详情顶栏");
        assert_eq!(
            title_height(&"很长的标题".repeat(40)),
            one,
            "超长标题应截断而不是折行"
        );
    }

    /// 端到端回归：会话列表超出视口时同样提供常显纵向滚动条并可拖动。
    #[gpui::test]
    fn 视图e2e_会话列表超出视口时显现滚动条并可拖动(
        cx: &mut gpui::TestAppContext,
    ) {
        let (panel, vcx) = open_session_panel_e2e(cx);
        let sessions: Vec<AiSession> = (0..PAGE_SIZE)
            .map(|i| AiSession {
                id: format!("s-{i}"),
                session_type: "claude".into(),
                title: format!("第 {i} 条历史会话标题"),
                timestamp: "2026-12-16T09:00:00+08:00".into(),
                model: None,
                wsl_distro: None,
                ssh_connection_id: None,
                project_path: None,
            })
            .collect();

        panel.update(vcx, |p, cx| {
            p.project_path = Some("D:/test".into());
            p.host = sessions;
            cx.notify();
        });
        draw_session_panel_frames(vcx, 3);

        let bar_bounds = vcx
            .debug_bounds("session-list-scrollbar")
            .expect("会话列表超出视口时应渲染纵向滚动条");
        let thumb_x = bar_bounds.right() - px(6.0);
        let thumb_start_y = bar_bounds.top() + px(16.0);
        let drag_to_y = bar_bounds.bottom() - px(16.0);

        vcx.simulate_mouse_move(
            gpui::point(thumb_x, thumb_start_y),
            None,
            gpui::Modifiers::none(),
        );
        vcx.simulate_mouse_down(
            gpui::point(thumb_x, thumb_start_y),
            MouseButton::Left,
            gpui::Modifiers::none(),
        );
        draw_session_panel_frames(vcx, 2);
        vcx.simulate_mouse_move(
            gpui::point(thumb_x, drag_to_y),
            Some(MouseButton::Left),
            gpui::Modifiers::none(),
        );
        vcx.simulate_mouse_up(
            gpui::point(thumb_x, drag_to_y),
            MouseButton::Left,
            gpui::Modifiers::none(),
        );
        draw_session_panel_frames(vcx, 2);

        let scrolled_y = panel.read_with(&*vcx, |p, _| -f32::from(p.list_scroll.offset().y));
        assert!(
            scrolled_y > 50.0,
            "拖动会话列表滚动条应向下滚动，实际 scroll_y = {scrolled_y}"
        );
    }
}
