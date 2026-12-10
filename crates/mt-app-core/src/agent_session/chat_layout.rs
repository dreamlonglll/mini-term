//! 原生聊天面板骨架的纯逻辑（B1，对标 orca native chat 的 appearance / dock / viewport）。
//!
//! 全部是无 GPUI 的数值与判定，视图层（`mt-app::agent_session`）每帧喂测量值进来、
//! 拿结论去排版。对照源（stablyai/orca @ 326470a4）：
//!
//! | 本模块 | orca |
//! |---|---|
//! | [`ChatTypeScale`] | `appearance/native-chat-appearance.css:1-19`、`native-chat-appearance-style.ts`（`nativeChatUiFontSize` / `resolveNativeChatFontSizes`） |
//! | [`chat_contrast_mix`] | `native-chat-appearance-style.ts::nativeChatContrastMix` |
//! | [`chat_font_size_for_action`] | `appearance/native-chat-font-size.ts::chatFontSizeForAction` |
//! | [`timeline_floor_px`] / [`DockFitState`] | `pane/dock/NativeChatDock.tsx`、`native-chat-dock-fit.ts`、`use-native-chat-dock-fit.ts` |
//! | [`shows_jump_to_latest`] / [`should_rearm_follow`] | `viewport/scroll/native-chat-autoscroll.ts` |
//! | [`reader_scroll_for_key`] | `viewport/scroll/native-chat-reader-scroll-input.ts`（键盘那一支） |
//! | [`root_key_route`] | `composer/focus/native-chat-root-key-routing.ts`、`native-chat-typing-redirect.ts` |
//! | [`transcript_inset_x_px`] | `native-chat-appearance-style.ts::nativeChatTranscriptOuterClass` |

use super::presentation::{CHAT_FONT_SIZE_DEFAULT, CHAT_FONT_SIZE_MAX, CHAT_FONT_SIZE_MIN};

// ─── 字号阶梯 ─────────────────────────────────────────────────

/// 代码字号（px）：独立设置，10–24，缺省 12（orca `codeFontSize`）。
pub const CHAT_CODE_FONT_SIZE_DEFAULT: u32 = 12;
pub const CHAT_CODE_FONT_SIZE_MIN: u32 = 10;
pub const CHAT_CODE_FONT_SIZE_MAX: u32 = 24;

/// 正文行高系数：1.2–2.2，步长 0.1，缺省 1.5（13px 时即 20px）。只作用于正文散文。
pub const CHAT_LINE_HEIGHT_DEFAULT: f32 = 1.5;
pub const CHAT_LINE_HEIGHT_MIN: f32 = 1.2;
pub const CHAT_LINE_HEIGHT_MAX: f32 = 2.2;
pub const CHAT_LINE_HEIGHT_STEP: f32 = 0.1;

/// 对比度：50–150，缺省 100（正文 = 前景 88%）。
pub const CHAT_CONTRAST_DEFAULT: u32 = 100;
pub const CHAT_CONTRAST_MIN: u32 = 50;
pub const CHAT_CONTRAST_MAX: u32 = 150;

/// 一套聊天字号阶梯与间距单位（px）。
///
/// orca 的公式（`native-chat-appearance.css`）：
/// - UI 字号：正文是缺省 13 时取 14，否则 clamp(正文, 12, 20)；
/// - `xs = min(正文, UI×12/14)`、`2xs = min(正文, UI×11/14)`、`3xs = max(9, UI×10/14)`；
/// - 代码字号独立；行高 = round(正文×20/13)，正文散文再按行高系数换算；
/// - **间距单位 = UI / 3.5**（UI 14px 时 4px），图标、间隙、行高都随它缩放。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChatTypeScale {
    pub body_px: f32,
    pub ui_px: f32,
    pub xs_px: f32,
    pub xxs_px: f32,
    pub xxxs_px: f32,
    pub code_px: f32,
    pub line_height_px: f32,
    pub prose_line_height_px: f32,
    /// Tailwind 的一个 spacing 单位（`--spacing`）。
    pub spacing_px: f32,
}

/// UI 字号：缺省 13 时保持 14px，其余跟随正文但限在 12–20（`nativeChatUiFontSize`）。
pub fn chat_ui_font_size(font_size: u32) -> f32 {
    if font_size == CHAT_FONT_SIZE_DEFAULT {
        14.0
    } else {
        (font_size as f32).clamp(12.0, 20.0)
    }
}

/// 行高系数归一：非有限值回缺省；两位小数后夹到 1.2–2.2（`normalizeLineHeight`）。
pub fn normalize_chat_line_height(value: f32) -> f32 {
    if !value.is_finite() {
        return CHAT_LINE_HEIGHT_DEFAULT;
    }
    let rounded = (value * 100.0).round() / 100.0;
    rounded.clamp(CHAT_LINE_HEIGHT_MIN, CHAT_LINE_HEIGHT_MAX)
}

