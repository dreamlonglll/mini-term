//! 非终端 GUI Agent Session 视图模块（与终端 tab 同级挂载在 `TerminalArea` 的 `SplitNode::Leaf` 内）。
//!
//! 组件树：
//! ```text
//! AgentSessionView
//!  ├─ Timeline (ChatScroller 虚拟列表 + 居中对话流 + 增量冻结 Markdown + 聚合 WorkLog + 右侧导航 rail
//!  │            + 「回到最新」32px 圆钮；最小高度 clamp(20, 40%, 65) 个 spacing 单位)
//!  ├─ Dock (分级收缩：任务清单 / diff / 交互卡 / 引用条 / 排队卡 / 输入框；有待处理交互时卡片顶替输入框，
//!  │        子代理的只读页签没有输入框，换成一行说明，见 `subagent_view`)
//!  ├─ Header (24px 透明叠加条，只有右侧 ⚙ 聊天设置下拉菜单钮)
//!  ├─ ChatFindBar (可选 Ctrl+F 会话内查找条)
//!  └─ Overlays (Rewind 确认浮层 / 拖拽遮罩 / 图片大图预览 / pane 右键菜单)
//! ```
//!
//! 骨架、字号阶梯、配色混比、贴底跟随与键位路由对标 orca native chat（B1，纯逻辑在
//! `mt_app_core::agent_session::chat_layout`）。

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    App, AppContext as _, Bounds, Context, Entity, EntityInputHandler as _, EventEmitter,
    FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent, ModifiersChangedEvent,
    MouseButton, ParentElement, Pixels, Point, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Task, Window, actions, canvas, div,
    prelude::FluentBuilder as _, px, relative,
};
use gpui_component::diff::DiffState;
use gpui_component::input::{
    InlineToken, InlineTokenClickEvent, InputContent, InputEvent, InputState, TextareaState,
};
use mt_app_core::agent_session::chat_layout::{
    DockFitApplies, DockFitMeasure, DockFitState, DockSpan, JUMP_BUTTON_BOTTOM_UNITS,
    JUMP_BUTTON_HIDDEN_SHIFT_PX, JUMP_BUTTON_SIZE_PX, JUMP_BUTTON_TRANSITION_MS,
    PANE_HEADER_BUTTON_WIDTH_PX, PANE_HEADER_HEIGHT_PX, PANE_HEADER_ICON_PX, ReaderScroll, RootKey,
    RootKeyRoute, TRANSCRIPT_BOTTOM_UNITS, TRANSCRIPT_TOP_UNITS, WIDE_VIEWPORT_PX,
    chat_font_size_action_enabled, chat_font_size_for_action, empty_state_compact, rail_fits,
    reader_scroll_for_key, root_key_route, timeline_floor_px, transcript_inset_x_px,
};
use mt_app_core::agent_session::session_context_for_copy;
use mt_app_core::agent_session::{
    AGENT_PASTE_FILE_PREFIX, AGENT_PASTE_FOLDER, AgentDriverKind, AgentRunStatus, AgentSessionId,
    AgentThreadState, BuiltinSlashCommand, ChatContentWidth, ChatFontSizeAction,
    ClipboardPasteDecision, ClipboardPasteInput, ComposerDraft, ComposerHistoryCursor,
    ComposerNoticeKind, ComposerNotices, ComposerPlaceholder, ComposerSendAction,
    ComposerSubmission, ComposerTriggerKind, DraftInlineToken, FollowUpBehavior, ForkCommandTarget,
    HiddenCharKind, HostSlashCommand, ImageIntakeKind, InlinePillKind, IntakeCandidate, KeyedRow,
    LARGE_PASTE_THRESHOLD_BYTES, MAX_ATTACHMENTS_PER_INTAKE, MAX_IMAGE_ATTACHMENTS_PER_MESSAGE,
    MessageAttachment, ModelArgMatch, ModelPickerRow, NewRowsAnchor, NewRowsLeftAt, NoticeAction,
    PendingImageInsertionTracker, PendingInteraction, PermissionMode, PlanStep, QueuedEditOutcome,
    ReplyQuote, STEER_CHORD_HOLD_MS, SkillSourceKind, SlashMenuItem, SteerPreview, TimelineItem,
    ToolbarFit, TurnStatus, append_draft_text, classify_attachment_path, classify_clipboard_html,
    composer_placeholder, count_missing_images, decide_clipboard_image_paste, decode_pill_token_id,
    detect_composer_trigger, encode_pill_token_id, exceeds_total_image_bytes,
    extend_replacement_range_for_trailing_space, extract_candidate_file_paths, fork_command_target,
    is_paste_as_text_shortcut, local_image_count, model_picker_rows, new_rows_anchor,
    new_rows_left_at, normalize_patch_for_diff_viewer, parse_clipboard_image_paths,
    parse_host_slash_command, plan_attachment_intake, plan_row_patch, quote_block_for_composer,
    rank_file_completions, rank_slash_menu_items, replace_text_range, reply_excerpt,
    resolve_composer_enter_action, resolve_effort_argument, resolve_model_argument,
    resolve_skill_source_kind, running_send_behavior, search_skill_items,
    serialize_composer_submission, skills_for_slash_menu, slash_commands_for_slash_menu,
    slash_items_for_prompt_position, strip_hidden_characters, total_image_attachment_bytes,
};
use mt_service::agent_session::{AgentSessionManager, QueuedEditStart, SubmissionRoute};
use mt_ui::tooltip::TooltipExt as _;

use crate::clipboard::{self, ClipboardImage};
use crate::i18n::{t, tr};
use crate::notify::ToastKind;
use crate::prompt::Confirm;
use crate::store::{AppStore, StoreEvent};
use crate::toast;
use crate::ui;
use mt_ui::wave::WaveExt as _;

mod async_questions;
mod aux_ui;
#[cfg(test)]
mod b5_e2e_fix_tests;
#[cfg(test)]
mod b6b_tests;
#[cfg(test)]
mod b7_tests;
#[cfg(test)]
mod b9_e2e_fix_tests;
#[cfg(test)]
mod b9_image_chip_tests;
#[cfg(test)]
mod b9_queue_tests;
#[cfg(test)]
mod b9_skills_tests;
mod chained_scroll;
mod chat_image_cache;
mod chat_images;
mod code_block;
mod composer;
mod context_ring;
mod diff_view;
#[cfg(test)]
mod e2e_fix_tests;
mod find;
mod goal;
mod history_window;
pub(crate) mod icons;
mod image_chips;
mod image_intake;
mod interaction;
mod link_menu;
mod markdown_cache;
mod markdown_keys;
mod math;
mod md_memo;
mod message_rows;
mod new_dialog;
mod popover_motion;
#[cfg(test)]
mod prerelease_fix_tests;
mod prompt_suggestion;
mod pulse;
mod queue_room;
mod quota_bar;
mod rail;
mod roster;
mod scrollbar;
mod scroller;
mod side_chat;
mod skills_menu;
mod subagent_sheet;
mod subagent_view;
#[cfg(test)]
mod t3_image_paste_tests;
pub(crate) mod theme;
mod timeline;
pub(crate) mod tool_words;
mod workspace_chip;

pub use composer::COMPOSER_CONTEXT;
use goal::goal_mode_available;
pub(crate) use icons::{ICON_ROTATE_CCW, ICON_SPARKLE};
pub use interaction::{APPROVAL_CARD_CONTEXT, QUESTION_LINE_CONTEXT};
use mt_app_core::agent_session::{is_bare_goal_command, parse_side_chat_command};
pub use new_dialog::{driver_vendor, open_default_gui_session, open_gui_session};

actions!(
    agent_session,
    [
        AgentComposerSend,
        AgentComposerAltSend,
        AgentComposerSteerQueuedHead
    ]
);

/// 视图向 `AppStore` 上报的焦点事件（与 `PaneEvent::Focused` 同构，驱动多分屏焦点底线）。
pub enum AgentViewEvent {
    Focused,
}

impl EventEmitter<AgentViewEvent> for AgentSessionView {}

use code_block::SessionCodeFeedback;
use diff_view::DiffStateCache;
use icons::{
    ICON_ALERT, ICON_ARROW_DOWN, ICON_CHECK, ICON_CHEVRON_RIGHT, ICON_CLIPBOARD, ICON_CLOSE,
    ICON_COPY, ICON_LIST_CHECKS, ICON_MESSAGE_SQUARE, ICON_MINUS, ICON_PAPERCLIP, ICON_PLUS,
    ICON_RESET, ICON_REWIND, ICON_SEARCH, ICON_SETTINGS, icon,
};
use interaction::InteractionCardState;
use scroller::ChatScrollerState;
use subagent_view::SessionSource;
use theme::{ChatTokens, ChatTypography};
use timeline::{
    HistoryLoaderPhase, ProjectOptions, TimelineRow, WorkLogEntry, project_rows_with_options,
    render_row, render_task_row, session_markdown_style,
};

/// 历史分页加载指示器延迟出现时长（§5.1：200ms 防闪屏）。
const OLDER_LOADER_SPINNER_DELAY: Duration = Duration::from_millis(200);
/// 向上滚动预取更早历史页的每页视觉行预算（§5.1：~200 行）。
const OLDER_HISTORY_PAGE_ROWS: usize = 200;

/// 「回到此处（Rewind to here?）」模态确认框状态（§5.2）。
#[derive(Clone, Debug)]
struct RewindHereDialog {
    turn_seq: u64,
    has_checkpoint: bool,
    restore_files: bool,
}

/// dock 分级收缩一帧的测量（canvas 探针在 prepaint 时写入，同帧末尾的观察探针读）。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct DockProbe {
    pane_height: f32,
    /// 面板顶边的窗口 y（与 `dock_top` 相减得时间线区的实际高度）。
    pane_top: f32,
    dock_top: f32,
    dock_bottom: f32,
    /// dock 内容末尾探针的 y（内容按当前档排出来的自然底边）。
    content_bottom: f32,
    /// 交互卡卡体（`overflow_hidden` 的裁剪框）的上下边；本帧没画卡片时为空（render 开头清掉）。
    card_clip: DockSpan,
    /// 交互卡钉住部件（标题行、页脚）合起来的上下边；同上。
    card_pinned: DockSpan,
}

/// 交互卡里的 dock 探针挂在哪一层（见 [`AgentSessionView::dock_card_probe`]）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DockCardPart {
    /// 卡体：会裁掉溢出内容的那一层。
    Clip,
    /// 钉住的标题行 / 页脚。
    Pinned,
}

/// 流式 delta 期间的渲染节流窗口（约 30Hz，避免每个 token 都触发整页重排）。
const STREAM_FLUSH_INTERVAL: Duration = Duration::from_millis(33);
/// 复制按钮 ✓ 状态保持时长（orca 规范：1.5s）。
const MESSAGE_COPIED_DURATION: Duration = Duration::from_millis(1500);
/// 空会话连接加载指示器的延迟出现时长（orca 规范：250ms 防闪屏）。
const CONNECTING_SPINNER_DELAY: Duration = Duration::from_millis(250);
/// 运行中回合实时计时更新间隔。
const ELAPSED_TICK_INTERVAL: Duration = Duration::from_secs(1);
/// 草稿自动落盘防抖窗口（§5.6：250ms）。
const DRAFT_SAVE_DEBOUNCE: Duration = Duration::from_millis(250);
/// 存完多久回头看写线程的结果（R1#48）。
const DRAFT_SAVE_CHECK: Duration = Duration::from_millis(400);
/// 草稿没存进去时隔多久重存一次（R1#48）。
const DRAFT_SAVE_RETRY: Duration = Duration::from_secs(5);
/// 上下文环悬停打开延迟（§5.6：150ms 防滑过误闪）。
const CONTEXT_HOVER_OPEN_DELAY: Duration = Duration::from_millis(150);
/// 上下文环鼠标移出关闭宽限期（允许鼠标移入浮卡，对齐 orca `HOVER_CLOSE_DELAY_MS = 100`）。
const CONTEXT_HOVER_CLOSE_DELAY: Duration = Duration::from_millis(100);
/// 停止按钮防双击间隔（§5.6：350ms）。
const STOP_DEBOUNCE_WINDOW: Duration = Duration::from_millis(350);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CompletionKind {
    File,
    Command,
    Skill,
}

/// 输入框要截下来的导航键（见 `handle_composer_nav_key`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ComposerNavKey {
    Up,
    Down,
    Tab,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CompletionGroup {
    Commands,
    Skills,
    Files,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CompletionAction {
    InsertFile(String),
    InsertSkill(String),
    /// agent 自己的斜杠命令：Tab 只补全成 `/name `；`dispatch`（位于句首）时 Enter / 点击直接发出。
    ProviderCommand {
        name: String,
        dispatch: bool,
    },
    /// 宿主命令（`/model` `/effort` `/plan` `/default`）：Enter / 点击执行，Tab 只补全文本。
    Host(BuiltinSlashCommand),
}

#[derive(Clone, Debug)]
pub(super) struct CompletionItem {
    /// 所属分组（用于渲染 2xs 大写分组标题）。
    pub group: Option<CompletionGroup>,
    /// 是否目录项（`@` 文件补全用文件夹图标）。
    pub is_dir: bool,
    /// 可选弱化前缀（如 `/` 菜单里的 `/skill:` 或 `$` 菜单里的 `$`）。
    pub muted_prefix: Option<String>,
    pub label: String,
    pub description: String,
    /// 可选右侧来源徽章（Project / Personal / Built-in / Plugin）。
    pub badge: Option<String>,
    /// 命令的参数提示（mono 灰字，跟在 token 后面）。
    pub argument_hint: String,
    /// 悬停提示（`@` 文件行的完整路径）。
    pub title: Option<String>,
    pub action: CompletionAction,
}

#[derive(Clone, Debug)]
pub(super) struct CompletionPopup {
    pub kind: CompletionKind,
    pub trigger_start_byte: usize,
    pub trigger_end_byte: usize,
    pub trigger_key: String,
    /// 触发词当前的查询串：查询变了高亮回到最佳匹配，没变（数据刷新）保留用户移过的高亮。
    pub query: String,
    pub items: Vec<CompletionItem>,
    pub selected: usize,
    pub loading: bool,
    pub error: Option<String>,
    /// `/` 与 `$` 菜单里技能目录的状态行与空文案（R1#24，见 `skills_menu`）。
    pub skill_menu: mt_app_core::agent_session::SkillMenuLayout,
}

/// 单个 GUI Agent Session 页签视图实体。
pub struct AgentSessionView {
    id: AgentSessionId,
    store: Entity<AppStore>,
    manager: Arc<AgentSessionManager>,
    /// 内容从哪来：管理器里的会话，还是一份只读的子代理记录（见 `subagent_view`）。
    source: SessionSource,
    focus_handle: FocusHandle,
    pub(super) composer_input: Entity<TextareaState>,
    pub(super) attachments: Vec<MessageAttachment>,
    /// 正在后台解码 / 缩放 / 压缩的图片占位槽位（对标 t3code `PreparingComposerImage`）。
    preparing_images: Vec<image_intake::PreparingImageSlot>,
    next_preparing_image_id: u64,
    preparing_image_tasks: HashMap<u64, Task<()>>,
    /// 后台准备 / IME 组字期间的文本粘贴位置锚点追踪器（对标 t3code `composerAttachmentInsertion.ts`）。
    pending_image_insertions: PendingImageInsertionTracker,
    /// 上一次同步的输入框正文快照，供 `InputEvent::Change` 推导编辑区间并映射挂起锚点。
    last_composer_text: String,
    /// 因中文 IME 正在组字而暂缓插入的行内图片 chip 队列，组字结束或提交前自动按锚点补插。
    deferred_image_chips: Vec<image_chips::DeferredImageChipInsertion>,
    /// 草稿图片附件的字节级指纹索引，用于截图连贴与跨路径同图去重。
    image_fingerprints: image_intake::ImageFingerprintIndex,
    /// 图片仍在后台准备时用户触发发送：挂起等待全部图片就绪后自动发出。
    held_send: Option<image_intake::HeldComposerSend>,
    composer_draft_revision: u64,
    /// 后台准备完成的图片正在插入行内 chip：该次 `InputEvent::Change` 不算用户编辑、不取消 `held_send`。
    joining_prepared_image: bool,
    #[cfg(test)]
    test_clipboard_html: Option<String>,
    scroller_state: Entity<ChatScrollerState>,
    /// 时间线视口自己的焦点：点空白处落在这里，PageUp / PageDown / Home / End / ↑↓ / 空格按它滚
    /// （orca `native-chat-reader-scroll-input`），可打印键转进输入框。
    timeline_focus: FocusHandle,
    cached_rows: Rc<Vec<TimelineRow>>,
    /// 视图级 Markdown `TextViewState` 缓存（切 tab / 过渡动画 / 查找开关不销毁重建）。
    markdown_cache: markdown_cache::MarkdownCacheHandle,
    /// 供 `ListState::set_item_measurement_readiness` 闭包只读查询的最新行快照。
    readiness_rows: Rc<RefCell<Rc<Vec<TimelineRow>>>>,
    last_seen_revision: u64,
    dirty_while_hidden: bool,
    refresh_count: usize,
    expanded_items: HashSet<String>,
    /// 用户手动展开工作过程的已完成回合 seq 集合（默认折叠）。
    expanded_turns: HashSet<u64>,
    question_drafts: HashMap<String, HashMap<String, String>>,
    interaction_card: InteractionCardState,
    pub(super) completion: Option<CompletionPopup>,
    /// 补全列表的滚动句柄：键盘移动高亮时把那一行滚进视野（R1#31）。
    pub(super) completion_scroll: ScrollHandle,
    /// 补全菜单里技能状态行的显隐计时（R1#24，见 `skills_menu`）。
    skill_menu_state: skills_menu::SkillMenuState,
    /// 输入卡上方的提示条（粘贴失败 / 隐藏字符 / 宿主命令错误等，R1#34）。
    pub(super) composer_notices: ComposerNotices,
    dismissed_trigger_key: Option<String>,
    completion_last_mouse_pos: Option<Point<Pixels>>,
    project_files: Option<Vec<String>>,
    files_loading: bool,
    files_load_error: Option<String>,
    recent_files: Vec<String>,
    turn_diff_preview: Option<(u64, String)>,
    diff_cache: DiffStateCache,
    plan_dock_expanded: bool,
    code_feedback: Entity<SessionCodeFeedback>,
    copied_msg_id: Option<String>,
    copy_reset_task: Option<Task<()>>,
    /// 回复跳转的落点行 key（描 1.5s 的环）。
    landing_row_key: Option<String>,
    landing_reset_task: Option<Task<()>>,
    reply_quote: Option<ReplyQuote>,
    /// ⚙ 按钮上一帧的窗口坐标（下拉菜单按它右对齐，orca `align="end"`）。
    settings_btn_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// 排队卡的折叠 / 行数上限 / dock 放不下时自动折起（R2#21，见 `queue_room`）。
    queue_room: queue_room::QueueRoomView,
    /// dock 分级收缩状态机与本帧测量（见 [`Self::observe_dock_fit`]）。
    dock_fit: DockFitState,
    dock_probe: Rc<Cell<DockProbe>>,
    /// 上一帧有没有显示交互卡（卡片离开时把焦点还给输入框，orca `use-native-chat-composer-reveal-focus`）。
    card_was_shown: bool,
    /// 正在编辑的排队消息：稳定 id + 开始编辑时它的内容（保存时比较后写入）。编辑期间
    /// 管理器给这条挂着编辑租约，它不会被自动发出。
    pub(super) editing_queued: Option<(u64, ComposerSubmission)>,
    /// 排队卡里原地编辑那一行的输入框（orca `NativeChatQueuedMessageComposer`），与主输入框互不干扰。
    pub(super) queue_edit_input: Entity<TextareaState>,
    /// 原地编辑保存不了的原因（右对齐一行，如「Commands can't be saved in a queued message.」）。
    pub(super) queue_edit_error: Option<&'static str>,
    pub(super) model_popover_open: bool,
    pub(super) model_search_input: Entity<InputState>,
    /// Effort 分档滑块自己的焦点：点一下滑块即聚焦，之后方向键 / Home / End / PageUp / PageDown
    /// 换档（orca `NativeChatEffortSlider` 的 `tabIndex=0` + `onKeyDown`）。
    pub(super) effort_slider_focus: FocusHandle,
    pub(super) mode_popover_open: bool,
    pub(super) more_controls_open: bool,
    /// 模型弹层里键盘 / 悬停高亮的那一行（过滤后列表的下标）与列表滚动句柄。
    pub(super) model_highlight: usize,
    /// 模型弹层里旧模型那一截：用户点过「More models / Fewer models」就按用户的（`None` = 没点过，
    /// 当前模型是旧模型时自动展开）。每次打开弹层重来（R1#9）。
    pub(super) legacy_models_choice: Option<bool>,
    /// 输入卡闪一次的起点（R1#51：「Add to chat」、回到此处回填时触发，见 `composer_glow_strength`）。
    pub(super) composer_glow_at: Option<std::time::Instant>,
    pub(super) model_list_scroll: ScrollHandle,
    /// 权限下拉的焦点（打开即聚焦，↑↓ / 首字母 / Enter / Esc）与高亮行。
    pub(super) mode_menu_focus: FocusHandle,
    pub(super) mode_highlight: usize,
    /// 单独按住 Ctrl/Cmd 已满 150ms（主圆钮改形，orca `useNativeChatSteerChordPreview`）。
    pub(super) steer_chord_held: bool,
    steer_chord_task: Option<Task<()>>,
    /// 鼠标停在哪一条排队行上（按稳定 id 记）：编辑 / 删除钮只在这一行渲染。不用
    /// `group_hover` 切 display —— 显隐在 paint 阶段才翻转，新显示的元素没 prepaint，gpui abort。
    pub(super) hovered_queued_row: Option<u64>,
    /// 上一帧控件行的分档（「…」弹层开着时沿用，成员不变）。
    pub(super) last_toolbar_fit: RefCell<ToolbarFit>,
    context_ring_hovered: bool,
    context_popover_hovered: bool,
    pub(super) context_popover_open: bool,
    /// 上面四个弹层（模型 / 权限 / 「…」/ 上下文环）的开合动画与触发钮位置（`popover_motion`）。
    popover_motion: popover_motion::ComposerPopoverMotion,
    context_hover_task: Option<Task<()>>,
    history_cursor: ComposerHistoryCursor,
    /// ↑↓ 取回写进输入框的那段文字：输入框的 Change 事件是异步送达的，靠它认出「这是取回、不是
    /// 用户编辑」——不退出浏览、也不弹补全菜单（orca recalledFromHistory）。
    history_recalled_text: Option<String>,
    suppress_history_exit: bool,
    last_stop_click_at: Option<Instant>,
    draft_save_task: Option<Task<()>>,
    last_placeholder_text: String,
    pub(super) panel_width_px: f32,
    panel_width_cell: Rc<Cell<f32>>,
    drag_over_active: bool,
    pub(super) applied_turn_mode: Option<PermissionMode>,
    pasted_preview: Option<(String, usize, String)>,
    /// 图片查看器（R2#24 / R3#23：画廊 + 复制 PNG + 下载）与它的画廊；查看器里正显示着、图还在读的
    /// 那一张（到了换上，见 `chat_images::poll_pending_media`）。
    media_lightbox: Option<Entity<crate::image_lightbox::ImageLightbox>>,
    _media_sub: Option<Subscription>,
    media_items: Vec<chat_images::MediaItem>,
    pending_media_nav: Option<usize>,
    /// 查看器里正看着的原图：翻走 / 查看器实体释放时放（见 `chat_image_cache`）。
    media_full: chat_image_cache::FullHolds,
    /// 时间线里画过的图（按显示框缩过的那份）：视图释放时放（见 `chat_image_cache`）。
    chat_images: Rc<chat_image_cache::ViewImages>,
    // M5：历史分页、NEW 分隔线、文件路径校验缓存、回到此处弹窗、会话内查找
    older_loading: bool,
    older_spinner_visible: bool,
    older_spinner_task: Option<Task<()>>,
    older_load_error: Option<String>,
    /// 自动加载停了（上次失败，或上次一行也没拿到）：顶部改出「Load earlier messages」按钮（orca `autoloadEnabled`）。
    older_autoload_paused: bool,
    /// 只读历史窗口（R5#30，见 `history_window.rs`）与它的代号（每开 / 关一次加一，旧代的页作废）。
    history_window: Option<history_window::HistoryWindowView>,
    history_generation: u64,
    /// 读者离开（页签隐藏 / 窗口失去激活）时读到的位置；回来时据此定 NEW（R5#8）。
    left_at: Option<NewRowsLeftAt>,
    /// `left_at` 是窗口失去激活时记的（页签还显示着）：之后读者在会话里按了鼠标 / 键盘就算回来了
    /// （见 [`Self::note_reader_pressed`]）。
    left_by_window: bool,
    /// 回来时定下的 NEW 锚点，输入或发送后清掉。
    new_divider: Option<NewRowsAnchor>,
    /// 刚回来、还没把 NEW 滚进视口：读者这期间按了鼠标或键盘就作废（orca `arriving`）。
    new_divider_arriving: bool,
    verified_file_paths: HashMap<String, String>,
    checked_file_paths: HashSet<String>,
    /// 上次清「路径不存在」记录时最后一个已结束回合的 seq（回合结束后重查一遍，R3#36）。
    path_recheck_seq: u64,
    rewind_dialog: Option<RewindHereDialog>,
    /// 正在「Fork from this response」的回合（后台复制会话期间 Fork 钮转圈，别的 Fork 钮不可点）。
    fork_pending: Option<u64>,
    /// 分叉会话的源会话还在不在库里（`None` = 还没查）：不在时分隔线只写「Forked from another chat」。
    fork_source_missing: Option<bool>,
    /// 消息导航 rail（R5#3）：悬停 / 键盘 / 列表面板 / 全史大纲。
    rail: rail::RailState,
    find_bar_open: bool,
    find_input: Entity<InputState>,
    /// 会话内查找的命中与自管正文 state（R5#4，见 `find.rs`）。
    find: find::FindState,
    /// 子代理全屏 sheet（R4#42，见 `subagent_sheet.rs`）。
    subagent_sheet: subagent_sheet::SubagentSheetState,
    /// 后台任务名册展开着（R4#43，见 `roster.rs`）。
    roster_open: bool,
    connecting_spinner_visible: bool,
    connecting_delay_task: Option<Task<()>>,
    elapsed_timer_task: Option<Task<()>>,
    throttle_task: Option<Task<()>>,
    pick_task: Option<Task<()>>,
    /// B7 起的输入框附加状态（Goal 模式、目标横幅……），见 `aux_ui`。
    aux: aux_ui::AuxUi,
    _subs: Vec<Subscription>,
}

impl AgentSessionView {
    pub fn new(
        id: AgentSessionId,
        store: Entity<AppStore>,
        manager: Arc<AgentSessionManager>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_source(id, store, manager, SessionSource::Managed, window, cx)
    }

    fn with_source(
        id: AgentSessionId,
        store: Entity<AppStore>,
        manager: Arc<AgentSessionManager>,
        source: SessionSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let read_only = source.is_read_only();
        let focus_handle = cx.focus_handle();
        let initial_placeholder = t("agentSession", "composerPlaceholder").to_string();
        let saved_draft = (!read_only).then(|| manager.load_draft(&id)).flatten();
        let composer_input = cx.new(|cx| {
            let mut st = TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .placeholder(initial_placeholder.clone());
            if let Some(draft) = saved_draft.as_ref()
                && !draft.text.is_empty()
            {
                let content = build_input_content_from_draft(&draft.text, &draft.tokens);
                st.set_value(content, window, cx);
            }
            st
        });
        let queue_edit_input = cx.new(|cx| {
            let mut st = TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .placeholder(t("agentSession", "composerPlaceholderEdit"));
            // Enter 保存、Shift+Enter 换行（orca 排队编辑框与主输入框同一套键）
            st.set_submit_on_enter(true, cx);
            st
        });
        let model_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t("agentSession", "searchModelsPlaceholder"))
        });
        let find_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t("agentSession", "findPlaceholder"))
        });
        let initial_composer_text = composer_input.read(cx).value().to_string();
        let initial_attachments = saved_draft
            .as_ref()
            .map(|d| d.attachments.clone())
            .unwrap_or_default();
        let initial_reply_quote = saved_draft.and_then(|d| {
            let author = d.reply_author.unwrap_or_default();
            let message_id = d.reply_message_id;
            d.reply_quote
                .filter(|q| !q.trim().is_empty())
                .map(|excerpt| ReplyQuote {
                    author,
                    excerpt,
                    message_id,
                })
        });
        let interaction_card = InteractionCardState::new(window, cx);
        let rail_state = rail::RailState::new(window, cx);
        let code_feedback = cx.new(|_| SessionCodeFeedback::default());

        let expanded_turns = HashSet::new();
        let now_ms = chrono::Utc::now().timestamp_millis();
        let initial_revision = source.revision(&manager, &id);
        let initial_state = source.snapshot(&manager, &id);
        let initial_applied_mode = initial_state.as_ref().and_then(|st| {
            matches!(
                st.status,
                AgentRunStatus::Working | AgentRunStatus::Stopping
            )
            .then_some(st.permission_mode)
        });
        let empty_verified = HashMap::new();
        let initial_rows = initial_state
            .as_ref()
            .map(|st| {
                project_rows_with_options(
                    st,
                    &expanded_turns,
                    now_ms,
                    &ProjectOptions {
                        history_loader: st.has_older_turns.then_some(HistoryLoaderPhase::Idle),
                        new_divider: None,
                        verified_file_paths: &empty_verified,
                        fork_source: None,
                        read_only_window: read_only,
                    },
                )
            })
            .unwrap_or_default();
        let row_count = initial_rows.len();
        let initial_rows = Rc::new(initial_rows);
        let markdown_cache = markdown_cache::MarkdownCacheHandle::new(cx.weak_entity());
        markdown_cache.prewarm_tail(&initial_rows, cx);
        let readiness_rows = Rc::new(RefCell::new(Rc::clone(&initial_rows)));
        let scroller_state = cx.new(|cx| ChatScrollerState::new(row_count, cx));
        {
            let cache = markdown_cache.clone();
            let rows_ref = Rc::clone(&readiness_rows);
            scroller_state
                .read(cx)
                .set_item_measurement_readiness(move |ix, cx| {
                    rows_ref
                        .borrow()
                        .get(ix)
                        .is_none_or(|row| cache.is_row_ready(row, cx))
                });
        }

        let mut subs = Vec::new();
        subs.push(
            cx.subscribe_in(&store, window, |this, _, event: &StoreEvent, window, cx| {
                match event {
                    StoreEvent::AgentSessionsChanged => {
                        this.on_store_agent_event(false, window, cx);
                    }
                    StoreEvent::AgentSessionContentChanged => {
                        this.on_store_agent_event(true, window, cx);
                    }
                    StoreEvent::Config(_) => {
                        // 字号 / 宽度变更会影响每行折行高度，触发重测
                        this.scroller_state.update(cx, |scroller, cx| {
                            if scroller.item_count() > 0 {
                                scroller.remeasure(cx);
                            }
                        });
                        cx.notify();
                    }
                    _ => {}
                }
            }),
        );
        // 跟随态 / 「回到最新」显隐变了才会通知（见 `ChatScrollerState::on_scrolled`）
        subs.push(cx.observe(&scroller_state, |_, _, cx| cx.notify()));
        // R5#8：窗口失去激活也算读者离开
        subs.push(cx.observe_window_activation(window, |this, window, cx| {
            this.on_window_activation_changed(window, cx);
        }));
        subs.push(cx.observe(&code_feedback, |this, _, cx| {
            this.scroller_state.update(cx, |scroller, cx| {
                if scroller.item_count() > 0 {
                    scroller.remeasure(cx);
                }
            });
            cx.notify();
        }));
        subs.push(cx.subscribe_in(
            &composer_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                match event {
                    InputEvent::Change => {
                        let recalled = this.history_recalled_text.as_deref()
                            == Some(this.composer_input.read(cx).value().as_ref());
                        if !recalled && !this.suppress_history_exit {
                            this.history_cursor.exit_on_edit();
                            this.history_recalled_text = None;
                        }
                        // §5.1：用户一旦开始输入即消除 NEW 分隔线
                        this.dismiss_new_divider(cx);
                        // 取回的文本在用户改动前不弹补全菜单
                        if recalled {
                            this.completion = None;
                        } else {
                            this.refresh_completion(window, cx);
                        }
                        if !this.joining_prepared_image {
                            let current_text = this.composer_input.read(cx).value().to_string();
                            if !this.pending_image_insertions.is_empty() {
                                this.pending_image_insertions
                                    .on_text_edit(&this.last_composer_text, &current_text);
                            }
                            this.last_composer_text = current_text;
                            this.bump_composer_draft_revision();
                            this.flush_deferred_image_chips(window, cx);
                        }
                        this.schedule_draft_save(cx);
                        // 草稿删光：跟着草稿走的提示（隐藏字符）一起消失
                        if this.attachments.is_empty()
                            && this.preparing_images.is_empty()
                            && this.composer_input.read(cx).value().is_empty()
                        {
                            this.composer_notices.on_draft_cleared();
                        }
                        cx.notify();
                    }
                    InputEvent::Focus => {
                        cx.emit(AgentViewEvent::Focused);
                    }
                    _ => {}
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &queue_edit_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => this.save_edit_queued(window, cx),
                InputEvent::Change => {
                    if this.queue_edit_error.take().is_some() {
                        cx.notify();
                    }
                    cx.notify();
                }
                _ => {}
            },
        ));
        subs.push(cx.subscribe_in(
            &model_search_input,
            window,
            |_this, _, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &find_input,
            window,
            |this, _, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.on_find_query_changed(cx);
                    cx.notify();
                }
            },
        ));

        let mut view = Self {
            id,
            store,
            manager,
            source,
            focus_handle,
            composer_input,
            attachments: initial_attachments,
            preparing_images: Vec::new(),
            next_preparing_image_id: 0,
            preparing_image_tasks: HashMap::new(),
            pending_image_insertions: PendingImageInsertionTracker::default(),
            last_composer_text: initial_composer_text,
            deferred_image_chips: Vec::new(),
            image_fingerprints: image_intake::ImageFingerprintIndex::default(),
            held_send: None,
            composer_draft_revision: 0,
            joining_prepared_image: false,
            #[cfg(test)]
            test_clipboard_html: None,
            scroller_state,
            timeline_focus: cx.focus_handle(),
            cached_rows: initial_rows,
            markdown_cache,
            readiness_rows,
            last_seen_revision: initial_revision,
            dirty_while_hidden: false,
            refresh_count: 0,
            expanded_items: HashSet::new(),
            expanded_turns,
            question_drafts: HashMap::new(),
            interaction_card,
            completion: None,
            completion_scroll: ScrollHandle::new(),
            skill_menu_state: Default::default(),
            composer_notices: ComposerNotices::default(),
            dismissed_trigger_key: None,
            completion_last_mouse_pos: None,
            project_files: None,
            files_loading: false,
            files_load_error: None,
            recent_files: Vec::new(),
            turn_diff_preview: None,
            diff_cache: DiffStateCache::default(),
            plan_dock_expanded: false,
            code_feedback,
            copied_msg_id: None,
            landing_row_key: None,
            landing_reset_task: None,
            copy_reset_task: None,
            reply_quote: initial_reply_quote,
            settings_btn_bounds: Rc::new(Cell::new(Bounds::default())),
            queue_room: queue_room::QueueRoomView::new(cx),
            dock_fit: DockFitState::default(),
            dock_probe: Rc::new(Cell::new(DockProbe::default())),
            card_was_shown: false,
            editing_queued: None,
            queue_edit_input,
            queue_edit_error: None,
            model_popover_open: false,
            model_search_input,
            effort_slider_focus: cx.focus_handle().tab_stop(true),
            mode_popover_open: false,
            more_controls_open: false,
            model_highlight: 0,
            legacy_models_choice: None,
            composer_glow_at: None,
            model_list_scroll: ScrollHandle::new(),
            mode_menu_focus: cx.focus_handle(),
            mode_highlight: 0,
            steer_chord_held: false,
            steer_chord_task: None,
            hovered_queued_row: None,
            last_toolbar_fit: RefCell::new(ToolbarFit::default()),
            context_ring_hovered: false,
            context_popover_hovered: false,
            context_popover_open: false,
            popover_motion: Default::default(),
            context_hover_task: None,
            history_cursor: ComposerHistoryCursor::default(),
            history_recalled_text: None,
            suppress_history_exit: false,
            last_stop_click_at: None,
            draft_save_task: None,
            last_placeholder_text: initial_placeholder,
            panel_width_px: 800.0,
            panel_width_cell: Rc::new(Cell::new(800.0)),
            drag_over_active: false,
            applied_turn_mode: initial_applied_mode,
            pasted_preview: None,
            media_lightbox: None,
            _media_sub: None,
            media_items: Vec::new(),
            pending_media_nav: None,
            media_full: chat_image_cache::FullHolds::default(),
            chat_images: Rc::new(chat_image_cache::ViewImages::default()),
            older_loading: false,
            older_spinner_visible: false,
            older_spinner_task: None,
            older_load_error: None,
            older_autoload_paused: false,
            history_window: None,
            history_generation: 0,
            left_at: None,
            left_by_window: false,
            new_divider: None,
            new_divider_arriving: false,
            verified_file_paths: HashMap::new(),
            checked_file_paths: HashSet::new(),
            path_recheck_seq: 0,
            rewind_dialog: None,
            fork_pending: None,
            fork_source_missing: None,
            rail: rail_state,
            find_bar_open: false,
            find_input,
            find: find::FindState::default(),
            subagent_sheet: subagent_sheet::SubagentSheetState::new(cx),
            roster_open: false,
            connecting_spinner_visible: false,
            connecting_delay_task: None,
            elapsed_timer_task: None,
            throttle_task: None,
            pick_task: None,
            aux: aux_ui::AuxUi::default(),
            _subs: subs,
        };
        // 关标签（视图释放）时把它画过的图放掉：gpui 的资源缓存与图集纹理不自动淘汰，
        // 不放就一直留到进程退出（理由与放的时机见 `chat_image_cache` 模块注释）
        cx.on_release(|this: &mut Self, cx: &mut App| {
            this.chat_images.release_all(cx, None);
            this.media_full.release_all(cx, None);
        })
        .detach();
        if let Some(st) = initial_state.as_ref() {
            view.schedule_file_path_verification(st, cx);
        }
        view.subscribe_rail_filter(window, cx);
        view.sync_background_timers(initial_state.as_ref(), false, cx);
        view
    }

    fn project_rows_for_state(&self, state: &AgentThreadState, now_ms: i64) -> Vec<TimelineRow> {
        // R5#30：历史窗口开着时画窗口里的回合（只读）
        let windowed = self.windowed_state(state);
        let state = windowed.as_ref().unwrap_or(state);
        let history_loader = state.has_older_turns.then(|| {
            if let Some(err) = &self.older_load_error {
                HistoryLoaderPhase::Failed(err.clone())
            } else if self.older_spinner_visible {
                HistoryLoaderPhase::Loading
            } else if self.older_autoload_paused && !self.older_loading {
                HistoryLoaderPhase::Manual
            } else {
                HistoryLoaderPhase::Idle
            }
        });
        // 源会话开着就用它此刻的名字（改过名也跟上）
        let live_source_title = state.forked_from.as_ref().and_then(|origin| {
            self.manager
                .snapshot(&AgentSessionId(origin.source_id.clone()))
                .map(|s| s.title)
        });
        let fork_source = state.forked_from.as_ref().map(|origin| {
            (
                live_source_title.as_deref().unwrap_or(&origin.source_title),
                self.fork_source_missing == Some(true),
            )
        });
        project_rows_with_options(
            state,
            &self.expanded_turns,
            now_ms,
            &ProjectOptions {
                history_loader,
                new_divider: self.new_divider.as_ref(),
                verified_file_paths: &self.verified_file_paths,
                fork_source,
                read_only_window: windowed.is_some() || self.read_only(),
            },
        )
    }

    /// 正在分叉的回合（右键菜单据此置灰「Fork from this response」）。
    pub(super) fn fork_pending(&self) -> Option<u64> {
        self.fork_pending
    }

    /// 「Fork from this response」（orca `useNativeChatFork.request` + `launchNativeChatFork`）：后台把
    /// 本会话复制到 `turn_seq`（含）成新会话，开在本页签右侧并激活；失败只提示，本会话不变。
    pub(super) fn fork_from_turn(
        &mut self,
        turn_seq: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.fork_pending.is_some() {
            return;
        }
        let Some(state) = self.snapshot(cx) else {
            return;
        };
        self.fork_pending = Some(turn_seq);
        cx.notify();
        let agent = state.driver.label();
        let mgr = Arc::clone(&self.manager);
        let sid = self.id.clone();
        let bg = cx
            .background_executor()
            .spawn(async move { mgr.fork_session(&sid, turn_seq) });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = bg.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.fork_pending = None;
                match outcome {
                    Ok(forked) => {
                        let anchor = Some(this.id.tracker_id());
                        this.store.update(cx, |store, cx| {
                            store.open_agent_pane(
                                &forked.project_id,
                                forked.id.clone(),
                                anchor,
                                window,
                                cx,
                            );
                        });
                        crate::workbench_area::activate_terminal_page(window, cx);
                    }
                    Err(err) => {
                        tracing::warn!(error = %format!("{err:#}"), "分叉会话失败");
                        this.toast(
                            ToastKind::Error,
                            tr!("agentSession", "forkFailed", agent = agent),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// `/fork`（orca `nativeChatForkCommand`）：从最新一个可分叉的已结束回合分叉；分叉中、正在回复且
    /// 之前没有可分叉的回合、或还没有回复时，在提示条里说明。
    fn run_fork_command(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.fork_pending.is_some() {
            return Err(t("agentSession", "forkPending").to_string());
        }
        let Some(state) = self.snapshot(cx) else {
            return Ok(());
        };
        let working = matches!(
            state.status,
            AgentRunStatus::Working | AgentRunStatus::Connecting | AgentRunStatus::Stopping
        );
        match fork_command_target(&state, working) {
            ForkCommandTarget::Through(seq) => {
                self.fork_from_turn(seq, window, cx);
                Ok(())
            }
            ForkCommandTarget::Busy => Err(tr!(
                "agentSession",
                "forkCommandWorking",
                agent = state.driver.label()
            )),
            ForkCommandTarget::Nothing => Err(t("agentSession", "forkCommandNothing").to_string()),
        }
    }

    /// 点「Forked from」分隔线：源会话开着就跳过去，关掉了就从库里重新打开；库里也没有了就把分隔线
    /// 改成「Forked from another chat」并提示。
    pub(super) fn open_fork_source(
        &mut self,
        source_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sid = AgentSessionId(source_id.to_string());
        match self.manager.reopen_session(&sid) {
            Ok(Some(src)) => {
                self.store.update(cx, |store, cx| {
                    store.open_agent_pane(&src.project_id, src.id.clone(), None, window, cx);
                });
                crate::workbench_area::activate_terminal_page(window, cx);
            }
            Ok(None) => {
                self.fork_source_missing = Some(true);
                self.refresh_rows_now(cx);
                self.toast(
                    ToastKind::Info,
                    t("agentSession", "forkSourceGone").to_string(),
                    cx,
                );
            }
            Err(err) => {
                self.toast(ToastKind::Error, format!("{err:#}"), cx);
            }
        }
    }

    /// 收到无载荷 `StoreEvent` 时的零拷贝版本比对 + 隐藏视图标脏短路（P0-1），
    /// 并在首次进入隐藏脏态时记住当前尾行 key 以便切回时展示 NEW 分隔线（§5.1）。
    fn on_store_agent_event(
        &mut self,
        throttled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rev = self.revision();
        if rev == self.last_seen_revision {
            return;
        }
        if !self.store.read(cx).is_agent_pane_visible(&self.id) {
            if !self.dirty_while_hidden {
                // 隐藏的视图不刷新行，`cached_rows` 仍是离开那一刻的样子
                self.note_reader_left(false, cx);
            }
            self.dirty_while_hidden = true;
            self.throttle_task = None;
            return;
        }
        if throttled {
            self.schedule_throttled_refresh(cx);
        } else {
            self.refresh_rows_now(cx);
        }
        if self.completion.is_some() {
            self.refresh_completion(window, cx);
            // 时间线没变时上面不重画；技能目录 / 加载状态变了菜单得跟上（R1#24）
            cx.notify();
        }
    }

    /// 切到本页签时刷新行、按离开时的位置画 NEW（见 [`Self::note_reader_returned`]），
    /// 并把焦点交到 Composer。
    pub fn on_activated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rev = self.revision();
        if self.dirty_while_hidden || rev != self.last_seen_revision || self.left_at.is_some() {
            self.note_reader_returned(window, cx);
        }
        self.focus_composer(window, cx);
    }

    /// 读者离开（页签隐藏 / 窗口失去激活）：记下读到哪一行、助手还在写的那条有多长
    /// （orca `leaving`）。还挂着没答复的 NEW、且它那行还在时留着它，不重新记。
    fn note_reader_left(&mut self, by_window: bool, cx: &mut Context<Self>) {
        self.new_divider_arriving = false;
        if self.left_at.is_some() {
            return;
        }
        let marked = self.new_divider.is_some()
            && self
                .cached_rows
                .iter()
                .any(|r| matches!(r, TimelineRow::NewDivider { .. }));
        if marked {
            return;
        }
        let writing = self
            .snapshot(cx)
            .and_then(|st| timeline::writing_row_key(&st, &self.cached_rows).map(str::to_string));
        let rows = timeline::new_rows_view(&self.cached_rows);
        self.left_at = Some(new_rows_left_at(&rows, writing.as_deref()));
        self.left_by_window = by_window;
    }

    /// 读者回来：离开后有新到（或继续长）的行、且开着「返回聊天时标记新消息」时画 NEW
    /// （R5#8）。下一帧再决定滚不滚：只有离开前贴底跟随、回来后还没按过鼠标键盘的才把它
    /// 滚到视口顶（orca 等一帧，让唤回窗口的那一下点击先算作「读者动过了」）。
    fn note_reader_returned(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_rows_now(cx);
        self.left_by_window = false;
        let Some(left) = self.left_at.take() else {
            return;
        };
        if !self.store.read(cx).chat_mark_new_messages() {
            return;
        }
        let Some(anchor) = new_rows_anchor(&left, &timeline::new_rows_view(&self.cached_rows))
        else {
            return;
        };
        self.new_divider = Some(anchor);
        if let Some(st) = self.snapshot(cx) {
            let now_ms = chrono::Utc::now().timestamp_millis();
            let next = self.project_rows_for_state(&st, now_ms);
            self.apply_projected_rows(next, cx);
        }
        self.new_divider_arriving = true;
        cx.on_next_frame(window, |this, _window, cx| this.reveal_new_divider(cx));
        cx.notify();
    }

    /// 读者按了鼠标或键盘：刚回来那次「滚到 NEW」作废（orca `readerActed`）。
    fn note_reader_acted(&mut self) {
        self.new_divider_arriving = false;
    }

    /// 读者在会话里按了鼠标 / 键盘（根节点的按键 / 按下处理器里调）。窗口失去激活时记的离开还挂着、
    /// 页签又显示着 = 窗口没报激活就有人在用（隐藏桌面上窗口激活恒为假；或点击先于激活通知到）：
    /// 这一下就是读者回来了（orca `pressedAway`：把读者叫回来的就是这一下），按回来定 NEW，但不滚。
    /// 页签切换那条路（`on_activated`）不依赖窗口激活，自己成立。
    fn note_reader_pressed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.left_by_window
            && self.left_at.is_some()
            && self.store.read(cx).is_agent_pane_visible(&self.id)
        {
            self.note_reader_returned(window, cx);
        }
        self.note_reader_acted();
    }

    fn reveal_new_divider(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.new_divider_arriving) {
            return;
        }
        let Some(ix) = self
            .cached_rows
            .iter()
            .position(|r| matches!(r, TimelineRow::NewDivider { .. }))
        else {
            return;
        };
        self.scroller_state.update(cx, |sc, cx| {
            if sc.is_following_tail() {
                sc.scroll_to_item(ix, cx);
            }
        });
    }

    /// 窗口失去 / 重新获得激活（R5#8：失去激活也算离开）。页签没在显示时由隐藏那条路管。
    fn on_window_activation_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.store.read(cx).is_agent_pane_visible(&self.id) {
            return;
        }
        if window.is_window_active() {
            if self.left_at.is_some() {
                self.note_reader_returned(window, cx);
            }
        } else {
            self.note_reader_left(true, cx);
        }
    }

    #[cfg(test)]
    pub(crate) fn refresh_count(&self) -> usize {
        self.refresh_count
    }

    pub(crate) fn focus_composer(&self, window: &mut Window, cx: &mut App) {
        self.composer_focus_handle(cx).focus(window, cx);
    }

    /// 输入框的焦点句柄（SSH 交互按钮点完把焦点还给它，见 `crate::ssh_activity`）；只读页签没有
    /// 输入框，落在时间线上，翻页与查找的按键照样能用。
    pub fn composer_focus_handle(&self, cx: &App) -> FocusHandle {
        if self.read_only() {
            return self.timeline_focus.clone();
        }
        self.composer_input.read(cx).focus_handle(cx)
    }

    /// 本会话第一次有了 SSH 交互记录（store 刚建好浮层）：重画一次把浮层挂进右上角那一列 ——
    /// 沿视图路径连同标题栏所在的终端区一起重画，标题栏的 SSH 按钮随之出现。
    pub fn mount_ssh_activity(&mut self, cx: &mut Context<Self>) {
        cx.notify();
    }

    pub fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
            || self.timeline_focus.is_focused(window)
            || self
                .composer_input
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
            || self
                .interaction_card
                .card_focus
                .contains_focused(window, cx)
            || self
                .interaction_card
                .reason_input
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
            || self
                .interaction_card
                .question_input
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
            || self
                .interaction_card
                .question_secret_input
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
    }

    fn schedule_throttled_refresh(&mut self, cx: &mut Context<Self>) {
        if self.throttle_task.is_some() {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(STREAM_FLUSH_INTERVAL).await;
            let _ = this.update(cx, |this, cx| {
                this.throttle_task = None;
                this.refresh_rows_now(cx);
            });
        });
        self.throttle_task = Some(task);
    }

    fn sync_rows_from_manager(&mut self, cx: &mut Context<Self>) -> bool {
        self.throttle_task = None;
        self.dirty_while_hidden = false;
        let rev = self.revision();
        let state = self.snapshot(cx);
        let now_ms = chrono::Utc::now().timestamp_millis();
        if let Some(st) = state.as_ref() {
            self.sync_history_window_with_live(st, cx);
            self.schedule_file_path_verification(st, cx);
            if self.fork_source_missing.is_none()
                && let Some(origin) = st.forked_from.as_ref()
            {
                self.fork_source_missing = Some(
                    !self
                        .manager
                        .session_exists(&AgentSessionId(origin.source_id.clone())),
                );
            }
        }
        let next = state
            .as_ref()
            .map(|st| self.project_rows_for_state(st, now_ms))
            .unwrap_or_default();
        let is_visible = self.store.read(cx).is_agent_pane_visible(&self.id);
        self.sync_background_timers(state.as_ref(), is_visible, cx);
        // 同步运行中回合实际使用的权限模式，供「下一条生效」tooltip 判断
        match state.as_ref() {
            Some(st)
                if matches!(
                    st.status,
                    AgentRunStatus::Working | AgentRunStatus::Stopping
                ) =>
            {
                if self.applied_turn_mode.is_none() {
                    self.applied_turn_mode = Some(st.permission_mode);
                }
            }
            _ => {
                self.applied_turn_mode = None;
            }
        }
        // 编辑中的那条若已不在队列里（被发走 / 删除 / 清空），不在这里悄悄结束编辑：输入框里还是
        // 用户的编辑内容，保存时按 id 比较会报「已发出或已删除」并把编辑退回输入框（orca 口径）
        let prev_rev = self.last_seen_revision;
        self.last_seen_revision = rev;
        self.refresh_count = self.refresh_count.saturating_add(1);

        let rows_changed = self.apply_projected_rows(next, cx);
        if rows_changed && self.find_bar_open {
            self.recompute_find_matches(false, cx);
        }
        rows_changed || prev_rev != rev
    }

    /// R5#21：向上加载更早一页历史（约 200 行）。加载超过 200ms 才在顶部淡显
    /// 「Loading earlier messages…」；失败显示红字 + Retry 并停掉自动加载；一行也没拿到
    /// 同样停掉自动加载、改出手动按钮（orca `useNativeChatHistoryPaging` 的 `autoloadEnabled`）。
    /// 加载条行固定高度、始终占在最前，新行插在它后面，`prepend` 保住视口不跳。
    pub(super) fn trigger_load_older_turns(&mut self, cx: &mut Context<Self>) {
        // R5#30：历史窗口开着时翻的是窗口（只读）
        if self.history_window_shown() {
            self.trigger_load_older_window(cx);
            return;
        }
        if self.older_loading {
            return;
        }
        self.begin_older_loading(cx);
        let generation = self.history_generation;
        let mgr = Arc::clone(&self.manager);
        let sid = self.id.clone();
        let bg = cx
            .background_executor()
            .spawn(async move { mgr.load_older_turns(&sid, OLDER_HISTORY_PAGE_ROWS) });
        cx.spawn(async move |this, cx| {
            let res = bg.await;
            let _ = this.update(cx, |this, cx| {
                // 这期间开了历史窗口（或又回来了）：这一页已经并进实时状态，加载条状态归新的那边管
                if this.history_generation != generation {
                    return;
                }
                this.older_loading = false;
                this.older_spinner_visible = false;
                this.older_spinner_task = None;
                match res {
                    Ok(page) => {
                        this.older_load_error = None;
                        // 一行也没拿到却还说有更早的：别在顶部来回自动重试，改成手动按钮
                        this.older_autoload_paused = page.turns.is_empty();
                        if let Some(st) = this.snapshot(cx) {
                            this.apply_older_page(&st, cx);
                            this.continue_rail_jump(st.has_older_turns, cx);
                        }
                    }
                    Err(err) => {
                        this.older_load_error = Some(err.to_string());
                        this.older_autoload_paused = true;
                        this.cancel_rail_jump();
                        this.refresh_history_loader_row(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 开始加载更早一页：加载条进「加载中」，200ms 后还没好才淡显文字。
    fn begin_older_loading(&mut self, cx: &mut Context<Self>) {
        self.older_loading = true;
        self.older_load_error = None;
        self.older_spinner_visible = false;
        self.refresh_history_loader_row(cx);
        self.older_spinner_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(OLDER_LOADER_SPINNER_DELAY)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.older_spinner_task = None;
                if this.older_loading {
                    this.older_spinner_visible = true;
                    this.refresh_history_loader_row(cx);
                    cx.notify();
                }
            });
        }));
    }

    /// 只重投影一遍让加载条换状态（行数不变，`apply_projected_rows` 只重测那一行）。
    fn refresh_history_loader_row(&mut self, cx: &mut Context<Self>) {
        if let Some(st) = self.snapshot(cx) {
            let now_ms = chrono::Utc::now().timestamp_millis();
            let next = self.project_rows_for_state(&st, now_ms);
            self.apply_projected_rows(next, cx);
        }
    }

    /// 更早一页到了：数出原首条正文行之前净增了几行，走 `prepend` 让视口停在原处。
    fn apply_older_page(&mut self, st: &AgentThreadState, cx: &mut Context<Self>) {
        let is_loader = |r: &TimelineRow| matches!(r, TimelineRow::HistoryLoader { .. });
        let old_first_content_key = self
            .cached_rows
            .iter()
            .find(|r| !is_loader(r))
            .map(|r| r.row_key().to_string());
        let old_anchor = usize::from(self.cached_rows.first().is_some_and(is_loader));
        let now_ms = chrono::Utc::now().timestamp_millis();
        let next = self.project_rows_for_state(st, now_ms);
        let new_has_loader = next.first().is_some_and(is_loader);
        self.last_seen_revision = self.revision();
        let new_anchor = old_first_content_key
            .as_deref()
            .and_then(|k| next.iter().position(|r| r.row_key() == k));
        match new_anchor {
            Some(new_ix) if new_ix > old_anchor => {
                let added = new_ix - old_anchor;
                // 加载条随最后一页消失：把它连同新行一起换进来
                let loader_gone = old_anchor == 1 && !new_has_loader;
                self.set_cached_rows(next);
                let total = self.cached_rows.len();
                self.scroller_state.update(cx, |sc, cx| {
                    // 读者停在加载条上（已滚到最顶）：插入后把原首条正文行顶回视口顶，
                    // 不然列表锚在加载条上，新插的一页会把正文整个往下推
                    let at_loader = old_anchor == 1 && sc.logical_scroll_top().item_ix == 0;
                    let ok = if loader_gone {
                        sc.splice(0..1, added + 1, cx)
                    } else {
                        sc.splice(old_anchor..old_anchor, added, cx)
                    };
                    if !ok {
                        sc.reset(total, cx);
                    } else if at_loader {
                        sc.scroll_to_item(new_ix, cx);
                    }
                });
            }
            _ => {
                self.apply_projected_rows(next, cx);
            }
        }
        if self.find_bar_open {
            self.recompute_find_matches(false, cx);
        }
    }

    /// 读者离开底部、滚到接近顶部（前 4 行进了视口）时自动预取更早一页（R5#21）。
    /// 不按像素算：重启后视口上方的行大多还没测过，像素距离会被低估成「到顶了」，
    /// 一路把整段历史都拉进来。
    fn maybe_prefetch_older_turns(&mut self, state: &AgentThreadState, cx: &mut Context<Self>) {
        let has_older = self
            .history_window
            .as_ref()
            .map_or(state.has_older_turns, |w| w.has_older);
        if !has_older
            || self.older_loading
            || self.older_autoload_paused
            || self.cached_rows.len() <= 2
        {
            return;
        }
        let sc = self.scroller_state.read(cx);
        // 内容不满一屏时没法往上滚，加载条本身就在视口里：直接接着加载
        let near_top = sc.is_scrolled_up() && sc.logical_scroll_top().item_ix <= 4;
        if near_top || sc.content_fits_viewport() {
            self.trigger_load_older_turns(cx);
        }
    }

    /// §5.2 / R3#36：从助手正文与推理正文里提取没检查过的候选路径，在后台批量 stat，存在的
    /// 文件与目录记下来。每个回合结束时清掉「不存在」的记录重查一遍：本回合新建的文件也会变成链接。
    fn schedule_file_path_verification(
        &mut self,
        state: &AgentThreadState,
        cx: &mut Context<Self>,
    ) {
        let settled_seq = state
            .turns
            .iter()
            .rev()
            .find(|t| t.status != TurnStatus::InProgress)
            .map_or(0, |t| t.seq);
        if settled_seq > self.path_recheck_seq {
            self.path_recheck_seq = settled_seq;
            let verified = &self.verified_file_paths;
            self.checked_file_paths.retain(|c| verified.contains_key(c));
        }
        let mut to_check: Vec<String> = Vec::new();
        for turn in &state.turns {
            for item in &turn.items {
                let text = match item {
                    TimelineItem::AssistantText {
                        markdown,
                        finished: true,
                        ..
                    } => markdown,
                    TimelineItem::Thinking {
                        text,
                        finished: true,
                        ..
                    } => text,
                    _ => continue,
                };
                for cand in extract_candidate_file_paths(text) {
                    if self.checked_file_paths.insert(cand.clone()) {
                        to_check.push(cand);
                    }
                }
            }
        }
        if to_check.is_empty() {
            return;
        }
        let cwd = state.cwd.clone();
        let bg = cx.background_executor().spawn(async move {
            let mut verified = Vec::new();
            for cand in to_check {
                let p = Path::new(&cand);
                let abs = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    cwd.join(p)
                };
                // 别的主机上的网络共享不去 stat（Windows 上会发起 SMB 连接、交出 NTLM 凭据）
                if mt_app_core::agent_session::foreign_network_path(&abs, &cwd) {
                    continue;
                }
                if abs.is_file() || abs.is_dir() {
                    verified.push((cand, abs.to_string_lossy().replace('\\', "/")));
                }
            }
            verified
        });
        cx.spawn(async move |this, cx| {
            let found = bg.await;
            if found.is_empty() {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                let mut changed = false;
                for (cand, abs) in found {
                    if this.verified_file_paths.insert(cand, abs).is_none() {
                        changed = true;
                    }
                }
                if changed && let Some(st) = this.snapshot(cx) {
                    let now_ms = chrono::Utc::now().timestamp_millis();
                    let next = this.project_rows_for_state(&st, now_ms);
                    this.apply_projected_rows(next, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 统一替换当前时间线行表：同步 `ListState` 就绪谓词快照并清理已移出行的 Markdown 缓存。
    fn set_cached_rows(&mut self, next: Vec<TimelineRow>) {
        let rc = Rc::new(next);
        self.markdown_cache.retain_for_rows(&rc);
        *self.readiness_rows.borrow_mut() = Rc::clone(&rc);
        self.cached_rows = rc;
    }

    /// 某段 >4KB Markdown 的首次后台解析落地：通知对应行重测真实高度并撤掉保守占位。
    fn on_markdown_parse_settled(&mut self, seg_id: &SharedString, cx: &mut Context<Self>) {
        if let Some(ix) = markdown_cache::find_row_index_for_seg(&self.cached_rows, seg_id.as_ref())
        {
            self.scroller_state.update(cx, |scroller, cx| {
                scroller.remeasure_items(ix..ix + 1, cx);
            });
        }
        cx.notify();
    }

    fn apply_projected_rows(&mut self, next: Vec<TimelineRow>, cx: &mut Context<Self>) -> bool {
        let patch = plan_row_patch(&self.cached_rows, &next);
        if patch.is_empty() {
            return false;
        }
        let old_len = self.cached_rows.len();
        let new_len = next.len();
        self.set_cached_rows(next);
        self.scroller_state.update(cx, |scroller, cx| {
            let first_fill = old_len == 0 && new_len > 0;
            if first_fill {
                scroller.reset(new_len, cx);
                return;
            }
            if let Some((old_range, new_count)) = patch.splice
                && !scroller.splice(old_range, new_count, cx)
            {
                scroller.reset(new_len, cx);
                return;
            }
            for range in patch.remeasure {
                scroller.remeasure_items(range, cx);
            }
        });
        true
    }

    /// 维护两个轻量计时器：
    /// 1. 空会话 `Connecting` 超过 250ms 才展示加载态，避免瞬态闪烁；
    /// 2. 存在运行中回合且视图可见时每秒刷新 `ActivityLine` 的等宽耗时。
    fn sync_background_timers(
        &mut self,
        state: Option<&AgentThreadState>,
        is_visible: bool,
        cx: &mut Context<Self>,
    ) {
        let is_empty_connecting =
            state.is_some_and(|st| st.turns.is_empty() && st.status == AgentRunStatus::Connecting);
        if is_empty_connecting {
            if !self.connecting_spinner_visible && self.connecting_delay_task.is_none() {
                self.connecting_delay_task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(CONNECTING_SPINNER_DELAY)
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        this.connecting_delay_task = None;
                        if this.snapshot(cx).is_some_and(|st| {
                            st.turns.is_empty() && st.status == AgentRunStatus::Connecting
                        }) {
                            this.connecting_spinner_visible = true;
                            cx.notify();
                        }
                    });
                }));
            }
        } else {
            self.connecting_spinner_visible = false;
            self.connecting_delay_task = None;
        }

        let has_active_turn =
            state.is_some_and(|st| st.turns.iter().any(|t| t.status == TurnStatus::InProgress));
        if has_active_turn && is_visible {
            if self.elapsed_timer_task.is_none() {
                self.elapsed_timer_task = Some(cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(ELAPSED_TICK_INTERVAL).await;
                        let keep_going = this
                            .update(cx, |this, cx| {
                                if !this.store.read(cx).is_agent_pane_visible(&this.id) {
                                    this.elapsed_timer_task = None;
                                    return false;
                                }
                                let Some(st) = this.snapshot(cx) else {
                                    this.elapsed_timer_task = None;
                                    return false;
                                };
                                if !st.turns.iter().any(|t| t.status == TurnStatus::InProgress) {
                                    this.elapsed_timer_task = None;
                                    return false;
                                }
                                let now_ms = chrono::Utc::now().timestamp_millis();
                                let next = this.project_rows_for_state(&st, now_ms);
                                if this.apply_projected_rows(next, cx) {
                                    cx.notify();
                                }
                                true
                            })
                            .unwrap_or(false);
                        if !keep_going {
                            break;
                        }
                    }
                }));
            }
        } else {
            self.elapsed_timer_task = None;
        }
    }

    fn refresh_rows_now(&mut self, cx: &mut Context<Self>) {
        if self.sync_rows_from_manager(cx) {
            cx.notify();
        }
    }

    pub(super) fn toggle_turn_work(&mut self, seq: u64, cx: &mut Context<Self>) {
        if !self.expanded_turns.remove(&seq) {
            self.expanded_turns.insert(seq);
        }
        if let Some(st) = self.snapshot(cx) {
            let now_ms = chrono::Utc::now().timestamp_millis();
            let next = self.project_rows_for_state(&st, now_ms);
            self.apply_projected_rows(next, cx);
        }
        cx.notify();
    }

    pub(super) fn mark_message_copied(&mut self, id: String, cx: &mut Context<Self>) {
        self.copied_msg_id = Some(id.clone());
        self.copy_reset_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(MESSAGE_COPIED_DURATION)
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.copied_msg_id.as_deref() == Some(id.as_str()) {
                    this.copied_msg_id = None;
                    this.copy_reset_task = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// 操作行「Scroll this message to top」：把这一行滚到视口顶部。
    pub(super) fn scroll_row_to_top(&mut self, row_key: &str, cx: &mut Context<Self>) {
        let Some(ix) = self.cached_rows.iter().position(|r| r.row_key() == row_key) else {
            return;
        };
        self.scroller_state.update(cx, |sc, cx| {
            sc.scroll_to_item(ix, cx);
        });
        cx.notify();
    }

    /// 气泡引用条点击：跳回被引用的原消息并描 1.5s 的落点环。原消息在收起的工作过程里时
    /// 先展开那一回合；已被分页卸载 / 回退掉的消息找不到就什么都不做。
    pub(super) fn jump_to_message(&mut self, message_id: &str, cx: &mut Context<Self>) {
        let find = |rows: &[TimelineRow]| {
            rows.iter()
                .position(|r| r.message_id() == Some(message_id))
                .map(|ix| (ix, rows[ix].row_key().to_string()))
        };
        let mut found = find(&self.cached_rows);
        if found.is_none()
            && let Some(seq) = message_id
                .split_once('-')
                .and_then(|(seq, _)| seq.parse::<u64>().ok())
            && self.expanded_turns.insert(seq)
        {
            self.refresh_rows_now(cx);
            found = find(&self.cached_rows);
        }
        let Some((ix, key)) = found else {
            return;
        };
        self.scroller_state.update(cx, |sc, cx| {
            sc.scroll_to_item(ix, cx);
        });
        self.landing_row_key = Some(key.clone());
        self.landing_reset_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(MESSAGE_COPIED_DURATION)
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.landing_row_key.as_deref() == Some(key.as_str()) {
                    this.landing_row_key = None;
                    this.landing_reset_task = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// 投递失败行「重试」：拿掉没发出去的那一回合，原样重发。
    pub(super) fn retry_unsent_turn(
        &mut self,
        turn_seq: u64,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mgr = self.store.read(cx).agent_manager();
        let Some(submission) = mgr.discard_unsent_turn(&self.id, turn_seq) else {
            return;
        };
        let route = mgr.send_submission(&self.id, submission);
        self.refresh_rows_now(cx);
        self.follow_own_send(route, cx);
    }

    /// 投递失败行「编辑」：拿掉没发出去的那一回合，把原文 / 附件 / 引用放回输入框。
    pub(super) fn edit_unsent_turn(
        &mut self,
        turn_seq: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mgr = self.store.read(cx).agent_manager();
        let Some(submission) = mgr.discard_unsent_turn(&self.id, turn_seq) else {
            return;
        };
        self.reply_quote = submission.reply_to;
        self.restore_message_to_composer(&submission.text, submission.attachments, window, cx);
        self.schedule_draft_save(cx);
        self.refresh_rows_now(cx);
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// 点已发送的文件卡：粘贴落盘的长文本开全文预览，其余在编辑器里打开。
    pub(super) fn open_sent_file_attachment(
        &mut self,
        path: &str,
        cwd: &Path,
        pasted_text: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let p = Path::new(path);
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd.join(p)
        };
        if pasted_text {
            // 粘贴落盘的文本很小（composer 只把长粘贴写成文件），同步读一次即可
            let content = std::fs::read_to_string(&abs).unwrap_or_default();
            let line_count = content.lines().count().max(1);
            self.close_all_popovers();
            self.pasted_preview = Some((path.to_string(), line_count, content));
            cx.notify();
            return;
        }
        if abs.is_file() {
            let store = self.store.clone();
            crate::workbench_area::open_active_file(store, abs, None, window, cx);
        }
    }

    fn dismiss_new_divider(&mut self, cx: &mut Context<Self>) {
        self.new_divider_arriving = false;
        if self.new_divider.take().is_some()
            && let Some(st) = self.snapshot(cx)
        {
            let now_ms = chrono::Utc::now().timestamp_millis();
            let next = self.project_rows_for_state(&st, now_ms);
            self.apply_projected_rows(next, cx);
        }
    }

    /// 「回复」：把被回复的消息摘成引用头挂到输入框上方。`message_id` 是那条消息在时间线上的
    /// 定位键（`{回合序号}-{条目 id}`），发出去后气泡里的引用条点一下能跳回原消息。
    pub(super) fn start_reply_quote(
        &mut self,
        author: String,
        text: String,
        message_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let excerpt = reply_excerpt(&text);
        if excerpt.is_empty() {
            return;
        }
        self.dismiss_new_divider(cx);
        self.reply_quote = Some(ReplyQuote {
            author,
            excerpt,
            message_id,
        });
        self.schedule_draft_save(cx);
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// 右键「Add to chat」：把选区整段按 `> 行` 引用接到草稿末尾（orca R2#6 的格式；行内 pill 保留），
    /// 立刻保存草稿并把焦点交给输入框。
    pub(super) fn append_quote_to_composer(
        &mut self,
        snippet: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.composer_input.read(cx).value().to_string();
        let block = quote_block_for_composer(&current, snippet);
        if block.is_empty() {
            return;
        }
        self.dismiss_new_divider(cx);
        self.composer_input.update(cx, |inp, cx| {
            let end = inp.value().len();
            inp.set_selected_range(end..end, cx);
            inp.insert(&block, window, cx);
        });
        self.schedule_draft_save(cx);
        self.focus_composer(window, cx);
        self.glow_composer(cx);
        cx.notify();
    }

    /// 输入卡闪一次（R1#51，orca `glowNativeChatComposer`）：再触发从头来。
    pub(super) fn glow_composer(&mut self, cx: &mut Context<Self>) {
        self.composer_glow_at = Some(std::time::Instant::now());
        cx.notify();
    }

    pub(super) fn clear_reply_quote(&mut self, cx: &mut Context<Self>) {
        if self.reply_quote.take().is_some() {
            self.schedule_draft_save(cx);
            cx.notify();
        }
    }

    /// 回复条里的 ×（「Cancel reply」）：去掉引用，焦点回输入框。
    pub(super) fn cancel_reply_quote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_reply_quote(cx);
        self.focus_composer(window, cx);
    }

    /// 被回复的原消息是否还在时间线里（回退 / 分页卸载后不在，回复条写「Message unavailable」）。
    pub(super) fn reply_target_available(&self, state: &AgentThreadState) -> bool {
        let Some(mid) = self
            .reply_quote
            .as_ref()
            .and_then(|q| q.message_id.as_deref())
        else {
            return false;
        };
        if self.cached_rows.iter().any(|r| r.message_id() == Some(mid)) {
            return true;
        }
        mid.split_once('-')
            .and_then(|(seq, _)| seq.parse::<u64>().ok())
            .is_some_and(|seq| state.turns.iter().any(|t| t.seq == seq))
    }

    /// 打开「回到此处（Rewind to here?）」模态确认框（§5.2）。
    pub(super) fn open_rewind_here_dialog(
        &mut self,
        turn_seq: u64,
        has_checkpoint: bool,
        cx: &mut Context<Self>,
    ) {
        self.close_all_popovers();
        // orca：有文件快照时「同时回滚工作区文件」默认勾上
        self.rewind_dialog = Some(RewindHereDialog {
            turn_seq,
            has_checkpoint,
            restore_files: has_checkpoint,
        });
        cx.notify();
    }

    /// 执行「回到此处」：截断对话、可选安全回滚文件、把原文与附件回填主输入框。
    ///
    /// 回滚文件要跑 git（快照差异 + 检出，大仓库可能好几秒），整段丢到后台线程，不卡 GUI 主线程
    /// （`docs/gpui-migration-progress.md`：mt-project 的阻塞调用由 mt-app 自己丢 background executor）。
    pub(super) fn execute_rewind_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 会话忙时确认按钮置灰；对话框开着期间又跑起来的回合同样不许截断
        if self.chat_busy(cx) {
            return;
        }
        let Some(dlg) = self.rewind_dialog.take() else {
            return;
        };
        let (pid, pname) = self
            .snapshot(cx)
            .map(|s| (s.project_id, s.title))
            .unwrap_or_default();
        let mgr = Arc::clone(&self.manager);
        let sid = self.id.clone();
        let restore_files = dlg.has_checkpoint && dlg.restore_files;
        let bg = cx
            .background_executor()
            .spawn(async move { mgr.rewind_to_turn(&sid, dlg.turn_seq, restore_files) });
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = bg.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match outcome {
                    Ok(res) => {
                        // 回到此处清空了排队区（含编辑租约）：输入框换成回填内容，编辑态一并结束
                        this.editing_queued = None;
                        this.queue_edit_error = None;
                        this.reply_quote = res.restored_reply_to;
                        this.new_divider = None;
                        this.restore_message_to_composer(
                            &res.restored_text,
                            res.restored_attachments,
                            window,
                            cx,
                        );
                        this.schedule_draft_save(cx);
                        this.refresh_rows_now(cx);
                        this.focus_composer(window, cx);
                        this.glow_composer(cx);
                        // 驱动没法从截断点续接时，agent 会忘掉保留下来的对话：必须说清楚
                        let msg = if res.context_reset {
                            t("agentSession", "rewindHereDoneContextReset")
                        } else {
                            t("agentSession", "rewindHereDone")
                        };
                        toast::push_message(ToastKind::Info, pid, pname, msg.to_string(), cx);
                    }
                    Err(err) => {
                        toast::push_message(
                            ToastKind::Error,
                            pid,
                            pname,
                            tr!("agentSession", "rewindFailed", err = format!("{err:#}")),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 会话正忙（工作中 / 连接中 / 停止中）：「回到此处」不可用（orca `Available when chat is idle`）。
    fn chat_busy(&self, cx: &App) -> bool {
        self.snapshot(cx).is_some_and(|s| {
            matches!(
                s.status,
                AgentRunStatus::Working | AgentRunStatus::Connecting | AgentRunStatus::Stopping
            )
        })
    }

    pub(super) fn toggle_expanded(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.expanded_items.remove(key) {
            self.expanded_items.insert(key.to_string());
        }
        // 精准定位高度变化的行，只对该行触发 remeasure_items 保留滚动锚点
        let affected_idx = self
            .cached_rows
            .iter()
            .position(|row| row.matches_expand_key(key));
        self.scroller_state.update(cx, |scroller, cx| {
            if let Some(idx) = affected_idx {
                scroller.remeasure_items(idx..idx + 1, cx);
            } else if scroller.item_count() > 0 {
                scroller.remeasure(cx);
            }
        });
        cx.notify();
    }

    fn collect_current_draft(&self, cx: &App) -> ComposerDraft {
        let content = self.composer_input.read(cx).content();
        ComposerDraft {
            text: content.text().to_string(),
            tokens: draft_tokens_of(&content),
            attachments: self.attachments.clone(),
            reply_quote: self.reply_quote.as_ref().map(|q| q.excerpt.clone()),
            reply_author: self
                .reply_quote
                .as_ref()
                .map(|q| q.author.clone())
                .filter(|a| !a.is_empty()),
            reply_message_id: self.reply_quote.as_ref().and_then(|q| q.message_id.clone()),
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
        }
    }

    /// 250ms 防抖落盘草稿（§5.6）：编辑排队消息时不覆盖用户原始草稿。
    fn schedule_draft_save(&mut self, cx: &mut Context<Self>) {
        if self.editing_queued.is_some() || self.read_only() {
            return;
        }
        // 存完隔一会儿看写线程有没有存进去：没存进去就亮「草稿未保存」图标、每 5s 重存一次，
        // 存进去了图标随重画消失（R1#48，orca「Orca keeps trying」）
        self.draft_save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DRAFT_SAVE_DEBOUNCE).await;
            loop {
                let saved = this
                    .update(cx, |this, cx| {
                        if this.editing_queued.is_some() {
                            return false;
                        }
                        let draft = this.collect_current_draft(cx);
                        this.manager.save_draft(&this.id, draft);
                        true
                    })
                    .unwrap_or(false);
                if !saved {
                    return;
                }
                cx.background_executor().timer(DRAFT_SAVE_CHECK).await;
                let unsaved = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        this.manager.draft_unsaved(&this.id)
                    })
                    .unwrap_or(false);
                if !unsaved {
                    return;
                }
                cx.background_executor().timer(DRAFT_SAVE_RETRY).await;
            }
        }));
    }

    fn record_recent_file(&mut self, rel_path: &str) {
        self.recent_files.retain(|p| p != rel_path);
        self.recent_files.insert(0, rel_path.to_string());
        if self.recent_files.len() > 20 {
            self.recent_files.truncate(20);
        }
    }

    fn close_all_popovers(&mut self) -> bool {
        let any = self.model_popover_open
            || self.mode_popover_open
            || self.more_controls_open
            || self.context_popover_open
            || self.pasted_preview.is_some()
            || self.rewind_dialog.is_some();
        self.model_popover_open = false;
        self.mode_popover_open = false;
        self.more_controls_open = false;
        self.context_popover_open = false;
        self.context_hover_task = None;
        self.pasted_preview = None;
        self.rewind_dialog = None;
        any
    }

    pub(super) fn toggle_model_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = !self.model_popover_open;
        self.close_all_popovers();
        self.model_popover_open = next;
        if next {
            self.model_search_input.update(cx, |inp, cx| {
                inp.set_value(String::new(), window, cx);
                inp.focus_handle(cx).focus(window, cx);
            });
            self.legacy_models_choice = None;
            // 高亮落在当前模型上（cmdk 打开时选中当前值）
            self.model_highlight = self
                .snapshot(cx)
                .and_then(|st| {
                    let current = st
                        .active_model_option()
                        .map(|m| m.id.clone())
                        .or_else(|| st.model.clone())?;
                    self.model_rows(&st, cx).iter().position(|row| {
                        matches!(row, ModelPickerRow::Model(m) if m.id.eq_ignore_ascii_case(&current))
                    })
                })
                .unwrap_or(0);
        } else {
            // 关掉弹层且焦点没被点到别处：还给输入框（orca `use-native-chat-picker-focus-return`）
            self.focus_composer(window, cx);
        }
        cx.notify();
    }

    pub(super) fn toggle_mode_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = !self.mode_popover_open;
        self.close_all_popovers();
        self.mode_popover_open = next;
        if next {
            self.mode_highlight = self
                .snapshot(cx)
                .and_then(|st| {
                    let shown = composer::shown_permission_mode(&st);
                    PermissionMode::modes_for(st.driver)
                        .iter()
                        .position(|m| *m == shown)
                })
                .unwrap_or(0);
            self.mode_menu_focus.focus(window, cx);
        } else {
            self.focus_composer(window, cx);
        }
        cx.notify();
    }

    /// 模型弹层按当前搜索词列出的行（渲染与键盘选择共用同一份）：隐藏的别名只在搜索时出，
    /// 旧模型折进末尾的「More models (N)」（R1#9，见 `mt_app_core::agent_session::model_catalog`）。
    pub(super) fn model_rows(&self, state: &AgentThreadState, cx: &App) -> Vec<ModelPickerRow> {
        let query = self.model_search_input.read(cx).value().to_string();
        let current = state
            .active_model_option()
            .map(|m| m.id.clone())
            .or_else(|| state.model.clone());
        model_picker_rows(
            state.driver,
            &state.available_models,
            &query,
            current.as_deref(),
            self.legacy_models_choice,
        )
    }

    /// 「More models (N)」/「Fewer models」：切换旧模型那一截，高亮留在切换行上。
    pub(super) fn toggle_legacy_models(&mut self, expanded: bool, cx: &mut Context<Self>) {
        self.legacy_models_choice = Some(!expanded);
        if let Some(state) = self.snapshot(cx)
            && let Some(ix) = self
                .model_rows(&state, cx)
                .iter()
                .position(|r| matches!(r, ModelPickerRow::LegacyToggle { .. }))
        {
            self.model_highlight = ix;
        }
        cx.notify();
    }

    pub(super) fn model_search_focused(&self, window: &Window, cx: &App) -> bool {
        self.model_search_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    }

    /// 模型列表里键盘上下移动高亮（首尾循环），并把高亮行滚进视野。
    pub(super) fn move_model_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(state) = self.snapshot(cx) else {
            return;
        };
        let len = self.model_rows(&state, cx).len();
        if len == 0 {
            return;
        }
        let cur = self.model_highlight.min(len - 1) as isize;
        let next = (cur + delta).rem_euclid(len as isize) as usize;
        self.model_highlight = next;
        self.model_list_scroll.scroll_to_item(next);
        cx.notify();
    }

    /// 搜索框里按 Enter：选中高亮的模型（弹层不关）。
    pub(super) fn confirm_model_highlight(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.snapshot(cx) else {
            return;
        };
        let rows = self.model_rows(&state, cx);
        match rows.get(self.model_highlight.min(rows.len().saturating_sub(1))) {
            Some(ModelPickerRow::Model(m)) => {
                let id = m.id.clone();
                self.choose_model(id, window, cx);
            }
            Some(ModelPickerRow::LegacyToggle { expanded, .. }) => {
                let expanded = *expanded;
                self.toggle_legacy_models(expanded, cx);
            }
            None => {}
        }
    }

    /// 选模型：立刻写入，弹层保持打开、焦点留在搜索框（orca 选中后不关）。
    pub(super) fn choose_model(
        &mut self,
        model: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_model(model, cx);
        self.model_search_input.update(cx, |inp, cx| {
            inp.focus_handle(cx).focus(window, cx);
        });
        cx.notify();
    }

    /// 选权限档：Plan 期间只改退出后回到的那一档；选完关下拉、焦点回输入框。
    pub(super) fn choose_permission_mode(
        &mut self,
        mode: PermissionMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_permission_mode(mode, cx);
        self.mode_popover_open = false;
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// 权限下拉的键盘：↑↓ 移动（循环）、首字母跳转、Enter / 空格选中、Esc 关闭。
    pub(super) fn mode_menu_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.snapshot(cx) else {
            return;
        };
        let modes = PermissionMode::modes_for(state.driver);
        if modes.is_empty() {
            return;
        }
        let ks = &event.keystroke;
        let len = modes.len();
        let cur = self.mode_highlight.min(len - 1);
        match ks.key.as_str() {
            "up" => self.mode_highlight = (cur + len - 1) % len,
            "down" => self.mode_highlight = (cur + 1) % len,
            "home" => self.mode_highlight = 0,
            "end" => self.mode_highlight = len - 1,
            "enter" | "space" => {
                self.choose_permission_mode(modes[cur], window, cx);
                cx.stop_propagation();
                return;
            }
            "escape" => {
                self.mode_popover_open = false;
                self.focus_composer(window, cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            key if key.chars().count() == 1 && !ks.modifiers.modified() => {
                // 首字母跳转：界面语言的档名 + 英文档名都认（中文界面下按 A / F 也能跳，
                // 见 `menu_typeahead_target`）
                let names: Vec<Vec<&str>> = modes
                    .iter()
                    .map(|&m| {
                        vec![
                            composer::permission_mode_label(m),
                            composer::permission_mode_label_in(mt_i18n::Locale::En, m),
                        ]
                    })
                    .collect();
                match mt_app_core::agent_session::menu_typeahead_target(&names, cur, key) {
                    Some(i) => self.mode_highlight = i,
                    None => return,
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// 退出 Plan：回到进入 Plan 前的那一档（Plan 期间在选择器里改过就是改后的那档）。
    pub(super) fn exit_plan_mode(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.snapshot(cx) else {
            return;
        };
        if state.permission_mode != PermissionMode::Plan {
            return;
        }
        let back = state.pre_plan_mode.unwrap_or(PermissionMode::Manual);
        let mgr = self.store.read(cx).agent_manager();
        mgr.set_permission_mode(&self.id, back);
    }

    /// 输入框里有可发的内容（文字、附件或仍在后台准备中的图片）。
    pub(super) fn composer_has_draft(&self, cx: &App) -> bool {
        !self.composer_input.read(cx).value().trim().is_empty()
            || !self.attachments.is_empty()
            || !self.preparing_images.is_empty()
    }

    pub(super) fn has_visible_preparing_images(&self) -> bool {
        self.preparing_images.iter().any(|s| !s.hidden_duplicate)
    }

    pub(super) fn bump_composer_draft_revision(&mut self) {
        self.composer_draft_revision = self.composer_draft_revision.wrapping_add(1);
        self.held_send = None;
    }

    pub(super) fn cancel_held_send(&mut self, cx: &mut Context<Self>) -> bool {
        if self.held_send.take().is_some() {
            cx.notify();
            true
        } else {
            false
        }
    }

    pub(super) fn cancel_preparing_image(&mut self, slot_id: u64, cx: &mut Context<Self>) {
        if let Some(pos) = self
            .preparing_images
            .iter()
            .position(|slot| slot.id == slot_id)
        {
            let removed = self.preparing_images.remove(pos);
            self.release_anchor_if_unused(removed.anchor_id);
            self.held_send = None;
            cx.notify();
        }
    }

    pub(super) fn cancel_all_preparing_images(&mut self) {
        self.preparing_images.clear();
        self.preparing_image_tasks.clear();
        self.pending_image_insertions.clear();
        self.deferred_image_chips.clear();
        self.held_send = None;
    }

    /// 释放已不再被任何准备中图片或延迟 chip 引用的插入锚点。
    pub(super) fn release_anchor_if_unused(&mut self, anchor_id: u64) {
        if anchor_id == 0 {
            return;
        }
        let used_by_slot = self
            .preparing_images
            .iter()
            .any(|slot| slot.anchor_id == anchor_id);
        let used_by_deferred = self
            .deferred_image_chips
            .iter()
            .any(|item| item.anchor_id == Some(anchor_id));
        if !used_by_slot && !used_by_deferred {
            self.pending_image_insertions.release(anchor_id);
        }
    }

    /// 外部通过 `set_value` 整体改写输入框后，同步文本快照与挂起锚点状态（`set_value` 不发 `Change`）。
    pub(super) fn sync_composer_text_after_set_value(
        &mut self,
        invalidate_anchors: bool,
        cx: &Context<Self>,
    ) {
        let next = self.composer_input.read(cx).value().to_string();
        if invalidate_anchors {
            self.pending_image_insertions.mark_all_lost();
        } else if !self.pending_image_insertions.is_empty() {
            self.pending_image_insertions
                .on_text_edit(&self.last_composer_text, &next);
        }
        self.last_composer_text = next;
    }

    fn current_image_attachment_bytes(&self) -> u64 {
        total_image_attachment_bytes(&self.attachments, |p| {
            std::fs::metadata(p).ok().map(|m| m.len())
        })
    }

    /// 是否有子输入框（查找条 / 排队编辑框 / 模型搜索框 / rail 过滤框）或模态预览浮层持焦，
    /// 用于避免根节点 `Ctrl+V` 误把剪贴板内容劫持到主 Composer（对标 t3code `shouldRedirectInputToComposer`）。
    fn sub_input_or_overlay_focused(&self, window: &Window, cx: &App) -> bool {
        (self.find_bar_open && self.find_input.read(cx).focus_handle(cx).is_focused(window))
            || (self.editing_queued.is_some()
                && self
                    .queue_edit_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window))
            || (self.model_popover_open
                && self
                    .model_search_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window))
            || self
                .rail
                .filter
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self.rewind_dialog.is_some()
            || self.pasted_preview.is_some()
            || self.media_lightbox.is_some()
    }

    /// 当前是否有待处理的审批 / 提问交互卡顶替了输入框。
    fn has_blocking_interaction(&self, cx: &App) -> bool {
        self.snapshot(cx)
            .is_some_and(|st| !st.pending_interactions.is_empty())
    }

    /// 挡住发送的原因（Send 禁用并把原因写进 tooltip，orca `sendBlockedReason` + t3code 80 MiB 总量检查）。
    pub(super) fn send_blocked_reason(&self) -> Option<&'static str> {
        match count_missing_images(&self.attachments, |p| Path::new(p).is_file()) {
            0 => {}
            1 => return Some(t("agentSession", "removeImageToSend")),
            _ => return Some(t("agentSession", "removeImagesToSend")),
        }
        if exceeds_total_image_bytes(self.current_image_attachment_bytes()) {
            return Some(t("agentSession", "removeImagesTotalTooLarge"));
        }
        None
    }

    /// 单独按住 Ctrl/Cmd（不带别的修饰键）满 150ms 才改形，松开 / 加按别的修饰键立刻还原
    /// （orca `NATIVE_CHAT_STEER_CHORD_HOLD_MS`：Ctrl+C / Ctrl+V 这类快和弦不闪）。
    pub(super) fn on_composer_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        cx: &mut Context<Self>,
    ) {
        let m = event.modifiers;
        let secondary_only = if cfg!(target_os = "macos") {
            m.platform && !m.control
        } else {
            m.control && !m.platform
        } && !m.shift
            && !m.alt
            && !m.function;
        if !secondary_only {
            self.cancel_steer_chord(cx);
            return;
        }
        if self.steer_chord_held || self.steer_chord_task.is_some() {
            return;
        }
        self.steer_chord_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(STEER_CHORD_HOLD_MS))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.steer_chord_task = None;
                this.steer_chord_held = true;
                cx.notify();
            });
        }));
    }

    pub(super) fn cancel_steer_chord(&mut self, cx: &mut Context<Self>) {
        self.steer_chord_task = None;
        if self.steer_chord_held {
            self.steer_chord_held = false;
            cx.notify();
        }
    }

    /// 点改形后的主圆钮：执行它显示的那个动作。
    pub(super) fn perform_steer_preview(
        &mut self,
        preview: SteerPreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_steer_chord(cx);
        match preview {
            SteerPreview::Queue => self.submit_composer(false, window, cx),
            SteerPreview::Steer => self.submit_composer(true, window, cx),
            SteerPreview::SteerQueued => {
                if let Some(head) = self
                    .snapshot(cx)
                    .and_then(|st| st.queued_prompts.first().map(|q| q.id))
                {
                    self.send_queued_now(head, window, cx);
                }
            }
        }
        self.focus_composer(window, cx);
    }

    pub(super) fn toggle_more_controls(&mut self, cx: &mut Context<Self>) {
        let next = !self.more_controls_open;
        self.close_all_popovers();
        self.more_controls_open = next;
        cx.notify();
    }

    /// 点击上下文环打开详情浮卡：只打开不切换（避免悬停刚打开时随手点一下误关）。
    pub(super) fn open_context_popover(&mut self, cx: &mut Context<Self>) {
        self.close_all_popovers();
        self.context_popover_open = true;
        cx.notify();
    }

    /// 关闭上下文详情浮卡并取消挂起的悬停定时器（右键菜单 / 外部关闭用）。
    pub(super) fn close_context_popover(&mut self, cx: &mut Context<Self>) {
        let changed = self.context_popover_open || self.context_hover_task.is_some();
        self.context_popover_open = false;
        self.context_hover_task = None;
        if changed {
            cx.notify();
        }
    }

    pub(super) fn on_context_ring_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.context_ring_hovered = hovered;
        self.schedule_context_hover_transition(cx);
    }

    pub(super) fn on_context_popover_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.context_popover_hovered = hovered;
        self.schedule_context_hover_transition(cx);
    }

    fn schedule_context_hover_transition(&mut self, cx: &mut Context<Self>) {
        self.context_hover_task = None;
        let wants_open = self.context_ring_hovered || self.context_popover_hovered;
        if wants_open == self.context_popover_open {
            return;
        }
        let delay = if wants_open {
            CONTEXT_HOVER_OPEN_DELAY
        } else {
            CONTEXT_HOVER_CLOSE_DELAY
        };
        self.context_hover_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                this.context_hover_task = None;
                let still_wants = this.context_ring_hovered || this.context_popover_hovered;
                if still_wants {
                    // 仅在不与其他主动弹窗冲突时自动悬停打开
                    if !this.model_popover_open
                        && !this.mode_popover_open
                        && !this.more_controls_open
                    {
                        this.context_popover_open = true;
                        cx.notify();
                    }
                } else if this.context_popover_open {
                    this.context_popover_open = false;
                    cx.notify();
                }
            });
        }));
    }

    /// 统一处理 Composer Enter / Ctrl+Enter / Ctrl+Shift+Enter 发送语义（拍板 A2）。
    pub(super) fn handle_composer_enter_action(
        &mut self,
        ctrl_or_cmd: bool,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_steer_chord(cx);
        // 输入法组字中的 Enter 只提交组字，不选补全也不发送（orca R1#57）。Windows 上 IME 吃掉的
        // Enter 是 VK_PROCESSKEY，根本到不了这里；这道闸防的是别的平台 / 输入法把 Enter 照常派发
        if self
            .composer_input
            .update(cx, |inp, cx| inp.marked_text_range(window, cx))
            .is_some()
        {
            return;
        }
        // 补全菜单开着且普通 Enter：加载中吞掉防误发，否则确认选中补全项
        if !ctrl_or_cmd
            && !shift
            && let Some(popup) = self.completion.as_ref()
        {
            if popup.loading && popup.items.is_empty() {
                return;
            }
            if !popup.items.is_empty() {
                let idx = popup.selected.min(popup.items.len() - 1);
                self.apply_completion(idx, window, cx);
                return;
            }
        }
        // Markdown 行键（R1#41）：围栏代码块里 Enter 换行、不发送
        if !ctrl_or_cmd
            && !shift
            && self.try_markdown_key(
                mt_app_core::agent_session::MarkdownKey::Enter,
                false,
                window,
                cx,
            )
        {
            return;
        }
        let Some(state) = self.snapshot(cx) else {
            return;
        };
        let is_running = matches!(
            state.status,
            AgentRunStatus::Working | AgentRunStatus::Stopping
        );
        // 运行中都能「插话」：agent 不支持回合中插话时插话 = 打断并发送（R1#52，管理器
        // `send_submission` / `send_queued_now` 按 `can_steer` 分流）；停止中一律排队
        let can_steer = state.status == AgentRunStatus::Working;
        let has_input = self.composer_has_draft(cx);
        let has_queued = !state.queued_prompts.is_empty();
        let enter_to_queue = self.store.read(cx).chat_enter_to_queue();

        match resolve_composer_enter_action(
            is_running,
            can_steer,
            has_input,
            has_queued,
            enter_to_queue,
            shift,
            ctrl_or_cmd,
        ) {
            Some(ComposerSendAction::SendNow | ComposerSendAction::Queue) => {
                self.submit_composer(false, window, cx);
            }
            Some(ComposerSendAction::Steer) => {
                self.submit_composer(true, window, cx);
            }
            Some(ComposerSendAction::SteerQueuedHead) => {
                if let Some(head) = state.queued_prompts.first() {
                    self.send_queued_now(head.id, window, cx);
                }
            }
            Some(ComposerSendAction::InsertNewline) | None => {}
        }
    }

    /// 主 32px 发送圆钮点击入口。
    pub(super) fn submit_composer_primary(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.snapshot(cx) else {
            return;
        };
        // 点 Send 等同按 Enter：运行中按「运行中 Enter 排队」配置排队或插话（不支持插话的
        // agent 插话 = 打断并发送）
        let enter_to_queue = self.store.read(cx).chat_enter_to_queue();
        let steer = state.status == AgentRunStatus::Working
            && running_send_behavior(state.status, enter_to_queue, false)
                == FollowUpBehavior::Steer;
        self.submit_composer(steer, window, cx);
        self.focus_composer(window, cx);
    }

    pub(super) fn submit_composer(
        &mut self,
        steer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.block_send_for_missing_images(cx) {
            return;
        }
        // 尚有图片正在后台解码 / 缩放 / 压缩：挂起本次发送，全部就绪后自动发出（对标 t3code `holdComposerSend`）
        if !self.preparing_images.is_empty() {
            self.held_send = Some(image_intake::HeldComposerSend {
                steer,
                draft_revision: self.composer_draft_revision,
            });
            cx.notify();
            return;
        }
        self.held_send = None;
        self.flush_deferred_image_chips(window, cx);
        let draft = self.collect_current_draft(cx);
        // Goal 模式（R5#7）：草稿是目标，不是消息（光秃秃的 `/goal` 例外，照常走下面的命令）
        if self.aux.goal_mode && !is_bare_goal_command(&draft.text) {
            self.submit_goal(draft, window, cx);
            return;
        }
        // 侧聊（R1#46）：`/side 问题` / `/btw 问题` 在旁边分叉出的会话里问，不发给本会话的 agent
        if let Some(question) = parse_side_chat_command(&draft.text) {
            self.run_side_chat(question, draft, window, cx);
            return;
        }
        // 整条草稿就是一条宿主命令（`/model 名`、`/effort 级`、`/plan`、`/default`）：宿主执行，
        // 不发给 agent；参数不对时报在提示条里、草稿留着（orca R1#43）。`/goal …` 只在宿主管
        // 目标的 agent（Codex）上是宿主命令，别的 agent 照常发给它自己的 `/goal`
        if draft.tokens.is_empty()
            && draft.attachments.is_empty()
            && self.reply_quote.is_none()
            && let Some(command) = parse_host_slash_command(&draft.text)
            && (!matches!(command, HostSlashCommand::Goal(_)) || self.goal_is_host_command(cx))
        {
            if self.run_host_command(command, window, cx) {
                self.completion = None;
                self.dismissed_trigger_key = None;
                self.draft_save_task = None;
                self.composer_input.update(cx, |input, cx| {
                    input.set_value(String::new(), window, cx);
                });
                self.pending_image_insertions.clear();
                self.deferred_image_chips.clear();
                self.last_composer_text.clear();
                self.store.read(cx).agent_manager().clear_draft(&self.id);
                self.composer_notices.on_draft_cleared();
                cx.notify();
            }
            return;
        }
        let cwd = self.snapshot(cx).map(|s| s.cwd).unwrap_or_default();
        let (body_text, attachments) =
            serialize_composer_submission(&draft.text, &draft.tokens, &draft.attachments, &cwd);
        if body_text.is_empty() && attachments.is_empty() && self.reply_quote.is_none() {
            return;
        }
        let reply_to = self.reply_quote.take();
        self.new_divider = None;

        self.attachments.clear();
        self.image_fingerprints.clear();
        self.pending_image_insertions.clear();
        self.deferred_image_chips.clear();
        self.held_send = None;
        self.bump_composer_draft_revision();
        self.completion = None;
        self.dismissed_trigger_key = None;
        self.draft_save_task = None;
        self.composer_notices.on_draft_cleared();
        // 发出去了：旧的发送 / 命令错误一并清掉（orca 同上 `run_host_command`）
        self.composer_notices
            .clear_kind(ComposerNoticeKind::CommandError);
        self.history_cursor.exit_on_edit();
        self.suppress_history_exit = true;
        self.composer_input.update(cx, |input, cx| {
            input.set_value(String::new(), window, cx);
        });
        self.last_composer_text.clear();
        self.suppress_history_exit = false;

        let mgr = self.store.read(cx).agent_manager();
        mgr.clear_draft(&self.id);
        let route = mgr.send_submission(
            &self.id,
            ComposerSubmission {
                text: body_text,
                attachments,
                steer,
                reply_to,
            },
        );
        self.refresh_rows_now(cx);
        self.follow_own_send(route, cx);
    }

    /// 以本会话（项目 + 标题）的名义弹一条 toast。
    fn toast(&self, kind: ToastKind, msg: String, cx: &mut Context<Self>) {
        if let Some(st) = self.snapshot(cx) {
            toast::push_message(kind, st.project_id, st.title, msg, cx);
        }
    }

    /// 草稿里有图片的文件已经不在，或全部图片总大小超过 80 MiB：挡住发送并提示，返回 `true`。
    fn block_send_for_missing_images(&self, cx: &mut Context<Self>) -> bool {
        let missing = count_missing_images(&self.attachments, |p| Path::new(p).is_file());
        if missing > 0 {
            let key = if missing == 1 {
                "removeImageToSend"
            } else {
                "removeImagesToSend"
            };
            self.toast(ToastKind::Error, t("agentSession", key).to_string(), cx);
            return true;
        }
        if exceeds_total_image_bytes(self.current_image_attachment_bytes()) {
            self.toast(
                ToastKind::Error,
                t("agentSession", "removeImagesTotalTooLarge").to_string(),
                cx,
            );
            return true;
        }
        false
    }

    /// 自己发出去、马上出现在时间线末尾的消息：滚到最新并恢复跟随（orca 默认行为，
    /// 用户此前往上翻过也一样）。进了排队的不滚——它还没进时间线。
    pub(super) fn follow_own_send(&mut self, route: SubmissionRoute, cx: &mut Context<Self>) {
        // 设置「发送时滚动到最新消息」关掉时保持原位（orca `nativeChatScrollToLatestOnSend`）
        if route.lands_in_timeline() && self.store.read(cx).chat_scroll_to_latest_on_send() {
            // 历史窗口开着：先回到实时（orca `revealLatest` 走 `jumpToLatest`）
            self.jump_to_latest(cx);
        }
    }

    pub(super) fn interrupt(&mut self, cx: &mut Context<Self>) {
        let mgr = self.store.read(cx).agent_manager();
        mgr.interrupt(&self.id);
    }

    /// 350ms 防双击停止（§5.6）。
    pub(super) fn request_stop_with_debounce(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        if self
            .last_stop_click_at
            .is_some_and(|prev| now.duration_since(prev) < STOP_DEBOUNCE_WINDOW)
        {
            return;
        }
        self.last_stop_click_at = Some(now);
        self.interrupt(cx);
    }

    pub(super) fn select_model(&mut self, model: String, cx: &mut Context<Self>) {
        let mgr = self.store.read(cx).agent_manager();
        mgr.set_model(&self.id, model);
    }

    pub(super) fn select_effort(&mut self, effort: String, cx: &mut Context<Self>) {
        let mgr = self.store.read(cx).agent_manager();
        mgr.set_effort(&self.id, effort);
    }

    /// 权限选择器选档：Plan 期间只改退出 Plan 后回到的那一档（Plan 独立于权限，orca interactionMode）。
    pub(super) fn select_permission_mode(&mut self, mode: PermissionMode, cx: &mut Context<Self>) {
        let mgr = self.store.read(cx).agent_manager();
        mgr.set_plan_base_mode(&self.id, mode);
    }

    pub(super) fn toggle_queued_collapsed(&mut self, cx: &mut Context<Self>) {
        let fit_folded = self.queue_room.frame.fit_folded;
        self.queue_room.room.toggle(fit_folded);
        cx.notify();
    }

    /// 开始在排队卡里原地编辑一条排队消息（按稳定 id，orca `NativeChatQueuedMessageComposer`）。
    /// 管理器给它挂编辑租约：编辑期间回合收尾也不会自动发出它。主输入框与它的草稿不受影响。
    pub(super) fn begin_edit_queued(
        &mut self,
        queue_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mgr = self.store.read(cx).agent_manager();
        if let Some(prev) = self.editing_queued.as_ref().map(|(id, _)| *id) {
            if prev == queue_id {
                self.focus_queue_edit(window, cx);
                return;
            }
            // 一次只编辑一条：换一条编辑时放开上一条的租约（上一条的改动不保存，同取消）
            self.editing_queued = None;
            mgr.cancel_edit_queued_prompt(&self.id, prev);
        }
        let QueuedEditStart::Held(sub) = mgr.begin_edit_queued_prompt(&self.id, queue_id) else {
            // 这条已经发走 / 删掉了
            self.refresh_rows_now(cx);
            return;
        };
        self.queue_edit_error = None;
        self.queue_edit_input.update(cx, |inp, cx| {
            let len = sub.text.len();
            inp.set_value(sub.text.clone(), window, cx);
            inp.set_selected_range(len..len, cx);
        });
        self.editing_queued = Some((queue_id, sub));
        self.focus_queue_edit(window, cx);
        self.refresh_rows_now(cx);
        cx.notify();
    }

    fn focus_queue_edit(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.queue_edit_input
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
    }

    /// 保存原地编辑：比较后写入。编辑期间这条被发走 / 删掉 / 改过时不写，把编辑内容接到主输入框
    /// 草稿后面并提示（orca `editGone` / `editChanged`）；命令不能存进队列（只提示、不退出编辑）。
    pub(super) fn save_edit_queued(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((queue_id, expected)) = self.editing_queued.clone() else {
            return;
        };
        let text = self.queue_edit_input.read(cx).value().trim().to_string();
        if text.starts_with('/') {
            self.queue_edit_error = Some(t("agentSession", "queueEditCommand"));
            cx.notify();
            return;
        }
        self.editing_queued = None;
        self.queue_edit_error = None;
        let mgr = self.store.read(cx).agent_manager();
        let outcome = mgr.save_edit_queued_prompt(
            &self.id,
            queue_id,
            &expected,
            ComposerSubmission {
                text: text.clone(),
                attachments: expected.attachments.clone(),
                steer: false,
                reply_to: expected.reply_to.clone(),
            },
        );
        match outcome {
            QueuedEditOutcome::Saved | QueuedEditOutcome::Removed => {
                self.focus_composer(window, cx);
            }
            QueuedEditOutcome::Changed | QueuedEditOutcome::Gone => {
                self.return_queue_edit_to_composer(&text, &expected, window, cx);
                let key = if outcome == QueuedEditOutcome::Gone {
                    "queuedEditGone"
                } else {
                    "queuedEditChanged"
                };
                self.toast(ToastKind::Info, t("agentSession", key).to_string(), cx);
            }
        }
        self.clear_queue_edit_input(window, cx);
        self.refresh_rows_now(cx);
    }

    pub(super) fn cancel_edit_queued(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((queue_id, _)) = self.editing_queued.take() {
            let mgr = self.store.read(cx).agent_manager();
            mgr.cancel_edit_queued_prompt(&self.id, queue_id);
            self.queue_edit_error = None;
            self.clear_queue_edit_input(window, cx);
            self.focus_composer(window, cx);
            self.refresh_rows_now(cx);
            cx.notify();
        }
    }

    fn clear_queue_edit_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.queue_edit_input.update(cx, |inp, cx| {
            inp.set_value(String::new(), window, cx);
        });
    }

    /// 编辑没能写回（那条已发走 / 删除 / 被改过）：编辑内容接在主输入框草稿后面，这条原有的
    /// 附件并进附件区（编辑内容里的 `[Image #k]` 还原成指向它们的 chip），回复引用在草稿没有
    /// 引用时带上——什么都不丢。
    fn return_queue_edit_to_composer(
        &mut self,
        edit_text: &str,
        original: &ComposerSubmission,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.collect_current_draft(cx);
        for att in &original.attachments {
            if !self.attachments.contains(att) {
                self.attachments.push(att.clone());
            }
        }
        let (edit_text, edit_tokens) =
            self.returned_text_with_chips(edit_text, &original.attachments);
        let (text, tokens) =
            append_draft_text(&current.text, &current.tokens, &edit_text, &edit_tokens);
        if self.reply_quote.is_none() {
            self.reply_quote = original.reply_to.clone();
        }
        let content = build_input_content_from_draft(&text, &tokens);
        self.suppress_history_exit = true;
        self.composer_input.update(cx, |inp, cx| {
            let len = text.len();
            inp.set_value(content, window, cx);
            inp.set_selected_range(len..len, cx);
        });
        self.sync_composer_text_after_set_value(false, cx);
        self.suppress_history_exit = false;
        self.schedule_draft_save(cx);
        self.focus_composer(window, cx);
    }

    /// 拖拽重排落下：把拖的那条挪到落点行的位置（往下拖落在它之后、往上拖落在它之前）。
    pub(super) fn drop_queued(
        &mut self,
        drag: &composer::QueuedDrag,
        to: usize,
        cx: &mut Context<Self>,
    ) {
        if !drag.is_for(&self.id) {
            return;
        }
        let mgr = self.store.read(cx).agent_manager();
        mgr.reorder_queued_prompt(&self.id, drag.queue_id(), to);
        self.refresh_rows_now(cx);
    }

    /// 「Send all」：整队合成一条发出（发不了时管理器什么都不动）。
    pub(super) fn send_all_queued(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mgr = self.store.read(cx).agent_manager();
        let route = mgr.send_all_queued(&self.id);
        self.refresh_rows_now(cx);
        self.follow_own_send(route, cx);
        self.focus_composer(window, cx);
    }

    /// 面板高度（dock 测量量到的上一帧值；排队卡按它决定显示几行）。
    pub(super) fn dock_pane_height(&self) -> f32 {
        self.dock_probe.get().pane_height
    }

    pub(super) fn send_queued_now(
        &mut self,
        queue_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 立即发送正在编辑的那条：放下编辑，发的是队列里那份
        if self
            .editing_queued
            .as_ref()
            .is_some_and(|(id, _)| *id == queue_id)
        {
            self.editing_queued = None;
            self.queue_edit_error = None;
            self.clear_queue_edit_input(window, cx);
        }
        let mgr = self.store.read(cx).agent_manager();
        let route = mgr.send_queued_now(&self.id, queue_id);
        self.refresh_rows_now(cx);
        self.follow_own_send(route, cx);
        self.return_focus_after_queue_op(window, cx);
    }

    /// 排队卡操作（立即发送 / 删除 / 清空）后焦点归还（orca R2#28）：有交互卡时留给卡片，
    /// 否则交给输入框，免得焦点随着被删的那一行一起丢掉。
    fn return_focus_after_queue_op(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let card_pending = self
            .snapshot(cx)
            .is_some_and(|st| !st.pending_interactions.is_empty());
        if !card_pending {
            self.focus_composer(window, cx);
        }
    }

    pub(super) fn clear_queued_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing_queued.take().is_some() {
            self.queue_edit_error = None;
            self.clear_queue_edit_input(window, cx);
        }
        let mgr = self.store.read(cx).agent_manager();
        mgr.clear_queued_prompts(&self.id);
        self.refresh_rows_now(cx);
        self.return_focus_after_queue_op(window, cx);
    }

    pub(super) fn resume_queue(&mut self, cx: &mut Context<Self>) {
        let mgr = self.store.read(cx).agent_manager();
        let route = mgr.resume_queue(&self.id);
        self.refresh_rows_now(cx);
        self.follow_own_send(route, cx);
    }

    /// 删除一条排队消息。正在原地编辑的那一行没有删除钮（换成了 Save / Cancel），不会把
    /// 编辑内容悄悄丢掉（B0 E2E「编辑时点 × 静默丢编辑」）。
    pub(super) fn remove_queued(
        &mut self,
        queue_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .editing_queued
            .as_ref()
            .is_some_and(|(id, _)| *id == queue_id)
        {
            self.editing_queued = None;
            self.queue_edit_error = None;
            self.clear_queue_edit_input(window, cx);
        }
        let mgr = self.store.read(cx).agent_manager();
        mgr.remove_queued_prompt(&self.id, queue_id);
        self.refresh_rows_now(cx);
        self.return_focus_after_queue_op(window, cx);
    }

    /// 点开一张本地图片（输入框附件 / 消息缩略图 / 图片胶囊）：同一组里的其它图片进画廊。
    pub(super) fn open_image_preview(
        &mut self,
        gallery: Vec<(PathBuf, String)>,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = gallery
            .into_iter()
            .map(|(path, name)| chat_images::MediaItem::local(path, name))
            .collect();
        self.open_media_viewer(items, index, window, cx);
    }

    /// 输入框里的图片附件（存在的那些），以及 `path` 在其中的位置（画廊）。
    pub(super) fn composer_image_gallery(&self, path: &Path) -> (Vec<(PathBuf, String)>, usize) {
        let gallery: Vec<(PathBuf, String)> = self
            .attachments
            .iter()
            .filter_map(|a| match a {
                MessageAttachment::LocalImage { name, path } if Path::new(path).is_file() => {
                    Some((PathBuf::from(path), name.clone()))
                }
                _ => None,
            })
            .collect();
        let index = gallery.iter().position(|(p, _)| p == path).unwrap_or(0);
        (gallery, index)
    }

    /// 缺失图片附件点击「重试」时，弹出文件选择器替换该索引位置的图片。
    pub(super) fn replace_missing_image(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prompt = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t("agentSession", "retryAttachImage").into()),
        });
        self.pick_task = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = prompt.await else {
                return;
            };
            let Some(chosen) = paths.into_iter().next() else {
                return;
            };
            let display_name = chosen
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("image.png")
                .to_string();
            if classify_attachment_path(&chosen) != ImageIntakeKind::RasterImage {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.push_composer_notice(
                        ComposerNoticeKind::Attachment,
                        tr!(
                            "agentSession",
                            "imageUnsupportedFormat",
                            name = display_name.as_str()
                        ),
                        cx,
                    );
                    this.focus_composer(window, cx);
                });
                return;
            }
            let chosen_for_bg = chosen.clone();
            let name_for_bg = display_name.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    image_intake::prepare_image_for_agent(
                        &chosen_for_bg,
                        Some(&name_for_bg),
                        false,
                        true,
                    )
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(prepared) => {
                        let path_str = prepared.path.to_string_lossy().into_owned();
                        this.image_fingerprints.record(
                            path_str.clone(),
                            &prepared.name,
                            false,
                            prepared.source_fingerprint,
                            prepared.prepared_fingerprint,
                        );
                        let att = MessageAttachment::LocalImage {
                            path: path_str,
                            name: prepared.name,
                        };
                        this.replace_image_attachment(index, att, window, cx);
                    }
                    Err(image_intake::ImagePrepareError::Unreadable) => {
                        this.push_composer_notice(
                            ComposerNoticeKind::Attachment,
                            tr!(
                                "agentSession",
                                "imageUnreadable",
                                name = display_name.as_str()
                            ),
                            cx,
                        );
                    }
                    Err(image_intake::ImagePrepareError::TooLarge) => {
                        this.push_composer_notice(
                            ComposerNoticeKind::Attachment,
                            tr!(
                                "agentSession",
                                "imageTooLargeAfterCompress",
                                name = display_name.as_str()
                            ),
                            cx,
                        );
                    }
                }
                this.focus_composer(window, cx);
            });
        }));
    }

    /// 点击输入框内原子 `InlineToken` 徽标：文件打开编辑页、长粘贴弹出全文预览。
    pub(super) fn on_inline_token_clicked(
        &mut self,
        ev: &InlineTokenClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(kind) = decode_pill_token_id(ev.token().id().as_ref()) else {
            return;
        };
        match kind {
            InlinePillKind::File { rel_path } => {
                let cwd = self.snapshot(cx).map(|s| s.cwd).unwrap_or_default();
                let p = Path::new(&rel_path);
                let abs = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    cwd.join(p)
                };
                if abs.is_file() {
                    let store = self.store.clone();
                    crate::workbench_area::open_active_file(store, abs, None, window, cx);
                }
            }
            InlinePillKind::PastedText {
                path, line_count, ..
            } => {
                let content = std::fs::read_to_string(&path).unwrap_or_default();
                self.close_all_popovers();
                self.pasted_preview = Some((path, line_count, content));
                cx.notify();
            }
            // 行内图片 chip（对标 t3code `ImageContextChip`）：图片仍在附件栏且存在时打开大图查看器画廊
            InlinePillKind::Image { path, .. } => {
                self.open_inline_image_chip(&path, window, cx);
            }
            InlinePillKind::Skill { .. } => {}
        }
    }

    pub(super) fn open_inline_image_chip(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let in_row = self
            .attachments
            .iter()
            .any(|a| matches!(a, MessageAttachment::LocalImage { path: p, .. } if p == path));
        let p = Path::new(path);
        if in_row && p.is_file() {
            let (gallery, index) = self.composer_image_gallery(p);
            if !gallery.is_empty() {
                self.open_image_preview(gallery, index, window, cx);
                return true;
            }
        }
        false
    }

    /// 捕获粘贴（`Ctrl/Cmd+V` 或输入框右键「粘贴」）：
    /// 1. 剪贴板里的复制文件（资源管理器 `Ctrl+C` 图片/文件 → `ExternalPaths`）；
    /// 2. 剪贴板位图/截图 + `CF_HTML` 图文决策（对标 T3 Code）：
    ///    - Word/Excel/WPS 复制富文本附带文字快照（HTML 无 `<img>`）→ 只贴文字、绝不误贴文字截图；
    ///    - 浏览器「复制图片」（HTML 仅 `<img>`、纯文本为 URL）→ 只附图片、不贴 URL；
    ///    - QQ/微信图文混排（HTML 既有 `<img>` 又有文字）或无 HTML 元数据的双内容剪贴板 → 先插文字再附图；
    /// 3. 单行/多行本地现有图片路径与 `file://` URI（兼容资源管理器「复制文件地址」带引号）；
    /// 4. 超过 32 KiB 的纯文本自动落保留目录并插入不可编辑「Pasted text」行内 pill（§5.6）。
    ///
    /// 返回 `true` 表示已消费，调用方应 `stop_propagation()` 阻止 `Textarea` 再插入原始文本。
    pub(super) fn try_paste_clipboard_attachment(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.try_paste_clipboard_attachment_with(false, window, cx)
    }

    /// 带 `bypass_auto_attachment` 标志的粘贴入口：`true` 时对应 `Ctrl/Cmd+Shift+V` 纯文本粘贴，
    /// 跳过图片附件、路径识图与 32 KiB 长文本折叠，仅插入清理过隐藏字符的纯文本。
    pub(super) fn try_paste_clipboard_attachment_with(
        &mut self,
        bypass_auto_attachment: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.has_blocking_interaction(cx) {
            return false;
        }
        let item = cx.read_from_clipboard();
        let plain_text = item.as_ref().and_then(|it| it.text());

        // `Ctrl/Cmd+Shift+V` 纯文本粘贴且剪贴板有文字：绕过一切图片/文件/长文本自动附件
        if bypass_auto_attachment
            && let Some(text) = plain_text.as_deref().filter(|t| !t.is_empty())
        {
            let cleaned = self.strip_pasted_hidden_chars(text, cx);
            self.composer_input.update(cx, |inp, cx| {
                inp.replace(cleaned, window, cx);
            });
            self.schedule_draft_save(cx);
            cx.notify();
            return true;
        }

        // 1. 资源管理器 / Finder 复制的文件（含图片与普通文件）
        if let Some(paths) = item.as_ref().and_then(|it| {
            it.entries().iter().find_map(|entry| match entry {
                gpui::ClipboardEntry::ExternalPaths(ext) if !ext.paths().is_empty() => {
                    Some(ext.paths().to_vec())
                }
                _ => None,
            })
        }) {
            self.attach_external_paths(&paths, window, cx);
            return true;
        }

        let text_paths = plain_text
            .as_deref()
            .and_then(|t| parse_clipboard_image_paths(t, |p| p.is_file()));

        // 2. 系统截图 / 浏览器复制图片 / 聊天软件图文混排（先按 CF_HTML 决策，再决定是否读位图）
        let has_image = composer_clipboard_has_image(item.as_ref());
        let html_image_content = if has_image
            && plain_text.as_deref().is_some_and(|t| !t.trim().is_empty())
            && text_paths.is_none()
        {
            self.read_composer_clipboard_html()
                .map(|html| classify_clipboard_html(&html))
        } else {
            None
        };

        let decision = decide_clipboard_image_paste(ClipboardPasteInput {
            has_image,
            plain_text: plain_text.as_deref(),
            html_image_content,
            bypass_auto_attachment,
            text_is_image_paths: text_paths.is_some(),
        });

        match decision {
            ClipboardPasteDecision::ImageOnly => {
                match read_composer_clipboard_image(item.as_ref()) {
                    ClipboardImage::Saved(path) => {
                        self.enqueue_images_for_preparation(vec![(path, None, true)], window, cx);
                        return true;
                    }
                    ClipboardImage::Unreadable => {
                        if let Some(paths) = text_paths {
                            self.attach_external_paths(&paths, window, cx);
                            return true;
                        }
                        self.push_composer_notice(
                            ComposerNoticeKind::PasteFailed,
                            t("agentSession", "pasteImageFailed").to_string(),
                            cx,
                        );
                        return true;
                    }
                    ClipboardImage::None => {}
                }
            }
            ClipboardPasteDecision::TextAndImage => {
                match read_composer_clipboard_image(item.as_ref()) {
                    ClipboardImage::Saved(path) => {
                        // 先插文字（orca 顺序，去掉隐藏字符），再后台准备并附图片
                        if let Some(text) = plain_text.as_deref() {
                            let text = self.strip_pasted_hidden_chars(text, cx);
                            if !self.insert_large_paste_pill(&text, window, cx) {
                                self.composer_input.update(cx, |inp, cx| {
                                    inp.replace(text, window, cx);
                                });
                            }
                        }
                        self.enqueue_images_for_preparation(vec![(path, None, true)], window, cx);
                        return true;
                    }
                    // 位图读不出来、但还有文字：照常贴文字（往下走），不报图片错误
                    ClipboardImage::Unreadable | ClipboardImage::None => {}
                }
            }
            ClipboardPasteDecision::PlainTextOnly | ClipboardPasteDecision::NoImage => {}
        }

        // 3. 本地已有图片文件路径（支持单行 / 多行、引号包裹与 `file://` URI）
        if let Some(text) = plain_text {
            if !bypass_auto_attachment && let Some(paths) = text_paths {
                self.attach_external_paths(&paths, window, cx);
                return true;
            }

            // 4. 去掉零宽 / 双向控制 / Tag 等隐藏字符（orca R1#35），提示条里说明去掉了多少
            let cleaned = self.strip_pasted_hidden_chars(&text, cx);

            // 5. >= 32 KiB 长纯文本：写保留目录并插入行内原子 PastedText pill
            if !bypass_auto_attachment && self.insert_large_paste_pill(&cleaned, window, cx) {
                return true;
            }
            if cleaned.len() != text.len() {
                self.composer_input.update(cx, |inp, cx| {
                    inp.replace(cleaned, window, cx);
                });
                self.schedule_draft_save(cx);
                cx.notify();
                return true;
            }
        }

        false
    }

    #[cfg(not(test))]
    fn read_composer_clipboard_html(&self) -> Option<String> {
        clipboard::read_clipboard_html()
    }

    #[cfg(test)]
    fn read_composer_clipboard_html(&self) -> Option<String> {
        self.test_clipboard_html.clone()
    }

    /// 将一批图片推入后台异步准备管线（解码校验 → EXIF 归正 → 2000px 缩放 → 10 MiB 分级压缩 →
    /// 字节指纹去重 → 80 MiB 总量检查），立刻在附件栏占位并支持点击 × 中途取消与等待就绪自动发送。
    pub(super) fn enqueue_images_for_preparation(
        &mut self,
        items: Vec<(PathBuf, Option<String>, bool)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            return;
        }
        let mut reserved = local_image_count(&self.attachments) + self.preparing_images.len();
        let mut queue: Vec<(u64, PathBuf, Option<String>, bool)> = Vec::new();
        let mut hit_limit = false;

        // 粘贴/选图触发当下立即捕获光标或选区锚点，确保后续继续打字或移开光标时 chip 仍落回原粘贴点
        // （对齐 t3code `captureComposerAttachmentInsertion`）。
        let (snapshot_text, capture_range) = {
            let inp = self.composer_input.read(cx);
            (inp.value().to_string(), inp.selected_range())
        };
        if !self.pending_image_insertions.is_empty() && self.last_composer_text != snapshot_text {
            self.pending_image_insertions
                .on_text_edit(&self.last_composer_text, &snapshot_text);
        }
        self.last_composer_text = snapshot_text;
        let anchor_id = self.pending_image_insertions.capture(capture_range);

        for (source, display_name, is_pasted) in items {
            if reserved >= MAX_IMAGE_ATTACHMENTS_PER_MESSAGE {
                hit_limit = true;
                if is_pasted {
                    let _ = std::fs::remove_file(&source);
                }
                continue;
            }
            reserved += 1;
            self.next_preparing_image_id = self.next_preparing_image_id.wrapping_add(1);
            let slot_id = self.next_preparing_image_id;
            let slot_name = display_name
                .clone()
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    source
                        .file_name()
                        .and_then(|s| s.to_str())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| t("agentSession", "pastedImageName").to_string());
            self.preparing_images
                .push(image_intake::PreparingImageSlot {
                    id: slot_id,
                    name: slot_name,
                    anchor_id,
                    hidden_duplicate: false,
                });
            queue.push((slot_id, source, display_name, is_pasted));
        }

        if hit_limit {
            self.push_composer_notice(
                ComposerNoticeKind::Attachment,
                tr!(
                    "agentSession",
                    "imageCountLimit",
                    max = MAX_IMAGE_ATTACHMENTS_PER_MESSAGE
                ),
                cx,
            );
        }

        if queue.is_empty() {
            self.release_anchor_if_unused(anchor_id);
            cx.notify();
            return;
        }

        // 新图入列时取消旧的「等待发送」挂起态，避免漏掉刚加入的图
        self.held_send = None;
        cx.notify();

        let batch_id = queue[0].0;
        let task = cx.spawn_in(window, async move |this, cx| {
            for (slot_id, source, display_name, is_pasted) in queue {
                let still_pending = this
                    .read_with(cx, |this, _| {
                        this.preparing_images.iter().any(|s| s.id == slot_id)
                    })
                    .unwrap_or(false);
                if !still_pending {
                    if is_pasted {
                        let _ = std::fs::remove_file(&source);
                    }
                    continue;
                }

                let src_for_bg = source.clone();
                let name_for_bg = display_name.clone();
                let prepared_res = cx
                    .background_executor()
                    .spawn(async move {
                        image_intake::prepare_image_for_agent(
                            &src_for_bg,
                            name_for_bg.as_deref(),
                            is_pasted,
                            true,
                        )
                    })
                    .await;

                let _ = this.update_in(cx, |this, window, cx| {
                    let Some(pos) = this.preparing_images.iter().position(|s| s.id == slot_id)
                    else {
                        // 在后台准备途中已被用户点 × 取消或草稿已清空：静默清理产物，不报错误
                        if let Ok(prep) = prepared_res {
                            if prep.owned_temp_copy {
                                let _ = std::fs::remove_file(&prep.path);
                            }
                        } else if is_pasted {
                            let _ = std::fs::remove_file(&source);
                        }
                        return;
                    };
                    let slot = this.preparing_images.remove(pos);

                    match prepared_res {
                        Err(err) => {
                            if is_pasted {
                                let _ = std::fs::remove_file(&source);
                            }
                            this.held_send = None;
                            let notice = match err {
                                image_intake::ImagePrepareError::Unreadable => tr!(
                                    "agentSession",
                                    "imageUnreadable",
                                    name = slot.name.as_str()
                                ),
                                image_intake::ImagePrepareError::TooLarge => tr!(
                                    "agentSession",
                                    "imageTooLargeAfterCompress",
                                    name = slot.name.as_str()
                                ),
                            };
                            this.push_composer_notice(ComposerNoticeKind::Attachment, notice, cx);
                        }
                        Ok(prep) => {
                            // 字节内容去重：粘贴图按内容去重，磁盘图按文件名+内容去重
                            if let Some(dup_path) = this.image_fingerprints.find_duplicate_path(
                                &this.attachments,
                                &prep.name,
                                is_pasted,
                                prep.source_fingerprint,
                                prep.prepared_fingerprint,
                            ) {
                                if prep.owned_temp_copy && prep.path != Path::new(&dup_path) {
                                    let _ = std::fs::remove_file(&prep.path);
                                }
                                this.attach_images_with_chips_at(
                                    vec![(PathBuf::from(dup_path), prep.name)],
                                    Some(slot.anchor_id),
                                    window,
                                    cx,
                                );
                                this.release_anchor_if_unused(slot.anchor_id);
                                return;
                            }

                            // 80 MiB 单条消息图片总大小校验
                            let total_after = this
                                .current_image_attachment_bytes()
                                .saturating_add(prep.byte_len);
                            if exceeds_total_image_bytes(total_after) {
                                if prep.owned_temp_copy {
                                    let _ = std::fs::remove_file(&prep.path);
                                }
                                this.held_send = None;
                                this.push_composer_notice(
                                    ComposerNoticeKind::Attachment,
                                    t("agentSession", "imageTotalSizeLimit").to_string(),
                                    cx,
                                );
                                this.release_anchor_if_unused(slot.anchor_id);
                                return;
                            }

                            let path_str = prep.path.to_string_lossy().into_owned();
                            this.image_fingerprints.record(
                                path_str,
                                &prep.name,
                                is_pasted,
                                prep.source_fingerprint,
                                prep.prepared_fingerprint,
                            );
                            this.attach_images_with_chips_at(
                                vec![(prep.path, prep.name)],
                                Some(slot.anchor_id),
                                window,
                                cx,
                            );
                        }
                    }
                    this.release_anchor_if_unused(slot.anchor_id);
                    cx.notify();
                });
            }

            let _ = this.update_in(cx, |this, window, cx| {
                this.preparing_image_tasks.remove(&batch_id);
                this.release_anchor_if_unused(anchor_id);
                if this.preparing_images.is_empty()
                    && let Some(held) = this.held_send.take()
                    && held.draft_revision == this.composer_draft_revision
                {
                    this.submit_composer(held.steer, window, cx);
                }
                cx.notify();
            });
        });
        self.preparing_image_tasks.insert(batch_id, task);
    }

    /// 去掉粘贴文本里的隐藏字符；去掉了就推一条「隐藏字符」提示（草稿清空或关闭前一直在）。
    fn strip_pasted_hidden_chars(&mut self, text: &str, cx: &mut Context<Self>) -> String {
        let stripped = strip_hidden_characters(text);
        if stripped.removed > 0 {
            let kinds = stripped
                .kinds
                .iter()
                .map(|k| match k {
                    HiddenCharKind::ZeroWidth => t("agentSession", "hiddenKindZeroWidth"),
                    HiddenCharKind::Bidi => t("agentSession", "hiddenKindBidi"),
                    HiddenCharKind::Tag => t("agentSession", "hiddenKindTag"),
                })
                .collect::<Vec<_>>()
                .join(", ");
            self.push_composer_notice(
                ComposerNoticeKind::HiddenCharacters,
                tr!(
                    "agentSession",
                    "hiddenCharsRemoved",
                    count = stripped.removed,
                    kinds = kinds
                ),
                cx,
            );
        }
        stripped.text
    }

    /// ≥32 KiB 的长文本：写进粘贴保留目录，在光标处插入不可编辑的「Pasted text」行内 pill。
    /// 文本不够长或落盘失败返回 `false`，由调用方按普通文字处理。
    fn insert_large_paste_pill(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if text.len() < LARGE_PASTE_THRESHOLD_BYTES {
            return false;
        }
        let Ok(saved_path) = save_large_paste_text(text) else {
            return false;
        };
        let line_count = text.lines().count().max(1);
        let token_id = encode_pill_token_id(&InlinePillKind::PastedText {
            path: saved_path.to_string_lossy().into_owned(),
            byte_len: text.len(),
            line_count,
        });
        // pill 文案就是「Pasted text」（orca R2#3）；行数留给预览浮层的标题
        let label = t("agentSession", "pastedTextPill").to_string();
        let raw_tok_text = format!("[{label}]");
        let token = InlineToken::new(token_id, raw_tok_text).with_label(label);
        self.composer_input.update(cx, |inp, cx| {
            let _ = inp.replace_with_token(token, window, cx);
        });
        self.schedule_draft_save(cx);
        cx.notify();
        true
    }

    /// 打开系统原生文件选择器以附加本地图片（支持多选），选完后将焦点还给 Composer。
    /// `+` 附件：选任意文件（图片进缩略图行，其他文件变成文件引用，orca `NativeChatAttachButton`）。
    pub(super) fn pick_attachment_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t("agentSession", "attachFile").into()),
        });
        self.pick_task = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = prompt.await else {
                return;
            };
            if paths.is_empty() {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.attach_external_paths(&paths, window, cx);
                this.focus_composer(window, cx);
            });
        }));
    }

    fn push_image_attachment(&mut self, path: PathBuf, name: String) {
        let path_str = path.to_string_lossy().into_owned();
        if self
            .attachments
            .iter()
            .any(|a| matches!(a, MessageAttachment::LocalImage { path: p, .. } if p == &path_str))
        {
            return;
        }
        self.attachments.push(MessageAttachment::LocalImage {
            path: path_str,
            name,
        });
    }

    /// 拖入 / 粘贴 / 选取的文件：图片进缩略图行并在光标处插「Image #N」chip（R1#18），其他文件
    /// （含目录）作为行内文件 pill 插到光标处（orca `insertFileReferences`，R2#15 / R1#19）。先按数量 /
    /// 可读性 / 大小筛（R2#27），问题报在提示条里。
    pub(crate) fn attach_external_paths(
        &mut self,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only() {
            return;
        }
        let cwd = self.snapshot(cx).map(|s| s.cwd).unwrap_or_default();
        let candidates: Vec<IntakeCandidate> = paths
            .iter()
            .map(|p| {
                let meta = std::fs::metadata(p).ok();
                IntakeCandidate {
                    name: p
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_string(),
                    size: meta.as_ref().map(|m| m.len()),
                    is_dir: meta.as_ref().is_some_and(|m| m.is_dir()),
                }
            })
            .collect();
        let plan = plan_attachment_intake(&candidates);
        if plan.too_many {
            self.push_composer_notice(
                ComposerNoticeKind::Attachment,
                tr!(
                    "agentSession",
                    "attachTooMany",
                    max = MAX_ATTACHMENTS_PER_INTAKE
                ),
                cx,
            );
            return;
        }
        let mut problems: Vec<String> = Vec::new();
        if plan.unreadable > 0 {
            problems.push(t("agentSession", "attachUnreadable").to_string());
        }
        if !plan.too_large.is_empty() {
            problems.push(tr!(
                "agentSession",
                "attachTooLarge",
                names = plan.too_large.join(", ")
            ));
        }
        let mut images: Vec<(PathBuf, Option<String>, bool)> = Vec::new();
        let mut files: Vec<usize> = Vec::new();
        for idx in plan.accepted {
            let p = &paths[idx];
            let candidate = &candidates[idx];
            if candidate.is_dir {
                files.push(idx);
                continue;
            }
            match classify_attachment_path(p) {
                ImageIntakeKind::RasterImage => {
                    if candidate.size == Some(0) {
                        problems.push(tr!(
                            "agentSession",
                            "imageUnreadable",
                            name = candidate.name.as_str()
                        ));
                        continue;
                    }
                    let name = (!candidate.name.is_empty()).then(|| candidate.name.clone());
                    images.push((p.clone(), name, false));
                }
                ImageIntakeKind::UnsupportedImage => {
                    problems.push(tr!(
                        "agentSession",
                        "imageUnsupportedFormat",
                        name = candidate.name.as_str()
                    ));
                }
                ImageIntakeKind::FileReference => {
                    files.push(idx);
                }
            }
        }
        if !problems.is_empty() {
            self.push_composer_notice(ComposerNoticeKind::Attachment, problems.join(" "), cx);
        }
        // 光栅图进后台异步准备（校验 / EXIF / 2000px 缩放 / 10 MiB 压缩 / 去重），非图片（含 SVG）插文件 pill
        self.enqueue_images_for_preparation(images, window, cx);
        for idx in files {
            let p = &paths[idx];
            let candidate = &candidates[idx];
            // 工作区里的用相对路径，外面的用绝对路径；目录带结尾 `/`
            let mut rel_path = p
                .strip_prefix(&cwd)
                .map(|r| r.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| p.to_string_lossy().into_owned());
            if candidate.is_dir && !rel_path.ends_with('/') {
                rel_path.push('/');
            }
            let tok_id = encode_pill_token_id(&InlinePillKind::File {
                rel_path: rel_path.clone(),
            });
            let display = format!("@{rel_path}");
            let token = InlineToken::new(tok_id, display.clone()).with_label(display);
            self.composer_input.update(cx, |input, cx| {
                let _ = input.replace_with_token(token, window, cx);
                let pos = input.cursor();
                if !input.value()[pos..].starts_with(' ') {
                    input.insert(" ", window, cx);
                }
            });
        }
        self.schedule_draft_save(cx);
        cx.notify();
    }

    pub(super) fn handle_composer_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        // 按了别的键：Ctrl 改形还原（orca：松键、按其他键、失焦都还原）
        self.cancel_steer_chord(cx);
        // 面板内 Ctrl/Cmd+F 打开会话查找条（不占用全局快捷键）
        let is_find = ks.key.eq_ignore_ascii_case("f")
            && ((cfg!(target_os = "macos") && ks.modifiers.platform)
                || (!cfg!(target_os = "macos") && ks.modifiers.control))
            && !ks.modifiers.alt
            && !ks.modifiers.shift;
        if is_find {
            self.open_chat_find_bar(window, cx);
            cx.stop_propagation();
            return;
        }
        // `Ctrl+Shift+V` / `Cmd+Shift+V`：以纯文本粘贴（跳过自动图片附件与 32 KiB 长文本折叠）
        if is_paste_as_text_shortcut(
            &ks.key,
            ks.modifiers.control,
            ks.modifiers.shift,
            ks.modifiers.alt,
            ks.modifiers.platform,
            cfg!(target_os = "macos"),
        ) && self
            .composer_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
            && self.try_paste_clipboard_attachment_with(true, window, cx)
        {
            cx.stop_propagation();
            return;
        }
        // Esc 严格优先级链（§5.6）：
        // 1) 关闭补全菜单 → 2) 关闭查找条 → 3) 关闭模型/模式/外观/预览/回退浮层 → 4) 取消排队编辑 → 5) 取消等待图片发送 → 6) 清除回复引用 → 7) 运行中打断
        if ks.key.as_str() == "escape" {
            // 取消挂起的上下文环 150ms 悬停打开定时器，防止按 Esc 后突然弹出浮卡
            self.context_hover_task = None;
            if let Some(popup) = self.completion.take() {
                self.dismissed_trigger_key = Some(popup.trigger_key);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if self.find_bar_open {
                self.close_chat_find_bar(window, cx);
                cx.stop_propagation();
                return;
            }
            if self.close_all_popovers() {
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if self.editing_queued.is_some() {
                self.cancel_edit_queued(window, cx);
                cx.stop_propagation();
                return;
            }
            if self.cancel_held_send(cx) {
                cx.stop_propagation();
                return;
            }
            if self.reply_quote.take().is_some() {
                self.schedule_draft_save(cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if self
                .snapshot(cx)
                .is_some_and(|st| st.status == AgentRunStatus::Working)
            {
                self.request_stop_with_debounce(cx);
                cx.stop_propagation();
                return;
            }
            return;
        }

        let nav = match ks.key.as_str() {
            "up" => Some(ComposerNavKey::Up),
            "down" => Some(ComposerNavKey::Down),
            "tab" => Some(ComposerNavKey::Tab),
            _ => None,
        };
        let no_mods = !ks.modifiers.control
            && !ks.modifiers.alt
            && !ks.modifiers.platform
            && !ks.modifiers.shift;
        if let Some(nav) = nav
            && self.handle_composer_nav_key(nav, no_mods, window, cx)
        {
            cx.stop_propagation();
        }
    }

    /// 输入框里的 ↑ / ↓ / Tab：补全菜单打开时移动选中项 / 补全（不论修饰键）；菜单关着时无修饰键的
    /// ↑ / ↓ 浏览历史（§5.6）。返回是否用掉了这个键（用掉了就别再交给输入框移光标 / 缩进）。
    ///
    /// 真机上这三个键先被 Textarea 自己的 `MoveUp` / `MoveDown` / `IndentInline` 绑定接走、
    /// 冒泡阶段的 `on_key_down` 收不到，所以输入卡在捕获阶段拦这三个动作再调到这里
    /// （`composer.rs` 的 `input_region`）；`handle_composer_key_down` 也走这里，单测口径不变。
    pub(super) fn handle_composer_nav_key(
        &mut self,
        key: ComposerNavKey,
        no_mods: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // 补全浮层打开时，支持 ↑ / ↓ / Tab 快速选择；菜单开着时不进历史浏览
        if let Some(popup) = self.completion.as_mut() {
            if popup.items.is_empty() {
                return false;
            }
            let len = popup.items.len();
            match key {
                ComposerNavKey::Up => {
                    popup.selected = if popup.selected == 0 {
                        len - 1
                    } else {
                        popup.selected - 1
                    };
                }
                ComposerNavKey::Down => popup.selected = (popup.selected + 1) % len,
                ComposerNavKey::Tab => {
                    // Tab 只补全（命令不派发，orca `use-native-chat-composer-keydown`）
                    let idx = popup.selected;
                    self.apply_completion_with(idx, false, window, cx);
                    return true;
                }
            }
            self.scroll_completion_to_selected();
            cx.notify();
            return true;
        }

        // 补全关闭且无修饰键时：↑ / ↓ 历史消息取回（§5.6）
        if !no_mods {
            return false;
        }
        // Markdown 行键（R1#41）：Tab 缩进代码行 / 嵌套列表项；草稿末尾闭合围栏上 ↓ 跳出代码块
        // （正在浏览历史时 ↓ 归历史，orca `recallingDown`）
        let md_key = match key {
            ComposerNavKey::Tab => Some(mt_app_core::agent_session::MarkdownKey::Tab),
            ComposerNavKey::Down if !self.history_cursor.is_active() => {
                Some(mt_app_core::agent_session::MarkdownKey::ArrowDown)
            }
            _ => None,
        };
        if let Some(md_key) = md_key
            && self.try_markdown_key(md_key, false, window, cx)
        {
            return true;
        }
        match key {
            // 有附件时不进历史浏览（取回会把附件晾在一边）。orca `use-native-chat-composer-keydown.ts`
            // 「attachments make the composer non-empty」：有附件就不算空，↑ ↓ 都不翻历史
            // （B5 E2E #14 报「带图片附件空输入 ↑ 不取回」，按 orca 口径这是对的，不改）
            ComposerNavKey::Up
                if self.attachments.is_empty() && self.preparing_images.is_empty() =>
            {
                let (cur_text, on_first_line) = {
                    let inp = self.composer_input.read(cx);
                    (inp.value().to_string(), inp.cursor_position().line == 0)
                };
                if let Some(st) = self.snapshot(cx)
                    && let Some(hist) =
                        self.history_cursor
                            .navigate_up(&st.turns, &cur_text, on_first_line)
                {
                    self.show_recalled_history(hist, window, cx);
                    return true;
                }
                false
            }
            ComposerNavKey::Down
                if self.history_cursor.is_active()
                    && self.attachments.is_empty()
                    && self.preparing_images.is_empty() =>
            {
                let on_last_line = {
                    let inp = self.composer_input.read(cx);
                    let last_line = inp.value().matches('\n').count();
                    inp.cursor_position().line as usize >= last_line
                };
                if let Some(st) = self.snapshot(cx)
                    && let Some(hist) = self.history_cursor.navigate_down(&st.turns, on_last_line)
                {
                    self.show_recalled_history(hist, window, cx);
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    /// 把取回的历史写进输入框（光标放末尾），并记下这段文字好让 Change 事件认出它。
    fn show_recalled_history(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.history_recalled_text = Some(text.clone());
        self.completion = None;
        self.suppress_history_exit = true;
        self.composer_input.update(cx, |inp, cx| {
            let len = text.len();
            inp.set_value(text, window, cx);
            inp.set_selected_range(len..len, cx);
        });
        self.sync_composer_text_after_set_value(true, cx);
        self.suppress_history_exit = false;
        cx.notify();
    }

    /// 面板根节点的按键（冒泡到这里的都是焦点在本面板里的键）：
    /// 1. Ctrl/Cmd+F 查找、查找条里的 Enter / Esc、Esc 收浮层；
    /// 2. 聊天字号快捷键（命中 `zoomIn / zoomOut / zoomReset` 此刻的键位，orca `use-native-chat-font-size`）；
    /// 3. 焦点在时间线 / 根节点（不在任何输入框）时：阅读滚动键（R5#28）与打字转入输入框（R5#27）；
    /// 4. Ctrl/Cmd+V：剪贴板里的图片 / 文件 / 长文本转附件（面板内任何焦点）；焦点不在输入框时
    ///    纯文本直接贴进输入框（orca 先换焦点再原生粘贴，gpui 里换焦点改不了这次按键的派发去向）。
    fn handle_root_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.note_reader_pressed(window, cx);
        let ks = &event.keystroke;
        let is_find = ks.key.eq_ignore_ascii_case("f")
            && ((cfg!(target_os = "macos") && ks.modifiers.platform)
                || (!cfg!(target_os = "macos") && ks.modifiers.control))
            && !ks.modifiers.alt
            && !ks.modifiers.shift;
        if is_find {
            self.open_chat_find_bar(window, cx);
            cx.stop_propagation();
            return;
        }
        if ks.key.as_str() == "escape" {
            self.context_hover_task = None;
            if self.subagent_sheet_escape(window, cx) {
                cx.stop_propagation();
                return;
            }
            if self.find_bar_open {
                self.close_chat_find_bar(window, cx);
                cx.stop_propagation();
                return;
            }
            if self.close_all_popovers() {
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if self.cancel_held_send(cx) {
                cx.stop_propagation();
                return;
            }
        }
        if let Some(action) = chat_font_size_shortcut(ks) {
            self.apply_chat_font_size_action(action, cx);
            cx.stop_propagation();
            return;
        }
        // Ctrl/Cmd+V 与 Ctrl/Cmd+Shift+V：焦点不在查找条/排队编辑/弹层搜索框/浮层且无交互卡挡住时，
        // 将粘贴导向主 Composer（消费掉按键，输入框自己的 `Paste` 不再重复贴）。
        let is_paste = ks.key.eq_ignore_ascii_case("v")
            && ((cfg!(target_os = "macos") && ks.modifiers.platform)
                || (!cfg!(target_os = "macos") && ks.modifiers.control))
            && !ks.modifiers.alt
            && !ks.modifiers.shift;
        let is_paste_as_text = is_paste_as_text_shortcut(
            &ks.key,
            ks.modifiers.control,
            ks.modifiers.shift,
            ks.modifiers.alt,
            ks.modifiers.platform,
            cfg!(target_os = "macos"),
        );
        if (is_paste || is_paste_as_text)
            && !self.read_only()
            && !self.sub_input_or_overlay_focused(window, cx)
            && !self.has_blocking_interaction(cx)
            && self.try_paste_clipboard_attachment_with(is_paste_as_text, window, cx)
        {
            self.focus_composer(window, cx);
            cx.stop_propagation();
            return;
        }

        // 以下只在焦点停在时间线 / 根节点 / 排队列表上（没有任何输入框持有按键）时生效
        let transcript_focused = self.timeline_focus.is_focused(window);
        if !(transcript_focused
            || self.focus_handle.is_focused(window)
            || self.queue_list_focused(window))
        {
            return;
        }
        let other_modifier = ks.modifiers.control
            || ks.modifiers.alt
            || ks.modifiers.platform
            || ks.modifiers.function;
        let space_pages = ks.key.as_str() != "space" || transcript_focused;
        if space_pages {
            let viewport = self.scroller_state.read(cx).viewport_height();
            if let Some(scroll) =
                reader_scroll_for_key(&ks.key, ks.modifiers.shift, other_modifier, viewport)
            {
                self.apply_reader_scroll(scroll, cx);
                cx.stop_propagation();
                return;
            }
        }
        if self.read_only() {
            return;
        }
        let route = root_key_route(
            RootKey {
                key: &ks.key,
                key_char: ks.key_char.as_deref(),
                control: ks.modifiers.control,
                alt: ks.modifiers.alt,
                shift: ks.modifiers.shift,
                platform: ks.modifiers.platform,
                function: ks.modifiers.function,
            },
            cfg!(target_os = "macos"),
            transcript_focused,
        );
        match route {
            RootKeyRoute::Insert(text) => {
                self.redirect_typed_text(&text, window, cx);
                cx.stop_propagation();
            }
            RootKeyRoute::FocusComposer => {
                self.focus_primary_input(window, cx);
                cx.stop_propagation();
            }
            RootKeyRoute::FocusForPaste => {
                // Ctrl/Cmd+V 的附件已在上面试过；Shift+Insert 走到这里再试一次
                if !is_paste && self.try_paste_clipboard_attachment(window, cx) {
                    self.focus_composer(window, cx);
                } else if let Some(text) = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .filter(|text| !text.is_empty())
                {
                    self.redirect_typed_text(&text, window, cx);
                } else {
                    self.focus_primary_input(window, cx);
                }
                cx.stop_propagation();
            }
            RootKeyRoute::None => {}
        }
    }

    /// 键盘阅读滚动：按像素 / 到顶 / 到底（到底即恢复跟随）。
    fn apply_reader_scroll(&mut self, scroll: ReaderScroll, cx: &mut Context<Self>) {
        self.scroller_state.update(cx, |sc, cx| match scroll {
            ReaderScroll::By(delta) => sc.scroll_by(delta, cx),
            ReaderScroll::ToTop => sc.scroll_to_top(cx),
            ReaderScroll::ToEnd => sc.scroll_to_end(cx),
        });
        cx.notify();
    }

    /// 有待处理交互时卡片顶替了输入框：主输入落在卡片上（提问卡当前题的手填框 / 卡片本身），否则是输入框。
    fn focus_primary_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.pending_card_kind(cx) {
            Some(_) => self.focus_interaction_input(window, cx),
            None => self.focus_composer(window, cx),
        }
    }

    /// 首条待处理交互：`Some(true)` = 提问卡，`Some(false)` = 审批 / 计划审批卡，`None` = 没有。
    fn pending_card_kind(&self, cx: &App) -> Option<bool> {
        self.snapshot(cx)?
            .pending_interactions
            .first()
            .map(|p| matches!(p, PendingInteraction::UserQuestion { .. }))
    }

    /// 打字转入输入框：替换选区写进去并聚焦（orca `insertTypedText`）。卡片顶替输入框时写进
    /// 卡片自己的输入：提问卡当前题的手填框、审批卡的页脚回复框（见 `type_into_interaction_card`）。
    fn redirect_typed_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(is_question) = self.pending_card_kind(cx) {
            self.type_into_interaction_card(text, is_question, window, cx);
            return;
        }
        self.dismiss_new_divider(cx);
        self.composer_input.update(cx, |inp, cx| {
            inp.replace(text.to_string(), window, cx);
        });
        self.focus_composer(window, cx);
        self.refresh_completion(window, cx);
        self.schedule_draft_save(cx);
        cx.notify();
    }

    /// 改聊天字号（⚙ 菜单与 Ctrl+= / Ctrl+- / Ctrl+0 共用）。
    pub(super) fn apply_chat_font_size_action(
        &mut self,
        action: ChatFontSizeAction,
        cx: &mut Context<Self>,
    ) {
        apply_chat_font_size_action(&self.store, action, cx);
    }

    pub(super) fn on_completion_item_mouse_move(
        &mut self,
        idx: usize,
        pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if self.completion_last_mouse_pos == Some(pos) {
            return;
        }
        self.completion_last_mouse_pos = Some(pos);
        if let Some(popup) = self.completion.as_mut()
            && idx < popup.items.len()
            && popup.selected != idx
        {
            popup.selected = idx;
            cx.notify();
        }
    }

    fn refresh_completion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (value, cursor, has_selection) = {
            let input = self.composer_input.read(cx);
            (
                input.value().to_string(),
                input.cursor(),
                !input.selected_range().is_empty(),
            )
        };
        if has_selection {
            self.completion = None;
            return;
        }
        let Some(state) = self.snapshot(cx) else {
            self.completion = None;
            return;
        };
        // `$` 只在技能前缀是 `$` 的 agent（Codex）上弹（orca `native-chat-picker-triggers.ts`）
        let skill_dollar = state.driver == AgentDriverKind::CodexAppServer;
        let Some(trigger) = detect_composer_trigger(&value, cursor, skill_dollar) else {
            self.dismissed_trigger_key = None;
            self.completion = None;
            return;
        };

        let trigger_key = trigger.cache_key();
        if self.dismissed_trigger_key.as_deref() == Some(trigger_key.as_str()) {
            self.completion = None;
            return;
        }

        // 同一个 token、查询没变（文件索引 / 技能目录刷新）：保留用户移过的高亮；否则回到最佳匹配
        let kept_selection = self
            .completion
            .as_ref()
            .filter(|p| p.trigger_key == trigger_key && p.query == trigger.query)
            .map(|p| p.selected);

        let (kind, items, best, loading, error) = match trigger.kind {
            ComposerTriggerKind::File => {
                self.ensure_project_files_loaded(window, cx);
                let files = self.project_files.as_deref().unwrap_or(&[]);
                let ranked = rank_file_completions(files, &self.recent_files, &trigger.query, 20);
                let items: Vec<CompletionItem> = ranked
                    .into_iter()
                    .map(|entry| CompletionItem {
                        group: Some(CompletionGroup::Files),
                        is_dir: entry.is_dir,
                        muted_prefix: None,
                        label: entry.basename,
                        description: entry.parent_dir,
                        badge: None,
                        argument_hint: String::new(),
                        title: Some(entry.rel_path.clone()),
                        action: CompletionAction::InsertFile(entry.rel_path),
                    })
                    .collect();
                (
                    CompletionKind::File,
                    items,
                    0,
                    self.files_loading,
                    self.files_load_error.clone(),
                )
            }
            ComposerTriggerKind::SlashCommand => {
                let at_start = trigger.at_prompt_start();
                let mut all_items: Vec<SlashMenuItem> = Vec::new();
                for command in self.available_host_commands(&state) {
                    all_items.push(SlashMenuItem::Builtin {
                        command,
                        description: host_command_description(command).to_string(),
                    });
                }
                for cmd in slash_commands_for_slash_menu(
                    &state.available_commands,
                    &state.available_skills,
                ) {
                    all_items.push(SlashMenuItem::ProviderCommand(cmd));
                }
                for sk in skills_for_slash_menu(&state.available_skills, true) {
                    all_items.push(SlashMenuItem::Skill(sk));
                }

                let positioned = slash_items_for_prompt_position(all_items, at_start);
                let ranking = rank_slash_menu_items(positioned, &trigger.query);
                let items: Vec<CompletionItem> = ranking
                    .items
                    .into_iter()
                    .take(24)
                    .map(|entry| match entry {
                        SlashMenuItem::Builtin {
                            command,
                            description,
                        } => CompletionItem {
                            group: Some(CompletionGroup::Commands),
                            is_dir: false,
                            muted_prefix: None,
                            label: format!("/{}", command.name()),
                            description,
                            badge: None,
                            argument_hint: command.argument_hint().to_string(),
                            title: None,
                            action: CompletionAction::Host(command),
                        },
                        SlashMenuItem::ProviderCommand(cmd) => CompletionItem {
                            group: Some(CompletionGroup::Commands),
                            is_dir: false,
                            muted_prefix: None,
                            // 同 Claude Code 自己的菜单：`/clear (reset, new)`，敲别名搜到时看得出为什么
                            label: if cmd.aliases.is_empty() {
                                format!("/{}", cmd.name)
                            } else {
                                format!("/{} ({})", cmd.name, cmd.aliases.join(", "))
                            },
                            description: cmd.description,
                            badge: None,
                            argument_hint: cmd.argument_hint,
                            title: None,
                            action: CompletionAction::ProviderCommand {
                                name: cmd.name,
                                dispatch: at_start,
                            },
                        },
                        SlashMenuItem::Skill(sk) => CompletionItem {
                            group: Some(CompletionGroup::Skills),
                            is_dir: false,
                            muted_prefix: Some("/skill:".into()),
                            label: sk.display_label().to_string(),
                            description: sk.summary_text().to_string(),
                            badge: skill_source_badge(resolve_skill_source_kind(&sk))
                                .map(str::to_string),
                            argument_hint: String::new(),
                            title: sk.path.clone(),
                            action: CompletionAction::InsertSkill(sk.name),
                        },
                    })
                    .collect();
                let best = ranking.best.min(items.len().saturating_sub(1));
                (CompletionKind::Command, items, best, false, None)
            }
            ComposerTriggerKind::Skill => {
                let matched = search_skill_items(&state.available_skills, &trigger.query);
                let items: Vec<CompletionItem> = matched
                    .into_iter()
                    .take(24)
                    .map(|sk| CompletionItem {
                        group: Some(CompletionGroup::Skills),
                        is_dir: false,
                        muted_prefix: Some("$".into()),
                        label: sk.display_label().to_string(),
                        description: sk.summary_text().to_string(),
                        badge: skill_source_badge(resolve_skill_source_kind(&sk))
                            .map(str::to_string),
                        argument_hint: String::new(),
                        title: sk.path.clone(),
                        action: CompletionAction::InsertSkill(sk.name),
                    })
                    .collect();
                (CompletionKind::Skill, items, 0, false, None)
            }
        };
        let selected = kept_selection
            .unwrap_or(best)
            .min(items.len().saturating_sub(1));
        let changed_selection = self
            .completion
            .as_ref()
            .is_none_or(|p| p.trigger_key != trigger_key || p.selected != selected);
        let prev_trigger_key = self.completion.take().map(|p| p.trigger_key);
        self.completion = Some(CompletionPopup {
            kind,
            trigger_start_byte: trigger.range_start,
            trigger_end_byte: trigger.range_end,
            trigger_key,
            query: trigger.query,
            items,
            selected,
            loading,
            error,
            skill_menu: Default::default(),
        });
        // R1#24：新打开的 `/` `$` 菜单重扫技能目录，排出状态行与空文案
        self.sync_skill_menu(prev_trigger_key.as_deref(), cx);
        if changed_selection {
            self.scroll_completion_to_selected();
        }
    }

    /// 当前会话可用的宿主斜杠命令（orca `structured-agent-session-slash-menu.ts`）：
    /// `/model` 总在；`/effort` 要能切 effort；`/plan` 要支持 Plan 且不在 Plan 里；`/default` 只在 Plan 里。
    fn available_host_commands(&self, state: &AgentThreadState) -> Vec<BuiltinSlashCommand> {
        let in_plan = state.permission_mode == PermissionMode::Plan;
        BuiltinSlashCommand::ALL
            .into_iter()
            .filter(|c| match c {
                BuiltinSlashCommand::Model => true,
                BuiltinSlashCommand::Effort => state.capabilities.can_switch_effort,
                BuiltinSlashCommand::Plan => state.capabilities.can_switch_mode && !in_plan,
                BuiltinSlashCommand::Default => in_plan,
                // 照列（orca：宿主与 agent 能分叉就给，不看有没有回复）；还没有可分叉的回复时执行才
                // 提示「还没有可以分叉的回复」。以前没回复就不列，`/fork` + Enter 选中了模糊命中的技能
                BuiltinSlashCommand::Fork => true,
                BuiltinSlashCommand::Goal => goal_mode_available(state),
                BuiltinSlashCommand::Side | BuiltinSlashCommand::Btw => true,
            })
            .collect()
    }

    /// 键盘移动补全高亮后把这一行滚进视野（orca `scrollIntoView({block:'nearest'})`）。
    pub(super) fn scroll_completion_to_selected(&self) {
        if let Some(popup) = self.completion.as_ref()
            && !popup.items.is_empty()
        {
            self.completion_scroll
                .scroll_to_item(completion_child_index(popup, popup.selected));
        }
    }

    /// Enter / 点击选中补全项：句首的 agent 命令直接发出、宿主命令直接执行，其余同 Tab。
    pub(super) fn apply_completion(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_completion_with(index, true, window, cx);
    }

    /// 选中补全项。`execute == false`（Tab）时命令只补全成文本（orca
    /// `use-native-chat-composer-keydown.ts:105-117`：Tab 只补全，句首 Enter 才派发）。
    pub(super) fn apply_completion_with(
        &mut self,
        index: usize,
        execute: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(popup) = self.completion.as_ref() else {
            return;
        };
        let Some(item) = popup.items.get(index) else {
            return;
        };
        let start = popup.trigger_start_byte;
        let end = popup.trigger_end_byte;
        let action = item.action.clone();
        let cur = self.composer_input.read(cx).value().to_string();

        let insert_text =
            |this: &mut Self, replacement: &str, window: &mut Window, cx: &mut Context<Self>| {
                let replace_end =
                    extend_replacement_range_for_trailing_space(&cur, end, replacement);
                let (next_text, next_cursor) =
                    replace_text_range(&cur, start, replace_end, replacement);
                this.composer_input.update(cx, |input, cx| {
                    input.set_value(next_text, window, cx);
                    input.set_selected_range(next_cursor..next_cursor, cx);
                });
                this.sync_composer_text_after_set_value(false, cx);
            };

        match action {
            CompletionAction::InsertFile(rel_path) => {
                self.record_recent_file(&rel_path);
                let tok_id = encode_pill_token_id(&InlinePillKind::File {
                    rel_path: rel_path.clone(),
                });
                let display = format!("@{rel_path}");
                let token = InlineToken::new(tok_id, display.clone()).with_label(display);
                self.composer_input.update(cx, |input, cx| {
                    let _ = input.replace_range_with_token(start..end, token, window, cx);
                    let pos = input.cursor();
                    let after = input.value();
                    if !after[pos..].starts_with(' ') {
                        input.insert(" ", window, cx);
                    }
                });
            }
            CompletionAction::InsertSkill(skill_name) => {
                let tok_id = encode_pill_token_id(&InlinePillKind::Skill {
                    name: skill_name.clone(),
                });
                let display = format!("${skill_name}");
                let token = InlineToken::new(tok_id, display.clone()).with_label(display);
                self.composer_input.update(cx, |input, cx| {
                    let _ = input.replace_range_with_token(start..end, token, window, cx);
                    let pos = input.cursor();
                    let after = input.value();
                    if !after[pos..].starts_with(' ') {
                        input.insert(" ", window, cx);
                    }
                });
            }
            CompletionAction::ProviderCommand { name, dispatch } => {
                if execute && dispatch {
                    // 句首命令按 Enter 直接发出（命令后面已经写了的正文一起带上）
                    let rest = cur[end.min(cur.len())..].trim_start();
                    let text = if rest.is_empty() {
                        format!("/{name}")
                    } else {
                        format!("/{name} {rest}")
                    };
                    self.composer_input.update(cx, |input, cx| {
                        input.set_value(text, window, cx);
                    });
                    self.sync_composer_text_after_set_value(true, cx);
                    self.completion = None;
                    self.dismissed_trigger_key = None;
                    self.handle_composer_enter_action(false, false, window, cx);
                    return;
                }
                insert_text(self, &format!("/{name} "), window, cx);
            }
            CompletionAction::Host(command) => {
                if execute && !command.completes_only() {
                    let (next_text, next_cursor) = replace_text_range(&cur, start, end, "");
                    self.composer_input.update(cx, |input, cx| {
                        input.set_value(next_text, window, cx);
                        input.set_selected_range(next_cursor..next_cursor, cx);
                    });
                    self.sync_composer_text_after_set_value(false, cx);
                    self.completion = None;
                    self.dismissed_trigger_key = None;
                    let cmd = match command {
                        BuiltinSlashCommand::Model => HostSlashCommand::Model(None),
                        BuiltinSlashCommand::Effort => HostSlashCommand::Effort(None),
                        BuiltinSlashCommand::Plan => HostSlashCommand::Plan,
                        BuiltinSlashCommand::Default => HostSlashCommand::Default,
                        BuiltinSlashCommand::Fork => HostSlashCommand::Fork,
                        BuiltinSlashCommand::Goal => HostSlashCommand::Goal(None),
                        // `completes_only` 的命令走不到这里（上面只补全文本）
                        BuiltinSlashCommand::Side | BuiltinSlashCommand::Btw => return,
                    };
                    self.run_host_command(cmd, window, cx);
                    self.schedule_draft_save(cx);
                    cx.notify();
                    return;
                }
                insert_text(self, &format!("/{} ", command.name()), window, cx);
            }
        }
        self.completion = None;
        self.dismissed_trigger_key = None;
        self.schedule_draft_save(cx);
        cx.notify();
    }

    /// 执行宿主斜杠命令（orca `structured-agent-session-composer.ts`）。成功返回 `true`，并清掉
    /// 提示条里旧的命令错误（orca 每次命令有了结果都 `onError(error)`，成功时为 null）；参数
    /// 解析不了时在输入卡上方提示条里报错（同类替换）、草稿留着（返回 `false`）。
    pub(super) fn run_host_command(
        &mut self,
        command: HostSlashCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let ok = self.execute_host_command(command, window, cx);
        if ok
            && self
                .composer_notices
                .clear_kind(ComposerNoticeKind::CommandError)
        {
            cx.notify();
        }
        ok
    }

    fn execute_host_command(
        &mut self,
        command: HostSlashCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(state) = self.snapshot(cx) else {
            return false;
        };
        match command {
            HostSlashCommand::Model(None) | HostSlashCommand::Effort(None) => {
                if !self.model_popover_open {
                    self.toggle_model_popover(window, cx);
                }
                true
            }
            HostSlashCommand::Model(Some(arg)) => {
                if !state.capabilities.can_switch_model {
                    self.push_composer_notice(
                        ComposerNoticeKind::CommandError,
                        t("agentSession", "hostModelUnsupported").to_string(),
                        cx,
                    );
                    return false;
                }
                match resolve_model_argument(&state.available_models, &arg) {
                    ModelArgMatch::Found(id) => {
                        self.select_model(id, cx);
                        true
                    }
                    ModelArgMatch::Ambiguous(labels) => {
                        self.push_composer_notice(
                            ComposerNoticeKind::CommandError,
                            tr!(
                                "agentSession",
                                "hostModelAmbiguous",
                                name = arg,
                                options = labels.join(", ")
                            ),
                            cx,
                        );
                        false
                    }
                    ModelArgMatch::NotFound => {
                        self.push_composer_notice(
                            ComposerNoticeKind::CommandError,
                            tr!("agentSession", "hostModelNotFound", name = arg),
                            cx,
                        );
                        false
                    }
                }
            }
            HostSlashCommand::Effort(Some(arg)) => {
                let efforts = state
                    .active_model_option()
                    .map(|m| m.supported_efforts.clone())
                    .filter(|e| !e.is_empty())
                    .unwrap_or_else(|| state.available_efforts.clone());
                if !state.capabilities.can_switch_effort {
                    self.push_composer_notice(
                        ComposerNoticeKind::CommandError,
                        t("agentSession", "hostEffortUnsupported").to_string(),
                        cx,
                    );
                    return false;
                }
                if efforts.is_empty() {
                    // 目录里一档都没有（模型不分强度 / 目录还没到）：不报「可选：」加空列表（B5 E2E #12）。
                    // 与输入框一致 —— 没有档位时不出强度控件（orca「No effort levels」）
                    self.push_composer_notice(
                        ComposerNoticeKind::CommandError,
                        t("agentSession", "hostEffortNoLevels").to_string(),
                        cx,
                    );
                    return false;
                }
                match resolve_effort_argument(&efforts, &arg) {
                    Some(id) => {
                        self.select_effort(id, cx);
                        true
                    }
                    None => {
                        let levels: Vec<String> = efforts.iter().map(|e| e.id.clone()).collect();
                        self.push_composer_notice(
                            ComposerNoticeKind::CommandError,
                            tr!(
                                "agentSession",
                                "hostEffortNotFound",
                                level = arg,
                                options = levels.join(", ")
                            ),
                            cx,
                        );
                        false
                    }
                }
            }
            HostSlashCommand::Plan => {
                if state.permission_mode != PermissionMode::Plan {
                    let mgr = self.store.read(cx).agent_manager();
                    mgr.set_permission_mode(&self.id, PermissionMode::Plan);
                }
                self.focus_composer(window, cx);
                true
            }
            HostSlashCommand::Default => {
                self.exit_plan_mode(cx);
                self.focus_composer(window, cx);
                true
            }
            HostSlashCommand::Fork => match self.run_fork_command(window, cx) {
                Ok(()) => true,
                Err(msg) => {
                    self.push_composer_notice(ComposerNoticeKind::CommandError, msg, cx);
                    false
                }
            },
            HostSlashCommand::Goal(arg) => self.run_goal_command(arg, window, cx),
        }
    }

    /// 往输入卡上方的提示条推一条（同类替换）。
    pub(super) fn push_composer_notice(
        &mut self,
        kind: ComposerNoticeKind,
        text: String,
        cx: &mut Context<Self>,
    ) {
        self.composer_notices.push(kind, text, None);
        cx.notify();
    }

    /// 关掉一条提示，焦点回输入框（orca × 关闭后焦点回到输入框）。
    pub(super) fn dismiss_composer_notice(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.composer_notices.dismiss(id) {
            self.focus_composer(window, cx);
            cx.notify();
        }
    }

    fn ensure_project_files_loaded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.project_files.is_some() || self.files_loading {
            return;
        }
        let Some(cwd) = self.snapshot(cx).map(|s| s.cwd) else {
            return;
        };
        self.files_loading = true;
        self.files_load_error = None;
        let bg = cx
            .background_executor()
            .spawn(async move { scan_project_files(&cwd, 2000) });
        let weak = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| {
                let result = bg.await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        match result {
                            Ok(files) => {
                                this.project_files = Some(files);
                                this.files_load_error = None;
                            }
                            Err(err) => {
                                this.project_files = Some(Vec::new());
                                this.files_load_error = Some(err);
                            }
                        }
                        this.files_loading = false;
                        this.refresh_completion(window, cx);
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    pub(super) fn toggle_turn_diff_preview(&mut self, turn_seq: u64, cx: &mut Context<Self>) {
        if self
            .turn_diff_preview
            .as_ref()
            .is_some_and(|(seq, _)| *seq == turn_seq)
        {
            self.turn_diff_preview = None;
            cx.notify();
            return;
        }
        // 比对 checkpoint 树要跑 git diff，放后台线程，算完再回主线程展示
        let mgr = Arc::clone(&self.manager);
        let sid = self.id.clone();
        let bg = cx
            .background_executor()
            .spawn(async move { mgr.turn_unified_diff(&sid, turn_seq) });
        cx.spawn(async move |this, cx| {
            let outcome = bg.await;
            let _ = this.update(cx, |this, cx| {
                let text = match outcome {
                    Ok(patch) if !patch.trim().is_empty() => patch,
                    Ok(_) => t("agentSession", "emptyTurnDiff").to_string(),
                    Err(err) => tr!("agentSession", "diffReadFailed", err = format!("{err:#}")),
                };
                this.turn_diff_preview = Some((turn_seq, text));
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn confirm_rewind_turn(
        &mut self,
        turn_seq: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mgr = Arc::clone(&self.manager);
        let sid = self.id.clone();
        let (pid, pname) = self
            .snapshot(cx)
            .map(|s| (s.project_id, s.title))
            .unwrap_or_default();
        Confirm::new(
            t("agentSession", "rewindConfirmTitle"),
            tr!(
                "agentSession",
                "rewindConfirmMessage",
                seq = turn_seq.to_string()
            ),
        )
        .ok_text(t("agentSession", "rewindConfirmOk"))
        .danger()
        .open(
            move |_window, cx| {
                // 回滚工作区文件要跑 git 检出，放后台线程，完成后再回主线程出 toast
                let mgr = Arc::clone(&mgr);
                let sid = sid.clone();
                let (pid, pname) = (pid.clone(), pname.clone());
                let bg = cx
                    .background_executor()
                    .spawn(async move { mgr.rewind_turn(&sid, turn_seq) });
                cx.spawn(async move |cx| {
                    let outcome = bg.await;
                    cx.update(|cx| {
                        let (kind, msg) = match outcome {
                            Ok(_) => (
                                ToastKind::Info,
                                t("agentSession", "rewindSuccess").to_string(),
                            ),
                            Err(err) => (
                                ToastKind::Error,
                                tr!("agentSession", "rewindFailed", err = format!("{err:#}")),
                            ),
                        };
                        toast::push_message(kind, pid, pname, msg, cx);
                    });
                })
                .detach();
            },
            window,
            cx,
        );
    }

    pub(super) fn trigger_notice_action(
        &mut self,
        action: NoticeAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            NoticeAction::SignIn => self.trigger_relogin(window, cx),
            NoticeAction::Retry => {
                let mgr = self.store.read(cx).agent_manager();
                let route = mgr.retry_last_turn(&self.id);
                self.refresh_rows_now(cx);
                self.follow_own_send(route, cx);
            }
            NoticeAction::Continue => {
                let mgr = self.store.read(cx).agent_manager();
                let route = mgr.continue_interrupted_turn(&self.id);
                // orca `NativeChatInterruptedContinue`：没送出去就明确告诉用户
                if matches!(route, SubmissionRoute::Dropped) {
                    self.toast(
                        ToastKind::Error,
                        t("agentSession", "interruptedContinueFailed").to_string(),
                        cx,
                    );
                }
                self.refresh_rows_now(cx);
                self.follow_own_send(route, cx);
            }
            NoticeAction::UpdateCli => {
                if let Some(st) = self.snapshot(cx) {
                    let cmd = match st.driver {
                        AgentDriverKind::ClaudeStream => "claude update",
                        AgentDriverKind::CodexAppServer => "npm i -g @openai/codex",
                        // orca `agent-cli-update-agents.ts`：agy 自带 `agy update`，装 Google 清单指定的版本
                        AgentDriverKind::AgyAcp => "agy update",
                        // pi 自带 `pi update`（不带参数 = 只更新 pi 本体）
                        AgentDriverKind::PiRpc => "pi update",
                    };
                    self.open_terminal_with_cmd(&st, cmd, window, cx);
                }
            }
        }
    }

    pub(super) fn trigger_relogin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(st) = self.snapshot(cx) else {
            return;
        };
        match st.driver {
            mt_app_core::agent_session::AgentDriverKind::CodexAppServer => {
                let mgr = self.store.read(cx).agent_manager();
                mgr.trigger_codex_login(&self.id);
            }
            mt_app_core::agent_session::AgentDriverKind::AgyAcp => {
                self.open_terminal_with_cmd(&st, "agy acp --login", window, cx);
            }
            mt_app_core::agent_session::AgentDriverKind::ClaudeStream => {
                self.open_terminal_with_cmd(&st, "claude", window, cx);
            }
            // pi 在 TUI 里 `/login`：开一个终端跑起 pi
            mt_app_core::agent_session::AgentDriverKind::PiRpc => {
                self.open_terminal_with_cmd(&st, "pi", window, cx);
            }
        }
    }

    fn open_terminal_with_cmd(
        &mut self,
        st: &AgentThreadState,
        cmd: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cwd_str = st.cwd.to_string_lossy().into_owned();
        let pid = st.project_id.clone();
        let anchor = Some(self.id.tracker_id());
        let line = format!("{cmd}\r");
        self.store.update(cx, |store, cx| {
            if let Some(pane_id) =
                store.new_terminal_with_cwd(&pid, None, anchor, Some(cwd_str), window, cx)
            {
                store.write_to_pane(&pid, &pane_id, &line, cx);
                store.focus_pane(&pid, &pane_id, window, cx);
            }
        });
    }

    /// 24px 透明叠加顶栏（orca `NativeChatPaneHeader` + `.pane-title-bar[data-chromeless]`）。
    ///
    /// 只有右侧一枚 ⚙ 聊天设置图标钮：18×24、图标 12px，前景 50% → 悬停 100%；
    /// 面板获焦（`data-active-pane`）或指针在顶栏上时显出，否则透明。图标后垫一圈画布色圆底，
    /// 压在首行文字上也看得清（`::before` 径向渐变的近似：外圈半透明 + 内圈实心）。
    fn render_header(
        &self,
        active: bool,
        tokens: ChatTokens,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let header_group = SharedString::from(format!("agent-pane-header-{}", self.id));
        let rest = ui::with_alpha(tokens.text_strong, 0.5);
        let full = tokens.text_strong;
        let backing = tokens.canvas_solid;
        let button = |id: &'static str, shape: &'static [mt_ui::icons::Shape]| {
            let btn_group = SharedString::from(format!("{id}-{}", self.id));
            let layer = || {
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
            };
            div()
                .id(id)
                .group(btn_group.clone())
                .relative()
                .flex_none()
                .w(px(PANE_HEADER_BUTTON_WIDTH_PX))
                .h(px(PANE_HEADER_HEIGHT_PX))
                .cursor_pointer()
                .wave_rounded(px(6.0))
                .child(
                    layer().child(
                        div()
                            .size(px(23.0))
                            .rounded_full()
                            .bg(ui::with_alpha(backing, 0.65))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(div().size(px(15.0)).rounded_full().bg(backing)),
                    ),
                )
                .child(layer().child(icon(shape, PANE_HEADER_ICON_PX, rest)))
                .child(
                    layer()
                        .opacity(0.0)
                        .group_hover(btn_group, |s| s.opacity(1.0))
                        .child(icon(shape, PANE_HEADER_ICON_PX, full)),
                )
        };
        let bounds_cell = Rc::clone(&self.settings_btn_bounds);
        let settings_probe = canvas(
            move |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut App| {
                bounds_cell.set(bounds)
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        // 显出判定挂在整条顶栏上：指针在顶栏任何位置都显出（orca 口径），不只按钮簇
        div()
            .id("agent-pane-header")
            .group(header_group.clone())
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h(px(PANE_HEADER_HEIGHT_PX))
            .px(px(2.0))
            .flex()
            .items_center()
            .justify_end()
            .child(
                div()
                    .id("agent-pane-header-actions")
                    .debug_selector(|| "agent-pane-header-actions".into())
                    // 时间线的覆盖式滚动条从面板顶部画起，压在 ⚙ 下面：按钮簇不挡的话，
                    // 点 ⚙ 会同时点到滚动条轨道、时间线翻一页（12-10 B1 E2E）
                    .occlude()
                    .flex()
                    .items_center()
                    .opacity(if active { 1.0 } else { 0.0 })
                    .group_hover(header_group, |s| s.opacity(1.0))
                    .child(
                        button("agent-chat-settings-btn", ICON_SETTINGS)
                            .child(settings_probe)
                            .tip(t("agentSession", "chatSettings"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                cx.stop_propagation();
                                this.open_chat_settings_menu(window, cx);
                            })),
                    ),
            )
    }

    /// ⚙ 聊天设置下拉菜单（orca `NativeChatSettingsButton`，`align="end"`、下偏 4px）：
    /// 「文字大小 … 13 px」标签行 + 增大 / 减小 / 重置（执行后菜单不关、数值与禁用态随之刷新）
    /// + 宽度三选一。
    pub(super) fn open_chat_settings_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let bounds = self.settings_btn_bounds.get();
        let position = gpui::point(bounds.right(), bounds.bottom() + px(4.0));
        let store = self.store.clone();
        crate::menu::show_live(
            position,
            crate::menu::MenuOptions {
                anchor_right: true,
                ..Default::default()
            },
            move |cx| chat_settings_menu_entries(&store, cx),
            window,
            cx,
        );
    }

    /// 面板级右键菜单项（orca `useNativeChatContextMenu` 的会话段 + `NativeChatStructuredPaneMenuItems`，
    /// 范围内的几项）：在聊天中查找、复制上下文、复制会话 ID、关闭标签页。
    /// 只能在视图**没在** update 中时调用（它要 `view.read`）；视图自己的监听器里用
    /// [`Self::pane_menu_entries_for`]。
    pub(super) fn pane_menu_entries(view: &Entity<Self>, cx: &App) -> Vec<crate::menu::MenuEntry> {
        let this = view.read(cx);
        Self::pane_menu_entries_for(view, this.cli_session_id_for_menu(cx), this.read_only())
    }

    fn cli_session_id_for_menu(&self, cx: &App) -> Option<String> {
        self.snapshot(cx)
            .and_then(|state| state.cli_session_id.clone())
            .filter(|id| !id.trim().is_empty())
    }

    /// 构造面板菜单项，不读视图实体：时间线右键监听器跑在视图的 update 里，再 `view.read`
    /// 会双重借用 panic（12-10 B1 E2E 复现）。
    fn pane_menu_entries_for(
        view: &Entity<Self>,
        cli_session_id: Option<String>,
        read_only: bool,
    ) -> Vec<crate::menu::MenuEntry> {
        use crate::menu::{MenuEntry, MenuItem};
        let mut entries = Vec::new();
        let view_find = view.clone();
        entries.push(
            MenuItem::new(t("agentSession", "findInChat"))
                .icon(|_, _| menu_icon(ICON_SEARCH))
                .shortcut(crate::menu::hotkey_label(true, false, false, "F"))
                .on_click(move |window, cx| {
                    view_find.update(cx, |this, cx| this.open_chat_find_bar(window, cx));
                })
                .into(),
        );
        let view_ctx = view.clone();
        entries.push(
            MenuItem::new(t("agentSession", "copyContext"))
                .icon(|_, _| menu_icon(ICON_CLIPBOARD))
                .on_click(move |window, cx| {
                    view_ctx.update(cx, |this, cx| this.copy_session_context(window, cx));
                })
                .into(),
        );
        if let Some(id) = cli_session_id {
            entries.push(MenuEntry::Separator);
            let view_id = view.clone();
            entries.push(
                MenuItem::new(t("agentSession", "copySessionId"))
                    .icon(|_, _| menu_icon(ICON_COPY))
                    .on_click(move |_window, cx| {
                        view_id.update(cx, |this, cx| this.copy_cli_session_id(&id, cx));
                    })
                    .into(),
            );
        }
        // 子代理页签随派出它的会话来去，不归用户关
        if read_only {
            return entries;
        }
        entries.push(MenuEntry::Separator);
        let view_close = view.clone();
        entries.push(
            MenuItem::new(t("agentSession", "closeTab"))
                .icon(|_, _| menu_icon(ICON_CLOSE))
                .danger()
                .shortcut(crate::hotkeys::hotkey_label("closeTab"))
                .on_click(move |window, cx| {
                    view_close.update(cx, |this, cx| this.close_own_tab(window, cx));
                })
                .into(),
        );
        entries
    }

    /// 面板空白处右键：只有面板级菜单项（最小宽 224px，orca `min-w-56`）。
    fn show_pane_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cli_session_id = self.cli_session_id_for_menu(cx);
        let entries = Self::pane_menu_entries_for(&cx.entity(), cli_session_id, self.read_only());
        crate::menu::show_with(position, entries, pane_menu_options(), window, cx);
    }

    /// 复制上下文（orca `copyAgentSessionContext`）：把本会话整理成交接摘录写进剪贴板；
    /// 没有可复制的内容时报「没有可用的聊天上下文」。
    pub(super) fn copy_session_context(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self
            .snapshot(cx)
            .and_then(|state| session_context_for_copy(&state.turns));
        match text {
            Some(text) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                self.toast(
                    ToastKind::Info,
                    t("agentSession", "contextCopied").to_string(),
                    cx,
                );
            }
            None => {
                self.toast(
                    ToastKind::Error,
                    t("agentSession", "noChatContext").to_string(),
                    cx,
                );
            }
        }
        self.focus_composer(window, cx);
    }

    /// 复制 CLI 会话 ID（orca `NativeChatProviderSessionIdMenuItem`）。
    pub(super) fn copy_cli_session_id(&mut self, id: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(id.to_string()));
        self.toast(
            ToastKind::Info,
            t("agentSession", "sessionIdCopied").to_string(),
            cx,
        );
    }

    /// 关掉本面板所在的标签页（与页签上的 ×、`closeTab` 快捷键同一个确认入口）。
    fn close_own_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((project_id, pane_id)) = self.store.read(cx).find_agent_pane(&self.id) else {
            return;
        };
        crate::pane_actions::close_pane(self.store.clone(), project_id, pane_id, window, cx);
    }

    fn render_pasted_preview_overlay(
        &self,
        tokens: ChatTokens,
        typo: ChatTypography,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let (_path, line_count, content) = self.pasted_preview.as_ref()?;
        let preview_text: String = content.chars().take(24_000).collect();
        Some(
            div()
                .id("agent-pasted-preview-backdrop")
                .absolute()
                .inset_0()
                .bg(ui::with_alpha(gpui::black(), 0.45))
                .flex()
                .items_center()
                .justify_center()
                .p(px(28.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _window, cx| {
                        this.pasted_preview = None;
                        cx.notify();
                    }),
                )
                .child(
                    // orca 文本附件预览：最宽 768px（max-w-3xl）、最高八成视口，等宽小字全文
                    div()
                        .id("agent-pasted-preview-card")
                        .w_full()
                        .max_w(px(768.0))
                        .max_h(relative(0.8))
                        .rounded(px(12.0))
                        .bg(tokens.card_bg)
                        .border_1()
                        .border_color(tokens.border_card)
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .flex_none()
                                .px(px(12.0))
                                .py(px(8.0))
                                .border_b_1()
                                .border_color(tokens.border_soft)
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(typo.xs_size())
                                        .text_color(tokens.text_strong)
                                        .child(format!(
                                            "{} ({})",
                                            t("agentSession", "pastedTextPreviewTitle"),
                                            tr!(
                                                "agentSession",
                                                "pastedTextLabel",
                                                lines = *line_count
                                            )
                                        )),
                                )
                                .child(
                                    div()
                                        .id("close-pasted-preview")
                                        .p(px(3.0))
                                        .rounded(px(4.0))
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(tokens.hover_bg))
                                        .wave_rounded(px(4.0))
                                        .child(icon(ICON_CLOSE, 12.0, tokens.text_muted))
                                        .on_click(cx.listener(|this, _, _window, cx| {
                                            this.pasted_preview = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(
                            ui::mono(div())
                                .id("agent-pasted-preview-scroll")
                                .flex_1()
                                .overflow_y_scroll()
                                .p(px(12.0))
                                .text_size(typo.xs_size())
                                .line_height(relative(1.6))
                                .text_color(tokens.text_body)
                                .child(preview_text),
                        ),
                ),
        )
    }

    /// 拖入文件时的遮罩（orca `NativeChatDropOverlay`）：盖满面板、画布色 80%；居中一张卡（圆角 14、
    /// fg/30 虚线、卡片底、左右 32 上下 20、浮起阴影）：36px 圆底里 18px 回形针 + 粗体标题 + 灰色副标题。
    /// 不拦鼠标（拖放事件照常落到面板上）。
    fn render_drop_overlay(&self, tokens: ChatTokens, typo: ChatTypography) -> Option<gpui::Div> {
        if !self.drag_over_active {
            return None;
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .bg(ui::with_alpha(tokens.canvas_solid, 0.8))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .debug_selector(|| "agent-drop-overlay-card".into())
                        .max_w(px(360.0))
                        .mx(px(16.0))
                        .px(px(32.0))
                        .py(px(20.0))
                        .rounded(px(14.0))
                        .bg(tokens.card_bg)
                        .border_1()
                        .border_dashed()
                        .border_color(ui::with_alpha(tokens.text_strong, 0.3))
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .size(px(36.0))
                                .rounded_full()
                                .bg(ui::with_alpha(tokens.text_strong, 0.1))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icon(ICON_PAPERCLIP, 18.0, tokens.text_strong)),
                        )
                        .child(
                            div()
                                .text_size(typo.body_size())
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(tokens.text_strong)
                                .child(t("agentSession", "dropFilesOverlay")),
                        )
                        .child(
                            div()
                                .text_size(typo.xs_size())
                                .text_color(tokens.text_muted)
                                .text_center()
                                .child(t("agentSession", "dropFilesOverlayHint")),
                        ),
                ),
        )
    }

    /// §5.2「回到此处（Rewind to here?）」模态确认框（含可选「同时回滚工作区文件」勾选框）。
    ///
    /// orca `NativeChatRewindDialog`：标题 + 说明；有快照时多一个默认勾上的「同时回滚工作区文件」；
    /// 勾上时确认键是红色的「回退对话和文件」，否则是普通的「回退」；会话忙时确认键置灰并提示
    /// 「会话空闲时可用」。勾选框下的说明沿用 mini-term 的真实口径（只恢复编辑工具改过的文件），
    /// 不照抄 orca 的「连手动修改一起撤销」。
    fn render_rewind_here_overlay(
        &self,
        tokens: ChatTokens,
        typo: ChatTypography,
        chat_busy: bool,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let dlg = self.rewind_dialog.as_ref()?;
        let has_cp = dlg.has_checkpoint;
        let restore_files = dlg.restore_files;
        let destructive = has_cp && restore_files;
        let confirm_label = if destructive {
            t("agentSession", "rewindChatAndFiles")
        } else {
            t("agentSession", "rewindHereOk")
        };
        let confirm_bg = if destructive {
            tokens.error
        } else {
            tokens.accent
        };
        Some(
            div()
                .id("agent-rewind-here-backdrop")
                .absolute()
                .inset_0()
                .bg(ui::with_alpha(gpui::black(), 0.5))
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _window, cx| {
                        this.rewind_dialog = None;
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .id("agent-rewind-here-card")
                        .w(px(400.0))
                        .max_w_full()
                        .p(px(16.0))
                        .rounded(px(12.0))
                        .bg(tokens.card_bg)
                        .border_1()
                        .border_color(tokens.border_card)
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .gap(px(12.0))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .text_size(ui::font_px(14.0))
                                .text_color(tokens.text_strong)
                                .child(icon(ICON_REWIND, 15.0, tokens.warning))
                                .child(t("agentSession", "rewindHereTitle")),
                        )
                        .child(
                            div()
                                .text_size(typo.xs_size())
                                .text_color(tokens.text_body)
                                .child(t("agentSession", "rewindHereDesc")),
                        )
                        .child(if has_cp {
                            div()
                                .id("agent-rewind-restore-files-toggle")
                                .p(px(8.0))
                                .rounded(px(8.0))
                                .bg(tokens.pill_bg)
                                .border_1()
                                .border_color(if restore_files {
                                    tokens.warning
                                } else {
                                    tokens.border_soft
                                })
                                .cursor_pointer()
                                .wave_rounded(px(8.0))
                                .flex()
                                .items_start()
                                .gap(px(8.0))
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    if let Some(d) = this.rewind_dialog.as_mut() {
                                        d.restore_files = !d.restore_files;
                                        cx.notify();
                                    }
                                }))
                                // 勾选框不让文字列挤扁（12-10 E2E：不勾时被压成 2px 竖条）
                                .child(
                                    div()
                                        .flex_none()
                                        .mt(px(1.5))
                                        .w(px(14.0))
                                        .h(px(14.0))
                                        .rounded(px(4.0))
                                        .border_1()
                                        .border_color(if restore_files {
                                            tokens.warning
                                        } else {
                                            tokens.border_card
                                        })
                                        .bg(if restore_files {
                                            tokens.warning
                                        } else {
                                            gpui::transparent_black()
                                        })
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .when(restore_files, |el| {
                                            el.child(icon(ICON_CHECK, 10.0, gpui::white()))
                                        }),
                                )
                                // 文字列可以窄于自身最长一行、按框宽折行（不溢出框右边）
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .text_size(typo.xs_size())
                                                .text_color(tokens.text_strong)
                                                .child(t(
                                                    "agentSession",
                                                    "rewindRestoreFilesLabel",
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_size(typo.xxs_size())
                                                .text_color(tokens.text_muted)
                                                .child(t("agentSession", "rewindRestoreFilesHint")),
                                        ),
                                )
                                .into_any_element()
                        } else {
                            div()
                                .text_size(typo.xxs_size())
                                .text_color(tokens.text_subtle)
                                .child(t("agentSession", "rewindNoCheckpointHint"))
                                .into_any_element()
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_end()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .id("agent-rewind-here-cancel")
                                        .px(px(12.0))
                                        .py(px(5.0))
                                        .rounded(px(7.0))
                                        .border_1()
                                        .border_color(tokens.border_soft)
                                        .text_size(typo.xs_size())
                                        .text_color(tokens.text_body)
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(tokens.hover_bg))
                                        .wave_rounded(px(7.0))
                                        .child(t("agentSession", "cancelEdit"))
                                        .on_click(cx.listener(|this, _, _window, cx| {
                                            this.rewind_dialog = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    div()
                                        .id("agent-rewind-here-confirm")
                                        .px(px(12.0))
                                        .py(px(5.0))
                                        .rounded(px(7.0))
                                        .bg(confirm_bg)
                                        .text_size(typo.xs_size())
                                        // accent 在暗色下近白：普通「回退」用 primary_fg，红底仍用白字
                                        .text_color(if destructive {
                                            gpui::white()
                                        } else {
                                            tokens.primary_fg
                                        })
                                        .child(confirm_label)
                                        .when(chat_busy, |el| {
                                            el.opacity(0.5)
                                                .cursor_not_allowed()
                                                .tip(t("agentSession", "rewindAvailableWhenIdle"))
                                        })
                                        .when(!chat_busy, |el| {
                                            el.cursor_pointer()
                                                .hover(|s| s.opacity(0.9))
                                                .wave_tint(px(7.0), tokens.primary_fg)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.execute_rewind_here(window, cx);
                                                }))
                                        }),
                                ),
                        ),
                ),
        )
    }

    /// 渲染前为当前已展开的工具 diff 卡与回合汇总文件行预构建 `DiffState` 缓存（避免每帧重解析）。
    fn prepare_diff_states(
        &mut self,
        cx: &mut Context<Self>,
    ) -> HashMap<String, (Entity<DiffState>, usize)> {
        let mut live_keys = HashSet::new();
        let mut out = HashMap::new();
        for row in self.cached_rows.iter() {
            match row {
                TimelineRow::WorkLog { key, entries, .. } if self.expanded_items.contains(key) => {
                    for entry in entries {
                        if let WorkLogEntry::EditDiff { id, diff, .. } = entry
                            && self.expanded_items.contains(id)
                        {
                            let cache_key = format!("tool-diff:{id}");
                            let patch = normalize_patch_for_diff_viewer(
                                &diff.file_path,
                                diff.old_path.as_deref(),
                                diff.change_kind,
                                &diff.preview_patch,
                            );
                            live_keys.insert(cache_key.clone());
                            if let Some(entry_val) = self.diff_cache.ensure(&cache_key, &patch, cx)
                            {
                                out.insert(cache_key, entry_val);
                            }
                        }
                    }
                }
                // 回合汇总卡：文件行展开后逐次编辑各一张 diff 行（默认展开，集合里记的是收起）；
                // 设置里隐藏了汇总卡就不预建
                TimelineRow::TurnDiffSummary { seq, aggregate, .. }
                    if self.store.read(cx).chat_show_turn_diffs() =>
                {
                    for (fidx, file) in aggregate.files.iter().enumerate() {
                        let open_key = diff_view::turn_diff_file_open_key(*seq, fidx);
                        if !self.expanded_items.contains(&open_key) {
                            continue;
                        }
                        let edits = mt_app_core::agent_session::turn_diff_file_edits(file);
                        for (eidx, edit) in edits.iter().enumerate() {
                            let closed_key = diff_view::turn_diff_edit_closed_key(*seq, fidx, eidx);
                            if self.expanded_items.contains(&closed_key) {
                                continue;
                            }
                            let cache_key = diff_view::turn_diff_edit_cache_key(*seq, fidx, eidx);
                            live_keys.insert(cache_key.clone());
                            if let Some(entry_val) =
                                self.diff_cache.ensure(&cache_key, &edit.patch, cx)
                            {
                                out.insert(cache_key, entry_val);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        self.diff_cache.retain_keys(&live_keys);
        out
    }

    /// 输入框上方可折叠任务清单 dock（最高 160px 可滚，§5.3）。
    fn render_plan_dock(
        &self,
        state: &AgentThreadState,
        tokens: ChatTokens,
        typo: ChatTypography,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        // orca `nativeChatDockedTaskList`：只要最新一版任务清单非空就一直显示（跨回合），默认收起
        let steps: &[PlanStep] = state.turns.iter().rev().find_map(|turn| {
            turn.items.iter().rev().find_map(|it| match it {
                TimelineItem::Plan { steps, .. } => Some(steps.as_slice()),
                _ => None,
            })
        })?;
        if steps.is_empty() {
            return None;
        }
        let done = mt_app_core::agent_session::completed_plan_steps(steps);
        let faint = tokens.text_subtle;
        let open = self.plan_dock_expanded;

        // orca composer 版任务清单：`rounded-md border bg-muted/30`，触发行 12/8px、xs 弱色
        let mut card = div()
            .w_full()
            .rounded(px(6.0))
            .overflow_hidden()
            .bg(tokens.task_dock_bg)
            .border_1()
            .border_color(tokens.border_card)
            .flex()
            .flex_col();
        if let Some(max_w) = typo.max_width_px {
            card = card.max_w(px(max_w));
        }

        Some(
            div()
                .flex_none()
                .w_full()
                .flex()
                .justify_center()
                .px(px(24.0))
                .pb(px(5.0))
                .child(
                    card.child(
                        div()
                            .id("agent-plan-dock-header")
                            .w_full()
                            .px(px(12.0))
                            .py(px(8.0))
                            .rounded(px(6.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(tokens.hover_bg).text_color(tokens.text_body))
                            .wave_rounded(px(6.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(typo.xs_size())
                            .text_color(faint)
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.plan_dock_expanded = !this.plan_dock_expanded;
                                cx.notify();
                            }))
                            .child(icon(ICON_LIST_CHECKS, 16.0, faint))
                            .child(
                                div()
                                    .flex_1()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .child(t("agentSession", "taskListTitle")),
                            )
                            .child(div().flex_none().child(format!("{done}/{}", steps.len())))
                            .child(icon(ICON_CHEVRON_RIGHT, 14.0, faint).rotation(if open {
                                0.25
                            } else {
                                0.0
                            })),
                    )
                    .when(open, |el| {
                        el.child(
                            div()
                                .id("agent-plan-dock-scroll")
                                .w_full()
                                .max_h(px(160.0))
                                .overflow_y_scroll()
                                .px(px(12.0))
                                .pb(px(8.0))
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .py(px(4.0))
                                .text_size(typo.xs_size())
                                .text_color(faint)
                                .children(steps.iter().map(|step| {
                                    render_task_row(
                                        step.status,
                                        step.label.clone(),
                                        false,
                                        faint,
                                        tokens,
                                    )
                                })),
                        )
                    }),
                ),
        )
    }

    fn render_turn_diff_sheet(
        &self,
        tokens: ChatTokens,
        typo: ChatTypography,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let (seq, patch) = self.turn_diff_preview.as_ref()?;
        let seq_val = *seq;
        let lines: Vec<String> = patch.lines().take(120).map(String::from).collect();
        let mut card = div()
            .w_full()
            .max_h(px(230.0))
            .rounded(px(10.0))
            .overflow_hidden()
            .border_1()
            .border_color(tokens.border_card)
            .bg(tokens.card_bg)
            .flex()
            .flex_col();
        if let Some(max_w) = typo.max_width_px {
            card = card.max_w(px(max_w));
        }
        Some(
            div()
                .flex_none()
                .w_full()
                .flex()
                .justify_center()
                .px(px(24.0))
                .pt(px(4.0))
                .pb(px(4.0))
                .child(
                    card.child(
                        div()
                            .flex_none()
                            .px(px(12.0))
                            .py(px(6.0))
                            .border_b_1()
                            .border_color(tokens.border_soft)
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_size(typo.xs_size())
                            .text_color(tokens.text_body)
                            .child(tr!("agentSession", "turnDiffTitle", seq = seq_val))
                            .child(
                                div()
                                    .id("close-turn-diff-sheet")
                                    .p(px(2.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(tokens.hover_bg))
                                    .wave_rounded(px(4.0))
                                    .child(icon(ICON_CLOSE, 12.0, tokens.text_muted))
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.turn_diff_preview = None;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("turn-diff-scroll")
                            .flex_1()
                            .overflow_y_scroll()
                            .px(px(10.0))
                            .py(px(6.0))
                            .flex()
                            .flex_col()
                            .children(lines.into_iter().map(|line| {
                                let (bg, fg) = if line.starts_with('+') && !line.starts_with("+++")
                                {
                                    (ui::diff_add_bg(), ui::diff_add_text())
                                } else if line.starts_with('-') && !line.starts_with("---") {
                                    (ui::diff_del_bg(), ui::diff_del_text())
                                } else if line.starts_with("@@") {
                                    (tokens.pill_bg, tokens.accent)
                                } else {
                                    (gpui::transparent_black(), tokens.text_body)
                                };
                                ui::mono(div())
                                    .w_full()
                                    .px(px(4.0))
                                    .bg(bg)
                                    .text_size(typo.xxs_size())
                                    .text_color(fg)
                                    .child(line)
                            })),
                    ),
                ),
        )
    }
}

impl Focusable for AgentSessionView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// 时间线区域的占位态（orca `NativeChatEmptyState` 的 `empty / loading / error`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChatPlaceholder {
    Empty,
    Loading,
    Error,
}

impl AgentSessionView {
    /// 占位态（orca `NativeChatEmptyState`）：48px 圆底图标 + 标题（UI 字号、加粗 500、强调前景）
    /// + 副标题（xs、faint、最宽 24rem）；面板矮于 12rem 时收成紧凑档（隐藏图标，间距 2 单位）。
    fn render_chat_placeholder(
        kind: ChatPlaceholder,
        title: SharedString,
        subtitle: Option<SharedString>,
        avail_h: f32,
        tokens: ChatTokens,
        typo: ChatTypography,
    ) -> gpui::Div {
        // 紧凑档按空态所在区域自己的高度判（orca 容器查询 `height < 12rem`：藏图标、缩间距）；
        // 再矮放不下副标题就只留标题，连标题都放不下时贴顶排（标题不被顶出可视区）
        let compact = empty_state_compact(avail_h);
        let tight = avail_h > 0.0 && avail_h < typo.sp(19.0).as_f32();
        let cramped = avail_h > 0.0 && avail_h < typo.sp(10.0).as_f32();
        let subtitle = subtitle.filter(|_| !tight);
        let (circle_bg, icon_color, shape) = match kind {
            ChatPlaceholder::Error => {
                (ui::with_alpha(tokens.error, 0.10), tokens.error, ICON_ALERT)
            }
            ChatPlaceholder::Empty | ChatPlaceholder::Loading => (
                tokens.accent_subtle,
                tokens.text_strong,
                ICON_MESSAGE_SQUARE,
            ),
        };
        let gap = typo.sp(if compact { 2.0 } else { 3.0 });
        // 贴顶档不留上下内边距：面板矮到时间线只剩顶栏那 24px（dock 收掉时间线下限）时，
        // 带着 8px 内边距的标题下半截会被时间线区裁掉（B4 E2E：170px 高时标题被截一半）
        let pad_y = if cramped {
            px(0.0)
        } else {
            typo.sp(if compact { 2.0 } else { 6.0 })
        };
        // 左右至少让出叠加顶栏右侧的 ⚙ 按钮（18px + 顶栏 2px 内边距），两边对称保持居中：
        // 窄面板（约 200px）里空态标题贴顶排时右端会压到按钮下面（B5 E2E 200×220）
        let pad_x = typo.sp(6.0).max(px(PANE_HEADER_BUTTON_WIDTH_PX + 4.0));
        div()
            .size_full()
            .min_h(px(0.0))
            .overflow_hidden()
            .flex()
            .flex_col()
            .when(cramped, |el| el.justify_start())
            .when(!cramped, |el| el.justify_center())
            .child(
                div()
                    .w_full()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(gap)
                    .px(pad_x)
                    .py(pad_y)
                    .when(!compact, |el| {
                        el.child(
                            div()
                                .size(typo.sp(12.0))
                                .rounded_full()
                                .bg(circle_bg)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icon(shape, typo.sp(6.0).as_f32(), icon_color)),
                        )
                    })
                    .child(
                        div()
                            .debug_selector(|| "agent-empty-title".into())
                            .text_size(typo.ui_size())
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(tokens.text_strong)
                            .text_center()
                            .child(title),
                    )
                    .when_some(subtitle, |el, subtitle| {
                        el.child(
                            div()
                                .max_w(px(384.0))
                                .text_size(typo.xs_size())
                                .text_color(tokens.text_subtle)
                                .text_center()
                                .child(subtitle),
                        )
                    }),
            )
    }

    /// 面板尺寸探针（绝对定位铺满根节点）：宽度驱动 Composer 控件行档位、时间线留白与 rail，
    /// 高度驱动时间线最小高度、空态紧凑档与 dock 分级收缩。
    fn render_size_probe(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let width_cell = Rc::clone(&self.panel_width_cell);
        let probe = Rc::clone(&self.dock_probe);
        let weak = cx.entity().downgrade();
        canvas(
            move |bounds: Bounds<Pixels>, _window: &mut Window, cx: &mut App| {
                let w = bounds.size.width.as_f32();
                let h = bounds.size.height.as_f32();
                let mut p = probe.get();
                let height_changed = (p.pane_height - h).abs() >= 1.0;
                p.pane_height = h;
                p.pane_top = bounds.top().as_f32();
                probe.set(p);
                let old_w = width_cell.get();
                let width_changed = w > 0.0
                    && ((w - old_w).abs() >= 12.0
                        || rail_fits(w) != rail_fits(old_w)
                        || (w >= WIDE_VIEWPORT_PX) != (old_w >= WIDE_VIEWPORT_PX));
                if width_changed {
                    width_cell.set(w);
                }
                if width_changed || height_changed {
                    let _ = weak.update(cx, |this, cx| {
                        if width_changed {
                            this.panel_width_px = w;
                        }
                        cx.notify();
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// dock 内容的指纹：只含内容本身（挂上 / 收起的部件、输入框行数），不含分级收缩自己改的
    /// 东西 —— 否则升一档就换指纹、从零重跑，永远停不下来。
    fn dock_fit_signature(&self, state: &AgentThreadState, cx: &App) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        state
            .pending_interactions
            .first()
            .map(|p| p.request_id().to_string())
            .hash(&mut h);
        state.pending_interactions.len().hash(&mut h);
        state.queued_prompts.len().hash(&mut h);
        // 任务清单条：最新一版清单的步数（跨回合常驻，清单为空才收起，同 `render_plan_dock`）
        state
            .turns
            .iter()
            .rev()
            .find_map(|turn| {
                turn.items.iter().rev().find_map(|it| match it {
                    TimelineItem::Plan { steps, .. } => Some(steps.len()),
                    _ => None,
                })
            })
            .hash(&mut h);
        self.queue_room.hash_fit_signature(&mut h);
        self.editing_queued.as_ref().map(|(id, _)| *id).hash(&mut h);
        self.queue_edit_input
            .read(cx)
            .value()
            .lines()
            .count()
            .hash(&mut h);
        self.plan_dock_expanded.hash(&mut h);
        self.turn_diff_preview
            .as_ref()
            .map(|(seq, _)| *seq)
            .hash(&mut h);
        self.reply_quote.is_some().hash(&mut h);
        self.attachments.len().hash(&mut h);
        self.preparing_images.len().hash(&mut h);
        self.held_send.is_some().hash(&mut h);
        self.interaction_card.collapsed.hash(&mut h);
        self.interaction_card.details_expanded.hash(&mut h);
        self.interaction_card.question_step.hash(&mut h);
        // 交互卡页脚回复框 / 手填框是自增高的多行框：行数变了卡片高度跟着变
        let card = &self.interaction_card;
        card.reason_input
            .read(cx)
            .value()
            .lines()
            .count()
            .hash(&mut h);
        card.question_input
            .read(cx)
            .value()
            .lines()
            .count()
            .hash(&mut h);
        self.composer_input
            .read(cx)
            .value()
            .lines()
            .count()
            .hash(&mut h);
        h.finish()
    }

    /// 喂一帧 dock 测量；档位变了就要一帧重排（见 [`DockFitState`]）。
    fn observe_dock_fit(
        &mut self,
        probe: DockProbe,
        applies: DockFitApplies,
        signature: u64,
        cx: &mut Context<Self>,
    ) {
        let measure = DockFitMeasure {
            pane_height_px: probe.pane_height,
            dock_allotted_px: probe.dock_bottom - probe.dock_top,
            dock_content_px: probe.content_bottom - probe.dock_top,
            pinned_clipped: mt_app_core::agent_session::chat_layout::dock_pinned_clipped(
                DockSpan {
                    top: probe.dock_top,
                    bottom: probe.dock_bottom,
                },
                probe.card_clip,
                probe.card_pinned,
            ),
        };
        if self.dock_fit.observe(measure, applies, signature) {
            cx.notify();
        }
    }

    /// 交互卡里的 dock 探针：absolute 铺满所在的那一层，prepaint 时把它的上下边记进
    /// `dock_probe`（卡体记成裁剪框，标题行 / 页脚并成一段钉住区间），给分级收缩判
    /// 「钉住部件有没有被裁掉」（[`dock_pinned_clipped`](mt_app_core::agent_session::chat_layout::dock_pinned_clipped)）。
    fn dock_card_probe(&self, part: DockCardPart) -> impl IntoElement {
        let probe = Rc::clone(&self.dock_probe);
        canvas(
            move |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut App| {
                let mut p = probe.get();
                let span = DockSpan {
                    top: bounds.top().as_f32(),
                    bottom: bounds.bottom().as_f32(),
                };
                match part {
                    DockCardPart::Clip => p.card_clip = span,
                    DockCardPart::Pinned => {
                        p.card_pinned = if p.card_pinned.bottom > p.card_pinned.top {
                            DockSpan {
                                top: p.card_pinned.top.min(span.top),
                                bottom: p.card_pinned.bottom.max(span.bottom),
                            }
                        } else {
                            span
                        };
                    }
                }
                probe.set(p);
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

impl Render for AgentSessionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.poll_pending_media(window, cx);
        if self.dirty_while_hidden || self.revision() != self.last_seen_revision {
            let _ = self.sync_rows_from_manager(cx);
        }

        let (
            has_bg,
            font_size,
            width_pref,
            enter_to_queue,
            code_font_size,
            line_height,
            contrast,
            chat_font,
        ) = {
            let store = self.store.read(cx);
            (
                store.background_art().is_some(),
                store.chat_font_size(),
                ChatContentWidth::from_config_str(store.chat_content_width()),
                store.chat_enter_to_queue(),
                store.chat_code_font_size(),
                store.chat_line_height() as f32,
                store.chat_contrast(),
                store.chat_font_family().and_then(ui::first_font_family),
            )
        };
        // 与当前活动拖拽对账，拖出窗口或 Esc 取消后自动清除遮罩
        if self.drag_over_active && !cx.has_active_drag() {
            self.drag_over_active = false;
        }
        // 读取上一帧实测的面板宽度（Composer 响应式控件行、时间线留白、rail 显隐）
        let measured_w = self.panel_width_cell.get();
        if (measured_w - self.panel_width_px).abs() >= 1.0 {
            self.panel_width_px = measured_w;
        }
        let pane_height = self.dock_probe.get().pane_height;
        let tokens = ChatTokens::resolve_with(has_bg, contrast);
        let rail_visible = rail_fits(self.panel_width_px);
        let base_typo = ChatTypography::with(font_size, code_font_size, line_height, width_pref);
        let typo = base_typo.with_inset(transcript_inset_x_px(
            base_typo.scale(),
            self.panel_width_px,
            rail_visible,
        ));
        let root_id = SharedString::from(format!("agent-session-view-{}", self.id));
        let root_eid = gpui::ElementId::Name(root_id.clone());
        // 空态紧凑档按时间线区自己的高度判（orca 容器查询 `height < 12rem` 量的是空态容器，
        // 不是整个面板；B0 E2E：面板恰 192px 时空态图标被顶出、副标题被输入框盖住）
        let timeline_h = {
            let p = self.dock_probe.get();
            if p.dock_top > p.pane_top {
                p.dock_top - p.pane_top
            } else {
                pane_height
            }
        };

        let Some(state) = self.snapshot(cx) else {
            // 会话记录读不出来（快照已不存在）：错误占位（orca `kind="error"`）
            return div()
                .id(root_id)
                .relative()
                .track_focus(&self.focus_handle)
                .size_full()
                .bg(tokens.canvas_bg)
                .when_some(chat_font, |el, family| el.font_family(family))
                .child(self.render_size_probe(cx))
                .child(Self::render_chat_placeholder(
                    ChatPlaceholder::Error,
                    t("agentSession", "loadErrorTitle").into(),
                    Some(t("agentSession", "loadErrorSubtitle").into()),
                    timeline_h,
                    tokens,
                    typo,
                ))
                .into_any_element();
        };

        // 上下文用量失效（压缩 / 清空 / 切模型）时同步归零浮卡与悬停态，避免下次有数据时误弹出
        if state.usage.context_usage_summary().is_none() {
            self.context_popover_open = false;
            self.context_ring_hovered = false;
            self.context_popover_hovered = false;
            self.context_hover_task = None;
        }

        // 占位文案（orca `nativeChatComposerPlaceholder`）：运行中不变；停止中发出的消息排进
        // 队列，写「停止后排队」（排队消息的原地编辑框自带「Edit message」）。Goal 模式等
        // 另有说法的先说（`placeholder_override`），其次是 agent 猜的下一句（R1#42）
        let desired_placeholder: String = match self
            .placeholder_override(&state)
            .or_else(|| self.visible_prompt_suggestion(&state, cx))
        {
            Some(text) => text,
            None => match composer_placeholder(state.status) {
                ComposerPlaceholder::QueueAfterStop => {
                    t("agentSession", "composerPlaceholderQueueAfterStop")
                }
                ComposerPlaceholder::Default => t("agentSession", "composerPlaceholder"),
            }
            .to_string(),
        };
        if self.last_placeholder_text != desired_placeholder {
            self.last_placeholder_text = desired_placeholder.clone();
            self.composer_input.update(cx, |inp, cx| {
                inp.set_placeholder(desired_placeholder, window, cx);
            });
        }

        // R5#21：离开底部后滚到接近顶部时自动预取更早一页历史
        self.maybe_prefetch_older_turns(&state, cx);
        // R5#3：rail 覆盖整个会话，有更早历史时读一次大纲
        if rail_visible {
            self.ensure_rail_outline(state.has_older_turns, cx);
        }

        // ── 交互卡顶替输入框（orca：提问 / 审批卡出现时输入框整个让位，草稿留在输入框实体里）──
        let card_shown = !state.pending_interactions.is_empty();
        let composer_focused = self
            .composer_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let mid_draft = composer_focused && !self.composer_input.read(cx).value().trim().is_empty();
        let find_focused =
            self.find_bar_open && self.find_input.read(cx).focus_handle(cx).is_focused(window);
        let take_focus = !find_focused
            && self.editing_queued.is_none()
            && (self.contains_focus(window, cx) || window.focused(cx).is_none());
        self.interaction_card.sync_for_pending(
            state.pending_interactions.first(),
            state.driver,
            take_focus,
            mid_draft,
            window,
            cx,
        );
        if self.card_was_shown && !card_shown {
            // 卡片离开、输入框回来：焦点原本在卡片（或面板）里就交还输入框
            let card_had_focus = self.interaction_card.has_focus(window, cx)
                || self.focus_handle.is_focused(window)
                || window.focused(cx).is_none();
            if card_had_focus {
                self.focus_composer(window, cx);
            }
        }
        self.card_was_shown = card_shown;

        // ── dock 分级收缩（本帧按上一帧量出的档位排版）──
        let fit_level = self.dock_fit.level();
        // 排队卡：行数上限、折不折（用户手动展开 / 正在编辑 / 焦点在列表里时不折）
        let queue_can_fold = self.sync_queue_room(&state, fit_level, typo, window, cx);
        let fit_applies = DockFitApplies {
            queue: queue_can_fold,
            composer_cap: false,
            card: card_shown && !self.interaction_card.collapsed,
        };
        let fit_signature = self.dock_fit_signature(&state, cx);

        let rows = Rc::clone(&self.cached_rows);
        let is_empty = rows.is_empty();
        let cwd = state.cwd.clone();
        let expanded = self.expanded_items.clone();
        let copied_msg_id = self.copied_msg_id.clone();
        let code_feedback = self.code_feedback.clone();
        let diff_cache = self.prepare_diff_states(cx);
        let text_style = session_markdown_style(tokens, typo, false, cx);
        let message_styles = message_rows::MessageStyles::new(tokens, typo);
        let landing_key = self.landing_row_key.clone();
        let fork_pending = self.fork_pending;
        let link_ctx = Arc::new(message_rows::MessageLinkCtx {
            cwd: state.cwd.clone(),
            project_id: state.project_id.clone(),
            title: state.title.clone(),
        });
        let chat_busy = matches!(
            state.status,
            AgentRunStatus::Working | AgentRunStatus::Connecting | AgentRunStatus::Stopping
        );
        // 历史窗口里的行按「忙」画：不给「回到此处」（只对实时状态里的回合有效，R5#30）
        let rows_busy = chat_busy || self.history_window_shown();
        self.markdown_cache.begin_frame();
        let inner_w = (self.panel_width_px - typo.inset_x_px * 2.0 - 10.0).max(200.0);
        let markdown_content_width_px = typo.max_width_px.map_or(inner_w, |cap| inner_w.min(cap));
        // 查找：非 Markdown 行整行标出（行下标 → 是不是当前项）；Markdown 正文复用视图级缓存
        let find_row_marks = if self.find_bar_open {
            self.find.row_marks()
        } else {
            HashMap::new()
        };
        let nav_rail = self.render_message_rail(
            rail_visible && !is_empty,
            &root_eid,
            tokens,
            typo,
            window,
            cx,
        );

        // R4#42：子代理 sheet（滑入进度每帧都取：关上后再打开才有动画）
        let sheet_shown = gpui_base::motion::transition(
            (root_eid.clone(), "subagent-sheet"),
            if self.subagent_sheet.is_open() {
                1.0_f32
            } else {
                0.0
            },
            subagent_sheet::sheet_transition(),
            window,
            cx,
        );
        self.prune_stopping(&state);
        let now_ms = chrono::Utc::now().timestamp_millis();
        let read_only = self.read_only();
        let subagent_sheet_el = if self.subagent_sheet.is_open() {
            let env = timeline::RowEnv {
                markdown_cache: None,
                markdown_content_width_px,
                cwd: &cwd,
                tokens,
                typo,
                expanded: &expanded,
                copied_msg_id: copied_msg_id.as_deref(),
                code_feedback: &code_feedback,
                diff_cache: &diff_cache,
                text_style: &text_style,
                md: &message_styles,
                landing_key: None,
                chat_busy,
                fork_pending,
                read_only,
                link_ctx: &link_ctx,
            };
            // 历史窗口里的子代理行也能开 sheet：查找范围带上窗口里的回合
            let sheet_state = self.sheet_lookup_state(&state);
            self.render_subagent_sheet(
                sheet_state.as_ref().unwrap_or(&state),
                &env,
                sheet_shown,
                pane_height,
                now_ms,
                cx,
            )
        } else {
            None
        };
        // R4#43：后台任务名册（输入框上方）。只读页签里停不了它们，子代理那几行时间线上就有
        let roster_dock = (!read_only)
            .then(|| self.render_background_roster(&state, now_ms, tokens, typo, cx))
            .flatten();

        let timeline_content = if is_empty {
            let loading = self.connecting_spinner_visible
                && state.status == AgentRunStatus::Connecting
                && state.cli_session_id.is_some();
            let resuming =
                state.status == AgentRunStatus::Connecting && state.cli_session_id.is_some();
            if loading {
                Self::render_chat_placeholder(
                    ChatPlaceholder::Loading,
                    t("agentSession", "loadingTitle").into(),
                    Some(t("agentSession", "loadingSubtitle").into()),
                    timeline_h,
                    tokens,
                    typo,
                )
                .into_any_element()
            } else if resuming {
                // 续接中的会话前 250ms 什么都不画，免得空态一闪而过
                div().size_full().into_any_element()
            } else {
                let agent = state.driver.label();
                let (title, subtitle) = match self.subagent_empty_words() {
                    Some((title, subtitle)) => (title.into(), subtitle.into()),
                    None => (
                        tr!("agentSession", "emptyTitle", agent = agent).into(),
                        tr!("agentSession", "emptySubtitle", agent = agent).into(),
                    ),
                };
                Self::render_chat_placeholder(
                    ChatPlaceholder::Empty,
                    title,
                    Some(subtitle),
                    timeline_h,
                    tokens,
                    typo,
                )
                .into_any_element()
            }
        } else {
            let view_entity = cx.entity();
            let allow_rearm_follow = !self.markdown_cache.has_pending(cx);
            let (list_state, jump_shown, scroll_pending) =
                self.scroller_state.update(cx, |sc, _| {
                    let pending = sc.sync_on_render(allow_rearm_follow);
                    (sc.list_state().clone(), sc.shows_jump_button(), pending)
                });
            // R5#30：历史窗口开着时「回到最新」常显，点了回到实时
            let jump_shown = jump_shown || self.history_window_shown();
            if scroll_pending {
                // 键盘翻页分帧走（见 `scroller::MAX_SCROLL_STEP_PX`）
                window.request_animation_frame();
            }
            let item_count = list_state.item_count();
            let top_pad = typo.sp(TRANSCRIPT_TOP_UNITS);
            let bottom_pad = typo.sp(TRANSCRIPT_BOTTOM_UNITS);
            let markdown_cache = self.markdown_cache.clone();
            // 首尾行的上下留白骑在行上（列表自带 padding 会让滚动范围短一截，同 `MessageScroller`）
            let list = gpui::list(list_state.clone(), move |ix, _window, cx| {
                let Some(row) = rows.get(ix) else {
                    return div().into_any_element();
                };
                let search_match = find_row_marks.get(&ix).copied();
                let env = timeline::RowEnv {
                    markdown_cache: Some(&markdown_cache),
                    markdown_content_width_px,
                    cwd: &cwd,
                    tokens,
                    typo,
                    expanded: &expanded,
                    copied_msg_id: copied_msg_id.as_deref(),
                    code_feedback: &code_feedback,
                    diff_cache: &diff_cache,
                    text_style: &text_style,
                    md: &message_styles,
                    landing_key: landing_key.as_deref(),
                    chat_busy: rows_busy,
                    fork_pending,
                    read_only,
                    link_ctx: &link_ctx,
                };
                div()
                    .w_full()
                    .when(ix == 0, |el| el.pt(top_pad))
                    .when(ix + 1 == item_count, |el| el.pb(bottom_pad))
                    .child(render_row(
                        row,
                        ix,
                        search_match,
                        &env,
                        view_entity.clone(),
                        cx,
                    ))
                    .into_any_element()
            })
            .size_full()
            .min_h(px(0.0));
            let scroller_entity = self.scroller_state.clone();
            let scroller_weak = self.scroller_state.downgrade();
            let scroller_weak_sb = self.scroller_state.downgrade();
            let scrollbar_handle = self.scroller_state.read(cx).scrollbar_handle();
            let safe_list = scroller::safe_list_wheel(scroller_entity, list, cx);
            let viewport = div()
                .id((root_eid.clone(), "viewport"))
                .relative()
                .size_full()
                .min_h(px(0.0))
                .min_w(px(0.0))
                .child(
                    // 滚轮交由内层 `safe_list_wheel` 按安全步长走 `ChatScrollerState::wheel_scroll`，
                    // 避免 `ScrollBounce` 在非回弹平台劫持滚轮走 `set_offset_from_scrollbar` 误触吸底；
                    // macOS 触控板边界残余仍由 `ScrollBounce` 做弹性回弹。
                    gpui_base::ScrollBounce::new(
                        (root_eid.clone(), "bounce"),
                        &scrollbar_handle,
                        safe_list,
                    )
                    .scroll_wheel(false)
                    .on_scroll(move |_, cx| {
                        let _ = scroller_weak.update(cx, |sc, cx| sc.note_external_scroll(cx));
                    }),
                )
                .child(scrollbar::ChatScrollbar::new(
                    (root_eid.clone(), "scrollbar"),
                    scrollbar_handle,
                    tokens,
                    scroller_weak_sb,
                    nav_rail.is_some(),
                ));

            // 「回到最新」：32px 玻璃圆钮，距底 3 单位，显隐 150ms 淡入 + 4px 位移；按下不抢焦点
            let jump_visibility = gpui_base::motion::transition(
                (root_eid.clone(), "jump-to-latest"),
                if jump_shown { 1.0_f32 } else { 0.0 },
                gpui_base::motion::Transition::new(Duration::from_millis(
                    JUMP_BUTTON_TRANSITION_MS,
                )),
                window,
                cx,
            );
            let jump_button = (jump_visibility > 0.0).then(|| {
                let (jump_bg, jump_hover, jump_border) = if tokens.is_dark {
                    (
                        ui::with_alpha(tokens.muted_bg, 0.95),
                        tokens.hover_bg,
                        ui::with_alpha(gpui::white(), 0.18),
                    )
                } else {
                    (
                        ui::with_alpha(tokens.popover_bg, 0.8),
                        ui::with_alpha(tokens.popover_bg, 0.95),
                        tokens.composer_border,
                    )
                };
                let size = typo.scaled(JUMP_BUTTON_SIZE_PX);
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(
                        typo.sp(JUMP_BUTTON_BOTTOM_UNITS)
                            - px(JUMP_BUTTON_HIDDEN_SHIFT_PX * (1.0 - jump_visibility)),
                    )
                    .flex()
                    .justify_center()
                    .opacity(jump_visibility)
                    // 按下不让根节点 / 时间线抢焦点（orca `keepFocus`）：挂在外层，按钮自己的
                    // 点击先登记，再轮到这里
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .child(
                        div()
                            .id("agent-jump-to-latest")
                            .size(size)
                            .rounded_full()
                            .border_1()
                            .border_color(jump_border)
                            .bg(jump_bg)
                            .shadow_sm()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(jump_hover))
                            .wave_full()
                            .tip(t("agentSession", "jumpToLatest"))
                            .child(icon(
                                ICON_ARROW_DOWN,
                                typo.sp(4.0).as_f32(),
                                tokens.text_strong,
                            ))
                            .when(jump_shown, |el| {
                                el.on_click(cx.listener(|this, _, _, cx| {
                                    this.jump_to_latest(cx);
                                }))
                            }),
                    )
            });

            div()
                .relative()
                .size_full()
                .min_h(px(0.0))
                .overflow_hidden()
                .child(viewport)
                .children(nav_rail)
                .children(jump_button)
                .into_any_element()
        };

        // 时间线：自带焦点（阅读滚动键），空白处右键出面板菜单；最小高度 clamp(20, 40%, 65) 单位，
        // dock 收缩到「放弃时间线最小高度」档后让出
        let timeline_floor = if fit_level.drops_transcript_floor() {
            px(0.0)
        } else {
            px(timeline_floor_px(pane_height, typo.scale()))
        };
        let timeline_area = div()
            .id((root_eid.clone(), "timeline"))
            .debug_selector(|| "agent-timeline-area".into())
            .relative()
            .flex_1()
            .min_h(timeline_floor)
            .w_full()
            .track_focus(&self.timeline_focus)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.show_pane_context_menu(ev.position, window, cx);
                }),
            )
            .child(timeline_content);

        let plan_dock = self.render_plan_dock(&state, tokens, typo, cx);
        // 交互卡的探针本帧重新量（这一帧没卡片就保持为空、不参与判定）
        {
            let mut p = self.dock_probe.get();
            p.card_clip = DockSpan::default();
            p.card_pinned = DockSpan::default();
            self.dock_probe.set(p);
        }
        let pending_el = interaction::render_pending_interaction(
            self,
            &state.pending_interactions,
            &self.question_drafts,
            // 终档 dock 整体滚动，各部件按自然高排（orca `dock-scrolls > * { shrink-0 }`）
            fit_level.card_scrolls() && !fit_level.dock_scrolls(),
            tokens,
            typo,
            cx,
        );
        let diff_sheet = self.render_turn_diff_sheet(tokens, typo, cx);
        // 输入框失焦时 Ctrl 改形还原（松键事件会派发到别处，这里补一刀）
        if (self.steer_chord_held || self.steer_chord_task.is_some()) && !composer_focused {
            self.steer_chord_held = false;
            self.steer_chord_task = None;
        }
        let composer_el = match self.render_subagent_footer(&state, tokens, typo, cx) {
            Some(footer) => footer.into_any_element(),
            None => {
                // 输入框底部工作目录芯片的分支 / 检出类型：目录变了才后台再探
                self.sync_workspace_probe(&state.cwd, cx);
                composer::render_composer(
                    self,
                    &state,
                    enter_to_queue,
                    !card_shown,
                    tokens,
                    typo,
                    window,
                    cx,
                )
            }
        };
        let pasted_preview_overlay = self.render_pasted_preview_overlay(tokens, typo, cx);
        let drop_overlay = self.render_drop_overlay(tokens, typo);
        let find_bar = self.render_find_bar(tokens, typo, self.panel_width_px, cx);
        // SSH 交互浮层（本会话有过 AI 经 mt-ssh-cli 的调用才有，由 store 按会话保管）：淡底取
        // 聊天画布色，悬浮框的尺寸按本视图的框算（探针报上去）
        let ssh_activity = self.store.read(cx).agent_ssh_activity(&self.id).cloned();
        if let Some(ssh) = &ssh_activity {
            ssh.update(cx, |ssh, _| ssh.set_idle_base(tokens.canvas_solid));
        }
        let ssh_probe = ssh_activity.clone().map(ssh_activity_bounds_probe);
        let top_right = find::top_right_column(find_bar, ssh_activity, typo);
        let rewind_here_overlay = self.render_rewind_here_overlay(tokens, typo, chat_busy, cx);
        let header = self.render_header(self.contains_focus(window, cx), tokens, cx);

        // dock 探针：dock 实际分到的框 + 内容排到哪（末尾 0 高探针的顶边）
        let dock_box_probe = {
            let probe = Rc::clone(&self.dock_probe);
            canvas(
                move |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut App| {
                    let mut p = probe.get();
                    p.dock_top = bounds.top().as_f32();
                    p.dock_bottom = bounds.bottom().as_f32();
                    probe.set(p);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        };
        let dock_end_probe = {
            let probe = Rc::clone(&self.dock_probe);
            canvas(
                move |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut App| {
                    let mut p = probe.get();
                    p.content_bottom = bounds.top().as_f32();
                    probe.set(p);
                },
                |_, _, _, _| {},
            )
            .flex_none()
            .w_full()
            .h(px(0.0))
        };
        // 同帧最后一个探针：探针都写完了，喂给分级收缩状态机
        let fit_observer = {
            let probe = Rc::clone(&self.dock_probe);
            let weak = cx.entity().downgrade();
            let used_timeline_h = timeline_h;
            let shows_placeholder = is_empty;
            canvas(
                move |_: Bounds<Pixels>, _window: &mut Window, cx: &mut App| {
                    let p = probe.get();
                    let _ = weak.update(cx, |this, cx| {
                        this.observe_dock_fit(p, fit_applies, fit_signature, cx);
                        // 空态按时间线区高度分档：这一帧量到的高度变了，下一帧按新高度排
                        // （时间线区高度不随空态内容变，不会来回抖）
                        let timeline_h = if p.dock_top > p.pane_top {
                            p.dock_top - p.pane_top
                        } else {
                            p.pane_height
                        };
                        if shows_placeholder && (timeline_h - used_timeline_h).abs() >= 1.0 {
                            cx.notify();
                        }
                    });
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size(px(0.0))
        };

        // 底部 dock（任务清单 / diff / 交互卡 / 引用 / 排队 + 输入框）：放不下时分级收缩，
        // 终档整体滚动（orca `NativeChatDock`）
        let dock_scrolls = fit_level.dock_scrolls();
        let bottom_dock = div()
            .id((root_eid.clone(), "dock"))
            .relative()
            .flex_shrink(1.0)
            .min_h(px(0.0))
            .w_full()
            .flex()
            .flex_col()
            .when(fit_level.drops_transcript_floor(), |el| {
                el.pt(px(PANE_HEADER_HEIGHT_PX))
            })
            .when(dock_scrolls, |el| el.overflow_y_scroll())
            .child(dock_box_probe)
            .children(plan_dock.map(|el| el.when(dock_scrolls, |el| el.flex_none())))
            .children(diff_sheet.map(|el| el.when(dock_scrolls, |el| el.flex_none())))
            .children(roster_dock.map(|el| el.when(dock_scrolls, |el| el.flex_none())))
            .children(pending_el)
            // 异步提问卡（R4#22）与目标横幅（R5#7）：交互卡顶替输入框时一起让位
            .children(
                (!card_shown)
                    .then(|| self.render_async_question_card(&state, tokens, typo, cx))
                    .flatten(),
            )
            .children(
                (!card_shown)
                    .then(|| self.render_goal_banner(&state, tokens, typo, cx))
                    .flatten(),
            )
            .child(composer_el)
            .child(dock_end_probe);

        div()
            .id(root_id)
            .relative()
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(tokens.canvas_bg)
            .when_some(chat_font, |el, family| el.font_family(family))
            .flex()
            .flex_col()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.note_reader_pressed(window, cx);
                    if this.close_all_popovers() {
                        cx.notify();
                    }
                    cx.emit(AgentViewEvent::Focused);
                }),
            )
            .on_drag_move(cx.listener(
                |this, event: &gpui::DragMoveEvent<gpui::ExternalPaths>, _window, cx| {
                    let inside =
                        !this.read_only() && event.bounds.contains(&event.event.position);
                    if this.drag_over_active != inside {
                        this.drag_over_active = inside;
                        cx.notify();
                    }
                },
            ))
            .on_drag_move(cx.listener(
                |this, event: &gpui::DragMoveEvent<crate::dnd::DragFilePath>, _window, cx| {
                    let inside =
                        !this.read_only() && event.bounds.contains(&event.event.position);
                    if this.drag_over_active != inside {
                        this.drag_over_active = inside;
                        cx.notify();
                    }
                },
            ))
            .on_drop(cx.listener(|this, item: &gpui::ExternalPaths, window, cx| {
                this.drag_over_active = false;
                if !item.paths().is_empty() {
                    this.attach_external_paths(item.paths(), window, cx);
                    this.focus_composer(window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_root_key_down(event, window, cx);
            }))
            // 会话内查找跟着全局「终端内查找」键位走（Ctrl/Cmd+F 及用户改过的键）：聊天里先接住，
            // 不落到工作区的终端查找（那里对聊天面板什么也不做，按键就被白白吞掉）
            .on_action(cx.listener(|this, _: &crate::TerminalSearch, window, cx| {
                this.open_chat_find_bar(window, cx);
            }))
            .on_action(cx.listener(|this, _: &AgentComposerSend, window, cx| {
                this.handle_composer_enter_action(false, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &AgentComposerAltSend, window, cx| {
                this.handle_composer_enter_action(true, false, window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &AgentComposerSteerQueuedHead, window, cx| {
                    this.handle_composer_enter_action(true, true, window, cx);
                }),
            )
            .child(self.render_size_probe(cx))
            .children(ssh_probe)
            .child(timeline_area)
            .child(bottom_dock)
            .child(header)
            .children(top_right)
            .children(subagent_sheet_el)
            .children(pasted_preview_overlay)
            // 图片查看器整窗浮层（deferred，不受祖先裁剪）
            .children(self.media_lightbox.clone())
            .children(rewind_here_overlay)
            .children(drop_overlay)
            .child(fit_observer)
            .into_any_element()
    }
}

/// 把聊天面板的窗口坐标报给 SSH 交互浮层（悬浮框的宽 / 最大高按它算，同终端 pane 的
/// `pane::ssh_activity_probe`）。坐标变了且框开着时下一帧重画浮层。
fn ssh_activity_bounds_probe(
    view: Entity<crate::ssh_activity::SshActivityView>,
) -> impl IntoElement {
    canvas(
        move |bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App| {
            if view.update(cx, |view, _| view.note_pane_bounds(bounds)) {
                let target = view.clone();
                window.on_next_frame(move |_, cx| target.update(cx, |_, cx| cx.notify()));
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// 提取无 ctrl/alt/platform 修饰的单个可打印字符，供交互卡“直接打字进理由框”使用。
fn printable_typing_char(ks: &gpui::Keystroke) -> Option<String> {
    if ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform || ks.modifiers.function {
        return None;
    }
    if let Some(ch) = ks.key_char.as_deref()
        && !ch.is_empty()
        && ch.chars().all(|c| !c.is_control())
    {
        return Some(ch.to_string());
    }
    if ks.key.chars().count() == 1 && ks.key.chars().all(|c| !c.is_control()) {
        return Some(ks.key.clone());
    }
    None
}

/// 这次按键是不是聊天字号快捷键：按 `zoomIn / zoomOut / zoomReset` 此刻生效的键位认
/// （与终端缩放共用改键；焦点在聊天面板里时它们只改聊天字号，orca `use-native-chat-font-size`）。
fn chat_font_size_shortcut(ks: &gpui::Keystroke) -> Option<ChatFontSizeAction> {
    [
        ("zoomIn", ChatFontSizeAction::Increase),
        ("zoomOut", ChatFontSizeAction::Decrease),
        ("zoomReset", ChatFontSizeAction::Reset),
    ]
    .into_iter()
    .find(|(id, _)| crate::hotkeys::keystroke_matches(id, ks))
    .map(|(_, action)| action)
}

/// 菜单项领位图标（14px、弱化前景，shadcn 菜单里 svg 的 `text-muted-foreground`）。
pub(super) fn menu_icon(shape: &'static [mt_ui::icons::Shape]) -> gpui::AnyElement {
    icon(shape, 14.0, ui::text_muted()).into_any_element()
}

/// 聊天右键菜单的版式：最小宽 224px（orca `min-w-56`）。
pub(super) fn pane_menu_options() -> crate::menu::MenuOptions {
    crate::menu::MenuOptions {
        min_width: Some(px(224.0)),
        ..Default::default()
    }
}

/// ⚙ 聊天设置菜单的条目（每次 keep-open 项执行完由菜单重建，数值与禁用态随之刷新）。
fn chat_settings_menu_entries(
    store: &Entity<AppStore>,
    cx: &mut App,
) -> Vec<crate::menu::MenuEntry> {
    use crate::menu::{MenuEntry, MenuItem};
    let (size, width) = {
        let s = store.read(cx);
        (s.chat_font_size(), s.chat_content_width())
    };
    let mut entries = vec![MenuEntry::HeaderValue(
        t("agentSession", "textSizeLabel").into(),
        tr!("agentSession", "fontSizePx", size = size).into(),
    )];
    for (action, label_key, shape, hotkey_id) in [
        (
            ChatFontSizeAction::Increase,
            "increaseFontSize",
            ICON_PLUS,
            "zoomIn",
        ),
        (
            ChatFontSizeAction::Decrease,
            "decreaseFontSize",
            ICON_MINUS,
            "zoomOut",
        ),
        (
            ChatFontSizeAction::Reset,
            "fontSizeReset",
            ICON_RESET,
            "zoomReset",
        ),
    ] {
        let store = store.clone();
        entries.push(
            MenuItem::new(t("agentSession", label_key))
                .icon(move |_, _| menu_icon(shape))
                .shortcut(crate::hotkeys::hotkey_label(hotkey_id))
                .disabled(!chat_font_size_action_enabled(size, action))
                .keep_open()
                .on_click(move |_window, cx| apply_chat_font_size_action(&store, action, cx))
                .into(),
        );
    }
    entries.push(MenuEntry::Separator);
    entries.push(MenuEntry::Header(t("agentSession", "widthLabel").into()));
    for (value, label_key) in [
        ("comfortable", "widthComfortable"),
        ("wide", "widthWide"),
        ("full", "widthFull"),
    ] {
        let store = store.clone();
        let mut item = MenuItem::new(t("agentSession", label_key)).on_click(move |_window, cx| {
            store.update(cx, |s, cx| s.set_chat_content_width(value, cx));
        });
        if width == value {
            item = item.icon(|_, _| menu_icon(ICON_CHECK));
        }
        entries.push(item.into());
    }
    entries
}

/// 按动作改聊天字号（到边界时不动）。
fn apply_chat_font_size_action(store: &Entity<AppStore>, action: ChatFontSizeAction, cx: &mut App) {
    store.update(cx, |s, cx| {
        let current = s.chat_font_size();
        if !chat_font_size_action_enabled(current, action) {
            return;
        }
        s.set_chat_font_size(chat_font_size_for_action(current, action), cx);
    });
}

/// 技能来源徽标，按 orca 四类（Project / Personal / Built-in / Plugin）；归不了类的不显示。
fn skill_source_badge(kind: SkillSourceKind) -> Option<&'static str> {
    match kind {
        SkillSourceKind::App => Some(t("agentSession", "skillSourcePlugin")),
        SkillSourceKind::Repo | SkillSourceKind::Project => {
            Some(t("agentSession", "skillSourceProject"))
        }
        SkillSourceKind::Personal => Some(t("agentSession", "skillSourcePersonal")),
        SkillSourceKind::System => Some(t("agentSession", "skillSourceBuiltIn")),
        SkillSourceKind::Other => None,
    }
}

/// 宿主斜杠命令在 `/` 菜单里的说明。
fn host_command_description(command: BuiltinSlashCommand) -> &'static str {
    match command {
        BuiltinSlashCommand::Model => t("agentSession", "slashModelDesc"),
        BuiltinSlashCommand::Effort => t("agentSession", "slashEffortDesc"),
        BuiltinSlashCommand::Plan => t("agentSession", "slashPlanDesc"),
        BuiltinSlashCommand::Default => t("agentSession", "slashDefaultDesc"),
        BuiltinSlashCommand::Fork => t("agentSession", "slashForkDesc"),
        BuiltinSlashCommand::Goal => t("agentSession", "slashGoalDesc"),
        BuiltinSlashCommand::Side | BuiltinSlashCommand::Btw => t("agentSession", "slashSideDesc"),
    }
}

/// 补全项在列表容器里的子元素下标（`/` 菜单命令、技能都有时带两行分组标题）。
pub(super) fn completion_child_index(popup: &CompletionPopup, item_idx: usize) -> usize {
    if !completion_shows_group_headers(popup) {
        return item_idx;
    }
    let first_skill = popup
        .items
        .iter()
        .position(|it| it.group == Some(CompletionGroup::Skills))
        .unwrap_or(popup.items.len());
    item_idx + 1 + usize::from(item_idx >= first_skill)
}

/// 只有 `/` 菜单里命令与技能同时在场才画分组标题（orca：`$` 与普通会话的 `@` 不画）。
/// 技能的状态行（加载中 / 失败，R1#24）也算技能在场：它画在 Skills 标题下。
pub(super) fn completion_shows_group_headers(popup: &CompletionPopup) -> bool {
    popup.kind == CompletionKind::Command
        && (popup.skill_menu.status_row.is_some()
            || popup
                .items
                .iter()
                .any(|it| it.group == Some(CompletionGroup::Skills)))
        && popup
            .items
            .iter()
            .any(|it| it.group == Some(CompletionGroup::Commands))
}

/// `InputContent` 里的行内 token（pill）转成可持久化 / 可拼接的 `DraftInlineToken` 列表。
fn draft_tokens_of(content: &InputContent) -> Vec<DraftInlineToken> {
    content
        .tokens()
        .iter()
        .map(|span| {
            let r = span.range();
            DraftInlineToken {
                start: r.start,
                end: r.end,
                id: span.token().id().to_string(),
                text: span.token().text().to_string(),
                label: span.token().label().to_string(),
            }
        })
        .collect()
}

/// 把持久化的 `ComposerDraft` 文本与行内 token 列表还原为 `InputContent`。
fn build_input_content_from_draft(text: &str, tokens: &[DraftInlineToken]) -> InputContent {
    let mut content = InputContent::new(text.to_string());
    for tok in tokens {
        if tok.start < tok.end && tok.end <= text.len() {
            let inline =
                InlineToken::new(tok.id.clone(), tok.text.clone()).with_label(tok.label.clone());
            if let Ok(next) = content.clone().with_token(tok.start..tok.end, inline) {
                content = next;
            }
        }
    }
    content
}

/// Agent 会话粘贴文件的保留目录 `{数据目录}/agent-session-pastes`（dev 实例随 `MT_APP_DATA_DIR`
/// 隔离）。对齐 orca `nativeChatPasteFolder()`（`userData/native-chat-pastes`）：不过期、不自动
/// 清理 —— 已发出的消息与存下的草稿可能还引用着里面的文件。旧版落在系统临时目录的不迁移。
/// 单测落到系统临时目录下的独立子目录，不碰真数据目录。
fn agent_paste_dir() -> PathBuf {
    #[cfg(not(test))]
    {
        crate::app_data_dir().join(AGENT_PASTE_FOLDER)
    }
    #[cfg(test)]
    {
        std::env::temp_dir().join(format!("mini-term-test-{AGENT_PASTE_FOLDER}"))
    }
}

/// 在保留目录里分配一个不会撞名的新文件路径 `<前缀><毫秒>-<pid>-<序号>.<ext>`（目录不在就建）。
fn new_agent_paste_path(prefix: &str, ext: &str) -> std::io::Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(1);

    let dir = agent_paste_dir();
    std::fs::create_dir_all(&dir)?;
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    Ok(dir.join(format!("{prefix}{ts}-{}-{seq}.{ext}", std::process::id())))
}

/// 本机图片文件转码出来的副本（如 `.bmp` → PNG）的文件名前缀。与粘贴图（`mt-paste-`）分开：
/// 原文件还在用户磁盘上，副本丢了能「重新附加」，粘贴图丢了只能移除。
const AGENT_CONVERTED_IMAGE_PREFIX: &str = "mt-image-";

/// 把剪贴板模块落在系统临时目录（24h 清理）的截图挪进保留目录，改名成粘贴文件
/// （`mt-paste-*`）。跨盘 `rename` 不了就复制后删掉临时那份；都不成就原地用，总比丢了好。
fn keep_pasted_file(path: &Path) -> PathBuf {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("png")
        .to_ascii_lowercase();
    let Ok(dest) = new_agent_paste_path(AGENT_PASTE_FILE_PREFIX, &ext) else {
        return path.to_path_buf();
    };
    if std::fs::rename(path, &dest).is_ok() {
        return dest;
    }
    if std::fs::copy(path, &dest).is_ok() {
        let _ = std::fs::remove_file(path);
        return dest;
    }
    path.to_path_buf()
}

/// 将 ≥32 KiB 的长粘贴文本落盘到保留目录，供行内 `PastedText` pill 预览与发送时展开。
fn save_large_paste_text(text: &str) -> std::io::Result<PathBuf> {
    let path = new_agent_paste_path(AGENT_PASTE_FILE_PREFIX, "txt")?;
    std::fs::write(&path, text)?;
    Ok(path)
}

/// 轻量后台遍历项目相对路径（供 `@文件` 补全使用，跳过 `.git`/`node_modules`/`target`）。
fn scan_project_files(root: &Path, limit: usize) -> Result<Vec<String>, String> {
    if !root.exists() {
        return Err(format!("directory does not exist: {}", root.display()));
    }
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if out.len() >= limit {
            break;
        }
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(err) if dir == root => return Err(err.to_string()),
            Err(_) => continue,
        };
        for entry in rd.flatten() {
            if out.len() >= limit {
                break;
            }
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if matches!(
                name_str.as_ref(),
                ".git" | "node_modules" | "target" | "dist" | "build" | ".next" | ".turbo"
            ) {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(rel) = path.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    out.sort();
    Ok(out)
}

/// 探测剪贴板里是否有光栅图片（不含 SVG）：生产态同时查 gpui 快照与 Win32 位图格式，
/// 测试态只看 gpui 模拟剪贴板快照，避免受测试机真实系统剪贴板污染。
#[cfg(not(test))]
fn composer_clipboard_has_image(item: Option<&gpui::ClipboardItem>) -> bool {
    let has_gpui_raster = item.is_some_and(|it| {
        it.entries()
            .iter()
            .any(|e| matches!(e, gpui::ClipboardEntry::Image(img) if img.format != gpui::ImageFormat::Svg))
    });
    if has_gpui_raster {
        return true;
    }
    #[cfg(windows)]
    {
        clipboard::win::clipboard_has_bitmap()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(test)]
fn composer_clipboard_has_image(item: Option<&gpui::ClipboardItem>) -> bool {
    item.is_some_and(|it| {
        it.entries()
            .iter()
            .any(|e| matches!(e, gpui::ClipboardEntry::Image(img) if img.format != gpui::ImageFormat::Svg))
    })
}

/// 读取剪贴板图片。生产态优先读 gpui 已编码的非 SVG 原图（保留透明度与 GIF 动图帧），
/// 再退 Windows Win32 `CF_DIBV5` / `CF_DIB` / `CF_BITMAP`；测试态只读 GPUI 模拟剪贴板快照。
#[cfg(not(test))]
fn read_composer_clipboard_image(item: Option<&gpui::ClipboardItem>) -> ClipboardImage {
    clipboard::read_clipboard_image_prefer_encoded(item)
}

#[cfg(test)]
fn read_composer_clipboard_image(item: Option<&gpui::ClipboardItem>) -> ClipboardImage {
    let Some(image) = item.and_then(|it| {
        it.entries().iter().find_map(|entry| match entry {
            gpui::ClipboardEntry::Image(img) if img.format != gpui::ImageFormat::Svg => Some(img),
            _ => None,
        })
    }) else {
        return ClipboardImage::None;
    };
    let ext = match image.format {
        gpui::ImageFormat::Png => "png",
        gpui::ImageFormat::Jpeg => "jpg",
        gpui::ImageFormat::Webp => "webp",
        gpui::ImageFormat::Gif => "gif",
        gpui::ImageFormat::Svg => "svg",
        gpui::ImageFormat::Bmp => "bmp",
        gpui::ImageFormat::Tiff => "tiff",
        gpui::ImageFormat::Ico => "ico",
        gpui::ImageFormat::Pnm => "pnm",
    };
    match clipboard::save_clipboard_image(&image.bytes, ext) {
        Ok(path) => ClipboardImage::Saved(path),
        Err(_) => ClipboardImage::Unreadable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 解析剪贴板图片路径兼容引号多行与file_uri并排除不存在文件() {
        let dir = std::env::temp_dir().join(format!(
            "mini-term-agent-img-path-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let png = dir.join("shot.PNG");
        std::fs::write(&png, b"fake").unwrap();
        let txt = dir.join("note.txt");
        std::fs::write(&txt, b"hello").unwrap();

        let quoted = format!("\"{}\"", png.display());
        assert_eq!(
            parse_clipboard_image_paths(&quoted, |p| p.is_file()),
            Some(vec![png.clone()])
        );
        assert_eq!(
            parse_clipboard_image_paths(&png.to_string_lossy(), |p| p.is_file()),
            Some(vec![png.clone()])
        );
        assert_eq!(
            parse_clipboard_image_paths(&txt.to_string_lossy(), |p| p.is_file()),
            None
        );
        assert_eq!(
            parse_clipboard_image_paths(&format!("{}\n{}", png.display(), png.display()), |p| {
                p.is_file()
            }),
            Some(vec![png.clone(), png.clone()])
        );
        assert_eq!(
            parse_clipboard_image_paths(&format!("{}\n普通文本", png.display()), |p| p
                .is_file()),
            None
        );
        assert_eq!(
            parse_clipboard_image_paths("C:\\not-exists-xyz-999.png", |p| p.is_file()),
            None
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bmp图片附加时自动转码为png以便模型读取() {
        let dir =
            std::env::temp_dir().join(format!("mini-term-agent-bmp-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let bmp_path = dir.join("sample.bmp");
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]));
        img.save_with_format(&bmp_path, image::ImageFormat::Bmp)
            .unwrap();

        let prepared = image_intake::prepare_image_for_agent(&bmp_path, None, false, true)
            .expect("BMP 应成功转为 PNG");
        assert_eq!(
            prepared.path.extension().and_then(|s| s.to_str()),
            Some("png"),
            "BMP 应转为 PNG"
        );
        let bytes = std::fs::read(&prepared.path).unwrap();
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

        let _ = std::fs::remove_file(&prepared.path);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 回归测试：Composer 聚焦在 `Textarea` 内派发 `input::Paste` 时，
    /// 捕获阶段拦截器能接住剪贴板图片（ExternalPaths / Image）并挂进附件列表，
    /// 同时阻止文本插入；普通文本粘贴则照常放行进 `Textarea`。
    #[gpui::test]
    fn composer_paste_action拦截图片附件且放行纯文本(cx: &mut gpui::TestAppContext) {
        use gpui::{ClipboardEntry, ClipboardItem, ExternalPaths};
        use mt_app_core::agent_session::AgentDriverKind;
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);

        let root_dir = std::env::temp_dir().join(format!(
            "mini-term-agent-paste-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&root_dir);
        let img_path = root_dir.join("clip-check.png");
        let px_img = image::RgbaImage::from_pixel(2, 2, image::Rgba([0, 128, 255, 255]));
        px_img
            .save_with_format(&img_path, image::ImageFormat::Png)
            .unwrap();

        let root_str = root_dir.to_string_lossy().into_owned();
        let config = mt_config::AppConfig {
            projects: vec![mt_config::ProjectConfig::new("p1", "paste-proj", &root_str)],
            last_active_project_id: Some("p1".into()),
            ..Default::default()
        };
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));

        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: root_dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });

        let (view, visual_cx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        visual_cx.update(|window, cx| {
            view.update(cx, |v, cx| v.on_activated(window, cx));
            let _ = window.draw(cx);
        });
        visual_cx.run_until_parked();

        // 1. 剪贴板写入 ExternalPaths 图片文件并派发 Paste action → 挂为 LocalImage，输入框里只多
        //    一个「Image #1」chip（R1#18），不插路径文字
        visual_cx.update(|window, cx| {
            cx.write_to_clipboard(ClipboardItem {
                entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
                    vec![img_path.clone()].into(),
                ))],
            });
            window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
        });
        visual_cx.run_until_parked();

        let (atts, text_after_img) = view.read_with(&*visual_cx, |v, cx| {
            (
                v.attachments.clone(),
                v.composer_input.read(cx).value().to_string(),
            )
        });
        assert_eq!(atts.len(), 1, "应通过 Paste 捕获附加图片文件");
        assert!(matches!(
            &atts[0],
            MessageAttachment::LocalImage { name, .. } if name == "clip-check.png"
        ));
        assert_eq!(
            text_after_img, "[Image #1] ",
            "拦截图片粘贴后只插 chip，不向输入框插入路径文字"
        );

        // 2. 剪贴板写入普通文本并派发 Paste action → 放行给 Textarea 正常粘贴
        visual_cx.update(|window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("hello world".into()));
            window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
        });
        visual_cx.run_until_parked();

        let (atts_after_text, text_after_text) = view.read_with(&*visual_cx, |v, cx| {
            (
                v.attachments.clone(),
                v.composer_input.read(cx).value().to_string(),
            )
        });
        assert_eq!(atts_after_text.len(), 1, "普通文本不应误加附件");
        assert_eq!(
            text_after_text, "[Image #1] hello world",
            "普通文本粘贴应放行进输入框"
        );

        let _ = std::fs::remove_dir_all(&root_dir);
    }

    #[gpui::test]
    fn agy_session_view_renders_and_switches_model_and_effort(cx: &mut gpui::TestAppContext) {
        use mt_app_core::agent_session::AgentDriverKind;
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);

        let root_dir = std::env::temp_dir().join(format!(
            "mini-term-agy-view-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&root_dir);

        let root_str = root_dir.to_string_lossy().into_owned();
        let config = mt_config::AppConfig {
            projects: vec![mt_config::ProjectConfig::new("p1", "agy-proj", &root_str)],
            last_active_project_id: Some("p1".into()),
            ..Default::default()
        };
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));

        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::AgyAcp,
            cwd: root_dir.clone(),
            worktree_branch: None,
            model: Some("gemini-4-hydrogen".into()),
            effort: Some("high".into()),
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });

        let (view, visual_cx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        visual_cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.select_model("gemini-4-hydrogen".into(), cx);
                v.select_effort("xhigh".into(), cx);
            });
            let _ = window.draw(cx);
        });
        visual_cx.run_until_parked();

        let snap = mgr.snapshot(&created.id).unwrap();
        assert_eq!(snap.driver, AgentDriverKind::AgyAcp);
        assert_eq!(snap.model.as_deref(), Some("gemini-4-hydrogen"));
        assert_eq!(snap.reasoning_effort.as_deref(), Some("xhigh"));
        assert_eq!(snap.display_effort_label().as_deref(), Some("XHigh"));

        let _ = std::fs::remove_dir_all(&root_dir);
    }

    #[gpui::test]
    fn composer_slash_and_dollar_menus_surface_and_insert_skills(cx: &mut gpui::TestAppContext) {
        use mt_app_core::agent_session::AgentDriverKind;
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);

        let root_dir = std::env::temp_dir().join(format!(
            "mini-term-slash-skill-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(root_dir.join(".agents/skills/demo-release"));
        let _ = std::fs::create_dir_all(root_dir.join(".agents/skills/hidden-only"));
        std::fs::write(
            root_dir.join(".agents/skills/demo-release/SKILL.md"),
            "---\nname: demo-release\ndescription: Release workflow\n---\n",
        )
        .unwrap();
        std::fs::write(
            root_dir.join(".agents/skills/hidden-only/SKILL.md"),
            "---\nname: hidden-only\ndescription: Internal only\nuser-invocable: false\n---\n",
        )
        .unwrap();

        let root_str = root_dir.to_string_lossy().into_owned();
        let config = mt_config::AppConfig {
            projects: vec![mt_config::ProjectConfig::new("p1", "skill-proj", &root_str)],
            last_active_project_id: Some("p1".into()),
            ..Default::default()
        };
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));

        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::AgyAcp,
            cwd: root_dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });

        // 等待后台冷态扫描完成。扫描跑在服务层的真线程上，机器忙时（全量并行跑测试、
        // 同时开着游戏）1s 不够，固定只等 1s 时这条测试会时好时坏
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !mgr
            .snapshot(&created.id)
            .is_some_and(|s| s.available_skills.iter().any(|k| k.name == "demo-release"))
        {
            assert!(
                std::time::Instant::now() < deadline,
                "10s 内没有扫到 .agents/skills 里的 demo-release"
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }

        let (view, visual_cx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });

        // 1. `/skill:rel` 命中 demo-release，过滤掉 user-invocable: false 的 hidden-only，带 `/skill:` 前缀
        visual_cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.composer_input.update(cx, |input, cx| {
                    input.set_value("/skill:rel", window, cx);
                    input.set_selected_range(10..10, cx);
                });
                v.refresh_completion(window, cx);
            });
            let _ = window.draw(cx);
        });
        let popup = view
            .read_with(&*visual_cx, |v, _| v.completion.clone())
            .unwrap();
        assert_eq!(popup.kind, CompletionKind::Command);
        assert!(popup.items.iter().any(|it| {
            it.muted_prefix.as_deref() == Some("/skill:") && it.label == "demo-release"
        }));
        assert!(!popup.items.iter().any(|it| it.label == "hidden-only"));

        // 2. 选中后替换为 `$demo-release `
        let target_idx = popup
            .items
            .iter()
            .position(|it| it.label == "demo-release")
            .unwrap();
        visual_cx.update(|window, cx| {
            view.update(cx, |v, cx| v.apply_completion(target_idx, window, cx));
        });
        let val = view.read_with(&*visual_cx, |v, cx| {
            v.composer_input.read(cx).value().to_string()
        });
        assert_eq!(val, "$demo-release ");

        // 3. 句中 `/` 同样能带出 skill 并精准替换中间区间；路径与金额不误弹
        visual_cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                let s = "先检查代码 /rel";
                v.composer_input.update(cx, |input, cx| {
                    input.set_value(s, window, cx);
                    input.set_selected_range(s.len()..s.len(), cx);
                });
                v.refresh_completion(window, cx);
            });
        });
        let mid_popup = view
            .read_with(&*visual_cx, |v, _| v.completion.clone())
            .unwrap();
        let mid_idx = mid_popup
            .items
            .iter()
            .position(|it| it.label == "demo-release")
            .unwrap();
        visual_cx.update(|window, cx| {
            view.update(cx, |v, cx| v.apply_completion(mid_idx, window, cx));
        });
        let mid_val = view.read_with(&*visual_cx, |v, cx| {
            v.composer_input.read(cx).value().to_string()
        });
        assert_eq!(mid_val, "先检查代码 $demo-release ");

        visual_cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.composer_input.update(cx, |input, cx| {
                    input.set_value("/src/main.rs", window, cx);
                    input.set_selected_range(4..4, cx);
                });
                v.refresh_completion(window, cx);
            });
        });
        assert!(view.read_with(&*visual_cx, |v, _| v.completion.is_none()));

        visual_cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.composer_input.update(cx, |input, cx| {
                    input.set_value("cost $9.99", window, cx);
                    input.set_selected_range(10..10, cx);
                });
                v.refresh_completion(window, cx);
            });
        });
        assert!(view.read_with(&*visual_cx, |v, _| v.completion.is_none()));

        let _ = std::fs::remove_dir_all(&root_dir);
    }

    #[gpui::test]
    fn 审批卡与提问卡渲染不触发重复_hover_panic(cx: &mut gpui::TestAppContext) {
        use mt_app_core::agent_session::{
            AgentDriverKind, ApprovalDetail, ApprovalSuggestion, InteractiveQuestion,
            InteractiveQuestionOption, PendingInteraction, PermissionMode,
        };
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(toast::init);

        let config = mt_config::AppConfig::default();
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));

        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::AgyAcp,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });

        let (view, visual_cx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });

        let approval = vec![PendingInteraction::ToolApproval {
            request_id: "req-1".into(),
            tool_use_id: Some("tu-1".into()),
            tool_name: "run_command".into(),
            title: "echo ok".into(),
            detail: ApprovalDetail::Command {
                command: "echo ok".into(),
                cwd: Some("/tmp".into()),
                reason: Some("test".into()),
            },
            suggestions: vec![ApprovalSuggestion {
                label: "本会话允许".into(),
                payload_json: "{}".into(),
            }],
            decision_reason: Some("Needs network access".into()),
            blocked_path: Some("/etc/hosts".into()),
            available_decisions: Vec::new(),
        }];
        let plan_approval = vec![PendingInteraction::PlanApproval {
            request_id: "plan-1".into(),
            tool_use_id: Some("tu-plan".into()),
            plan_markdown: "1. Read code\n2. Apply patch".into(),
            restore_mode: Some(PermissionMode::Manual),
        }];
        let question = vec![PendingInteraction::UserQuestion {
            request_id: "q-1".into(),
            tool_use_id: None,
            questions: vec![InteractiveQuestion {
                key: "Create?".into(),
                header: "Confirm".into(),
                question: "Create?".into(),
                multi_select: false,
                options: vec![InteractiveQuestionOption {
                    label: "Yes (Recommended)".into(),
                    description: "Proceed".into(),
                    preview: Some("let ok = true;".into()),
                }],
                ..Default::default()
            }],
        }];

        visual_cx.update(|_window, cx| {
            view.update(cx, |v, cx| {
                let tokens = ChatTokens::resolve(false);
                let typo = ChatTypography::resolve(13, ChatContentWidth::Comfortable);
                assert!(
                    interaction::render_pending_interaction(
                        v,
                        &approval,
                        &v.question_drafts,
                        false,
                        tokens,
                        typo,
                        cx,
                    )
                    .is_some()
                );
                assert!(
                    interaction::render_pending_interaction(
                        v,
                        &plan_approval,
                        &v.question_drafts,
                        false,
                        tokens,
                        typo,
                        cx,
                    )
                    .is_some()
                );
                assert!(
                    interaction::render_pending_interaction(
                        v,
                        &question,
                        &v.question_drafts,
                        false,
                        tokens,
                        typo,
                        cx,
                    )
                    .is_some()
                );
            });
        });
    }

    /// M0 P0-1 验收：5 个会话视图并存，其中 1 个流式输出时，其余 4 个视图刷新计数增量严格为 0；
    /// 切到后台的隐藏会话收到内容更新时只标脏不刷新，重新激活时立即同步最新行。
    #[gpui::test]
    fn p0_1_五会话中单会话流式输出不刷新其余视图且隐藏视图延迟刷新(
        cx: &mut gpui::TestAppContext,
    ) {
        use mt_app_core::agent_session::{AgentDriverKind, DriverEvent};
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);

        let root_dir = std::env::temp_dir();
        let config = mt_config::AppConfig {
            projects: vec![mt_config::ProjectConfig::new(
                "p1",
                "p0-1-proj",
                root_dir.to_string_lossy().into_owned(),
            )],
            last_active_project_id: Some("p1".into()),
            ..Default::default()
        };
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());

        let mut sids = Vec::new();
        for _ in 0..5 {
            let created = mgr.create_session(CreateSessionRequest {
                project_id: "p1".into(),
                driver: AgentDriverKind::ClaudeStream,
                cwd: root_dir.clone(),
                worktree_branch: None,
                model: None,
                effort: None,
                permission_mode: PermissionMode::Manual,
                warm_connect: false,
                ephemeral: true,
            });
            sids.push(created.id);
        }

        let (_, visual_cx) = cx.add_window_view(|window, cx| {
            let views: Vec<Entity<AgentSessionView>> = sids
                .iter()
                .map(|sid| {
                    store.update(cx, |s, cx| {
                        s.open_agent_pane("p1", sid.clone(), None, window, cx);
                        s.agent_view(sid).unwrap().clone()
                    })
                })
                .collect();
            struct FiveViews(Vec<Entity<AgentSessionView>>);
            impl Render for FiveViews {
                fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                    // 仅最后一个 tab（index 4）处于激活态，作为当前展示视图
                    div().size_full().child(self.0[4].clone())
                }
            }
            FiveViews(views)
        });
        visual_cx.run_until_parked();

        // 取出 5 个视图句柄，记录基线刷新计数
        let views: Vec<Entity<AgentSessionView>> = sids
            .iter()
            .map(|sid| store.read_with(&*visual_cx, |s, _| s.agent_view(sid).unwrap().clone()))
            .collect();
        let before: Vec<usize> = views
            .iter()
            .map(|v| v.read_with(&*visual_cx, |view, _| view.refresh_count()))
            .collect();

        // 仅对激活中的第 5 个会话（index 4）注入流式输出，并模拟 StoreEvent 广播
        mgr.apply_driver_events_batch(
            &sids[4],
            vec![
                DriverEvent::TurnStarted {
                    turn_id: "t1".into(),
                    user_submission: Some(ComposerSubmission {
                        text: "hello".into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 1000,
                },
                DriverEvent::TextDelta {
                    item_id: "a1".into(),
                    delta: "streaming...".into(),
                },
            ],
        );
        visual_cx.update(|window, cx| {
            store.update(cx, |_, cx| {
                cx.emit(StoreEvent::AgentSessionContentChanged);
                cx.emit(StoreEvent::AgentSessionsChanged);
            });
            let _ = window.draw(cx);
        });
        visual_cx.run_until_parked();

        let after_active_stream: Vec<usize> = views
            .iter()
            .map(|v| v.read_with(&*visual_cx, |view, _| view.refresh_count()))
            .collect();
        for i in 0..4 {
            assert_eq!(
                after_active_stream[i], before[i],
                "无关会话视图 #{i} 刷新计数不应增加"
            );
        }
        assert!(
            after_active_stream[4] > before[4],
            "当前活跃流式会话视图应正常刷新"
        );

        // 此时对隐藏中的第 1 个会话（index 0）注入流式内容 → 仍应标脏而不触发刷新
        mgr.apply_driver_events_batch(
            &sids[0],
            vec![DriverEvent::TurnStarted {
                turn_id: "t-bg".into(),
                user_submission: Some(ComposerSubmission {
                    text: "background".into(),
                    attachments: vec![],
                    steer: false,
                    reply_to: None,
                }),
                now_ms: 2000,
            }],
        );
        visual_cx.update(|window, cx| {
            store.update(cx, |_, cx| {
                cx.emit(StoreEvent::AgentSessionContentChanged);
            });
            let _ = window.draw(cx);
        });
        visual_cx.run_until_parked();
        assert_eq!(
            views[0].read_with(&*visual_cx, |v, _| v.refresh_count()),
            before[0],
            "隐藏视图收到事件应只标脏不刷新"
        );
        assert!(
            views[0].read_with(&*visual_cx, |v, _| v.dirty_while_hidden),
            "隐藏视图应保留脏标记"
        );

        // 切回激活后 on_activated 应立即补齐刷新
        visual_cx.update(|window, cx| {
            views[0].update(cx, |v, cx| v.on_activated(window, cx));
        });
        assert!(views[0].read_with(&*visual_cx, |v, _| v.refresh_count()) > before[0]);
        assert!(!views[0].read_with(&*visual_cx, |v, _| v.dirty_while_hidden));
    }

    /// M0 §3 组件库原型验证 + 中间工具行状态变更重测：
    /// 确认 `MessageScroller`、`Bubble`、`Message`、`ShimmerText`、`Attachment`、
    /// `Diff`、`Questionnaire`、`InlineToken` 在本仓亮/暗与透明背景下均可正常构建与绘制。
    #[gpui::test]
    fn m0_组件库原型与中间工具行状态更新验证(cx: &mut gpui::TestAppContext) {
        use gpui_component::attachment::{Attachment, AttachmentStatus};
        use gpui_component::bubble::{Bubble, BubbleContent, BubbleVariant};
        use gpui_component::diff::{Diff, DiffFile, DiffParseOptions, DiffState};
        use gpui_component::input::{InlineToken, Textarea};
        use gpui_component::message::{Message, MessageAlignment, MessageContent};
        use gpui_component::questionnaire::{
            QuestionnaireChoiceDefinition, QuestionnaireItemDefinition, QuestionnaireState,
        };
        use gpui_component::shimmer::ShimmerText;
        use mt_app_core::agent_session::{AgentDriverKind, DriverEvent, ToolStatus};
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);

        // 1. 组件原型在亮色与暗色、透明背景下构建与绘制零 panic
        let (proto_view, proto_cx) = cx.add_window_view(|window, cx| {
            let diff_files = DiffFile::parse_with(
                "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-old\n+new\n",
                DiffParseOptions::default(),
            )
            .unwrap();
            let diff_state = cx.new(|cx| DiffState::new(diff_files, cx));
            let q_state = cx.new(|cx| {
                QuestionnaireState::new(
                    vec![
                        QuestionnaireItemDefinition::new("q1", "Continue?")
                            .with_choice(QuestionnaireChoiceDefinition::new("yes", "Yes"))
                            .with_choice(QuestionnaireChoiceDefinition::new("no", "No")),
                    ],
                    cx,
                )
                .unwrap()
            });
            let ta_state = cx.new(|cx| {
                let mut s = TextareaState::new(window, cx);
                let _ = s.replace_with_token(
                    InlineToken::new("file:Cargo.toml", "@Cargo.toml"),
                    window,
                    cx,
                );
                s
            });
            assert_eq!(ta_state.read(cx).tokens().len(), 1);

            struct ProtoHost {
                diff_state: Entity<DiffState>,
                _q_state: Entity<QuestionnaireState>,
                ta_state: Entity<TextareaState>,
            }
            impl Render for ProtoHost {
                fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                    div()
                        .size(px(640.0))
                        .bg(gpui::transparent_black())
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            Message::new().alignment(MessageAlignment::End).content(
                                MessageContent::new().bubble(
                                    Bubble::new()
                                        .alignment(MessageAlignment::End)
                                        .with_variant(BubbleVariant::Outline)
                                        .content(BubbleContent::new().child("User message")),
                                ),
                            ),
                        )
                        .child(Message::new().alignment(MessageAlignment::Start).content(
                            MessageContent::new().bubble(
                                Bubble::new().with_variant(BubbleVariant::Ghost).content(
                                    BubbleContent::new().child(ShimmerText::new("Thinking…")),
                                ),
                            ),
                        ))
                        .child(
                            Attachment::new()
                                .id("att-proto")
                                .status(AttachmentStatus::Complete),
                        )
                        .child(div().h(px(120.0)).child(Diff::new(&self.diff_state)))
                        .child(Textarea::new(&self.ta_state).appearance(false))
                }
            }
            ProtoHost {
                diff_state,
                _q_state: q_state,
                ta_state,
            }
        });
        let _ = proto_view;
        proto_cx.update(|window, cx| {
            crate::ui::set_palette(crate::ui::Palette::dark());
            let _ = window.draw(cx);
            crate::ui::set_palette(crate::ui::Palette::light());
            let _ = window.draw(cx);
            crate::ui::set_palette(crate::ui::Palette::dark());
        });

        // 2. MessageScroller：中间工具行状态从 Running 变 Completed 时精准重测，尾行跟随稳定
        let config = mt_config::AppConfig::default();
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });

        mgr.apply_driver_events_batch(
            &created.id,
            vec![
                DriverEvent::TurnStarted {
                    turn_id: "t1".into(),
                    user_submission: Some(ComposerSubmission {
                        text: "run tool".into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 1000,
                },
                DriverEvent::ToolStarted {
                    item_id: "tool-1".into(),
                    name: "Bash".into(),
                    summary: "cargo check".into(),
                    input_json: "{}".into(),
                    file_diff: None,
                    started_at_ms: Some(1100),
                    parent_tool_use_id: None,
                },
                DriverEvent::TextDelta {
                    item_id: "a1".into(),
                    delta: "running check...".into(),
                },
            ],
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });
        assert!(view.read_with(&*vcx, |v, cx| v.scroller_state.read(cx).is_following_tail()));
        let count_before = view.read_with(&*vcx, |v, cx| v.scroller_state.read(cx).item_count());
        // UserBubble + TurnStatusBar（紧跟气泡）+ WorkLog + AssistantMessage + ActivityLine
        assert_eq!(count_before, 5);

        // 更新位于中间（index 2）的工具行状态为 Completed，行数不变仍能精准重测并保持 tail 跟随
        mgr.apply_driver_events_batch(
            &created.id,
            vec![DriverEvent::ToolCompleted {
                item_id: "tool-1".into(),
                output_text: Some("Finished dev profile".into()),
                file_diff: None,
                status: ToolStatus::Completed,
                exit_code: Some(0),
                duration_ms: Some(250),
            }],
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });
        let count_after = view.read_with(&*vcx, |v, cx| v.scroller_state.read(cx).item_count());
        assert_eq!(count_after, 5);
        assert!(view.read_with(&*vcx, |v, cx| v.scroller_state.read(cx).is_following_tail()));
        assert!(matches!(
            &view.read_with(&*vcx, |v, _| v.cached_rows[2].clone()),
            TimelineRow::WorkLog { entries, .. }
                if matches!(&entries[0], timeline::WorkLogEntry::Tool { status: ToolStatus::Completed, .. })
        ));
    }

    /// M1 验收：
    /// 1. 已完成回合有思考/工具过程时，默认折叠在 `TurnStatusBar` 下且保留最终答案可见；
    /// 2. 点击 `toggle_turn_work` 后展开 `WorkLog`，再次切换重新折叠；
    /// 3. 面板内外观设置（字号 / 列宽）经 `AppStore` 实时生效且触发渲染无 panic；
    /// 4. 仅全会话最新已完成助手回复的操作行 `AssistantActions.is_latest = true`。
    #[gpui::test]
    fn m1_回合折叠与外观设置及消息操作行验收(cx: &mut gpui::TestAppContext) {
        use mt_app_core::agent_session::{AgentDriverKind, DriverEvent, ToolStatus, TurnOutcome};
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(toast::init);
        cx.update(crate::menu::init);

        let config = mt_config::AppConfig::default();
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });

        mgr.apply_driver_events_batch(
            &created.id,
            vec![
                DriverEvent::TurnStarted {
                    turn_id: "t1".into(),
                    user_submission: Some(ComposerSubmission {
                        text: "检查一下代码，~50% 左右".into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 1000,
                },
                DriverEvent::ThinkingDelta {
                    item_id: "th1".into(),
                    delta: "先读文件".into(),
                },
                DriverEvent::ToolStarted {
                    item_id: "tool-1".into(),
                    name: "Read".into(),
                    summary: "src/main.rs".into(),
                    input_json: "{}".into(),
                    file_diff: None,
                    started_at_ms: Some(1100),
                    parent_tool_use_id: None,
                },
                DriverEvent::ToolCompleted {
                    item_id: "tool-1".into(),
                    output_text: Some("fn main() {}".into()),
                    file_diff: None,
                    status: ToolStatus::Completed,
                    exit_code: None,
                    duration_ms: Some(30),
                },
                DriverEvent::TextDelta {
                    item_id: "a1".into(),
                    delta: "一切正常，耗时 ~3s。".into(),
                },
                DriverEvent::TurnCompleted {
                    outcome: TurnOutcome::Completed,
                    error: None,
                    cost_usd: Some(0.0042),
                    now_ms: 6000,
                },
            ],
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });

        // 1. 回合完成后默认折叠 WorkLog，但保留 UserBubble + TurnStatusBar + 带操作行的 AssistantMessage
        let rows_collapsed = view.read_with(&*vcx, |v, _| (*v.cached_rows).clone());
        assert!(
            rows_collapsed.iter().any(|r| matches!(
                r,
                TimelineRow::TurnStatusBar {
                    has_collapsible_work: true,
                    work_expanded: false,
                    ..
                }
            )),
            "已完成且带过程条目的回合应默认折叠在 TurnStatusBar 下"
        );
        assert!(
            !rows_collapsed
                .iter()
                .any(|r| matches!(r, TimelineRow::WorkLog { .. })),
            "折叠态不应渲染 WorkLog"
        );
        assert!(
            rows_collapsed.iter().any(|r| matches!(
                r,
                TimelineRow::AssistantMessage {
                    actions: Some(timeline::AssistantActions {
                        is_latest: true,
                        ..
                    }),
                    ..
                }
            )),
            "最新已完成助手回复操作行应常显"
        );
        // 确认单波浪号被安全转义，避免 GFM 误当删除线
        let md_block = rows_collapsed.iter().find_map(|r| match r {
            TimelineRow::AssistantMessage { content, .. } => Some(content.to_string()),
            _ => None,
        });
        assert!(
            md_block.as_deref().is_some_and(|s| s.contains("\\~3s")),
            "单波浪号应被转义：{md_block:?}"
        );

        // 2. 展开回合工作过程 → 出现 WorkLog；再次折叠 → WorkLog 消失
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.toggle_turn_work(1, cx));
            let _ = window.draw(cx);
        });
        let rows_expanded = view.read_with(&*vcx, |v, _| (*v.cached_rows).clone());
        assert!(
            rows_expanded
                .iter()
                .any(|r| matches!(r, TimelineRow::WorkLog { .. })),
            "点开 TurnStatusBar 后应展开 WorkLog"
        );

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.toggle_turn_work(1, cx));
            let _ = window.draw(cx);
        });
        assert!(!view.read_with(&*vcx, |v, _| {
            v.cached_rows
                .iter()
                .any(|r| matches!(r, TimelineRow::WorkLog { .. }))
        }));

        // 3. 切换字号与内容列宽（Wide / Full）+ 打开 ⚙ 聊天设置菜单绘制无 panic
        vcx.update(|window, cx| {
            store.update(cx, |s, cx| {
                s.set_chat_font_size(Some(16), cx);
                s.set_chat_content_width("wide", cx);
            });
            view.update(cx, |v, cx| v.open_chat_settings_menu(window, cx));
            let _ = window.draw(cx);
        });
        assert!(vcx.update(|_, cx| crate::menu::is_open(cx)));
        assert_eq!(store.read_with(&*vcx, |s, _| s.chat_font_size()), 16);
        assert_eq!(
            store.read_with(&*vcx, |s, _| s.chat_content_width()),
            "wide"
        );
    }

    /// M2 验收：一个包含「读 + 搜 + 改(diff) + 失败命令(exit N + 长输出) + 子代理(归属子工具) + 任务清单更新」
    /// 的完整回合，在展开工具列表、编辑 diff 卡、回合汇总卡、子代理汇总行与任务清单 dock 时全部渲染通过。
    #[gpui::test]
    fn m2_工具摘要_diff卡_回合汇总_任务清单与子代理全链路验收(
        cx: &mut gpui::TestAppContext,
    ) {
        use mt_app_core::agent_session::{
            AgentDriverKind, DiffChangeKind, DriverEvent, InlineFileDiff, PlanStep, PlanStepStatus,
            ToolStatus, TurnOutcome, build_unified_file_patch,
        };
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(toast::init);

        let config = mt_config::AppConfig::default();
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });

        let (patch, added, removed, truncated) = build_unified_file_patch(
            "src/lib.rs",
            None,
            DiffChangeKind::Modified,
            "let old = 1;\n",
            "let new_val = 2;\nlet extra = 3;\n",
            160,
        );
        let long_out = "x".repeat(5000);

        mgr.apply_driver_events_batch(
            &created.id,
            vec![
                DriverEvent::TurnStarted {
                    turn_id: "t-m2".into(),
                    user_submission: Some(ComposerSubmission {
                        text: "全面重构并跑测试".into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 1000,
                },
                DriverEvent::PlanUpdated {
                    item_id: "plan-1".into(),
                    steps: vec![
                        PlanStep {
                            label: "读源码".into(),
                            status: PlanStepStatus::InProgress,
                        },
                        PlanStep {
                            label: "改代码并跑测试".into(),
                            status: PlanStepStatus::Pending,
                        },
                    ],
                },
                DriverEvent::ToolStarted {
                    item_id: "t-read".into(),
                    name: "Read".into(),
                    summary: "src/lib.rs".into(),
                    input_json: r#"{"file_path":"src/lib.rs"}"#.into(),
                    file_diff: None,
                    started_at_ms: Some(1100),
                    parent_tool_use_id: None,
                },
                DriverEvent::ToolCompleted {
                    item_id: "t-read".into(),
                    output_text: Some("let old = 1;".into()),
                    file_diff: None,
                    status: ToolStatus::Completed,
                    exit_code: None,
                    duration_ms: Some(25),
                },
                DriverEvent::ToolStarted {
                    item_id: "t-search".into(),
                    name: "Grep".into(),
                    summary: "old".into(),
                    input_json: "{}".into(),
                    file_diff: None,
                    started_at_ms: Some(1150),
                    parent_tool_use_id: None,
                },
                DriverEvent::ToolCompleted {
                    item_id: "t-search".into(),
                    output_text: Some("src/lib.rs:1".into()),
                    file_diff: None,
                    status: ToolStatus::Completed,
                    exit_code: None,
                    duration_ms: Some(40),
                },
                DriverEvent::ToolStarted {
                    item_id: "t-edit".into(),
                    name: "Edit".into(),
                    summary: "src/lib.rs".into(),
                    input_json: "{}".into(),
                    file_diff: Some(InlineFileDiff {
                        file_path: "src/lib.rs".into(),
                        old_path: None,
                        change_kind: DiffChangeKind::Modified,
                        added_lines: added,
                        removed_lines: removed,
                        preview_patch: patch,
                        truncated,
                    }),
                    started_at_ms: Some(1200),
                    parent_tool_use_id: None,
                },
                DriverEvent::ToolCompleted {
                    item_id: "t-edit".into(),
                    output_text: Some("updated".into()),
                    file_diff: None,
                    status: ToolStatus::Completed,
                    exit_code: None,
                    duration_ms: Some(65),
                },
                DriverEvent::ToolStarted {
                    item_id: "t-cmd".into(),
                    name: "Bash".into(),
                    summary: "cargo test".into(),
                    input_json: r#"{"command":"cargo test --workspace"}"#.into(),
                    file_diff: None,
                    started_at_ms: Some(1300),
                    parent_tool_use_id: None,
                },
                DriverEvent::ToolCompleted {
                    item_id: "t-cmd".into(),
                    output_text: Some(long_out),
                    file_diff: None,
                    status: ToolStatus::Failed,
                    exit_code: Some(101),
                    duration_ms: Some(1400),
                },
                DriverEvent::ToolStarted {
                    item_id: "t-sub".into(),
                    name: "Task".into(),
                    summary: "Inspect failure logs".into(),
                    input_json: "{}".into(),
                    file_diff: None,
                    started_at_ms: Some(2800),
                    parent_tool_use_id: None,
                },
                DriverEvent::ToolStarted {
                    item_id: "t-sub-kid".into(),
                    name: "Read".into(),
                    summary: "Cargo.toml".into(),
                    input_json: "{}".into(),
                    file_diff: None,
                    started_at_ms: Some(2900),
                    parent_tool_use_id: Some("t-sub".into()),
                },
                DriverEvent::ToolCompleted {
                    item_id: "t-sub-kid".into(),
                    output_text: Some("[package]".into()),
                    file_diff: None,
                    status: ToolStatus::Completed,
                    exit_code: None,
                    duration_ms: Some(15),
                },
                DriverEvent::ToolCompleted {
                    item_id: "t-sub".into(),
                    output_text: Some("Identified root cause".into()),
                    file_diff: None,
                    status: ToolStatus::Completed,
                    exit_code: None,
                    duration_ms: Some(850),
                },
                DriverEvent::PlanUpdated {
                    item_id: "plan-1".into(),
                    steps: vec![
                        PlanStep {
                            label: "读源码".into(),
                            status: PlanStepStatus::Completed,
                        },
                        PlanStep {
                            label: "改代码并跑测试".into(),
                            status: PlanStepStatus::InProgress,
                        },
                    ],
                },
                DriverEvent::TextDelta {
                    item_id: "a-final".into(),
                    delta: "已完成修改并定位了失败原因。".into(),
                },
                DriverEvent::TurnCompleted {
                    outcome: TurnOutcome::Completed,
                    error: None,
                    cost_usd: Some(0.01),
                    now_ms: 5000,
                },
            ],
        );

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.refresh_rows_now(cx);
                v.toggle_turn_work(1, cx);
                v.plan_dock_expanded = true;
                v.toggle_expanded("worklog-1-0", cx);
                v.toggle_expanded("t-edit", cx);
                v.toggle_expanded("t-cmd", cx);
                v.toggle_expanded("subagents-1", cx);
                v.toggle_expanded("turn-diff-file:1:0", cx);
            });
            let _ = window.draw(cx);
        });

        let rows = view.read_with(&*vcx, |v, _| (*v.cached_rows).clone());
        // 验证：存在带失败计数的 WorkLog、子代理汇总行、回合 diff 汇总卡与带 prev_steps 的任务清单成员
        assert!(rows.iter().any(|r| matches!(
            r,
            TimelineRow::WorkLog {
                counts_text: Some(_),
                ..
            }
        )));
        assert!(rows.iter().any(|r| matches!(
            r,
            TimelineRow::SubagentSummary { subagents, .. }
                if subagents.len() == 1 && subagents[0].child_tool_count == 1
        )));
        assert!(rows.iter().any(|r| matches!(
            r,
            TimelineRow::TurnDiffSummary { aggregate, .. }
                if aggregate.files.len() == 1 && aggregate.total_added == 2 && aggregate.total_removed == 1
        )));
        assert!(rows.iter().any(|r| match r {
            TimelineRow::WorkLog { entries, .. } => entries.iter().any(|e| matches!(
                e,
                WorkLogEntry::TaskList { prev_steps, .. } if !prev_steps.is_empty()
            )),
            _ => false,
        }));
        // 验证 diff_cache 已为展开的编辑行和回合汇总文件行里的逐次编辑（默认展开）缓存好 DiffState
        let cache_hit = view.read_with(&*vcx, |v, _| {
            v.diff_cache.get("tool-diff:t-edit").is_some()
                && v.diff_cache
                    .get(&diff_view::turn_diff_edit_cache_key(1, 0, 0))
                    .is_some()
        });
        assert!(
            cache_hit,
            "已展开的工具 diff 卡与回合汇总文件行应命中 DiffState 缓存"
        );
    }

    /// M3 验收：
    /// 1. 审批卡：is_held 重复键被忽略、方向键切按钮、在卡上直接打字进入理由框、提交失败时理由退回主输入框草稿；
    /// 2. 提问卡：数字键选中单选项后 200ms 自动推进到第 2 题，支持自由输入并提交；
    /// 3. 通知分类与状态：限流横幅在 ActivityLine 呈现、Stopping 状态映射、审批决策微行、后续回合完成后旧错误自动变灰（is_stale = true）。
    #[gpui::test]
    fn m3_交互审批卡_分步提问与结构化通知全链路验收(
        cx: &mut gpui::TestAppContext,
    ) {
        use mt_app_core::agent_session::{
            ApprovalDecision, ApprovalDetail, DriverEvent, InteractionReply, InteractiveQuestion,
            InteractiveQuestionOption, NoticeKind, NoticeLevel, PendingInteraction, TurnOutcome,
        };
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(toast::init);

        let config = mt_config::AppConfig::default();
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });

        // 1. 注入待审批工具请求并测试键盘导航（忽略 is_held、→ 移焦点、直接打字进理由框）
        mgr.apply_driver_events_batch(
            &created.id,
            vec![
                DriverEvent::TurnStarted {
                    turn_id: "t-m3-1".into(),
                    user_submission: Some(ComposerSubmission {
                        text: "deploy".into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 1000,
                },
                DriverEvent::InteractionRequested(PendingInteraction::ToolApproval {
                    request_id: "req-m3-1".into(),
                    tool_use_id: Some("tu-1".into()),
                    tool_name: "Bash".into(),
                    title: "Run deploy script".into(),
                    detail: ApprovalDetail::Command {
                        command: "echo 1\necho 2\necho 3\necho 4".into(),
                        cwd: Some("/tmp".into()),
                        reason: Some("Deploy step".into()),
                    },
                    suggestions: vec![],
                    decision_reason: Some("Needs approval".into()),
                    blocked_path: Some("/var/deploy".into()),
                    available_decisions: Vec::new(),
                }),
            ],
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });

        // 卡出现时焦点落在默认项 Allow（逻辑下标 0）；is_held 的 Tab 应被忽略；
        // 页脚视觉顺序是倒序 [Deny, Allow for this session, Allow]，从最右的 Allow 再 Tab 回到最左的 Deny
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.interaction_card.yielded_to_draft = false;
                let held_ev = KeyDownEvent {
                    keystroke: gpui::Keystroke::parse("tab").unwrap(),
                    is_held: true,
                    prefer_character_input: false,
                };
                v.handle_interaction_key_down(&held_ev, window, cx);
                assert_eq!(
                    v.interaction_card.focused_btn_idx, 0,
                    "is_held 重复键不应改变焦点按钮"
                );

                let tap_ev = KeyDownEvent {
                    keystroke: gpui::Keystroke::parse("tab").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                };
                v.handle_interaction_key_down(&tap_ev, window, cx);
                assert_eq!(
                    v.interaction_card.focused_btn_idx, 2,
                    "Tab 从默认项 Allow 绕到最左的 Deny"
                );
                assert!(v.interaction_card.focus_visible, "键盘导航后焦点环可见");

                // ←→ 不再在按钮间循环（orca 只用 Tab）
                let right_ev = KeyDownEvent {
                    keystroke: gpui::Keystroke::parse("right").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                };
                v.handle_interaction_key_down(&right_ev, window, cx);
                assert_eq!(v.interaction_card.focused_btn_idx, 2);

                // 在审批卡上直接打字自动进入理由框
                let mut type_ks = gpui::Keystroke::parse("x").unwrap();
                type_ks.key_char = Some("x".into());
                let type_ev = KeyDownEvent {
                    keystroke: type_ks,
                    is_held: false,
                    prefer_character_input: false,
                };
                v.handle_interaction_key_down(&type_ev, window, cx);
            });
            let _ = window.draw(cx);
        });
        assert_eq!(
            view.read_with(&*vcx, |v, cx| v
                .interaction_card
                .reason_input
                .read(cx)
                .value()
                .to_string()),
            "x"
        );

        // 提交带理由的拒绝（无真实进程时底层返回 Err → 卡还开着，理由回到卡上的回复框）
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.submit_interaction_reply(
                    "deny_send",
                    InteractionReply::Approval {
                        request_id: "req-m3-1".into(),
                        decision: ApprovalDecision::Deny {
                            reason: Some("改用干跑模式".into()),
                        },
                    },
                    Some("改用干跑模式".into()),
                    window,
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        for _ in 0..40 {
            let words = view.read_with(&*vcx, |v, cx| {
                v.interaction_card.reason_input.read(cx).value().to_string()
            });
            if words.contains("改用干跑模式") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
            vcx.run_until_parked();
        }
        assert_eq!(
            view.read_with(&*vcx, |v, cx| v
                .interaction_card
                .reason_input
                .read(cx)
                .value()
                .to_string()),
            "改用干跑模式",
            "审批理由发送失败且卡还开着时，理由应回到卡上的回复框"
        );
        assert!(
            view.read_with(&*vcx, |v, _| v.interaction_card.submitting_choice.is_none()),
            "失败后解除提交锁定"
        );
        assert!(
            !view
                .read_with(&*vcx, |v, cx| v.composer_input.read(cx).value().to_string())
                .contains("改用干跑模式"),
            "卡还开着时不往主输入框塞理由"
        );

        // 2. 切到 2 题分步提问卡：验证数字键 1 选中并 200ms 后推进到第 2 题
        mgr.apply_driver_events_batch(
            &created.id,
            vec![
                DriverEvent::InteractionResolved {
                    request_id: "req-m3-1".into(),
                    summary_text: Some("Denied Bash: 改用干跑模式".into()),
                    denied: true,
                    record: None,
                },
                DriverEvent::InteractionRequested(PendingInteraction::UserQuestion {
                    request_id: "q-m3-2".into(),
                    tool_use_id: None,
                    questions: vec![
                        InteractiveQuestion {
                            key: "env".into(),
                            header: "Env".into(),
                            question: "Target environment?".into(),
                            multi_select: false,
                            options: vec![
                                InteractiveQuestionOption {
                                    label: "Staging (Recommended)".into(),
                                    description: "Safe preview".into(),
                                    preview: None,
                                },
                                InteractiveQuestionOption {
                                    label: "Production".into(),
                                    description: "Live traffic".into(),
                                    preview: None,
                                },
                            ],
                            ..Default::default()
                        },
                        InteractiveQuestion {
                            key: "note".into(),
                            header: "Note".into(),
                            question: "Release note?".into(),
                            multi_select: false,
                            options: vec![InteractiveQuestionOption {
                                label: "Auto".into(),
                                description: "Generate from git log".into(),
                                preview: None,
                            }],
                            ..Default::default()
                        },
                    ],
                }),
            ],
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.interaction_card.yielded_to_draft = false;
                let key1 = KeyDownEvent {
                    keystroke: gpui::Keystroke::parse("1").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                };
                v.handle_interaction_key_down(&key1, window, cx);
            });
        });
        // 等待 200ms 自动推进到第 2 题
        vcx.background_executor
            .advance_clock(Duration::from_millis(250));
        vcx.run_until_parked();
        assert_eq!(
            view.read_with(&*vcx, |v, _| v.interaction_card.question_step),
            1,
            "单选选中后 200ms 应自动跳到下一题"
        );

        // 末题单选选中后 200ms 自动提交（orca：末题不再停在 Submit 上）
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                let key1 = KeyDownEvent {
                    keystroke: gpui::Keystroke::parse("1").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                };
                v.handle_interaction_key_down(&key1, window, cx);
            });
        });
        vcx.background_executor
            .advance_clock(Duration::from_millis(250));
        vcx.run_until_parked();
        let drafts = view.read_with(&*vcx, |v, _| v.question_drafts.get("q-m3-2").cloned());
        let drafts = drafts.expect("末题选中后应已提交答案");
        assert_eq!(
            drafts.get("env").map(String::as_str),
            Some("Staging (Recommended)")
        );
        assert_eq!(drafts.get("note").map(String::as_str), Some("Auto"));

        // 3. 限流横幅 + 失败回合 + 后续成功回合使旧错误自动标 is_stale = true
        mgr.apply_driver_events_batch(
            &created.id,
            vec![
                DriverEvent::InteractionResolved {
                    request_id: "q-m3-2".into(),
                    summary_text: None,
                    denied: false,
                    record: None,
                },
                DriverEvent::RateLimited {
                    message: "Rate limited, retrying in 5s".into(),
                    retry_attempt: Some(1),
                    max_attempts: Some(3),
                    details: None,
                    retry_at_ms: None,
                    server_busy: false,
                },
            ],
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });
        // orca：限流走活动行（种类 · 重试中（第几次 / 共几次）），原始消息放悬停提示
        let rate_kind = crate::i18n::t("agentSession", "retryKindRateLimited");
        assert!(
            view.read_with(&*vcx, |v, _| v.cached_rows.iter().any(|r| matches!(
                r,
                TimelineRow::ActivityLine { label, tooltip, .. }
                    if label.contains(rate_kind)
                        && label.contains("1/3")
                        && tooltip.as_deref() == Some("Rate limited, retrying in 5s")
            )))
        );

        // 回合 1 失败并记录错误，随后回合 2 成功完成 → 回合 1 的错误通知应变为 is_stale = true
        mgr.apply_driver_events_batch(
            &created.id,
            vec![
                DriverEvent::StructuredNotice {
                    level: NoticeLevel::Error,
                    kind: NoticeKind::RateLimited,
                    text: "Too many requests".into(),
                    details: Some("HTTP 429 body".into()),
                    action: Some(NoticeAction::Retry),
                },
                DriverEvent::TurnCompleted {
                    outcome: TurnOutcome::Failed,
                    error: None,
                    cost_usd: None,
                    now_ms: 2000,
                },
                DriverEvent::TurnStarted {
                    turn_id: "t-m3-2".into(),
                    user_submission: Some(ComposerSubmission {
                        text: "retry".into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 3000,
                },
                DriverEvent::TextDelta {
                    item_id: "a-ok".into(),
                    delta: "成功完成".into(),
                },
                DriverEvent::TurnCompleted {
                    outcome: TurnOutcome::Completed,
                    error: None,
                    cost_usd: None,
                    now_ms: 4000,
                },
            ],
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });
        let rows = view.read_with(&*vcx, |v, _| (*v.cached_rows).clone());
        assert!(
            rows.iter().any(|r| matches!(
                r,
                TimelineRow::SystemNotice {
                    notice_kind: NoticeKind::ApprovalDecision,
                    ..
                }
            )),
            "审批结束后应在时间线留下紧凑决策记录"
        );
        assert!(
            rows.iter().any(|r| matches!(
                r,
                TimelineRow::SystemNotice {
                    notice_kind: NoticeKind::RateLimited,
                    is_stale: true,
                    ..
                }
            )),
            "后续回合成功后，先前错误通知应标记为 is_stale 变灰"
        );
    }

    /// M4 验收（一）：
    /// 1. `@` 文件补全生成不可编辑 `file:` 行内原子 pill 并记入最近使用列表；
    /// 2. 粘贴 ≥ 32 KiB 长纯文本自动落临时文件并转为 `paste:` 行内原子 pill；
    /// 3. 250ms 防抖自动落盘草稿，重建 `AgentSessionView` 时文本与所有行内 pill 完整还原；
    /// 4. 提交发送时把 `paste:` 展开回原文、把 `file:` 写入 `FileMention` 附件，并清空草稿。
    #[gpui::test]
    fn m4_行内pill_长粘贴转文件与草稿持久化还原验收(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::ClipboardItem;
        use mt_app_core::agent_session::{AgentDriverKind, DriverEvent};
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(toast::init);

        let root_dir = std::env::temp_dir().join(format!(
            "mini-term-m4-pill-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(root_dir.join("src"));
        std::fs::write(root_dir.join("src/main.rs"), "fn main() {}\n").unwrap();

        let root_str = root_dir.to_string_lossy().into_owned();
        let config = mt_config::AppConfig {
            projects: vec![mt_config::ProjectConfig::new("p1", "m4-proj", &root_str)],
            last_active_project_id: Some("p1".into()),
            ..Default::default()
        };
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: root_dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });

        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });

        // 1. 预置项目文件清单，输入 `@main` 触发文件补全并确认插入行内 file pill
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.project_files = Some(vec!["src/main.rs".into(), "README.md".into()]);
                v.composer_input.update(cx, |inp, cx| {
                    inp.set_value("请检查 @main", window, cx);
                    let end = inp.value().len();
                    inp.set_selected_range(end..end, cx);
                });
                v.refresh_completion(window, cx);
                assert!(
                    v.completion
                        .as_ref()
                        .is_some_and(|p| p.kind == CompletionKind::File && !p.items.is_empty()),
                    "@main 应命中 src/main.rs"
                );
                v.apply_completion(0, window, cx);
            });
            let _ = window.draw(cx);
        });
        assert!(
            view.read_with(&*vcx, |v, cx| v
                .composer_input
                .read(cx)
                .tokens()
                .iter()
                .any(|sp| sp.token().id().as_ref() == "file:src/main.rs")),
            "补全确认后应写入 file:src/main.rs 原子 InlineToken"
        );
        assert_eq!(
            view.read_with(&*vcx, |v, _| v.recent_files.clone()),
            vec!["src/main.rs".to_string()]
        );

        // 2. 粘贴 >= 32 KiB 纯文本 → 自动转临时文件 + paste: 行内原子 pill
        let huge_text = format!("{}\nTAIL_MARKER_M4", "log line 0123456789\n".repeat(2000));
        assert!(huge_text.len() >= LARGE_PASTE_THRESHOLD_BYTES);
        vcx.update(|window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(huge_text.clone()));
            view.update(cx, |v, cx| {
                let consumed = v.try_paste_clipboard_attachment(window, cx);
                assert!(
                    consumed,
                    "超过 32KiB 的纯文本粘贴应被拦截转为 PastedText pill"
                );
            });
            let _ = window.draw(cx);
        });
        let paste_token_path = view.read_with(&*vcx, |v, cx| {
            v.composer_input.read(cx).tokens().iter().find_map(|sp| {
                match decode_pill_token_id(sp.token().id().as_ref()) {
                    Some(InlinePillKind::PastedText { path, .. }) => Some(path),
                    _ => None,
                }
            })
        });
        assert!(
            paste_token_path.is_some(),
            "粘贴 32KiB+ 文本后应存在 paste: 原子 token"
        );

        // 3. 推进时钟 300ms 触发 250ms 防抖保存草稿，再新建视图验证草稿与两枚 pill 原样还原
        vcx.background_executor
            .advance_clock(Duration::from_millis(300));
        vcx.run_until_parked();
        assert!(
            mgr.load_draft(&created.id).is_some(),
            "250ms 防抖后应已写入草稿缓存"
        );

        let (restored_view, vcx2) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        vcx2.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert_eq!(
            restored_view.read_with(&*vcx2, |v, cx| v.composer_input.read(cx).tokens().len()),
            2,
            "新建视图应从草稿还原 file + paste 两枚行内 pill"
        );

        // 4. 在运行态中排队提交（不会尝试拉起真 CLI），校验序列化后的文本展开了大粘贴且附带 FileMention，且草稿被清空
        mgr.apply_driver_events_batch(
            &created.id,
            vec![DriverEvent::TurnStarted {
                turn_id: "t-busy".into(),
                user_submission: Some(ComposerSubmission {
                    text: "running".into(),
                    attachments: vec![],
                    steer: false,
                    reply_to: None,
                }),
                now_ms: 1000,
            }],
        );
        vcx2.update(|window, cx| {
            restored_view.update(cx, |v, cx| {
                v.submit_composer(false, window, cx);
            });
            let _ = window.draw(cx);
        });
        let snap = mgr.snapshot(&created.id).unwrap();
        assert_eq!(snap.queued_prompts.len(), 1);
        assert!(
            !snap.queued_prompts[0].text.contains("TAIL_MARKER_M4"),
            "长粘贴不展开进正文（orca R2#3）"
        );
        assert!(
            snap.queued_prompts[0].attachments.iter().any(|a| matches!(
                a,
                MessageAttachment::FileMention { path, .. }
                    if Some(path) == paste_token_path.as_ref()
            )),
            "长粘贴作为文件附件只给路径"
        );
        assert!(
            snap.queued_prompts[0]
                .attachments
                .iter()
                .any(|a| matches!(a, MessageAttachment::FileMention { display, .. } if display == "src/main.rs")),
            "提交序列化应补充 FileMention 附件"
        );
        assert!(
            mgr.load_draft(&created.id).is_none(),
            "发送后应清空已保存草稿"
        );

        if let Some(p) = paste_token_path {
            let _ = std::fs::remove_file(p);
        }
        let _ = std::fs::remove_dir_all(&root_dir);
    }

    /// M4 验收（二）：
    /// 1. 上下文环（D7 用量分级色 + 150ms 悬停浮卡）、合并模型·effort 弹窗、权限模式弹窗与极窄屏溢出菜单渲染零 panic；
    /// 2. 排队卡编辑 / 重排 / 失败暂停与恢复全流程；
    /// B4：补全菜单（参数提示、Tab 只补全、句首 Enter 直接发出、句中只补全、`$` 只对 Codex）、
    /// 宿主斜杠命令（参数不对报在提示条里、草稿留着；`/model` 打开弹层）、粘贴去隐藏字符。
    #[gpui::test]
    fn b4_补全菜单宿主命令与提示条(cx: &mut gpui::TestAppContext) {
        use mt_app_core::agent_session::{
            AgentDriverKind, ComposerNoticeKind, DriverEvent, SlashCommandOption,
        };
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(toast::init);
        let config = mt_config::AppConfig::default();
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        // 回合进行中：Enter 发出的东西进队列，不必真起 CLI 就能看到「发出」了什么
        mgr.apply_driver_events_batch(
            &created.id,
            vec![
                DriverEvent::CommandsUpdated(vec![
                    SlashCommandOption {
                        name: "compact".into(),
                        description: "Compact context".into(),
                        builtin: true,
                        argument_hint: "[instructions]".into(),
                        ..Default::default()
                    },
                    SlashCommandOption {
                        name: "clear".into(),
                        description: "Clear".into(),
                        builtin: true,
                        ..Default::default()
                    },
                ]),
                DriverEvent::TurnStarted {
                    turn_id: "t1".into(),
                    user_submission: Some(ComposerSubmission {
                        text: "第一问".into(),
                        ..ComposerSubmission::default()
                    }),
                    now_ms: 1000,
                },
            ],
        );
        let type_text = |text: &'static str| {
            move |v: &mut AgentSessionView,
                  window: &mut Window,
                  cx: &mut Context<AgentSessionView>| {
                v.composer_input.update(cx, |inp, cx| {
                    inp.set_value(text, window, cx);
                    inp.set_selected_range(text.len()..text.len(), cx);
                });
                v.refresh_completion(window, cx);
            }
        };

        // 1. 句首 `/comp`：命令带参数提示、可派发；菜单画出来
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| type_text("/comp")(v, window, cx));
            let _ = window.draw(cx);
        });
        let popup = view.read_with(&*vcx, |v, _| v.completion.clone()).unwrap();
        let idx = popup
            .items
            .iter()
            .position(|it| it.label == "/compact")
            .unwrap();
        assert_eq!(popup.items[idx].argument_hint, "[instructions]");
        assert_eq!(
            popup.items[idx].action,
            CompletionAction::ProviderCommand {
                name: "compact".into(),
                dispatch: true
            }
        );
        assert!(vcx.debug_bounds("agent-completion-menu").is_some());

        // 2. Tab 只补全成 `/compact `
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.apply_completion_with(idx, false, window, cx));
        });
        let val = view.read_with(&*vcx, |v, cx| v.composer_input.read(cx).value().to_string());
        assert_eq!(val, "/compact ");
        assert!(mgr.snapshot(&created.id).unwrap().queued_prompts.is_empty());

        // 3. 句首 Enter：直接发出（运行中 → 进队列）
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                type_text("/comp")(v, window, cx);
                let idx = v
                    .completion
                    .as_ref()
                    .and_then(|p| p.items.iter().position(|it| it.label == "/compact"))
                    .unwrap();
                v.apply_completion(idx, window, cx);
            });
        });
        let snap = mgr.snapshot(&created.id).unwrap();
        assert_eq!(snap.queued_prompts.len(), 1);
        assert_eq!(snap.queued_prompts[0].text, "/compact");

        // 4. 句中 `/`：命令照列但只补全；Claude 上 `$` 不弹
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                type_text("先 /comp")(v, window, cx);
                let popup = v.completion.as_ref().unwrap();
                let item = popup
                    .items
                    .iter()
                    .find(|it| it.label == "/compact")
                    .unwrap();
                assert_eq!(
                    item.action,
                    CompletionAction::ProviderCommand {
                        name: "compact".into(),
                        dispatch: false
                    }
                );
                type_text("use $tdd")(v, window, cx);
                assert!(v.completion.is_none(), "Claude 的技能前缀不是 `$`");
            });
        });

        // 5. 宿主命令：参数不对 → 提示条报错、草稿留着；`/model` → 打开模型弹层、清空草稿
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                type_text("/model nope")(v, window, cx);
                v.completion = None;
                v.handle_composer_enter_action(false, false, window, cx);
                assert_eq!(v.composer_input.read(cx).value(), "/model nope");
                assert!(
                    v.composer_notices
                        .ordered()
                        .iter()
                        .any(|n| n.kind == ComposerNoticeKind::CommandError)
                );
            });
            let _ = window.draw(cx);
        });
        assert!(vcx.debug_bounds("agent-composer-notices").is_some());
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                type_text("/model")(v, window, cx);
                v.completion = None;
                v.handle_composer_enter_action(false, false, window, cx);
                assert!(v.model_popover_open);
                assert_eq!(v.composer_input.read(cx).value(), "");
                // 宿主命令成功：旧的命令错误随之清掉（orca 每次命令有结果都 onError(error|null)）
                assert!(
                    !v.composer_notices
                        .ordered()
                        .iter()
                        .any(|n| n.kind == ComposerNoticeKind::CommandError),
                    "成功的宿主命令清掉旧错误"
                );
            });
        });
        assert_eq!(
            mgr.snapshot(&created.id).unwrap().queued_prompts.len(),
            1,
            "宿主命令不发给 agent"
        );

        // 6. 粘贴去掉隐藏字符并提示；草稿删光后这条提示跟着消失
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.model_popover_open = false;
                v.focus_composer(window, cx);
            });
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                "a\u{200B}b\u{202E}c".into(),
            ));
            view.update(cx, |v, cx| {
                assert!(v.try_paste_clipboard_attachment(window, cx));
                assert_eq!(v.composer_input.read(cx).value(), "abc");
                assert!(v.composer_notices.ordered().iter().any(|n| n.kind
                    == ComposerNoticeKind::HiddenCharacters
                    && n.text.contains('2')));
                v.composer_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
            });
        });
        vcx.run_until_parked();
        let kinds: Vec<ComposerNoticeKind> = view.read_with(&*vcx, |v, _| {
            v.composer_notices
                .ordered()
                .iter()
                .map(|n| n.kind)
                .collect()
        });
        // 隐藏字符提示随草稿清空消失；第 5 步的命令错误已被之后成功的 `/model` 清掉
        assert!(kinds.is_empty(), "{kinds:?}");
    }

    /// B4：非图片文件作为行内文件 pill 插到光标处、读不到的报在提示条里（R2#15 / R2#27）；
    /// 「Add to chat」整段引用且不丢已有 pill（R2#6）；草稿恢复带回回复对象与原消息（R2#25）。
    #[gpui::test]
    fn b4_附件转行内pill与回复对象随草稿恢复(cx: &mut gpui::TestAppContext) {
        use mt_app_core::agent_session::{AgentDriverKind, ComposerNoticeKind};
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(toast::init);
        let root = std::env::temp_dir().join(format!("mt-b4-attach-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&root);
        std::fs::write(root.join("notes.txt"), "hello").unwrap();
        let config = mt_config::AppConfig::default();
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: root.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.attach_external_paths(&[root.join("notes.txt")], window, cx);
                assert!(v.attachments.is_empty(), "非图片不进附件条");
                let tokens = v.composer_input.read(cx).tokens();
                assert_eq!(tokens.len(), 1);
                assert_eq!(
                    decode_pill_token_id(tokens[0].token().id().as_ref()),
                    Some(InlinePillKind::File {
                        rel_path: "notes.txt".into()
                    })
                );
                v.attach_external_paths(&[root.join("gone.txt")], window, cx);
                assert!(
                    v.composer_notices
                        .ordered()
                        .iter()
                        .any(|n| n.kind == ComposerNoticeKind::Attachment)
                );
                assert_eq!(v.composer_input.read(cx).tokens().len(), 1);

                v.append_quote_to_composer("甲\n\n乙", window, cx);
                let value = v.composer_input.read(cx).value().to_string();
                assert!(value.ends_with("\n\n> 甲\n>\n> 乙\n\n"), "{value:?}");
                assert_eq!(
                    v.composer_input.read(cx).tokens().len(),
                    1,
                    "引用不冲掉已有 pill"
                );

                v.start_reply_quote(
                    "assistant".into(),
                    "原回答".into(),
                    Some("1-a1".into()),
                    window,
                    cx,
                );
            });
        });
        vcx.background_executor
            .advance_clock(Duration::from_millis(300));
        vcx.run_until_parked();
        let draft = mgr.load_draft(&created.id).unwrap();
        assert_eq!(draft.reply_author.as_deref(), Some("assistant"));
        assert_eq!(draft.reply_message_id.as_deref(), Some("1-a1"));

        let (restored, vcx2) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        vcx2.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let quote = restored
            .read_with(&*vcx2, |v, _| v.reply_quote.clone())
            .unwrap();
        assert_eq!(quote.author, "assistant");
        assert_eq!(quote.message_id.as_deref(), Some("1-a1"));
        assert!(
            vcx2.debug_bounds("agent-reply-strip").is_some(),
            "回复条画在输入卡里"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// B0 E2E：面板很矮、dock 里只有输入框时，输入卡不能被截掉（矮于时间线最小高度时让出最小高度、
    /// 再不行 dock 整体滚动）；面板恰在 192px 时空态的图标与标题不被输入框盖住。
    #[gpui::test]
    fn b4_矮面板只有输入框时输入卡不被截掉(cx: &mut gpui::TestAppContext) {
        use mt_app_core::agent_session::AgentDriverKind;
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(toast::init);
        let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        for window_h in [150.0_f32, 170.0, 192.0, 260.0] {
            vcx.simulate_resize(gpui::size(gpui::px(520.0), gpui::px(window_h)));
            for _ in 0..10 {
                vcx.update(|window, cx| {
                    view.update(cx, |v, cx| v.refresh_rows_now(cx));
                    let _ = window.draw(cx);
                });
                vcx.run_until_parked();
            }
            let card = vcx
                .debug_bounds("agent-composer-card")
                .expect("输入卡画出来了");
            let level = view.read_with(vcx, |v, _| v.dock_fit.level());
            assert!(
                card.bottom().as_f32() <= window_h + 0.5 || level.dock_scrolls(),
                "{window_h}px：输入卡底边在窗口里，或 dock 已整体可滚（{card:?}，{level:?}）"
            );
            assert!(
                card.top().as_f32() >= -0.5 || level.dock_scrolls(),
                "{window_h}px：输入卡顶边没被顶出窗口（{card:?}，{level:?}）"
            );
            if window_h >= 192.0
                && let Some(title) = vcx.debug_bounds("agent-empty-title")
            {
                assert!(
                    title.bottom() <= card.top() + gpui::px(0.5),
                    "{window_h}px：空态标题不被输入卡盖住（{title:?} / {card:?}）"
                );
                assert!(
                    title.top().as_f32() >= -0.5,
                    "{window_h}px：空态标题没被顶出 {title:?}"
                );
            }
        }
    }

    /// B4：按住 Ctrl 满 150ms 主圆钮改形（不满不改、松开还原）；不支持插话的 agent（Claude）运行中
    /// Ctrl+Enter = 打断并发送：消息挪到队首、记下「打断后发它」、会话进入停止中。
    #[gpui::test]
    fn b4_按住ctrl改形与不支持插话时打断并发送(cx: &mut gpui::TestAppContext) {
        use mt_app_core::agent_session::{AgentDriverKind, DriverEvent};
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(toast::init);
        let config = mt_config::AppConfig::default();
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        mgr.apply_driver_events_batch(
            &created.id,
            vec![DriverEvent::TurnStarted {
                turn_id: "t1".into(),
                user_submission: Some(ComposerSubmission {
                    text: "第一问".into(),
                    ..ComposerSubmission::default()
                }),
                now_ms: 1000,
            }],
        );
        let ctrl = gpui::ModifiersChangedEvent {
            modifiers: gpui::Modifiers::control(),
            capslock: Default::default(),
        };
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.focus_composer(window, cx);
                v.composer_input
                    .update(cx, |inp, cx| inp.set_value("插一句", window, cx));
                v.on_composer_modifiers_changed(&ctrl, cx);
                assert!(!v.steer_chord_held, "不满 150ms 不改形");
            });
            let _ = window.draw(cx);
        });
        vcx.background_executor
            .advance_clock(Duration::from_millis(200));
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            assert!(view.read(cx).steer_chord_held);
            let _ = window.draw(cx);
        });
        assert!(
            vcx.debug_bounds("agent-steer-preview-btn").is_some(),
            "按住 Ctrl 满 150ms 主圆钮改形"
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                // 加按 Shift：还原
                let shift = gpui::ModifiersChangedEvent {
                    modifiers: gpui::Modifiers::control_shift(),
                    capslock: Default::default(),
                };
                v.on_composer_modifiers_changed(&shift, cx);
                assert!(!v.steer_chord_held);
                // 默认「运行中 Enter 排队」：Ctrl+Enter = 插话；Claude 不支持插话 → 打断并发送
                v.handle_composer_enter_action(true, false, window, cx);
            });
            let _ = window.draw(cx);
        });
        let snap = mgr.snapshot(&created.id).unwrap();
        assert_eq!(snap.queued_prompts.len(), 1);
        assert_eq!(snap.queued_prompts[0].text, "插一句");
        assert_eq!(snap.send_after_interrupt, Some(snap.queued_prompts[0].id));
        assert_eq!(snap.status, AgentRunStatus::Stopping);
    }

    /// 3. 历史消息 ↑ / ↓ 取回与 Esc 优先级关闭浮层/取消编辑。
    #[gpui::test]
    fn m4_排队卡管理_历史取回_上下文环与模型effort弹窗验收(
        cx: &mut gpui::TestAppContext,
    ) {
        use mt_app_core::agent_session::{
            AgentDriverKind, AgentErrorInfo, DriverEvent, EffortOption, ModelOption, TurnOutcome,
        };
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(toast::init);

        let config = mt_config::AppConfig::default();
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::CodexAppServer,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: Some("claude-sonnet-4-6".into()),
            effort: Some("high".into()),
            permission_mode: PermissionMode::Plan,
            warm_connect: false,
            ephemeral: true,
        });
        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });

        // 注入模型/effort、D7 上下文用量（92% 红色告警）、以及一轮已完成历史 + 一个运行中回合
        mgr.apply_driver_events_batch(
            &created.id,
            vec![
                DriverEvent::Initialized {
                    cli_session_id: Some("cli-m4".into()),
                    model: Some("claude-sonnet-4-6".into()),
                    effort: Some("high".into()),
                    permission_mode: Some(PermissionMode::Plan),
                    models: vec![
                        ModelOption {
                            id: "claude-sonnet-4-6".into(),
                            resolved_id: None,
                            label: "Claude Sonnet 4.6".into(),
                            description: Some("Balanced".into()),
                            supported_efforts: vec![],
                            default_effort: None,
                            is_default: false,
                        },
                        ModelOption {
                            id: "claude-opus-4-6".into(),
                            resolved_id: None,
                            label: "Claude Opus 4.6".into(),
                            description: Some("Deep reasoning".into()),
                            supported_efforts: vec![],
                            default_effort: None,
                            is_default: false,
                        },
                    ],
                    efforts: vec![
                        EffortOption {
                            id: "low".into(),
                            label: "Low".into(),
                            description: None,
                        },
                        EffortOption {
                            id: "medium".into(),
                            label: "Medium".into(),
                            description: None,
                        },
                        EffortOption {
                            id: "high".into(),
                            label: "High".into(),
                            description: None,
                        },
                    ],
                    commands: vec![],
                    skills: vec![],
                },
                DriverEvent::UsageUpdated {
                    input_tokens: Some(120_000),
                    output_tokens: Some(8_500),
                    cache_read_tokens: Some(65_000),
                    turn_cost_usd: None,
                    total_cost_usd: Some(0.245),
                    context_used_tokens: Some(185_000),
                    context_window_tokens: Some(200_000),
                },
                DriverEvent::TurnStarted {
                    turn_id: "t1".into(),
                    user_submission: Some(ComposerSubmission {
                        text: "第一条历史提问".into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 1000,
                },
                DriverEvent::TurnCompleted {
                    outcome: TurnOutcome::Completed,
                    error: None,
                    cost_usd: None,
                    now_ms: 2000,
                },
                DriverEvent::TurnStarted {
                    turn_id: "t2".into(),
                    user_submission: Some(ComposerSubmission {
                        text: "第二条运行中提问".into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 3000,
                },
            ],
        );

        // 1. 运行中排队两条消息 → 重排 → 编辑并保存
        mgr.send_submission(
            &created.id,
            ComposerSubmission {
                text: "排队 A".into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        );
        mgr.send_submission(
            &created.id,
            ComposerSubmission {
                text: "排队 B".into(),
                attachments: vec![],
                steer: false,
                reply_to: None,
            },
        );

        let ids: Vec<u64> = mgr
            .snapshot(&created.id)
            .unwrap()
            .queued_prompts
            .iter()
            .map(|q| q.id)
            .collect();
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.refresh_rows_now(cx);
                // 拖拽重排：把 B 拖到 A 的位置
                let drag = composer::QueuedDrag::for_test(&created.id, ids[1], 1);
                v.drop_queued(&drag, 0, cx);
                // 用户自己的草稿与引用：排队消息在卡片里原地编辑，主输入框原样不动
                v.reply_quote = Some(ReplyQuote {
                    author: "assistant".into(),
                    excerpt: "我的引用".into(),
                    message_id: None,
                });
                v.composer_input
                    .update(cx, |inp, cx| inp.set_value("我的草稿", window, cx));
                v.begin_edit_queued(ids[1], window, cx);
                assert_eq!(v.editing_queued.as_ref().map(|(id, _)| *id), Some(ids[1]));
                assert_eq!(v.queue_edit_input.read(cx).value().as_ref(), "排队 B");
                assert_eq!(v.composer_input.read(cx).value().as_ref(), "我的草稿");
                // 命令不能存进队列：提示原因、编辑不退出
                v.queue_edit_input
                    .update(cx, |inp, cx| inp.set_value("/compact", window, cx));
                v.save_edit_queued(window, cx);
                assert!(v.editing_queued.is_some());
                assert!(v.queue_edit_error.is_some());
                v.queue_edit_input.update(cx, |inp, cx| {
                    inp.set_value("排队 B（已改）", window, cx);
                });
                v.save_edit_queued(window, cx);
                assert!(v.editing_queued.is_none());
                assert_eq!(v.composer_input.read(cx).value().as_ref(), "我的草稿");
                assert_eq!(
                    v.reply_quote.as_ref().map(|q| q.excerpt.as_str()),
                    Some("我的引用"),
                    "编辑排队消息不得清掉用户自己的回复引用"
                );
            });
            let _ = window.draw(cx);
        });
        let snap = mgr.snapshot(&created.id).unwrap();
        assert_eq!(snap.queued_prompts[0].text, "排队 B（已改）");
        assert_eq!(snap.queued_prompts[0].id, ids[1], "编辑按 id 写回原条目");
        assert_eq!(snap.queued_prompts[1].text, "排队 A");

        // 1.5 编辑中的队首不被回合收尾自动发出；编辑期间被删掉 → 保存时编辑内容退回输入框
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_edit_queued(ids[1], window, cx);
                v.queue_edit_input.update(cx, |inp, cx| {
                    inp.set_value("排队 B（再改）", window, cx);
                });
            });
            let _ = window.draw(cx);
        });
        mgr.apply_driver_events_batch(
            &created.id,
            vec![DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 4000,
            }],
        );
        let snap = mgr.snapshot(&created.id).unwrap();
        assert_eq!(snap.queued_prompts.len(), 2, "编辑中的那条不得被自动发出");
        assert_eq!(snap.turns.len(), 2);
        // 下一回合开跑（测试里没有真驱动：保持忙碌，删掉挡路的那条后不会触发真实发送）
        mgr.apply_driver_events_batch(
            &created.id,
            vec![DriverEvent::TurnStarted {
                turn_id: "t3".into(),
                user_submission: None,
                now_ms: 4100,
            }],
        );
        mgr.remove_queued_prompt(&created.id, ids[1]);
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.save_edit_queued(window, cx);
                assert!(v.editing_queued.is_none());
                assert_eq!(
                    v.composer_input.read(cx).value().as_ref(),
                    "我的草稿\n\n排队 B（再改）",
                    "编辑没能写回时原草稿与编辑内容都要留在输入框"
                );
                v.composer_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                v.reply_quote = None;
            });
            let _ = window.draw(cx);
        });
        let snap = mgr.snapshot(&created.id).unwrap();
        let texts: Vec<&str> = snap
            .queued_prompts
            .iter()
            .map(|q| q.text.as_str())
            .collect();
        assert_eq!(texts, vec!["排队 A"]);
        assert!(snap.queue_edit_hold.is_none());

        // 2. 上下文环 150ms 悬停展开浮卡 + 合并模型/effort 弹窗 + 权限模式弹窗 + 极窄屏溢出菜单绘制零 panic
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.on_context_ring_hover(true, cx));
            let _ = window.draw(cx);
        });
        vcx.background_executor
            .advance_clock(Duration::from_millis(200));
        vcx.run_until_parked();
        assert!(view.read_with(&*vcx, |v, _| v.context_popover_open));

        vcx.update(|window, cx| {
            let _ = window.draw(cx);
            view.update(cx, |v, cx| v.toggle_model_popover(window, cx));
            let _ = window.draw(cx);
            view.update(cx, |v, cx| v.toggle_mode_popover(window, cx));
            let _ = window.draw(cx);
            view.update(cx, |v, cx| {
                v.panel_width_px = 380.0;
                v.panel_width_cell.set(380.0);
                v.toggle_more_controls(cx);
            });
            let _ = window.draw(cx);
            // Esc 关闭浮层
            view.update(cx, |v, cx| {
                let esc = KeyDownEvent {
                    keystroke: gpui::Keystroke::parse("escape").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                };
                v.handle_composer_key_down(&esc, window, cx);
                assert!(!v.more_controls_open, "Esc 应优先关闭打开的浮层");
            });
        });

        // 3. 回合失败自动暂停队列 → 历史 ↑ / ↓ 取回最近消息
        mgr.apply_driver_events_batch(
            &created.id,
            vec![DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Failed,
                error: Some(AgentErrorInfo {
                    code: "test_err".into(),
                    message: "boom".into(),
                    auth_required: false,
                }),
                cost_usd: None,
                now_ms: 4000,
            }],
        );
        assert!(mgr.snapshot(&created.id).unwrap().queue_paused);

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.refresh_rows_now(cx);
                let up = KeyDownEvent {
                    keystroke: gpui::Keystroke::parse("up").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                };
                v.handle_composer_key_down(&up, window, cx);
                assert_eq!(
                    v.composer_input.read(cx).value().as_ref(),
                    "第二条运行中提问"
                );
                v.handle_composer_key_down(&up, window, cx);
                assert_eq!(v.composer_input.read(cx).value().as_ref(), "第一条历史提问");
                let down = KeyDownEvent {
                    keystroke: gpui::Keystroke::parse("down").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                };
                v.handle_composer_key_down(&down, window, cx);
                assert_eq!(
                    v.composer_input.read(cx).value().as_ref(),
                    "第二条运行中提问"
                );
                v.handle_composer_key_down(&down, window, cx);
                assert_eq!(v.composer_input.read(cx).value().as_ref(), "");
            });
            let _ = window.draw(cx);
        });
    }

    /// B0 功能缺陷修复验收（视图侧）：
    /// 1. 文字 + 位图同在剪贴板：两样都要（先插文字、再附图），截图落进数据目录下的保留目录；
    ///    走 Ctrl+V 键路径时同一次粘贴只附一张图（根节点按键与 `Paste` 动作不重复处理）；
    /// 2. 草稿里的图片文件已不在：挡住发送、草稿原样保留；
    /// 3. 自己发出的消息进了时间线才回到最新并恢复跟随，进排队不动滚动位置；
    /// 4. Effort 滑块聚焦后键盘可用（Home / End / ←→ / PageDown，对齐 orca）。
    #[gpui::test]
    fn b0_混合粘贴_缺图挡发送_发送后回到最新与effort键盘(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{ClipboardEntry, ClipboardItem, ClipboardString};
        use mt_app_core::agent_session::{
            AgentDriverKind, DriverEvent, EffortOption, ModelOption, TurnOutcome,
            is_pasted_image_path,
        };
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(toast::init);

        let config = mt_config::AppConfig::default();
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::CodexAppServer,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: Some("gpt-5".into()),
            effort: Some("high".into()),
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });

        // 一轮已完成的历史 + 一个运行中回合（保持忙碌：测试里没有真驱动，提交只会进排队）
        let effort = |id: &str, label: &str| EffortOption {
            id: id.into(),
            label: label.into(),
            description: None,
        };
        let user = |text: &str| ComposerSubmission {
            text: text.into(),
            attachments: vec![],
            steer: false,
            reply_to: None,
        };
        mgr.apply_driver_events_batch(
            &created.id,
            vec![
                DriverEvent::Initialized {
                    cli_session_id: Some("cli-b0".into()),
                    model: Some("gpt-5".into()),
                    effort: Some("high".into()),
                    permission_mode: Some(PermissionMode::Manual),
                    models: vec![ModelOption {
                        id: "gpt-5".into(),
                        resolved_id: None,
                        label: "GPT-5".into(),
                        description: None,
                        supported_efforts: vec![],
                        default_effort: None,
                        is_default: false,
                    }],
                    efforts: vec![
                        effort("low", "Low"),
                        effort("medium", "Medium"),
                        effort("high", "High"),
                    ],
                    commands: vec![],
                    skills: vec![],
                },
                DriverEvent::TurnStarted {
                    turn_id: "t1".into(),
                    user_submission: Some(user("第一问")),
                    now_ms: 1000,
                },
                DriverEvent::TextDelta {
                    item_id: "a1".into(),
                    delta: "第一答".into(),
                },
                DriverEvent::TurnCompleted {
                    outcome: TurnOutcome::Completed,
                    error: None,
                    cost_usd: None,
                    now_ms: 2000,
                },
                DriverEvent::TurnStarted {
                    turn_id: "t2".into(),
                    user_submission: Some(user("第二问")),
                    now_ms: 3000,
                },
            ],
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });

        // 1. 文字 + 位图：先插文字、再附图片，截图落在保留目录
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(2, 2, image::Rgba([10, 200, 30, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let mixed = ClipboardItem {
            entries: vec![
                ClipboardEntry::String(ClipboardString::new("看这张图".into())),
                ClipboardEntry::Image(gpui::Image::from_bytes(gpui::ImageFormat::Png, png)),
            ],
        };
        vcx.update(|window, cx| {
            cx.write_to_clipboard(mixed.clone());
            view.update(cx, |v, cx| v.focus_composer(window, cx));
            window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
        });
        vcx.run_until_parked();
        let (atts, text) = view.read_with(&*vcx, |v, cx| {
            (
                v.attachments.clone(),
                v.composer_input.read(cx).value().to_string(),
            )
        });
        // 文字之后是图片的「Image #1」chip（R1#18），与文字隔一个空格
        assert_eq!(
            text, "看这张图 [Image #1] ",
            "混合剪贴板里的文字也要贴进输入框"
        );
        assert_eq!(atts.len(), 1, "混合剪贴板里的位图也要附上");
        let MessageAttachment::LocalImage { path: kept, .. } = &atts[0] else {
            panic!("应附为本地图片");
        };
        let kept_path = PathBuf::from(kept);
        assert!(kept_path.is_file());
        assert_eq!(
            kept_path.parent(),
            Some(agent_paste_dir().as_path()),
            "截图应落在数据目录下的保留目录，而不是 24h 清理的系统临时目录"
        );
        assert!(is_pasted_image_path(kept));

        // 键路径（Ctrl/Cmd+V）：根节点按键处理消费了这次粘贴，`Paste` 动作不再重复附图
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.composer_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                v.attachments.clear();
            });
        });
        vcx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-v"
        });
        let (atts, text) = view.read_with(&*vcx, |v, cx| {
            (
                v.attachments.clone(),
                v.composer_input.read(cx).value().to_string(),
            )
        });
        assert_eq!(atts.len(), 1, "一次粘贴只附一张图");
        assert_eq!(text, "看这张图 [Image #1] ", "一次粘贴只插一遍文字");

        // 2. 图片文件已不在：挡住发送，草稿原样留着
        let gone = agent_paste_dir().join("mt-paste-gone-for-test.png");
        let _ = std::fs::remove_file(&gone);
        let queued_before = mgr.snapshot(&created.id).unwrap().queued_prompts.len();
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.attachments = vec![MessageAttachment::LocalImage {
                    path: gone.to_string_lossy().into_owned(),
                    name: "gone.png".into(),
                }];
                v.submit_composer(false, window, cx);
                assert_eq!(v.attachments.len(), 1, "被挡下时附件不清");
                assert_eq!(
                    v.composer_input.read(cx).value().as_ref(),
                    "看这张图 [Image #1] "
                );
            });
            // 缺图卡（粘贴图：只给移除）照常绘制
            let _ = window.draw(cx);
        });
        assert_eq!(
            mgr.snapshot(&created.id).unwrap().queued_prompts.len(),
            queued_before,
            "缺图时不得发出 / 排队"
        );
        let _ = std::fs::remove_file(&kept_path);

        // 3. 进排队不动滚动位置；进时间线回到最新并恢复跟随
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.attachments.clear();
                v.scroller_state.update(cx, |sc, cx| {
                    sc.scroll_to_item(0, cx);
                });
                assert!(!v.scroller_state.read(cx).is_following_tail());
                // 运行中、不插话：进排队
                v.submit_composer(false, window, cx);
                assert!(
                    !v.scroller_state.read(cx).is_following_tail(),
                    "进排队的消息还不在时间线里，不该把用户拉回底部"
                );
                v.follow_own_send(SubmissionRoute::Sent, cx);
                assert!(
                    v.scroller_state.read(cx).is_following_tail(),
                    "自己发出的消息进了时间线：回到最新并恢复跟随"
                );
            });
            let _ = window.draw(cx);
        });
        let snap = mgr.snapshot(&created.id).unwrap();
        assert_eq!(snap.queued_prompts.len(), queued_before + 1);
        assert_eq!(snap.queued_prompts.last().unwrap().text, "看这张图");

        // 4. Effort 滑块：打开弹窗、聚焦滑块后键盘换档
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.toggle_model_popover(window, cx));
            let _ = window.draw(cx);
            let focus = view.read(cx).effort_slider_focus.clone();
            focus.focus(window, cx);
            let _ = window.draw(cx);
        });
        let effort_now = || {
            mgr.snapshot(&created.id)
                .unwrap()
                .reasoning_effort
                .clone()
                .unwrap_or_default()
        };
        assert_eq!(effort_now(), "high");
        vcx.simulate_keystrokes("home");
        assert_eq!(effort_now(), "low", "Home 到首档");
        vcx.simulate_keystrokes("right");
        assert_eq!(effort_now(), "medium", "→ 进一档");
        vcx.simulate_keystrokes("end");
        assert_eq!(effort_now(), "high", "End 到末档");
        vcx.simulate_keystrokes("pagedown");
        assert_eq!(effort_now(), "medium", "PageDown 退一档");
        vcx.simulate_keystrokes("up");
        assert_eq!(effort_now(), "high", "↑ 进一档");
    }

    /// M5 验收：
    /// 1. 离开期间有新消息到达 → 切回激活后自动插入 `NewDivider` 并滚到它，开始输入立即消失；
    /// 2. 结构化引用回复（气泡顶部紧凑引用）与「Add to chat」追加 `> ` 引用；
    /// 3. 会话内查找条（Ctrl+F）匹配计数、上下循环跳转、高亮渲染与 Esc 关闭；
    /// 4. 右侧精简消息导航 rail 渲染与跳转；
    /// 5. 「回到此处（Rewind to here?）」浮层确认后截断对话并将原文填回主输入框。
    #[gpui::test]
    fn m5_new分隔线_引用回复_回到此处_会话内查找与导航rail验收(
        cx: &mut gpui::TestAppContext,
    ) {
        use mt_app_core::agent_session::{AgentDriverKind, DriverEvent, TurnOutcome};
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(toast::init);

        let root_dir = std::env::temp_dir().join(format!(
            "mini-term-m5-view-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&root_dir);
        std::fs::write(root_dir.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();

        let root_str = root_dir.to_string_lossy().into_owned();
        let config = mt_config::AppConfig {
            projects: vec![mt_config::ProjectConfig::new("p1", "m5-proj", &root_str)],
            last_active_project_id: Some("p1".into()),
            ..Default::default()
        };
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: root_dir.clone(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });

        let (_, vcx) = cx.add_window_view(|window, cx| {
            let v = store.update(cx, |s, cx| {
                s.open_agent_pane("p1", created.id.clone(), None, window, cx);
                s.agent_view(&created.id).unwrap().clone()
            });
            struct Host(Entity<AgentSessionView>);
            impl Render for Host {
                fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                    div().size_full().child(self.0.clone())
                }
            }
            Host(v)
        });
        let view = store.read_with(&*vcx, |s, _| s.agent_view(&created.id).unwrap().clone());

        // 1. 写入首轮含存在文件路径 Cargo.toml 的对话 + 带结构化引用的第 2 轮
        mgr.apply_driver_events_batch(
            &created.id,
            vec![
                DriverEvent::TurnStarted {
                    turn_id: "t1".into(),
                    user_submission: Some(ComposerSubmission {
                        text: "检查 Cargo.toml 中的关键词 alpha".into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 1000,
                },
                DriverEvent::TextDelta {
                    item_id: "a1".into(),
                    delta: "已检查 Cargo.toml 并找到 alpha 配置。".into(),
                },
                DriverEvent::TurnCompleted {
                    outcome: TurnOutcome::Completed,
                    error: None,
                    cost_usd: None,
                    now_ms: 2000,
                },
            ],
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });

        // 模拟切离当前项目（视图进入隐藏态），隐藏期间到达第 2 轮（带结构化 reply_to）
        vcx.update(|_window, cx| {
            store.update(cx, |s, _| {
                s.active_project_id = Some("other-project".into());
            });
        });
        mgr.apply_driver_events_batch(
            &created.id,
            vec![
                DriverEvent::TurnStarted {
                    turn_id: "t2".into(),
                    user_submission: Some(ComposerSubmission {
                        text: "继续处理 alpha 第二步".into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: Some(ReplyQuote {
                            author: "assistant".into(),
                            excerpt: "已检查 Cargo.toml".into(),
                            message_id: Some("1-a1".into()),
                        }),
                    }),
                    now_ms: 3000,
                },
                DriverEvent::TextDelta {
                    item_id: "a2".into(),
                    delta: "第二步已完成。".into(),
                },
                DriverEvent::TurnCompleted {
                    outcome: TurnOutcome::Completed,
                    error: None,
                    cost_usd: None,
                    now_ms: 4000,
                },
            ],
        );
        vcx.update(|window, cx| {
            // 视图处于隐藏态收到事件应标脏，随后切回项目并激活应出现 NEW 分隔线
            view.update(cx, |v, cx| {
                v.on_store_agent_event(false, window, cx);
                assert!(v.dirty_while_hidden);
            });
            store.update(cx, |s, _| {
                s.active_project_id = Some("p1".into());
            });
            view.update(cx, |v, cx| {
                v.on_activated(window, cx);
            });
            let _ = window.draw(cx);
        });
        assert!(
            view.read_with(&*vcx, |v, _| v
                .cached_rows
                .iter()
                .any(|r| matches!(r, TimelineRow::NewDivider { .. }))),
            "隐藏期间到达新消息后切回应展示 NEW 分隔线"
        );

        // 用户开始输入（或 Add to chat）后，NEW 分隔线应立刻消失
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.append_quote_to_composer("参考这句", window, cx);
            });
            let _ = window.draw(cx);
        });
        assert!(
            !view.read_with(&*vcx, |v, _| v
                .cached_rows
                .iter()
                .any(|r| matches!(r, TimelineRow::NewDivider { .. }))),
            "用户开始输入后 NEW 分隔线应消失"
        );
        assert!(view.read_with(&*vcx, |v, cx| {
            v.composer_input.read(cx).value().contains("> 参考这句")
        }));

        // 2. 会话内查找条（Ctrl+F）：搜索 `alpha` 应命中 3 行并支持上下跳转
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.open_chat_find_bar(window, cx);
                v.find_input.update(cx, |inp, cx| {
                    inp.set_value("alpha", window, cx);
                });
                v.recompute_find_matches(true, cx);
            });
            let _ = window.draw(cx);
        });
        let match_cnt = view.read_with(&*vcx, |v, _| v.find.hits.len());
        assert_eq!(match_cnt, 3, "两轮共 3 处 alpha（按出现次数计）");
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.step_find_match(1, cx);
                assert_eq!(v.find.current, 1);
                v.step_find_match(-1, cx);
                assert_eq!(v.find.current, 0);
                v.close_chat_find_bar(window, cx);
                assert!(!v.find_bar_open);
            });
            let _ = window.draw(cx);
        });

        // 3. 「回到此处（Rewind to here?）」：对第 2 轮打开弹窗并确认 → 截断到只剩第 1 轮，原文回填主输入框
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.open_rewind_here_dialog(2, false, cx);
            });
            let _ = window.draw(cx);
            view.update(cx, |v, cx| {
                v.execute_rewind_here(window, cx);
            });
        });
        // 截断（可能带 git 回滚）在 background executor 上跑，结果再回主线程回填输入框
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert_eq!(mgr.snapshot(&created.id).unwrap().turns.len(), 1);
        assert_eq!(
            view.read_with(&*vcx, |v, cx| v.composer_input.read(cx).value().to_string()),
            "继续处理 alpha 第二步"
        );
        assert_eq!(
            view.read_with(&*vcx, |v, _| v
                .reply_quote
                .as_ref()
                .map(|q| q.excerpt.clone())),
            Some("已检查 Cargo.toml".to_string())
        );

        let _ = std::fs::remove_dir_all(&root_dir);
    }

    // ─── B1：面板骨架（orca 对标）────────────────────────────────

    /// B1 测试公共装配：菜单层、toast 层、一个 Claude 会话视图。
    fn b1_view(
        cx: &mut gpui::TestAppContext,
    ) -> (
        Entity<AgentSessionView>,
        &mut gpui::VisualTestContext,
        Entity<AppStore>,
        Arc<AgentSessionManager>,
        AgentSessionId,
    ) {
        use mt_app_core::agent_session::AgentDriverKind;
        use mt_service::agent_session::CreateSessionRequest;

        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(toast::init);
        cx.update(crate::menu::init);
        let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mgr = store.read_with(cx, |s, _| s.agent_manager());
        let created = mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver: AgentDriverKind::ClaudeStream,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        });
        let id = created.id.clone();
        let (view, vcx) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        (view, vcx, store, mgr, id)
    }

    /// 一轮「用户提问 → 助手回答」的已完成回合。
    fn b1_finished_turn(
        mgr: &Arc<AgentSessionManager>,
        id: &AgentSessionId,
        user: &str,
        answer: &str,
    ) {
        use mt_app_core::agent_session::{DriverEvent, TurnOutcome};
        mgr.apply_driver_events_batch(
            id,
            vec![
                DriverEvent::TurnStarted {
                    turn_id: format!("t-{user}"),
                    user_submission: Some(ComposerSubmission {
                        text: user.into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 1000,
                },
                DriverEvent::TextDelta {
                    item_id: format!("a-{user}"),
                    delta: answer.into(),
                },
                DriverEvent::TurnCompleted {
                    outcome: TurnOutcome::Completed,
                    error: None,
                    cost_usd: None,
                    now_ms: 2000,
                },
            ],
        );
    }

    /// R5#3：消息导航 rail 的键盘操作走真实按键分发 —— 焦点在刻度栏上时 Home / ↓ / End 在全部消息
    /// 间移动并预览、Enter 跳转；消息多于刻度容量时 Alt+↓ 打开列表、筛选后 Enter 跳过去、Esc 关列表
    /// 并把焦点还给刻度栏。
    #[gpui::test]
    fn b6_消息导航rail键盘移动预览跳转与列表筛选(cx: &mut gpui::TestAppContext) {
        let (view, vcx, _store, mgr, id) = b1_view(cx);
        for n in 1..=3 {
            b1_finished_turn(&mgr, &id, &format!("问题 q{n}"), &format!("回答 a{n}"));
        }
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });
        let items = view.read_with(&*vcx, |v, _| v.rail_items());
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].text, "问题 q1");
        let ids: Vec<String> = items.iter().map(|i| i.message_id.clone()).collect();

        vcx.update(|window, cx| {
            let focus = view.read(cx).rail.focus.clone();
            focus.focus(window, cx);
            let _ = window.draw(cx);
        });
        let focus_and_preview = |vcx: &mut gpui::VisualTestContext| {
            view.read_with(&*vcx, |v, _| {
                (
                    v.rail.focus_id().map(str::to_string),
                    v.rail.preview_id().map(str::to_string),
                )
            })
        };
        vcx.simulate_keystrokes("home");
        assert_eq!(
            focus_and_preview(vcx),
            (Some(ids[0].clone()), Some(ids[0].clone()))
        );
        vcx.simulate_keystrokes("down");
        assert_eq!(focus_and_preview(vcx).0.as_deref(), Some(ids[1].as_str()));
        vcx.simulate_keystrokes("end");
        assert_eq!(focus_and_preview(vcx).0.as_deref(), Some(ids[2].as_str()));
        vcx.simulate_keystrokes("up");
        assert_eq!(focus_and_preview(vcx).0.as_deref(), Some(ids[1].as_str()));
        vcx.simulate_keystrokes("enter");
        assert_eq!(
            view.read_with(&*vcx, |v, _| v.rail.clicked_id().map(str::to_string)),
            Some(ids[1].clone()),
            "Enter 跳到键盘焦点那条"
        );
        assert!(
            view.read_with(&*vcx, |v, _| v.rail.preview_id().is_none()),
            "跳转收掉预览卡"
        );

        // 长会话：消息多于刻度容量（最多 20 根）→ 列表模式，Alt+↓ 打开列表并聚焦筛选框
        for n in 4..=30 {
            b1_finished_turn(&mgr, &id, &format!("问题 q{n}"), &format!("回答 a{n}"));
        }
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
            let focus = view.read(cx).rail.focus.clone();
            focus.focus(window, cx);
            let _ = window.draw(cx);
        });
        let items = view.read_with(&*vcx, |v, _| v.rail_items());
        assert_eq!(items.len(), 30);
        vcx.simulate_keystrokes("alt-down");
        assert_eq!(
            view.read_with(&*vcx, |v, _| v.rail.list_mode()),
            Some(rail::RailListMode::Focus)
        );
        assert!(vcx.update(|window, cx| {
            view.read(cx)
                .rail
                .filter
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        }));
        vcx.simulate_input("q27");
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.simulate_keystrokes("enter");
        assert_eq!(
            view.read_with(&*vcx, |v, _| v.rail.list_mode()),
            None,
            "选中后关列表"
        );
        assert_eq!(
            view.read_with(&*vcx, |v, _| v.rail.clicked_id().map(str::to_string)),
            Some(items[26].message_id.clone())
        );
        assert!(
            vcx.update(|window, cx| view.read(cx).rail.focus.is_focused(window)),
            "焦点还给刻度栏"
        );

        // Esc：有查询先清查询，再按一次关列表
        vcx.simulate_keystrokes("alt-down");
        vcx.simulate_input("zz");
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.simulate_keystrokes("escape");
        assert_eq!(
            view.read_with(&*vcx, |v, cx| v.rail.filter.read(cx).value().to_string()),
            ""
        );
        assert!(view.read_with(&*vcx, |v, _| v.rail.list_mode().is_some()));
        vcx.simulate_keystrokes("escape");
        assert_eq!(view.read_with(&*vcx, |v, _| v.rail.list_mode()), None);
        assert!(vcx.update(|window, cx| view.read(cx).rail.focus.is_focused(window)));
    }

    /// GUI 会话的 SSH 交互浮层：没有记录时什么都不挂；第一条记录到达时 store 建浮层，聊天视图
    /// 把它挂进右上角那一列（探针报上面板坐标、淡底取聊天画布色）；按钮状态带着条数与「在跑」；
    /// 打开后悬浮框真画出来，查找条开着时落在查找条下方。
    #[gpui::test]
    fn ssh交互记录到达后浮层挂进聊天区右上角(cx: &mut gpui::TestAppContext) {
        use crate::ssh_activity::wire::{FeedEvent, FeedOwner, Op, StartInfo};

        let (view, vcx, store, _mgr, id) = b1_view(cx);
        let draw = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|window, cx| {
                window.refresh();
                let _ = window.draw(cx);
            });
        };
        draw(vcx);
        assert!(
            store.read_with(&*vcx, |s, _| s.agent_ssh_activity(&id).is_none()),
            "没有过记录：不建浮层"
        );

        let ssh = vcx.update(|_, cx| {
            store
                .update(cx, |s, cx| s.ensure_agent_ssh_activity(&id, cx))
                .expect("会话还在，建得出浮层")
        });
        vcx.update(|_, cx| {
            ssh.update(cx, |ssh, cx| {
                ssh.apply(
                    vec![FeedEvent::Start {
                        owner: FeedOwner::Agent(std::sync::Arc::from(id.as_str())),
                        call: 1,
                        info: StartInfo {
                            op: Op::Exec,
                            connection: "prod".into(),
                            command: Some("uptime".into()),
                            cwd: None,
                            timeout_secs: None,
                            local_path: None,
                            remote_path: None,
                        },
                    }],
                    cx,
                )
            });
        });
        draw(vcx);
        let button = ssh.read_with(&*vcx, |ssh, _| ssh.button_state());
        assert_eq!(
            button.map(|b| (b.count, b.running, b.open)),
            Some((1, true, false))
        );
        let (pane, top, idle) = ssh.read_with(&*vcx, |ssh, _| ssh.mount_state_for_test());
        assert!(pane.is_some(), "聊天视图挂了浮层的探针");
        assert!(top.is_none(), "关着时不画悬浮框");
        assert!(idle.is_some(), "淡底取聊天画布色");

        // 打开：悬浮框画出来
        vcx.update(|window, cx| ssh.update(cx, |ssh, cx| ssh.toggle(window, cx)));
        draw(vcx);
        draw(vcx);
        let top_alone = ssh
            .read_with(&*vcx, |ssh, _| ssh.mount_state_for_test().1)
            .expect("打开后悬浮框画出来了");

        // 查找条开着时悬浮框排在它下方
        vcx.update(|window, cx| view.update(cx, |v, cx| v.open_chat_find_bar(window, cx)));
        draw(vcx);
        draw(vcx);
        let top_below_find = ssh
            .read_with(&*vcx, |ssh, _| ssh.mount_state_for_test().1)
            .expect("查找条开着时悬浮框照样在");
        assert!(
            top_below_find > top_alone,
            "查找条在上、悬浮框在下：{top_alone:?} → {top_below_find:?}"
        );
    }

    /// R5#4：会话内查找走真实按键分发 —— Ctrl+F（全局「终端内查找」键位）在聊天里打开查找条、
    /// 焦点进输入框；按出现次数计数，Markdown 正文按渲染文字的区间高亮；Enter / Shift+Enter
    /// 上下跳（首尾相接）；Esc 关闭并把焦点还给打开前的输入框。
    #[gpui::test]
    fn b6_会话内查找按键打开按次计数区间高亮跳转与关闭(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, vcx, _store, mgr, id) = b1_view(cx);
        vcx.update(|_, cx| {
            cx.bind_keys([gpui::KeyBinding::new("ctrl-f", crate::TerminalSearch, None)]);
        });
        b1_finished_turn(&mgr, &id, "alpha 与 Alpha", "**ALPHA** 结果");
        b1_finished_turn(&mgr, &id, "没有命中", "第二段 alpha");
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
            let composer = view.read(cx).composer_input.clone();
            composer.read(cx).focus_handle(cx).focus(window, cx);
            let _ = window.draw(cx);
        });

        vcx.simulate_keystrokes("ctrl-f");
        assert!(
            view.read_with(&*vcx, |v, _| v.find_bar_open),
            "Ctrl+F 在聊天里打开查找条"
        );
        assert!(vcx.update(|window, cx| {
            view.read(cx)
                .find_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        }));
        vcx.simulate_input("alpha");
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let (hits, user_seg) = view.read_with(&*vcx, |v, _| {
            let key = v
                .cached_rows
                .iter()
                .find_map(|r| match r {
                    TimelineRow::UserBubble { key, .. } => Some(key.clone()),
                    _ => None,
                })
                .unwrap();
            (v.find.hits.len(), format!("user-md-{key}"))
        });
        assert_eq!(
            hits, 4,
            "按出现次数：第一问 2 处、两段回答各 1 处（加粗不影响）"
        );
        let ranges = view
            .read_with(&*vcx, |v, _| v.find.prose_ranges(&user_seg))
            .unwrap();
        assert_eq!(
            ranges,
            vec![0..5, 10..15],
            "区间落在渲染文字上（「与」占 3 字节）"
        );
        assert_eq!(view.read_with(&*vcx, |v, _| v.find.current), 0);

        vcx.simulate_keystrokes("enter");
        assert_eq!(
            view.read_with(&*vcx, |v, _| v.find.current),
            1,
            "Enter 下一处"
        );
        vcx.simulate_keystrokes("shift-enter");
        vcx.simulate_keystrokes("shift-enter");
        assert_eq!(
            view.read_with(&*vcx, |v, _| v.find.current),
            3,
            "Shift+Enter 上一处，首尾相接"
        );

        vcx.simulate_keystrokes("escape");
        assert!(!view.read_with(&*vcx, |v, _| v.find_bar_open), "Esc 关闭");
        assert!(
            vcx.update(|window, cx| view
                .read(cx)
                .composer_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)),
            "焦点还给打开前的输入框"
        );
        assert!(view.read_with(&*vcx, |v, _| v.find.hits.is_empty()));
        // 查询词保留：再打开时还在
        vcx.simulate_keystrokes("ctrl-f");
        assert_eq!(
            view.read_with(&*vcx, |v, cx| v.find_input.read(cx).value().to_string()),
            "alpha"
        );
    }

    /// R4#42 / R4#43：子代理 sheet 与后台任务名册。sheet 打开后焦点进 sheet、Ctrl+F 不开查找
    /// （查找搜的是被盖住的主时间线）；Esc 先收切换器、再关 sheet 并把焦点还给打开前的输入框；
    /// sheet 正文 = Prompt + 子代理自己的时间线 + 结尾；名册列出在跑的子代理与后台命令，Stop 记「停止中」。
    #[gpui::test]
    fn b6_子代理sheet按键关闭与切换_名册列出后台任务(
        cx: &mut gpui::TestAppContext,
    ) {
        use mt_app_core::agent_session::{
            BackgroundTask, BackgroundTaskKind, DriverEvent, RosterKind, SubagentEnding,
            SubagentMeta, ToolCallMeta, ToolStatus, collect_roster,
        };
        let (view, vcx, _store, mgr, id) = b1_view(cx);
        vcx.update(|_, cx| {
            cx.bind_keys([gpui::KeyBinding::new("ctrl-f", crate::TerminalSearch, None)]);
        });
        let task = |item: &str, summary: &str, prompt: &str, start: i64| DriverEvent::ToolStarted {
            item_id: item.into(),
            name: "Task".into(),
            summary: summary.into(),
            input_json: format!(r#"{{"prompt":"{prompt}","description":"{summary}"}}"#),
            file_diff: None,
            started_at_ms: Some(start),
            parent_tool_use_id: None,
        };
        mgr.apply_driver_events_batch(
            &id,
            vec![
                DriverEvent::TurnStarted {
                    turn_id: "t-sub".into(),
                    user_submission: Some(ComposerSubmission {
                        text: "派两个子代理".into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 1000,
                },
                task("task-a", "Explore repo", "look at the repo", 1000),
                task("task-b", "Write tests", "write tests", 1100),
                DriverEvent::ToolMetaUpdated {
                    item_id: "task-a".into(),
                    meta: ToolCallMeta {
                        subagent: SubagentMeta {
                            role: Some("Explore".into()),
                            task_id: Some("ta".into()),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                },
                DriverEvent::SubagentContent {
                    parent_tool_use_id: "task-a".into(),
                    event: Box::new(DriverEvent::TextDelta {
                        item_id: "a-text".into(),
                        delta: "子代理正在看代码".into(),
                    }),
                },
                DriverEvent::ToolStarted {
                    item_id: "child-read".into(),
                    name: "Read".into(),
                    summary: "src/main.rs".into(),
                    input_json: r#"{"file_path":"src/main.rs"}"#.into(),
                    file_diff: None,
                    started_at_ms: Some(1200),
                    parent_tool_use_id: Some("task-a".into()),
                },
                DriverEvent::ToolCompleted {
                    item_id: "task-b".into(),
                    output_text: Some(
                        "[Subagent hand-back] done\n  tests written\nagentId: x".into(),
                    ),
                    file_diff: None,
                    status: ToolStatus::Completed,
                    exit_code: None,
                    duration_ms: Some(2000),
                },
                DriverEvent::BackgroundTaskUpdated(BackgroundTask {
                    task_id: "bash-1".into(),
                    kind: BackgroundTaskKind::Command,
                    description: "npm run dev".into(),
                    started_at_ms: 1000,
                    ..Default::default()
                }),
            ],
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.refresh_rows_now(cx);
                v.roster_open = true;
            });
            let _ = window.draw(cx);
            let composer = view.read(cx).composer_input.clone();
            composer.read(cx).focus_handle(cx).focus(window, cx);
            let _ = window.draw(cx);
        });

        // 名册：在跑的子代理 + 后台命令（已完成的子代理不在名册里）
        let roster = collect_roster(&mgr.snapshot(&id).unwrap());
        let kinds: Vec<(&str, RosterKind)> =
            roster.iter().map(|e| (e.id.as_str(), e.kind)).collect();
        assert_eq!(
            kinds,
            vec![
                ("task-a", RosterKind::Subagent),
                ("bash-1", RosterKind::Command)
            ]
        );

        // sheet 正文：Prompt + 自己的时间线；完成的那个有 Result
        let state = mgr.snapshot(&id).unwrap();
        let a = timeline::project_subagent_rows(&state, "task-a", 5000, &HashMap::new()).unwrap();
        assert_eq!(a.prompt.as_deref(), Some("look at the repo"));
        assert!(
            a.rows
                .iter()
                .any(|r| matches!(r, TimelineRow::WorkLog { .. })),
            "子代理自己的 Read 调用成行"
        );
        assert!(a.rows.iter().any(|r| matches!(
            r,
            TimelineRow::AssistantMessage { content, actions: None, .. } if content.contains("正在看代码")
        )));
        assert_eq!(a.ending, None, "还在跑、已有步骤：不收尾");
        let b = timeline::project_subagent_rows(&state, "task-b", 5000, &HashMap::new()).unwrap();
        assert_eq!(
            b.ending,
            Some(SubagentEnding::Reply("tests written".into()))
        );

        // 打开（↗ / 名册行）：焦点进 sheet，Ctrl+F 不开查找
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.open_subagent_sheet("task-a", window, cx));
            let _ = window.draw(cx);
        });
        assert!(vcx.update(|window, cx| view.read(cx).subagent_sheet.focus.is_focused(window)));
        vcx.simulate_keystrokes("ctrl-f");
        assert!(
            !view.read_with(&*vcx, |v, _| v.find_bar_open),
            "sheet 盖着时不开查找"
        );

        // Stop：记「停止中」，任务还在跑就一直记着
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.stop_background_task("ta".into(), cx));
            let _ = window.draw(cx);
        });
        assert!(view.read_with(&*vcx, |v, _| v.subagent_sheet.stopping.contains("ta")));

        // 切换器开着时 Esc 先收切换器，再按才关 sheet
        vcx.update(|window, cx| {
            view.update(cx, |v, _| v.subagent_sheet.switcher_open = true);
            let _ = window.draw(cx);
        });
        vcx.simulate_keystrokes("escape");
        assert!(view.read_with(&*vcx, |v, _| {
            !v.subagent_sheet.switcher_open && v.subagent_sheet.is_open()
        }));
        // 切到另一个子代理
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.open_subagent_sheet("task-b", window, cx));
            let _ = window.draw(cx);
        });
        assert_eq!(
            view.read_with(&*vcx, |v, _| v.subagent_sheet.open.clone())
                .as_deref(),
            Some("task-b")
        );
        vcx.simulate_keystrokes("escape");
        assert!(
            !view.read_with(&*vcx, |v, _| v.subagent_sheet.is_open()),
            "Esc 关 sheet"
        );
        assert!(
            vcx.update(|window, cx| view
                .read(cx)
                .composer_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)),
            "焦点还给打开前的输入框"
        );
        // 关上后 Ctrl+F 照常打开查找
        vcx.simulate_keystrokes("ctrl-f");
        assert!(view.read_with(&*vcx, |v, _| v.find_bar_open));
    }

    /// R5#12：⚙ 菜单 = 「文字大小 … N px」标签行 + 增大 / 减小 / 重置（执行后不关菜单、数值与禁用态
    /// 随之刷新）+ 宽度三选一（选完关菜单）。
    #[gpui::test]
    fn b1_齿轮菜单字号项不关菜单且数值刷新(cx: &mut gpui::TestAppContext) {
        let (view, vcx, store, _mgr, _id) = b1_view(cx);
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
            view.update(cx, |v, cx| v.open_chat_settings_menu(window, cx));
        });
        let text_size = t("agentSession", "textSizeLabel");
        let px_label = |n: u32| tr!("agentSession", "fontSizePx", size = n);
        let increase = t("agentSession", "increaseFontSize");
        let decrease = t("agentSession", "decreaseFontSize");
        let reset = t("agentSession", "fontSizeReset");
        let entries = vcx
            .update(|_, cx| crate::menu::open_entries_snapshot(cx))
            .unwrap();
        assert_eq!(entries[0], format!("# {text_size} | {}", px_label(13)));
        assert_eq!(entries[1], increase);
        assert_eq!(entries[2], decrease);
        assert_eq!(
            entries[3],
            format!("{reset} [disabled]"),
            "缺省字号时「重置」禁用"
        );
        assert_eq!(entries[4], "---");
        assert_eq!(entries[5], format!("# {}", t("agentSession", "widthLabel")));
        assert_eq!(entries.len(), 9);

        assert!(vcx.update(|window, cx| crate::menu::activate_open_item(increase, window, cx)));
        assert_eq!(store.read_with(&*vcx, |s, _| s.chat_font_size()), 14);
        assert!(
            vcx.update(|_, cx| crate::menu::is_open(cx)),
            "字号项执行后菜单不关"
        );
        let entries = vcx
            .update(|_, cx| crate::menu::open_entries_snapshot(cx))
            .unwrap();
        assert_eq!(entries[0], format!("# {text_size} | {}", px_label(14)));
        assert_eq!(entries[3], reset, "离开缺省后「重置」可用");

        assert!(vcx.update(|window, cx| crate::menu::activate_open_item(reset, window, cx)));
        assert_eq!(store.read_with(&*vcx, |s, _| s.chat_font_size()), 13);
        assert!(store.read_with(&*vcx, |s, _| s.config().chat_font_size.is_none()));

        let wide = t("agentSession", "widthWide");
        assert!(vcx.update(|window, cx| crate::menu::activate_open_item(wide, window, cx)));
        assert_eq!(
            store.read_with(&*vcx, |s, _| s.chat_content_width()),
            "wide"
        );
        assert!(
            !vcx.update(|_, cx| crate::menu::is_open(cx)),
            "宽度项选完关菜单"
        );
    }

    /// R5#24：焦点在面板里时 Ctrl+= / Ctrl+- / Ctrl+0 只改聊天字号（终端字号不动）。
    #[gpui::test]
    fn b1_面板内缩放快捷键只改聊天字号(cx: &mut gpui::TestAppContext) {
        let (view, vcx, store, _mgr, _id) = b1_view(cx);
        let terminal_before = store.read_with(&*vcx, |s, _| s.config().terminal_font_size);
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
            view.update(cx, |v, cx| v.focus_composer(window, cx));
        });
        let (zoom_in, zoom_out, zoom_reset) = if cfg!(target_os = "macos") {
            ("cmd-=", "cmd--", "cmd-0")
        } else {
            ("ctrl-=", "ctrl--", "ctrl-0")
        };
        vcx.simulate_keystrokes(zoom_in);
        vcx.simulate_keystrokes(zoom_in);
        assert_eq!(store.read_with(&*vcx, |s, _| s.chat_font_size()), 15);
        vcx.simulate_keystrokes(zoom_out);
        assert_eq!(store.read_with(&*vcx, |s, _| s.chat_font_size()), 14);
        vcx.simulate_keystrokes(zoom_reset);
        assert_eq!(store.read_with(&*vcx, |s, _| s.chat_font_size()), 13);
        assert_eq!(
            store.read_with(&*vcx, |s, _| s.config().terminal_font_size),
            terminal_before,
            "聊天面板里的缩放键不碰终端字号"
        );
        assert!(
            view.read_with(&*vcx, |v, cx| v.composer_input.read(cx).value().is_empty()),
            "缩放键不往输入框里打字"
        );
    }

    /// R5#27 / R1#37：焦点在时间线上时，可打印键转进输入框并聚焦；Backspace 只聚焦不删字。
    #[gpui::test]
    fn b1_时间线获焦时打字转入输入框(cx: &mut gpui::TestAppContext) {
        let (view, vcx, _store, mgr, id) = b1_view(cx);
        b1_finished_turn(&mgr, &id, "hello", "world");
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
            view.update(cx, |v, cx| v.timeline_focus.focus(window, cx));
        });
        vcx.simulate_keystrokes("a");
        let (text, composer_focused) = vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                (
                    v.composer_input.read(cx).value().to_string(),
                    v.composer_input
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window),
                )
            })
        });
        assert_eq!(text, "a");
        assert!(composer_focused, "打字后焦点落到输入框");

        vcx.update(|window, cx| view.update(cx, |v, cx| v.timeline_focus.focus(window, cx)));
        vcx.simulate_keystrokes("backspace");
        let (text, composer_focused) = vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                (
                    v.composer_input.read(cx).value().to_string(),
                    v.composer_input
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window),
                )
            })
        });
        assert_eq!(text, "a", "Backspace 只把焦点交给输入框，不删字");
        assert!(composer_focused);
    }

    /// R5#28：时间线获焦时 Home / End 滚到顶 / 回到最新（End 恢复跟随）。
    #[gpui::test]
    fn b1_阅读滚动键滚时间线(cx: &mut gpui::TestAppContext) {
        let (view, vcx, _store, mgr, id) = b1_view(cx);
        for i in 0..12 {
            b1_finished_turn(&mgr, &id, &format!("q{i}"), &"一段较长的回答。".repeat(20));
        }
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
            view.update(cx, |v, cx| v.timeline_focus.focus(window, cx));
        });
        assert!(view.read_with(&*vcx, |v, cx| v.scroller_state.read(cx).is_following_tail()));
        vcx.simulate_keystrokes("home");
        let (following, top) = view.read_with(&*vcx, |v, cx| {
            let sc = v.scroller_state.read(cx);
            (sc.is_following_tail(), sc.logical_scroll_top().item_ix)
        });
        assert!(!following, "Home 脱离跟随");
        assert_eq!(top, 0, "Home 滚到第一行");
        vcx.simulate_keystrokes("end");
        assert!(
            view.read_with(&*vcx, |v, cx| v.scroller_state.read(cx).is_following_tail()),
            "End 回到最新并恢复跟随"
        );
    }

    /// R4#1 / R1#39：待处理交互卡顶替整个输入框，草稿不丢；正打着草稿时卡片不抢默认按钮焦点
    /// （`yielded_to_draft`，Enter 不会误批准）；卡片离开后输入框回来、草稿还在。
    #[gpui::test]
    fn b1_交互卡顶替输入框且草稿不丢(cx: &mut gpui::TestAppContext) {
        use mt_app_core::agent_session::{ApprovalDetail, DriverEvent};
        let (view, vcx, _store, mgr, id) = b1_view(cx);
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
            view.update(cx, |v, cx| {
                v.composer_input
                    .update(cx, |inp, cx| inp.set_value("还没写完的草稿", window, cx));
                v.focus_composer(window, cx);
            });
        });
        mgr.apply_driver_events_batch(
            &id,
            vec![
                DriverEvent::TurnStarted {
                    turn_id: "t-card".into(),
                    user_submission: Some(ComposerSubmission {
                        text: "deploy".into(),
                        attachments: vec![],
                        steer: false,
                        reply_to: None,
                    }),
                    now_ms: 1000,
                },
                DriverEvent::InteractionRequested(PendingInteraction::ToolApproval {
                    request_id: "req-card".into(),
                    tool_use_id: None,
                    tool_name: "Bash".into(),
                    title: "Run".into(),
                    detail: ApprovalDetail::Command {
                        command: "echo hi".into(),
                        cwd: None,
                        reason: None,
                    },
                    suggestions: vec![],
                    decision_reason: None,
                    blocked_path: None,
                    available_decisions: Vec::new(),
                }),
            ],
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });
        let (yielded, card_focused, draft) = vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                (
                    v.interaction_card.yielded_to_draft,
                    v.interaction_card.card_focus.is_focused(window),
                    v.composer_input.read(cx).value().to_string(),
                )
            })
        });
        assert!(yielded, "正打着草稿：卡片让位，Enter 不批准");
        assert!(card_focused, "焦点交给卡片容器（输入框已被顶替）");
        assert_eq!(draft, "还没写完的草稿", "草稿留在输入框实体里");
        assert!(view.read_with(&*vcx, |v, _| v.card_was_shown), "交互卡在场");

        // 交互处理完：卡片离开，输入框回来并拿回焦点，草稿原样
        mgr.apply_driver_events_batch(
            &id,
            vec![DriverEvent::InteractionResolved {
                request_id: "req-card".into(),
                denied: true,
                summary_text: None,
                record: None,
            }],
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
            let _ = window.draw(cx);
        });
        let (draft, composer_focused) = vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                (
                    v.composer_input.read(cx).value().to_string(),
                    v.composer_input
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window),
                )
            })
        });
        assert_eq!(draft, "还没写完的草稿");
        assert!(composer_focused, "卡片离开后焦点回到输入框");
    }

    /// B1 × B3 合并口径：B3 审批卡顶替了写到一半的草稿时，Enter / Space 不按到默认项，焦点环不亮；
    /// 第一次 Tab 落到默认项 Allow 并亮焦点环（orca mid-draft）；面板里打字转入卡片的页脚回复框。
    #[gpui::test]
    fn 合并_顶替草稿的审批卡回车不批准且首次tab落到默认项(
        cx: &mut gpui::TestAppContext,
    ) {
        use mt_app_core::agent_session::{ApprovalDetail, DriverEvent};
        let (view, vcx, _store, mgr, id) = b1_view(cx);
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
            view.update(cx, |v, cx| {
                v.composer_input
                    .update(cx, |inp, cx| inp.set_value("半截草稿", window, cx));
                v.focus_composer(window, cx);
            });
        });
        mgr.apply_driver_events_batch(
            &id,
            vec![
                DriverEvent::TurnStarted {
                    turn_id: "t-mid".into(),
                    user_submission: None,
                    now_ms: 1000,
                },
                DriverEvent::InteractionRequested(PendingInteraction::ToolApproval {
                    request_id: "req-mid".into(),
                    tool_use_id: None,
                    tool_name: "Bash".into(),
                    title: "Run".into(),
                    detail: ApprovalDetail::Command {
                        command: "echo hi".into(),
                        cwd: None,
                        reason: None,
                    },
                    suggestions: vec![],
                    decision_reason: None,
                    blocked_path: None,
                    available_decisions: Vec::new(),
                }),
            ],
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });
        let key = |k: &'static str| KeyDownEvent {
            keystroke: gpui::Keystroke::parse(k).unwrap(),
            is_held: false,
            prefer_character_input: false,
        };
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                assert!(v.interaction_card.yielded_to_draft);
                assert!(!v.interaction_card.focus_visible, "让位时不亮焦点环");
                v.handle_interaction_key_down(&key("enter"), window, cx);
                assert!(
                    v.interaction_card.submitting_choice.is_none(),
                    "让位时 Enter 不批准"
                );
                assert!(v.interaction_card.yielded_to_draft);

                v.handle_interaction_key_down(&key("tab"), window, cx);
                assert!(!v.interaction_card.yielded_to_draft, "Tab 解除让位");
                assert_eq!(
                    v.interaction_card.focused_btn_idx, 0,
                    "第一次 Tab 落到默认项"
                );
                assert!(v.interaction_card.focus_visible);

                // 面板里打字转入卡片的页脚回复框，主输入框草稿不动
                v.redirect_typed_text("x", window, cx);
            });
        });
        let (reason, draft) = view.read_with(&*vcx, |v, cx| {
            (
                v.interaction_card.reason_input.read(cx).value().to_string(),
                v.composer_input.read(cx).value().to_string(),
            )
        });
        assert_eq!(reason, "x");
        assert_eq!(draft, "半截草稿");
    }

    /// R5#11 / R5#25 / R5#26：面板右键菜单 = 在聊天中查找 / 复制上下文 /（有 CLI 会话 ID 时）复制
    /// 会话 ID / 关闭标签页；复制上下文写进剪贴板的是交接摘录，复制会话 ID 写的是 CLI 会话 ID。
    #[gpui::test]
    fn b1_面板右键菜单复制上下文与会话id(cx: &mut gpui::TestAppContext) {
        use mt_app_core::agent_session::DriverEvent;
        let (view, vcx, _store, mgr, id) = b1_view(cx);
        // 还没有任何消息：复制上下文报「没有可用的聊天上下文」，剪贴板不动
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("sentinel".into()));
            view.update(cx, |v, cx| v.copy_session_context(window, cx));
        });
        assert_eq!(
            vcx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text())),
            Some("sentinel".to_string())
        );

        mgr.apply_driver_events_batch(
            &id,
            vec![DriverEvent::Initialized {
                cli_session_id: Some("cli-b1".into()),
                model: None,
                effort: None,
                permission_mode: None,
                models: vec![],
                efforts: vec![],
                commands: vec![],
                skills: vec![],
            }],
        );
        b1_finished_turn(&mgr, &id, "请检查 README", "已检查，没有问题。");
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });

        // 走时间线右键监听器的真实路径：视图正在 update 中打开菜单（曾双重借用 panic）
        let labels: Vec<String> = vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.show_pane_context_menu(gpui::point(px(10.0), px(10.0)), window, cx)
            });
            crate::menu::open_entries_snapshot(cx).unwrap()
        });
        assert_eq!(
            labels,
            vec![
                t("agentSession", "findInChat").to_string(),
                t("agentSession", "copyContext").to_string(),
                "---".to_string(),
                t("agentSession", "copySessionId").to_string(),
                "---".to_string(),
                t("agentSession", "closeTab").to_string(),
            ]
        );

        assert!(vcx.update(|window, cx| {
            crate::menu::activate_open_item(t("agentSession", "copyContext"), window, cx)
        }));
        let copied = vcx
            .update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()))
            .unwrap_or_default();
        assert!(
            copied.contains("请检查 README"),
            "上下文含用户消息：{copied}"
        );
        assert!(
            copied.contains("已检查，没有问题。"),
            "上下文含助手回答：{copied}"
        );

        vcx.update(|window, cx| {
            let entries = AgentSessionView::pane_menu_entries(&view, cx);
            crate::menu::show_with(
                gpui::point(px(10.0), px(10.0)),
                entries,
                pane_menu_options(),
                window,
                cx,
            );
        });
        assert!(vcx.update(|window, cx| {
            crate::menu::activate_open_item(t("agentSession", "copySessionId"), window, cx)
        }));
        assert_eq!(
            vcx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text())),
            Some("cli-b1".to_string())
        );
    }

    /// R5#10：贴底时不显示「回到最新」；往上滚超过 48px 显示，End 回到最新后收起。
    #[gpui::test]
    fn b1_回到最新按钮只在离底超过阈值时出现(cx: &mut gpui::TestAppContext) {
        let (view, vcx, _store, mgr, id) = b1_view(cx);
        for i in 0..12 {
            b1_finished_turn(&mgr, &id, &format!("q{i}"), &"一段较长的回答。".repeat(20));
        }
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
            let _ = window.draw(cx);
        });
        assert!(!view.read_with(&*vcx, |v, cx| v.scroller_state.read(cx).shows_jump_button()));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.scroller_state
                    .update(cx, |sc, cx| sc.scroll_by(-20.0, cx));
            });
            let _ = window.draw(cx);
        });
        assert!(
            !view.read_with(&*vcx, |v, cx| v.scroller_state.read(cx).shows_jump_button()),
            "离底 20px 还不显示"
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.scroller_state
                    .update(cx, |sc, cx| sc.scroll_by(-200.0, cx));
            });
            let _ = window.draw(cx);
        });
        assert!(view.read_with(&*vcx, |v, cx| v.scroller_state.read(cx).shows_jump_button()));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.scroller_state.update(cx, |sc, cx| sc.scroll_to_end(cx))
            });
            let _ = window.draw(cx);
        });
        assert!(!view.read_with(&*vcx, |v, cx| v.scroller_state.read(cx).shows_jump_button()));
    }

    /// 上下文窗口圆环与浮卡对齐 orca：
    /// - 未知窗口 / Unknown 态隐藏环（不按模型名瞎猜）；
    /// - 颜色仅中性弱色与 >=90% 红色两档（无 75% 琥珀档）；
    /// - 权威报告支持 >100% 不钳位读数、分类明细与按需加载分区；
    /// - 悬停 150ms 打开 / 移出 100ms 关闭、点击只打开不切换、右键关闭、Esc 取消挂起悬停、
    ///   收到 Unknown 自动归零浮卡态。
    #[gpui::test]
    fn context_ring_and_popover_parity_with_orca(cx: &mut gpui::TestAppContext) {
        use mt_app_core::agent_session::{ContextUsageCategory, ContextUsageUpdate, DriverEvent};

        let (view, vcx, _store, mgr, id) = b1_view(cx);
        let tokens = theme::ChatTokens::resolve_with(false, 100);

        // 1. 颜色仅两档：非临界为中性弱色，临界为红
        assert_eq!(context_ring::ring_color(false, tokens), tokens.text_muted);
        assert_eq!(context_ring::ring_color(true, tokens), tokens.error);
        assert_eq!(
            context_ring::progress_bar_color(false, tokens),
            tokens.text_strong
        );
        assert_eq!(context_ring::progress_bar_color(true, tokens), tokens.error);

        // 2. 即使设置了模型名但缺少真实窗口，也不猜窗口 → 隐藏圆环
        mgr.apply_driver_events_batch(
            &id,
            vec![
                DriverEvent::ModelChanged("claude-opus-4-6".into()),
                DriverEvent::ContextUsageUpdated(ContextUsageUpdate::Estimate {
                    used_tokens: 40_000,
                    window_tokens: None,
                }),
            ],
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
            let _ = window.draw(cx);
        });
        assert!(
            vcx.debug_bounds("agent-context-ring-btn").is_none(),
            "缺少窗口事实时不应猜测窗口渲染圆环"
        );

        // 3. 权威报告（含 >100%、counted + deferred 分类）→ 渲染圆环与 288px 浮卡
        mgr.apply_driver_events_batch(
            &id,
            vec![DriverEvent::ContextUsageUpdated(
                ContextUsageUpdate::Report {
                    used_tokens: 210_000,
                    window_tokens: 200_000,
                    percentage: Some(105),
                    categories: vec![
                        ContextUsageCategory {
                            name: "Messages".into(),
                            tokens: 180_000,
                            deferred: false,
                        },
                        ContextUsageCategory {
                            name: "System prompt".into(),
                            tokens: 30_000,
                            deferred: false,
                        },
                        ContextUsageCategory {
                            name: "MCP tools".into(),
                            tokens: 15_000,
                            deferred: true,
                        },
                    ],
                    auto_compact_at: Some(165_000),
                },
            )],
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
            let _ = window.draw(cx);
        });
        let ring_bounds = vcx
            .debug_bounds("agent-context-ring-btn")
            .expect("有权威报告后应渲染 28px 圆环按钮");
        assert!((ring_bounds.size.width - px(28.0)).abs() < px(0.5));
        assert!((ring_bounds.size.height - px(28.0)).abs() < px(0.5));

        // 4. 悬停不足 150ms 时按 Esc 取消挂起的悬停打开
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.on_context_ring_hover(true, cx));
            let _ = window.draw(cx);
        });
        vcx.background_executor
            .advance_clock(Duration::from_millis(80));
        vcx.run_until_parked();
        assert!(!view.read_with(&*vcx, |v, _| v.context_popover_open));

        vcx.update(|window, cx| {
            let esc = KeyDownEvent {
                keystroke: gpui::Keystroke::parse("escape").unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            view.update(cx, |v, cx| v.handle_composer_key_down(&esc, window, cx));
        });
        vcx.background_executor
            .advance_clock(Duration::from_millis(200));
        vcx.run_until_parked();
        assert!(
            !view.read_with(&*vcx, |v, _| v.context_popover_open),
            "Esc 应取消尚未触发的 150ms 悬停打开定时器"
        );

        // 5. 悬停满 150ms 展开 → 点击只打开不切换 → 移出 100ms 关闭
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.on_context_ring_hover(false, cx));
            view.update(cx, |v, cx| v.on_context_ring_hover(true, cx));
            let _ = window.draw(cx);
        });
        vcx.background_executor
            .advance_clock(Duration::from_millis(160));
        vcx.run_until_parked();
        assert!(view.read_with(&*vcx, |v, _| v.context_popover_open));

        vcx.update(|window, cx| {
            let _ = window.draw(cx);
            let _ = window.draw(cx);
            // 再次点击（open_context_popover）保持打开不误关
            view.update(cx, |v, cx| v.open_context_popover(cx));
        });
        assert!(
            view.read_with(&*vcx, |v, _| v.context_popover_open),
            "点击上下文环只打开不切换"
        );
        let pop_bounds = vcx
            .debug_bounds("agent-context-popover")
            .expect("展开后应渲染上下文详情浮卡");
        assert!((pop_bounds.size.width - px(288.0)).abs() < px(1.0));

        // 移出后 50ms 仍开着，满 100ms 后关闭
        vcx.update(|_window, cx| {
            view.update(cx, |v, cx| v.on_context_ring_hover(false, cx));
        });
        vcx.background_executor
            .advance_clock(Duration::from_millis(50));
        vcx.run_until_parked();
        assert!(view.read_with(&*vcx, |v, _| v.context_popover_open));
        vcx.background_executor
            .advance_clock(Duration::from_millis(70));
        vcx.run_until_parked();
        assert!(
            !view.read_with(&*vcx, |v, _| v.context_popover_open),
            "移出满 100ms 应关闭浮卡"
        );

        // 6. 打开后右键关闭；再次打开后收到 Unknown，下一帧自动归零浮卡态且隐藏圆环
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.open_context_popover(cx));
            assert!(view.read(cx).context_popover_open);
            view.update(cx, |v, cx| v.close_context_popover(cx));
            assert!(!view.read(cx).context_popover_open);
            view.update(cx, |v, cx| v.open_context_popover(cx));
            let _ = window.draw(cx);
        });
        mgr.apply_driver_events_batch(
            &id,
            vec![DriverEvent::ContextUsageUpdated(
                ContextUsageUpdate::Unknown {
                    clear_window: false,
                },
            )],
        );
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
            let _ = window.draw(cx);
        });
        assert!(!view.read_with(&*vcx, |v, _| v.context_popover_open));
        assert!(vcx.debug_bounds("agent-context-ring-btn").is_none());
    }
}