impl ChatTypeScale {
    pub fn resolve(font_size: u32, code_font_size: u32, line_height: f32) -> Self {
        let font_size = font_size.clamp(CHAT_FONT_SIZE_MIN, CHAT_FONT_SIZE_MAX);
        let body = font_size as f32;
        let ui = chat_ui_font_size(font_size);
        let code = code_font_size.clamp(CHAT_CODE_FONT_SIZE_MIN, CHAT_CODE_FONT_SIZE_MAX) as f32;
        let line_height_px = (body * 20.0 / CHAT_FONT_SIZE_DEFAULT as f32).round();
        let line_height = normalize_chat_line_height(line_height);
        let prose_line_height_px = if (line_height - CHAT_LINE_HEIGHT_DEFAULT).abs() < f32::EPSILON
        {
            line_height_px
        } else {
            (body * line_height).round()
        };
        Self {
            body_px: body,
            ui_px: ui,
            xs_px: body.min(ui * 12.0 / 14.0),
            xxs_px: body.min(ui * 11.0 / 14.0),
            xxxs_px: (ui * 10.0 / 14.0).max(9.0),
            code_px: code,
            line_height_px,
            prose_line_height_px,
            spacing_px: ui / 3.5,
        }
    }

    /// `n` 个 Tailwind spacing 单位（`p-3` = 3 单位）换算成 px。
    pub fn space(self, units: f32) -> f32 {
        units * self.spacing_px
    }

    /// 以 UI 14px 为基准写的定值 px 按当前 UI 字号等比换算（= `px × spacing / 4`）。
    pub fn scaled(self, px_at_default: f32) -> f32 {
        px_at_default * self.spacing_px / 4.0
    }
}

/// 正文对前景的混比（百分比）：100 → 88%；50 → 亮 64% / 暗 56%；150 → 100%
/// （`nativeChatContrastMix`，两段线性）。
pub fn chat_contrast_mix(contrast: u32, light: bool) -> f32 {
    let value = (contrast as f32).clamp(CHAT_CONTRAST_MIN as f32, CHAT_CONTRAST_MAX as f32);
    let lowest = if light { 64.0 } else { 56.0 };
    if value < 100.0 {
        88.0 - (100.0 - value) * (88.0 - lowest) / 50.0
    } else {
        88.0 + (value - 100.0) * 12.0 / 50.0
    }
}

/// 强调文字混比：正文 + 10，封顶 100（`--chat-strong-mix`）。
pub fn chat_strong_mix(body_mix: f32) -> f32 {
    (body_mix + 10.0).min(100.0)
}

/// 聊天字号快捷键 / ⚙ 菜单的三种动作（orca `zoom.in / zoom.out / zoom.reset`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatFontSizeAction {
    Increase,
    Decrease,
    Reset,
}

/// 执行动作后的配置值：`None` = 回缺省（库里不存）。越界时夹到 12–28，夹回缺省 13 也存 `None`。
pub fn chat_font_size_for_action(current: u32, action: ChatFontSizeAction) -> Option<u32> {
    let next = match action {
        ChatFontSizeAction::Reset => return None,
        ChatFontSizeAction::Increase => current.saturating_add(1),
        ChatFontSizeAction::Decrease => current.saturating_sub(1),
    }
    .clamp(CHAT_FONT_SIZE_MIN, CHAT_FONT_SIZE_MAX);
    (next != CHAT_FONT_SIZE_DEFAULT).then_some(next)
}

/// 菜单项是否可用：到边界、或已是缺省值时禁用（`NativeChatSettingsButton`）。
pub fn chat_font_size_action_enabled(current: u32, action: ChatFontSizeAction) -> bool {
    match action {
        ChatFontSizeAction::Increase => current < CHAT_FONT_SIZE_MAX,
        ChatFontSizeAction::Decrease => current > CHAT_FONT_SIZE_MIN,
        ChatFontSizeAction::Reset => current != CHAT_FONT_SIZE_DEFAULT,
    }
}

// ─── 面板骨架 ─────────────────────────────────────────────────

/// 叠加顶栏高度（`--pane-card-header-height`）。
pub const PANE_HEADER_HEIGHT_PX: f32 = 24.0;
/// 顶栏右侧图标按钮：宽 18px、整条高，图标 12px。
pub const PANE_HEADER_BUTTON_WIDTH_PX: f32 = 18.0;
pub const PANE_HEADER_ICON_PX: f32 = 12.0;

/// 时间线上 / 下留白（`pt-10` / `pb-8` spacing 单位）。上边让出叠加顶栏。
pub const TRANSCRIPT_TOP_UNITS: f32 = 10.0;
pub const TRANSCRIPT_BOTTOM_UNITS: f32 = 8.0;
/// 内容列自己的左右内边距（`px-[5px]`，定值，不随字号）。
pub const TRANSCRIPT_COLUMN_PAD_PX: f32 = 5.0;
/// 面板窄于这个宽度时不显示消息导航 rail（`NATIVE_CHAT_RAIL_MIN_WIDTH_PX`）。
pub const RAIL_MIN_PANEL_WIDTH_PX: f32 = 512.0;
/// Tailwind `sm` 断点（视口 ≥ 40rem）：外层左右留白从 3 单位升到 4 单位。
pub const WIDE_VIEWPORT_PX: f32 = 640.0;
/// 空态在面板矮于 12rem 时收成紧凑档（隐藏图标、间距收到 2 单位）。
pub const EMPTY_STATE_COMPACT_BELOW_PX: f32 = 192.0;

/// rail 放得下吗（面板宽 ≥ 512px）。
pub fn rail_fits(panel_width_px: f32) -> bool {
    panel_width_px >= RAIL_MIN_PANEL_WIDTH_PX
}

/// 时间线外层左右内边距（px）：rail 显示时 9 单位（36px），否则视口 ≥640px 时 4 单位、
/// 窄视口 3 单位（`px-9` / `px-3 sm:px-4`）。不含内容列自己的 5px。
pub fn transcript_inset_x_px(
    scale: ChatTypeScale,
    viewport_width_px: f32,
    rail_visible: bool,
) -> f32 {
    if rail_visible {
        scale.space(9.0)
    } else if viewport_width_px >= WIDE_VIEWPORT_PX {
        scale.space(4.0)
    } else {
        scale.space(3.0)
    }
}

/// 空态是否该收成紧凑档（`native-chat-empty-state.css` 的容器查询）。
pub fn empty_state_compact(height_px: f32) -> bool {
    height_px > 0.0 && height_px < EMPTY_STATE_COMPACT_BELOW_PX
}

/// 时间线最小高度 `clamp(20 单位, 40%, 65 单位)`（`NativeChatDockTranscript`）：
/// 默认字号下即 clamp(80px, 40%, 260px)。
pub fn timeline_floor_px(pane_height_px: f32, scale: ChatTypeScale) -> f32 {
    let lo = scale.space(20.0);
    let hi = scale.space(65.0);
    (pane_height_px.max(0.0) * 0.4).min(hi).max(lo)
}

// ─── dock 分级收缩 ─────────────────────────────────────────────

/// dock 放不下时逐级回退的档位，累积生效、按顺序：先折队列，再给输入框封顶，再让交互卡内滚，
/// 再放弃时间线最小高度，最后 dock 整体滚动（`NATIVE_CHAT_DOCK_FIT_LEVELS`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum DockFitLevel {
    #[default]
    Fits,
    Queue,
    Composer,
    Card,
    Transcript,
    Dock,
}

impl DockFitLevel {
    const ALL: [Self; 6] = [
        Self::Fits,
        Self::Queue,
        Self::Composer,
        Self::Card,
        Self::Transcript,
        Self::Dock,
    ];

    /// 排队列表折起（用户正在编辑 / 主动展开的不折，由调用方判）。
    pub fn folds_queue(self) -> bool {
        self >= Self::Queue
    }

    /// 输入框行数从 8 行封到 3 行（只在提问卡与输入框同时可见时适用）。
    pub fn caps_composer(self) -> bool {
        self >= Self::Composer
    }

    /// 交互卡内部滚动。
    pub fn card_scrolls(self) -> bool {
        self >= Self::Card
    }

    /// 放弃时间线最小高度；dock 顶部让出顶栏高度。
    pub fn drops_transcript_floor(self) -> bool {
        self >= Self::Transcript
    }

    /// dock 整体滚动（终档，不再测量）。
    pub fn dock_scrolls(self) -> bool {
        self >= Self::Dock
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|l| *l == self).unwrap_or(0)
    }
}

/// 中间档适不适用：没有队列 / 没有「提问卡 + 输入框」/ 没有交互卡时跳过对应档，免得白测一轮。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DockFitApplies {
    pub queue: bool,
    pub composer_cap: bool,
    pub card: bool,
}

impl DockFitApplies {
    fn allows(self, level: DockFitLevel) -> bool {
        match level {
            DockFitLevel::Queue => self.queue,
            DockFitLevel::Composer => self.composer_cap,
            DockFitLevel::Card => self.card,
            _ => true,
        }
    }
}

/// `current` 之上的下一个适用档（已到终档时原样返回）。
pub fn next_dock_fit_level(current: DockFitLevel, applies: DockFitApplies) -> DockFitLevel {
    DockFitLevel::ALL
        .iter()
        .copied()
        .skip(current.index() + 1)
        .find(|level| applies.allows(*level))
        .unwrap_or(DockFitLevel::Dock)
}

/// 一帧的 dock 测量：面板总高、dock 实际分到的高、dock 内容按当前档排出来的自然高，
/// 以及交互卡的钉住部件（标题行 / 页脚）有没有被裁掉（见 [`dock_pinned_clipped`]）。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DockFitMeasure {
    pub pane_height_px: f32,
    pub dock_allotted_px: f32,
    pub dock_content_px: f32,
    pub pinned_clipped: bool,
}

/// 测量误差容忍（`SLACK`）。
const DOCK_FIT_SLACK_PX: f32 = 0.5;

/// 一段竖直区间（窗口坐标，上边 / 下边）。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DockSpan {
    pub top: f32,
    pub bottom: f32,
}

/// 交互卡的钉住部件（标题行到页脚这一整段）有没有被裁掉：必须整段落在 dock 框里，也落在
/// 卡片自己的裁剪框（`overflow_hidden` 的卡体）里（orca `nativeChatDockFits` 的 pinned 检查）。
///
/// 只看 dock 内容的末尾放不放得下是不够的：卡片各层都能收缩（`min_h(0)`），正文又有两行保底，
/// 放不下时收缩的是卡片外框、溢出的页脚被卡体裁掉，末尾探针却照样落在 dock 里 —— 分级收缩
/// 就停在「交互卡内滚」档不往上走（12-10 E2E：窗口压到 360 / 300 高时页脚按钮被裁掉、看不见）。
pub fn dock_pinned_clipped(dock: DockSpan, clip: DockSpan, pinned: DockSpan) -> bool {
    if clip.bottom <= clip.top || pinned.bottom <= pinned.top {
        return false;
    }
    let top_bound = dock.top.max(clip.top);
    let bottom_bound = dock.bottom.min(clip.bottom);
    pinned.top < top_bound - DOCK_FIT_SLACK_PX || pinned.bottom > bottom_bound + DOCK_FIT_SLACK_PX
}

/// dock 分级收缩的跨帧状态机。
///
/// orca 在同一帧里逐档改属性、强制回流、量到放得下为止；gpui 一帧只排一次版，所以这里
/// 把「试下一档」摊到后续帧：放不下就升一档并要一帧重绘，放得下就停。重新从 0 档开始的
/// 时机与 orca 相同 —— 面板长高（`ResizeObserver` 量到根节点变化）或 dock 内容换了
/// （新挂上 / 折起的部件、输入框行数变化，由调用方压成 `signature`）；面板变矮只从当前档往上试。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DockFitState {
    level: DockFitLevel,
    pane_height_px: f32,
    signature: u64,
    primed: bool,
}

impl DockFitState {
    pub fn level(&self) -> DockFitLevel {
        self.level
    }

    /// 喂一帧测量；返回 `true` = 档位变了，需要再排一帧。
    pub fn observe(
        &mut self,
        measure: DockFitMeasure,
        applies: DockFitApplies,
        signature: u64,
    ) -> bool {
        let grew = measure.pane_height_px > self.pane_height_px + DOCK_FIT_SLACK_PX;
        let content_changed = signature != self.signature;
        let first = !self.primed;
        self.primed = true;
        self.pane_height_px = measure.pane_height_px;
        self.signature = signature;
        if !first && (grew || content_changed) && self.level != DockFitLevel::Fits {
            // 从 0 档重跑：这一帧量的是旧档位的排版，不拿来判
            self.level = DockFitLevel::Fits;
            return true;
        }
        if self.level.dock_scrolls() || measure.dock_allotted_px <= 0.0 {
            return false;
        }
        if measure.dock_content_px <= measure.dock_allotted_px + DOCK_FIT_SLACK_PX
            && !measure.pinned_clipped
        {
            return false;
        }
        let next = next_dock_fit_level(self.level, applies);
        if next == self.level {
            return false;
        }
        self.level = next;
        true
    }
}

// ─── 贴底跟随与「回到最新」 ──────────────────────────────────

/// 离底超过这个距离才显示「回到最新」（`NATIVE_CHAT_BOTTOM_THRESHOLD_PX`）。
pub const JUMP_TO_LATEST_THRESHOLD_PX: f32 = 48.0;
/// 离底这么近时重新跟随（`NATIVE_CHAT_FOLLOW_REARM_PX`，容忍取整误差）。
pub const FOLLOW_REARM_PX: f32 = 4.0;
/// 「回到最新」按钮：32px 圆，距底 12px（3 单位），显隐 150ms + 4px 位移。
pub const JUMP_BUTTON_SIZE_PX: f32 = 32.0;
pub const JUMP_BUTTON_BOTTOM_UNITS: f32 = 3.0;
pub const JUMP_BUTTON_TRANSITION_MS: u64 = 150;
pub const JUMP_BUTTON_HIDDEN_SHIFT_PX: f32 = 4.0;

/// 只给已脱离跟随、且离底 >48px 的读者显示按钮（`shouldShowJumpToLatest`）。
pub fn shows_jump_to_latest(following: bool, distance_from_bottom_px: f32) -> bool {
    !following && distance_from_bottom_px > JUMP_TO_LATEST_THRESHOLD_PX
}

/// 脱离跟随的视图在朝末尾靠近、且离底 ≤4px 时重新跟随（`nextFollowingEnd` 的 detached 分支）：
/// 离底比上一次还远（内容在长 / 读者往上走）不算。
pub fn should_rearm_follow(following: bool, distance_px: f32, previous_distance_px: f32) -> bool {
    !following && distance_px <= previous_distance_px && distance_px <= FOLLOW_REARM_PX
}

// ─── 键盘滚动 ─────────────────────────────────────────────────

/// 一次键盘滚动的去向。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReaderScroll {
    /// 正数向下（朝末尾）。
    By(f32),
    ToTop,
    ToEnd,
}

/// 方向键一步的像素（Chromium `kPixelsPerLineStep`）。
pub const READER_LINE_STEP_PX: f32 = 40.0;
/// 翻页取视口的 87.5%（Chromium `kFractionToStepWhenPaging`）。
pub const READER_PAGE_FRACTION: f32 = 0.875;

/// 时间线获焦时的阅读滚动键（`READER_SCROLL_KEYS` + `isModifiedScrollKey`）：
/// ↑↓ 一行、PageUp/PageDown 一页、Home/End 到头 / 到尾、空格翻页（Shift+空格往回）。
/// 带 Ctrl / Alt / ⌘ 的组合、以及除 Shift+空格外的 Shift 组合都留给快捷键。
pub fn reader_scroll_for_key(
    key: &str,
    shift: bool,
    other_modifier: bool,
    viewport_height_px: f32,
) -> Option<ReaderScroll> {
    if other_modifier || (shift && key != "space") {
        return None;
    }
    let page = (viewport_height_px * READER_PAGE_FRACTION).max(READER_LINE_STEP_PX);
    match key {
        "up" => Some(ReaderScroll::By(-READER_LINE_STEP_PX)),
        "down" => Some(ReaderScroll::By(READER_LINE_STEP_PX)),
        "pageup" => Some(ReaderScroll::By(-page)),
        "pagedown" => Some(ReaderScroll::By(page)),
        "home" => Some(ReaderScroll::ToTop),
        "end" => Some(ReaderScroll::ToEnd),
        "space" => Some(ReaderScroll::By(if shift { -page } else { page })),
        _ => None,
    }
}

// ─── 打字转入输入框 ───────────────────────────────────────────

/// 面板里（不在任何输入框上）按下一个键该怎么办（`routeNativeChatRootKeyToInput`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RootKeyRoute {
    /// 可打印字符：聚焦输入框并把这个字符写进去。
    Insert(String),
    /// Backspace / Delete：只聚焦输入框，不删字。
    FocusComposer,
    /// Ctrl+V / Shift+Insert（mac ⌘V）：先把焦点交给输入框（没有输入框时交给答题框）再粘贴。
    FocusForPaste,
    None,
}

/// 一次按键里路由要看的部分（与 gpui `Keystroke` 解耦，便于单测）。
#[derive(Clone, Copy, Debug, Default)]
pub struct RootKey<'a> {
    pub key: &'a str,
    pub key_char: Option<&'a str>,
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    pub platform: bool,
    pub function: bool,
}

/// `is_mac`：mac 上 Option 是输入字符的键，其他平台 Alt+键 是快捷键。
/// `transcript_focused`：时间线自己获焦时空格归它翻页，不转进输入框。
pub fn root_key_route(key: RootKey<'_>, is_mac: bool, transcript_focused: bool) -> RootKeyRoute {
    let primary = if is_mac { key.platform } else { key.control };
    // 编辑键：不带任何修饰时只聚焦
    if matches!(key.key, "backspace" | "delete")
        && !key.control
        && !key.alt
        && !key.shift
        && !key.platform
    {
        return RootKeyRoute::FocusComposer;
    }
    // 粘贴：先换焦点，原生粘贴随后落在输入框里
    let paste_chord = primary
        && !key.alt
        && key.key.eq_ignore_ascii_case("v")
        && (if is_mac { !key.control } else { !key.platform });
    let shift_insert =
        !is_mac && key.shift && !key.control && !key.platform && !key.alt && key.key == "insert";
    if paste_chord || shift_insert {
        return RootKeyRoute::FocusForPaste;
    }
    if key.control || key.platform || key.function || (key.alt && !is_mac) {
        return RootKeyRoute::None;
    }
    if key.key == "space" && transcript_focused {
        return RootKeyRoute::None;
    }
    match printable_of(key) {
        Some(ch) => RootKeyRoute::Insert(ch),
        None => RootKeyRoute::None,
    }
}

/// 一次按键打出来的单个字符（`event.key.length === 1`）：优先 `key_char`（含 Shift 大小写），
/// 否则单字符的 `key`；空格的 `key` 是 `"space"`。
fn printable_of(key: RootKey<'_>) -> Option<String> {
    if let Some(ch) = key.key_char
        && ch.chars().count() == 1
        && ch.chars().all(|c| !c.is_control())
    {
        return Some(ch.to_string());
    }
    if key.key == "space" {
        return Some(" ".to_string());
    }
    let mut chars = key.key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if !c.is_control() => Some(c.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.01
    }

    #[test]
    fn 字号阶梯按_orca_公式随正文缩放() {
        let def = ChatTypeScale::resolve(13, 12, 1.5);
        assert_eq!(def.body_px, 13.0);
        assert_eq!(def.ui_px, 14.0);
        assert_eq!(def.xs_px, 12.0);
        assert_eq!(def.xxs_px, 11.0);
        assert_eq!(def.xxxs_px, 10.0);
        assert_eq!(def.code_px, 12.0);
        assert_eq!(def.line_height_px, 20.0);
        assert_eq!(def.prose_line_height_px, 20.0);
        assert!(approx(def.spacing_px, 4.0));
        assert!(approx(def.space(10.0), 40.0));
        assert!(approx(def.scaled(24.0), 24.0));

        // 16px：UI 跟正文，xs/2xs 按 UI 比例取，间距 16/3.5
        let big = ChatTypeScale::resolve(16, 14, 1.5);
        assert_eq!(big.ui_px, 16.0);
        assert!(approx(big.xs_px, 16.0 * 12.0 / 14.0));
        assert!(approx(big.xxs_px, 16.0 * 11.0 / 14.0));
        assert!(approx(big.xxxs_px, 16.0 * 10.0 / 14.0));
        assert_eq!(big.code_px, 14.0);
        assert_eq!(big.line_height_px, 25.0);
        assert!(approx(big.spacing_px, 16.0 / 3.5));

        // 12px：xs/2xs 不得超过正文；3xs 保底 9px
        let small = ChatTypeScale::resolve(12, 12, 1.5);
        assert_eq!(small.ui_px, 12.0);
        assert!(approx(small.xs_px, 12.0 * 12.0 / 14.0));
        assert!(small.xs_px <= small.body_px);
        assert_eq!(small.xxxs_px, 9.0);

        // 28px：UI 封顶 20，正文与行高照放大
        let huge = ChatTypeScale::resolve(99, 99, 1.5);
        assert_eq!(huge.body_px, 28.0);
        assert_eq!(huge.ui_px, 20.0);
        assert_eq!(huge.code_px, 24.0);
        assert_eq!(huge.line_height_px, 43.0);

        // 行高系数只改正文散文行高
        let airy = ChatTypeScale::resolve(13, 12, 2.0);
        assert_eq!(airy.line_height_px, 20.0);
        assert_eq!(airy.prose_line_height_px, 26.0);
        assert_eq!(normalize_chat_line_height(9.0), 2.2);
        assert_eq!(normalize_chat_line_height(f32::NAN), 1.5);
    }

    #[test]
    fn 对比度两段线性且强调色封顶() {
        assert!(approx(chat_contrast_mix(100, false), 88.0));
        assert!(approx(chat_contrast_mix(50, true), 64.0));
        assert!(approx(chat_contrast_mix(50, false), 56.0));
        assert!(approx(chat_contrast_mix(150, true), 100.0));
        assert!(approx(chat_contrast_mix(75, false), 72.0));
        assert!(approx(chat_contrast_mix(10, false), 56.0));
        assert!(approx(chat_strong_mix(88.0), 98.0));
        assert!(approx(chat_strong_mix(100.0), 100.0));
    }

    #[test]
    fn 字号动作越界夹紧且回缺省存空() {
        use ChatFontSizeAction::*;
        assert_eq!(chat_font_size_for_action(13, Increase), Some(14));
        assert_eq!(chat_font_size_for_action(14, Decrease), None);
        assert_eq!(chat_font_size_for_action(28, Increase), Some(28));
        assert_eq!(chat_font_size_for_action(12, Decrease), Some(12));
        assert_eq!(chat_font_size_for_action(20, Reset), None);
        assert!(!chat_font_size_action_enabled(28, Increase));
        assert!(!chat_font_size_action_enabled(12, Decrease));
        assert!(!chat_font_size_action_enabled(13, Reset));
        assert!(chat_font_size_action_enabled(14, Reset));
    }

    #[test]
    fn 时间线最小高度按_clamp_取值() {
        let def = ChatTypeScale::resolve(13, 12, 1.5);
        assert!(approx(timeline_floor_px(100.0, def), 80.0));
        assert!(approx(timeline_floor_px(400.0, def), 160.0));
        assert!(approx(timeline_floor_px(2000.0, def), 260.0));
        let big = ChatTypeScale::resolve(20, 12, 1.5);
        assert!(approx(timeline_floor_px(100.0, big), 20.0 * 20.0 / 3.5));
    }

    #[test]
    fn 内容列留白按宽度与_rail_切换() {
        let def = ChatTypeScale::resolve(13, 12, 1.5);
        assert!(approx(transcript_inset_x_px(def, 1200.0, true), 36.0));
        assert!(approx(transcript_inset_x_px(def, 1200.0, false), 16.0));
        assert!(approx(transcript_inset_x_px(def, 600.0, false), 12.0));
        assert!(rail_fits(512.0));
        assert!(!rail_fits(511.0));
        assert!(empty_state_compact(150.0));
        assert!(!empty_state_compact(192.0));
        assert!(!empty_state_compact(0.0));
    }

    #[test]
    fn dock_回退档按顺序跳过不适用档() {
        let none = DockFitApplies::default();
        assert_eq!(
            next_dock_fit_level(DockFitLevel::Fits, none),
            DockFitLevel::Transcript
        );
        let queue_only = DockFitApplies {
            queue: true,
            ..Default::default()
        };
        assert_eq!(
            next_dock_fit_level(DockFitLevel::Fits, queue_only),
            DockFitLevel::Queue
        );
        assert_eq!(
            next_dock_fit_level(DockFitLevel::Queue, queue_only),
            DockFitLevel::Transcript
        );
        let card = DockFitApplies {
            queue: true,
            card: true,
            ..Default::default()
        };
        assert_eq!(
            next_dock_fit_level(DockFitLevel::Queue, card),
            DockFitLevel::Card
        );
        assert_eq!(
            next_dock_fit_level(DockFitLevel::Transcript, card),
            DockFitLevel::Dock
        );
        assert_eq!(
            next_dock_fit_level(DockFitLevel::Dock, card),
            DockFitLevel::Dock
        );
        assert!(DockFitLevel::Card.folds_queue() && DockFitLevel::Card.card_scrolls());
        assert!(!DockFitLevel::Card.drops_transcript_floor());
        assert!(DockFitLevel::Dock.dock_scrolls());
    }

    #[test]
    fn dock_放不下逐帧升档_放得下停_变高或换内容从零重跑() {
        let applies = DockFitApplies {
            queue: true,
            card: true,
            ..Default::default()
        };
        let mut fit = DockFitState::default();
        let tight = DockFitMeasure {
            pane_height_px: 300.0,
            dock_allotted_px: 180.0,
            dock_content_px: 260.0,
            pinned_clipped: false,
        };
        // 首帧放不下 → 折队列
        assert!(fit.observe(tight, applies, 1));
        assert_eq!(fit.level(), DockFitLevel::Queue);
        // 还放不下 → 交互卡内滚
        assert!(fit.observe(tight, applies, 1));
        assert_eq!(fit.level(), DockFitLevel::Card);
        // 放得下了 → 停
        let ok = DockFitMeasure {
            dock_content_px: 170.0,
            ..tight
        };
        assert!(!fit.observe(ok, applies, 1));
        assert_eq!(fit.level(), DockFitLevel::Card);
        // 面板变矮：从当前档继续往上
        let shorter = DockFitMeasure {
            pane_height_px: 200.0,
            dock_allotted_px: 100.0,
            dock_content_px: 170.0,
            pinned_clipped: false,
        };
        assert!(fit.observe(shorter, applies, 1));
        assert_eq!(fit.level(), DockFitLevel::Transcript);
        assert!(fit.observe(shorter, applies, 1));
        assert_eq!(fit.level(), DockFitLevel::Dock);
        // 终档不再测
        assert!(!fit.observe(shorter, applies, 1));
        // 面板长高 → 从 0 档重跑
        assert!(fit.observe(tight, applies, 1));
        assert_eq!(fit.level(), DockFitLevel::Fits);
        // 内容换了也从 0 档重跑
        assert!(fit.observe(tight, applies, 1));
        assert_eq!(fit.level(), DockFitLevel::Queue);
        assert!(fit.observe(tight, applies, 2));
        assert_eq!(fit.level(), DockFitLevel::Fits);
    }

    /// 12-10 E2E：卡片外框收缩到放得进 dock、溢出的页脚被卡体裁掉时，末尾探针照样落在 dock 里；
    /// 钉住部件被裁也算放不下，继续升档直到 dock 整体滚动。
    #[test]
    fn 交互卡页脚被裁也算放不下_继续升档() {
        let dock = DockSpan {
            top: 100.0,
            bottom: 300.0,
        };
        let card = DockSpan {
            top: 120.0,
            bottom: 290.0,
        };
        // 标题行到页脚整段在卡里、在 dock 里
        assert!(!dock_pinned_clipped(
            dock,
            card,
            DockSpan {
                top: 130.0,
                bottom: 285.0
            }
        ));
        // 页脚溢出卡体（被 overflow_hidden 裁掉）
        assert!(dock_pinned_clipped(
            dock,
            card,
            DockSpan {
                top: 130.0,
                bottom: 330.0
            }
        ));
        // 标题行被顶出 dock 顶边
        let tall_card = DockSpan {
            top: 60.0,
            bottom: 290.0,
        };
        assert!(dock_pinned_clipped(
            dock,
            tall_card,
            DockSpan {
                top: 70.0,
                bottom: 280.0
            }
        ));
        // 没有卡片 / 没量到钉住部件：不判
        assert!(!dock_pinned_clipped(
            dock,
            DockSpan::default(),
            DockSpan {
                top: 0.0,
                bottom: 999.0
            }
        ));
        assert!(!dock_pinned_clipped(
            dock,
            card,
            DockSpan {
                top: f32::INFINITY,
                bottom: f32::NEG_INFINITY
            }
        ));

        let applies = DockFitApplies {
            card: true,
            ..Default::default()
        };
        let mut fit = DockFitState::default();
        let clipped = DockFitMeasure {
            pane_height_px: 300.0,
            dock_allotted_px: 200.0,
            dock_content_px: 200.0,
            pinned_clipped: true,
        };
        assert!(fit.observe(clipped, applies, 1));
        assert_eq!(fit.level(), DockFitLevel::Card);
        assert!(fit.observe(clipped, applies, 1));
        assert_eq!(fit.level(), DockFitLevel::Transcript);
        assert!(fit.observe(clipped, applies, 1));
        assert_eq!(fit.level(), DockFitLevel::Dock);
        // 钉住部件都露出来了 → 停在当前档
        let mut fit = DockFitState::default();
        assert!(fit.observe(clipped, applies, 1));
        assert!(!fit.observe(
            DockFitMeasure {
                pinned_clipped: false,
                ..clipped
            },
            applies,
            1
        ));
        assert_eq!(fit.level(), DockFitLevel::Card);
    }

    #[test]
    fn 回到最新阈值与重新跟随() {
        assert!(!shows_jump_to_latest(true, 500.0));
        assert!(!shows_jump_to_latest(false, 48.0));
        assert!(shows_jump_to_latest(false, 48.5));
        assert!(should_rearm_follow(false, 3.0, 20.0));
        assert!(should_rearm_follow(false, 4.0, 4.0));
        assert!(!should_rearm_follow(false, 5.0, 20.0));
        assert!(!should_rearm_follow(false, 2.0, 1.0));
        assert!(!should_rearm_follow(true, 0.0, 10.0));
    }

    #[test]
    fn 键盘滚动键位() {
        assert_eq!(
            reader_scroll_for_key("pagedown", false, false, 400.0),
            Some(ReaderScroll::By(350.0))
        );
        assert_eq!(
            reader_scroll_for_key("pageup", false, false, 400.0),
            Some(ReaderScroll::By(-350.0))
        );
        assert_eq!(
            reader_scroll_for_key("home", false, false, 400.0),
            Some(ReaderScroll::ToTop)
        );
        assert_eq!(
            reader_scroll_for_key("end", false, false, 400.0),
            Some(ReaderScroll::ToEnd)
        );
        assert_eq!(
            reader_scroll_for_key("up", false, false, 400.0),
            Some(ReaderScroll::By(-40.0))
        );
        assert_eq!(
            reader_scroll_for_key("space", true, false, 400.0),
            Some(ReaderScroll::By(-350.0))
        );
        assert_eq!(reader_scroll_for_key("end", true, false, 400.0), None);
        assert_eq!(reader_scroll_for_key("home", false, true, 400.0), None);
        assert_eq!(reader_scroll_for_key("a", false, false, 400.0), None);
        // 极矮视口一页至少一行
        assert_eq!(
            reader_scroll_for_key("pagedown", false, false, 10.0),
            Some(ReaderScroll::By(40.0))
        );
    }

    #[test]
    fn 打字转入输入框的路由() {
        let k = |key: &'static str, key_char: Option<&'static str>| RootKey {
            key,
            key_char,
            ..Default::default()
        };
        assert_eq!(
            root_key_route(k("a", Some("a")), false, false),
            RootKeyRoute::Insert("a".into())
        );
        assert_eq!(
            root_key_route(
                RootKey {
                    shift: true,
                    ..k("a", Some("A"))
                },
                false,
                false
            ),
            RootKeyRoute::Insert("A".into())
        );
        assert_eq!(
            root_key_route(k("space", Some(" ")), false, false),
            RootKeyRoute::Insert(" ".into())
        );
        // 时间线获焦时空格归它翻页
        assert_eq!(
            root_key_route(k("space", Some(" ")), false, true),
            RootKeyRoute::None
        );
        // 选中文字后的 Ctrl+C 不抢
        assert_eq!(
            root_key_route(
                RootKey {
                    control: true,
                    ..k("c", Some("c"))
                },
                false,
                false
            ),
            RootKeyRoute::None
        );
        // Alt+键在非 mac 是快捷键；mac 上 Option 输入字符
        assert_eq!(
            root_key_route(
                RootKey {
                    alt: true,
                    ..k("x", Some("x"))
                },
                false,
                false
            ),
            RootKeyRoute::None
        );
        assert_eq!(
            root_key_route(
                RootKey {
                    alt: true,
                    ..k("x", Some("≈"))
                },
                true,
                false
            ),
            RootKeyRoute::Insert("≈".into())
        );
        assert_eq!(
            root_key_route(k("backspace", None), false, false),
            RootKeyRoute::FocusComposer
        );
        assert_eq!(
            root_key_route(
                RootKey {
                    control: true,
                    ..k("backspace", None)
                },
                false,
                false
            ),
            RootKeyRoute::None
        );
        assert_eq!(
            root_key_route(
                RootKey {
                    control: true,
                    ..k("v", Some("v"))
                },
                false,
                false
            ),
            RootKeyRoute::FocusForPaste
        );
        assert_eq!(
            root_key_route(
                RootKey {
                    shift: true,
                    ..k("insert", None)
                },
                false,
                false
            ),
            RootKeyRoute::FocusForPaste
        );
        assert_eq!(
            root_key_route(
                RootKey {
                    platform: true,
                    ..k("v", Some("v"))
                },
                true,
                false
            ),
            RootKeyRoute::FocusForPaste
        );
        // 功能键 / 方向键不转
        assert_eq!(
            root_key_route(k("f5", None), false, false),
            RootKeyRoute::None
        );
        assert_eq!(
            root_key_route(k("enter", None), false, false),
            RootKeyRoute::None
        );
        assert_eq!(
            root_key_route(k("escape", None), false, false),
            RootKeyRoute::None
        );
    }
}
