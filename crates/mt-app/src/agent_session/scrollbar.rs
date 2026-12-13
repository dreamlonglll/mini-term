//! GUI 会话时间线右侧悬浮胶囊滚动条。
//!
//! 取代 `gpui-component` 默认带实心轨道条的 `.vertical_scrollbar`：
//! - **零轨道割裂**：静息与滚动态完全透明无轨道；仅在悬停或拖动时浮现极轻柔的胶囊微光轨，
//!   既提供点击定位参考又不遮挡主题背景图；
//! - **避让顶栏与右侧消息导航 rail**：顶部自动避开 24px 透明顶栏按钮（`PANE_HEADER_HEIGHT_PX + 4px`），
//!   滑块停靠在右缘 `3..7px`（悬停/拖动向左舒展至 `3..10px`），与占 `right: 10..34px` 的 `nav_rail`
//!   严格互不重叠；
//! - **流体可打断动效**：宽度（4px ↔ 7px）、显隐（110ms 淡入 / 950ms 停驻 / 420ms 淡出）与拖动高亮
//!   均可半路打断平滑衔接；贴底静息完全隐去、历史回看静息保留轻盈位置余影；流式回复贴底追尾期间不误唤醒；
//! - **零闲置帧开销**：950ms 停驻期走单发定时唤醒，播完彻底静默；服从 `mt_ui::motion::animations_enabled()`；
//! - **跟手交互**：滑块拖动冻结估算总高（`start_drag` / `end_drag`）零抖动，点击轨道直接定位到落点并
//!   无缝衔接拖动，滚轮透传列表、按下不抢焦点也不触发正文选区。

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    App, BorderStyle, Bounds, Corners, CursorStyle, DispatchPhase, Edges, Element, ElementId,
    GlobalElementId, Hitbox, HitboxBehavior, Hsla, InspectorElementId, LayoutId, MouseButton,
    MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent, Pixels, Position, Style, Task,
    WeakEntity, Window, fill, point, px, quad, size,
};
use gpui_base::ScrollbarHandle;
use mt_app_core::agent_session::chat_layout::PANE_HEADER_HEIGHT_PX;
use mt_ui::motion::{Easing, animations_enabled, ease};

use super::scroller::{ChatScrollerState, TimelineScrollbarHandle};
use super::theme::{ChatTokens, mix_srgb};

/// 右侧无 `nav_rail` 时的命中热区宽（px）。
const HIT_WIDTH_DEFAULT_PX: f32 = 12.0;
/// 右侧有 `nav_rail`（占 `right: 10..34px`）时的命中热区宽（px），与 rail 零重叠。
const HIT_WIDTH_WITH_RAIL_PX: f32 = 10.0;
/// 滑块右缘留白（px）。
const RIGHT_INSET_PX: f32 = 3.0;
/// 静息 / 滚动态纤细胶囊宽（px，占 `right: 3..7px`）。
const IDLE_WIDTH_PX: f32 = 4.0;
/// 悬停 / 拖动展开后的胶囊宽（px，向左舒展至 `right: 3..10px`）。
const ACTIVE_WIDTH_PX: f32 = 7.0;
/// 悬停柔光轨道相对展开滑块单侧外扩（px → 轨道宽 9px）。
const TRACK_PAD_X_PX: f32 = 1.0;
/// 悬停柔光轨道上下微余量（px）。
const TRACK_PAD_Y_PX: f32 = 2.0;
/// 正常高度下顶部避让右上角 24px 透明顶栏按钮（px）。
const TOP_INSET_NORMAL_PX: f32 = PANE_HEADER_HEIGHT_PX + 4.0;
/// 视口极矮时的紧凑顶部留白（px）。
const TOP_INSET_COMPACT_PX: f32 = 6.0;
/// 视口高度低于该值时启用紧凑顶部留白（px）。
const COMPACT_HEIGHT_THRESHOLD_PX: f32 = 120.0;
/// 底部留白（px）。
const BOTTOM_INSET_PX: f32 = 6.0;
/// 滑块最小高度（px），超长会话也能一抓即中。
const MIN_THUMB_PX: f32 = 28.0;
/// 命中滑块时的上下额外容差（px），避免贴边误判成点轨道跳走。
const THUMB_GRAB_SLOP_PX: f32 = 4.0;

const FADE_IN_DURATION: Duration = Duration::from_millis(110);
const FADE_DELAY: Duration = Duration::from_millis(950);
const FADE_DURATION: Duration = Duration::from_millis(420);
const EXPAND_IN_DURATION: Duration = Duration::from_millis(150);
const EXPAND_OUT_DURATION: Duration = Duration::from_millis(180);
const DRAG_IN_DURATION: Duration = Duration::from_millis(110);
const DRAG_OUT_DURATION: Duration = Duration::from_millis(160);
/// 向上翻看历史并停手后，淡出停留的残留显度系数（占滚动态不透明度的比例）；贴底则为 0。
const RESTING_HISTORY_VISIBILITY: f32 = 0.40;

// ─── 纯几何与补间（单测直打） ─────────────────────────────────

/// 一帧算出来的滚动条布局几何。
#[derive(Clone, Copy, Debug, PartialEq)]
struct ChatScrollbarLayout {
    hit_bounds: Bounds<Pixels>,
    track_top: f32,
    track_height: f32,
    thumb_top: f32,
    thumb_height: f32,
    max_scroll_y: f32,
    scroll_y: f32,
    at_bottom: bool,
}

impl ChatScrollbarLayout {
    /// 计算本帧滚动条几何；内容未超出视口或视口过矮时返回 `None`。
    fn compute(
        bounds: Bounds<Pixels>,
        content_height: f32,
        viewport_height: f32,
        scroll_y: f32,
        rail_shown: bool,
    ) -> Option<Self> {
        let bounds_h = f32::from(bounds.size.height);
        let bounds_w = f32::from(bounds.size.width);
        let max_scroll_y = content_height - viewport_height;
        if bounds_w <= 1.0 || viewport_height <= 1.0 || max_scroll_y <= 1.0 {
            return None;
        }
        let top_inset = if bounds_h < COMPACT_HEIGHT_THRESHOLD_PX {
            TOP_INSET_COMPACT_PX
        } else {
            TOP_INSET_NORMAL_PX
        };
        let track_height = (bounds_h - top_inset - BOTTOM_INSET_PX).max(0.0);
        if track_height < MIN_THUMB_PX {
            return None;
        }
        let track_top = f32::from(bounds.origin.y) + top_inset;
        let ratio = (viewport_height / content_height).clamp(0.0, 1.0);
        let thumb_height =
            (track_height * ratio).clamp(MIN_THUMB_PX.min(track_height), track_height);
        let clamped_y = scroll_y.clamp(0.0, max_scroll_y);
        let travel = (track_height - thumb_height).max(0.0);
        let thumb_top = track_top + travel * (clamped_y / max_scroll_y);
        let at_bottom = (max_scroll_y - clamped_y) <= 2.0;

        let hit_w = if rail_shown {
            HIT_WIDTH_WITH_RAIL_PX
        } else {
            HIT_WIDTH_DEFAULT_PX
        }
        .min(bounds_w);
        let hit_bounds = Bounds::new(
            point(
                px(f32::from(bounds.origin.x) + bounds_w - hit_w),
                px(track_top),
            ),
            size(px(hit_w), px(track_height)),
        );

        Some(Self {
            hit_bounds,
            track_top,
            track_height,
            thumb_top,
            thumb_height,
            max_scroll_y,
            scroll_y: clamped_y,
            at_bottom,
        })
    }

    /// 滑块顶部位于 `target_thumb_top` 时对应的内容滚动偏移（px）。
    fn scroll_y_for_thumb_top(&self, target_thumb_top: f32) -> f32 {
        let travel = self.track_height - self.thumb_height;
        if travel <= 0.0 || self.max_scroll_y <= 0.0 {
            return 0.0;
        }
        let ratio = ((target_thumb_top - self.track_top) / travel).clamp(0.0, 1.0);
        ratio * self.max_scroll_y
    }

    /// 指针 y 是否落在滑块（含上下微容差）上。
    fn hits_thumb(&self, y: f32) -> bool {
        y >= self.thumb_top - THUMB_GRAB_SLOP_PX
            && y <= self.thumb_top + self.thumb_height + THUMB_GRAB_SLOP_PX
    }

    /// 点击轨道空白处：把滑块居中对齐到 `click_y`，返回 `(新的 scroll_y, 贴手 grab_offset)`。
    fn jump_for_track_click(&self, click_y: f32) -> (f32, f32) {
        let travel = (self.track_height - self.thumb_height).max(0.0);
        let centered_top =
            (click_y - self.thumb_height * 0.5).clamp(self.track_top, self.track_top + travel);
        let target_scroll_y = self.scroll_y_for_thumb_top(centered_top);
        let grab_offset = (click_y - centered_top).clamp(0.0, self.thumb_height);
        (target_scroll_y, grab_offset)
    }

    /// 按展开程度 `expand`（0..1）算出本帧滑块矩形（锚定右缘向左舒展）。
    fn thumb_bounds(&self, viewport_bounds: Bounds<Pixels>, expand: f32) -> Bounds<Pixels> {
        let width = lerp(IDLE_WIDTH_PX, ACTIVE_WIDTH_PX, expand.clamp(0.0, 1.0));
        let right = f32::from(viewport_bounds.origin.x) + f32::from(viewport_bounds.size.width)
            - RIGHT_INSET_PX;
        Bounds::new(
            point(px(right - width), px(self.thumb_top)),
            size(px(width), px(self.thumb_height)),
        )
    }

    /// 悬停柔光轨道矩形（居中包裹展开后的滑块）。
    fn track_bounds(&self, viewport_bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        let width = ACTIVE_WIDTH_PX + TRACK_PAD_X_PX * 2.0;
        let right = f32::from(viewport_bounds.origin.x) + f32::from(viewport_bounds.size.width)
            - (RIGHT_INSET_PX - TRACK_PAD_X_PX).max(0.5);
        let vp_top = f32::from(viewport_bounds.origin.y);
        let vp_bottom = vp_top + f32::from(viewport_bounds.size.height);
        let top = (self.track_top - TRACK_PAD_Y_PX).max(vp_top);
        let bottom = (self.track_top + self.track_height + TRACK_PAD_Y_PX).min(vp_bottom);
        Bounds::new(
            point(px(right - width), px(top)),
            size(px(width), px((bottom - top).max(0.0))),
        )
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

/// 可随时打断重瞄目标的标量补间。
#[derive(Clone, Copy, Debug)]
struct RetargetTween {
    from: f32,
    to: f32,
    started_at: Instant,
    duration: Duration,
    easing: Easing,
}

impl RetargetTween {
    fn settled(value: f32, now: Instant) -> Self {
        Self {
            from: value,
            to: value,
            started_at: now,
            duration: Duration::ZERO,
            easing: Easing::EaseOut,
        }
    }

    fn value_at(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return self.to;
        }
        let elapsed = now.saturating_duration_since(self.started_at);
        if elapsed >= self.duration {
            return self.to;
        }
        let t = (elapsed.as_secs_f32() / self.duration.as_secs_f32()).clamp(0.0, 1.0);
        self.from + (self.to - self.from) * ease(self.easing, t)
    }

    fn running_at(&self, now: Instant) -> bool {
        !self.duration.is_zero() && now.saturating_duration_since(self.started_at) < self.duration
    }

    fn retarget(
        &mut self,
        target: f32,
        full_duration: Duration,
        easing: Easing,
        now: Instant,
        animated: bool,
    ) {
        let current = self.value_at(now);
        if !animated || full_duration.is_zero() {
            *self = Self::settled(target, now);
            return;
        }
        if (target - self.to).abs() < 1e-4
            && (self.running_at(now) || (current - target).abs() < 1e-4)
        {
            return;
        }
        let delta = (target - current).abs().clamp(0.0, 1.0);
        self.from = current;
        self.to = target;
        self.started_at = now;
        self.duration = full_duration.mul_f32(delta);
        self.easing = easing;
    }

    fn start_from(
        &mut self,
        from: f32,
        target: f32,
        full_duration: Duration,
        easing: Easing,
        now: Instant,
        animated: bool,
    ) {
        if !animated || full_duration.is_zero() {
            *self = Self::settled(target, now);
            return;
        }
        let delta = (target - from).abs().clamp(0.0, 1.0);
        self.from = from;
        self.to = target;
        self.started_at = now;
        self.duration = full_duration.mul_f32(delta);
        self.easing = easing;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FadeSchedule {
    Idle,
    Wait(Duration),
    Animate,
}

/// 跨帧状态（挂在 `window.with_element_state` 随元素生命周期自动回收）。
struct ScrollbarState {
    hovered: bool,
    dragging: Option<f32>,
    expand: RetargetTween,
    drag_glow: RetargetTween,
    fade_in: RetargetTween,
    last_scroll_y: Option<f32>,
    last_at_bottom: bool,
    last_activity_at: Option<Instant>,
    fade_timer: Option<(Instant, Task<()>)>,
}

impl Default for ScrollbarState {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            hovered: false,
            dragging: None,
            expand: RetargetTween::settled(0.0, now),
            drag_glow: RetargetTween::settled(0.0, now),
            fade_in: RetargetTween::settled(1.0, now),
            last_scroll_y: None,
            last_at_bottom: true,
            last_activity_at: None,
            fade_timer: None,
        }
    }
}

impl ScrollbarState {
    fn active(&self) -> bool {
        self.hovered || self.dragging.is_some()
    }

    fn resting_floor(at_bottom: bool) -> f32 {
        if at_bottom {
            0.0
        } else {
            RESTING_HISTORY_VISIBILITY
        }
    }

    fn decay_alpha(&self, now: Instant, at_bottom: bool, animated: bool) -> f32 {
        if self.active() {
            return 1.0;
        }
        let floor = Self::resting_floor(at_bottom);
        let Some(at) = self.last_activity_at else {
            return floor;
        };
        let idle = now.saturating_duration_since(at);
        if idle < FADE_DELAY {
            return 1.0;
        }
        if !animated {
            return floor;
        }
        let fade_elapsed = idle - FADE_DELAY;
        if fade_elapsed >= FADE_DURATION {
            return floor;
        }
        let t = (fade_elapsed.as_secs_f32() / FADE_DURATION.as_secs_f32()).clamp(0.0, 1.0);
        floor + (1.0 - floor) * (1.0 - ease(Easing::EaseOut, t))
    }

    fn effective_visibility(&self, now: Instant, at_bottom: bool, animated: bool) -> f32 {
        let wake = self.fade_in.value_at(now);
        let decay = self.decay_alpha(now, at_bottom, animated);
        wake.min(decay).clamp(0.0, 1.0)
    }

    /// 唤醒滚动条并从当前显示透明度平滑抬到 1.0，避免半路重唤醒跳变。
    fn wake(&mut self, now: Instant, at_bottom: bool, animated: bool) {
        let current = self.effective_visibility(now, at_bottom, animated);
        self.last_activity_at = Some(now);
        self.fade_in.start_from(
            current,
            1.0,
            FADE_IN_DURATION,
            Easing::EaseOutUi,
            now,
            animated,
        );
    }

    /// 同步本帧滚动位置：用户主动滚屏时唤醒，流式输出贴底追尾期间保持静默不打扰。
    fn sync_scroll(&mut self, scroll_y: f32, at_bottom: bool, now: Instant, animated: bool) {
        match self.last_scroll_y {
            None => {
                self.last_scroll_y = Some(scroll_y);
                self.last_at_bottom = at_bottom;
            }
            Some(prev_y) => {
                let stayed_pinned_at_bottom = self.last_at_bottom && at_bottom;
                let moved = (scroll_y - prev_y).abs() > 0.5;
                self.last_scroll_y = Some(scroll_y);
                self.last_at_bottom = at_bottom;
                if moved && !stayed_pinned_at_bottom {
                    self.wake(now, at_bottom, animated);
                }
            }
        }
    }

    fn set_hovered(
        &mut self,
        now_hovered: bool,
        now: Instant,
        at_bottom: bool,
        animated: bool,
    ) -> bool {
        if self.hovered == now_hovered {
            return false;
        }
        if now_hovered {
            // 必须在翻转 `self.hovered = true` 之前采样当前淡出透明度，避免 `active()` 抢先返回 1.0 造成跳变
            self.wake(now, at_bottom, animated);
            self.hovered = true;
            self.fade_timer = None;
            self.expand
                .retarget(1.0, EXPAND_IN_DURATION, Easing::EaseOutUi, now, animated);
        } else {
            self.hovered = false;
            if self.dragging.is_none() {
                self.last_activity_at = Some(now);
                self.expand
                    .retarget(0.0, EXPAND_OUT_DURATION, Easing::EaseOut, now, animated);
            }
        }
        true
    }

    fn begin_drag(&mut self, grab_offset: f32, now: Instant, at_bottom: bool, animated: bool) {
        self.wake(now, at_bottom, animated);
        self.dragging = Some(grab_offset);
        self.fade_timer = None;
        self.expand
            .retarget(1.0, EXPAND_IN_DURATION, Easing::EaseOutUi, now, animated);
        self.drag_glow
            .retarget(1.0, DRAG_IN_DURATION, Easing::EaseOutUi, now, animated);
    }

    fn finish_drag(&mut self, now: Instant, animated: bool) -> bool {
        if self.dragging.take().is_none() {
            return false;
        }
        self.drag_glow
            .retarget(0.0, DRAG_OUT_DURATION, Easing::EaseOut, now, animated);
        if !self.hovered {
            self.last_activity_at = Some(now);
            self.expand
                .retarget(0.0, EXPAND_OUT_DURATION, Easing::EaseOut, now, animated);
        }
        true
    }

    fn schedule(&self, now: Instant, animated: bool) -> FadeSchedule {
        if self.expand.running_at(now)
            || self.drag_glow.running_at(now)
            || self.fade_in.running_at(now)
        {
            return FadeSchedule::Animate;
        }
        if self.active() {
            return FadeSchedule::Idle;
        }
        let Some(at) = self.last_activity_at else {
            return FadeSchedule::Idle;
        };
        let idle = now.saturating_duration_since(at);
        if idle < FADE_DELAY {
            return FadeSchedule::Wait(FADE_DELAY.saturating_sub(idle));
        }
        if animated && idle < FADE_DELAY + FADE_DURATION {
            FadeSchedule::Animate
        } else {
            FadeSchedule::Idle
        }
    }
}

type SharedScrollbarState = Rc<RefCell<ScrollbarState>>;

/// 根据 `ChatTokens` 与本帧交互状态算出轨道与滑块颜色。
fn resolve_colors(
    tokens: ChatTokens,
    visibility: f32,
    expand: f32,
    drag_glow: f32,
) -> (Hsla, Hsla, Option<Hsla>) {
    let fg = Hsla {
        a: 1.0,
        ..tokens.text_strong
    };
    let accent = Hsla {
        a: 1.0,
        ..tokens.accent
    };
    let thumb_hue = if tokens.themed_accent && drag_glow > 0.001 {
        mix_srgb(fg, accent, 0.45 * drag_glow)
    } else {
        fg
    };

    let (scroll_a, hover_a, drag_a, track_a) = if tokens.is_dark {
        (0.24_f32, 0.46_f32, 0.64_f32, 0.045_f32)
    } else {
        (0.20_f32, 0.38_f32, 0.54_f32, 0.050_f32)
    };
    let thumb_a = lerp(lerp(scroll_a, hover_a, expand), drag_a, drag_glow) * visibility;
    let thumb_color = Hsla {
        a: thumb_a.clamp(0.0, 1.0),
        ..thumb_hue
    };
    let track_color = Hsla {
        a: (track_a * expand * visibility).clamp(0.0, 1.0),
        ..fg
    };
    // 带背景图皮肤下叠加一层极淡画布色细边，避免浅/深图区域吞掉滑块边缘
    let rim_color = tokens.has_bg_art.then(|| Hsla {
        a: (0.20 * visibility).clamp(0.0, 1.0),
        ..tokens.canvas_solid
    });
    (track_color, thumb_color, rim_color)
}

// ─── GPUI Element ────────────────────────────────────────────

/// GUI 会话时间线悬浮胶囊滚动条元素（挂在 `viewport` 内，绝对定位铺满）。
pub(super) struct ChatScrollbar {
    id: ElementId,
    handle: TimelineScrollbarHandle,
    tokens: ChatTokens,
    scroller: WeakEntity<ChatScrollerState>,
    rail_shown: bool,
}

impl ChatScrollbar {
    pub(super) fn new(
        id: impl Into<ElementId>,
        handle: TimelineScrollbarHandle,
        tokens: ChatTokens,
        scroller: WeakEntity<ChatScrollerState>,
        rail_shown: bool,
    ) -> Self {
        Self {
            id: id.into(),
            handle,
            tokens,
            scroller,
            rail_shown,
        }
    }
}

pub(super) struct ChatScrollbarPrepaint {
    layout: Option<ChatScrollbarLayout>,
    hitbox: Option<Hitbox>,
    state: SharedScrollbarState,
}

impl Element for ChatScrollbar {
    type RequestLayoutState = ();
    type PrepaintState = ChatScrollbarPrepaint;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let style = Style {
            position: Position::Absolute,
            inset: Edges::all(px(0.0).into()),
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        let state = match id {
            Some(gid) => window.with_element_state::<SharedScrollbarState, _>(gid, |prev, _| {
                let s = prev.unwrap_or_default();
                (s.clone(), s)
            }),
            None => Rc::new(RefCell::new(ScrollbarState::default())),
        };

        let content_h = f32::from(self.handle.content_size().height);
        let viewport_h = f32::from(self.handle.viewport_bounds().size.height);
        let scroll_y = -f32::from(self.handle.offset().y);
        let layout =
            ChatScrollbarLayout::compute(bounds, content_h, viewport_h, scroll_y, self.rail_shown);

        let hitbox = if let Some(layout) = layout {
            Some(window.insert_hitbox(layout.hit_bounds, HitboxBehavior::Normal))
        } else {
            let mut st = state.borrow_mut();
            if st.dragging.take().is_some() {
                self.handle.end_drag();
            }
            st.hovered = false;
            st.fade_timer = None;
            None
        };

        ChatScrollbarPrepaint {
            layout,
            hitbox,
            state,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (Some(layout), Some(hitbox)) = (prepaint.layout, prepaint.hitbox.as_ref()) else {
            return;
        };
        let now = Instant::now();
        let animated = animations_enabled();
        let currently_hovered = hitbox.is_hovered(window);

        let (visibility, expand, drag_glow, dragging, schedule, activity_stamp) = {
            let mut st = prepaint.state.borrow_mut();
            st.sync_scroll(layout.scroll_y, layout.at_bottom, now, animated);
            st.set_hovered(currently_hovered, now, layout.at_bottom, animated);
            let visibility = st.effective_visibility(now, layout.at_bottom, animated);
            let expand = st.expand.value_at(now);
            let drag_glow = st.drag_glow.value_at(now);
            let dragging = st.dragging.is_some();
            let schedule = st.schedule(now, animated);
            let stamp = st.last_activity_at;
            (visibility, expand, drag_glow, dragging, schedule, stamp)
        };

        // 悬停或拖动期间保持标准箭头光标，避免底层可选文字把光标切回 I-beam
        window.set_cursor_style(CursorStyle::Arrow, hitbox);
        if dragging {
            window.set_window_cursor_style(CursorStyle::Arrow);
        }

        if visibility > 0.004 {
            let (track_color, thumb_color, rim_color) =
                resolve_colors(self.tokens, visibility, expand, drag_glow);
            if track_color.a > 0.002 {
                let track_bounds = layout.track_bounds(bounds);
                let track_r = f32::from(track_bounds.size.width) * 0.5;
                window.paint_quad(
                    fill(track_bounds, track_color).corner_radii(Corners::all(px(track_r))),
                );
            }
            if thumb_color.a > 0.004 {
                let thumb_bounds = layout.thumb_bounds(bounds, expand);
                let thumb_r = f32::from(thumb_bounds.size.width) * 0.5;
                if let Some(rim) = rim_color {
                    window.paint_quad(quad(
                        thumb_bounds,
                        Corners::all(px(thumb_r)),
                        thumb_color,
                        Edges::all(px(0.75)),
                        rim,
                        BorderStyle::Solid,
                    ));
                } else {
                    window.paint_quad(
                        fill(thumb_bounds, thumb_color).corner_radii(Corners::all(px(thumb_r))),
                    );
                }
            }
        }

        // 动效调度：补间中要下一帧；停驻等待期挂单发定时器；彻底静止 0 帧开销
        let view = window.current_view();
        match schedule {
            FadeSchedule::Animate => {
                prepaint.state.borrow_mut().fade_timer = None;
                window.request_animation_frame();
            }
            FadeSchedule::Wait(wait) => {
                if let Some(stamp) = activity_stamp {
                    let mut st = prepaint.state.borrow_mut();
                    let already_armed = st.fade_timer.as_ref().is_some_and(|(t, _)| *t == stamp);
                    if !already_armed {
                        let delay = wait + Duration::from_millis(4);
                        let task = window.spawn(cx, async move |cx| {
                            cx.background_executor().timer(delay).await;
                            let _ = cx.update(|_, cx| cx.notify(view));
                        });
                        st.fade_timer = Some((stamp, task));
                    }
                }
            }
            FadeSchedule::Idle => {
                prepaint.state.borrow_mut().fade_timer = None;
            }
        }

        // ── 鼠标事件接线 ──
        {
            let st = prepaint.state.clone();
            let hb = hitbox.clone();
            let handle = self.handle.clone();
            let scroller = self.scroller.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || event.button != MouseButton::Left
                    || !hb.is_hovered(window)
                {
                    return;
                }
                cx.stop_propagation();
                window.prevent_default();
                let click_y = f32::from(event.position.y);
                let now = Instant::now();
                let animated = animations_enabled();
                handle.start_drag();
                let grab_offset = if layout.hits_thumb(click_y) {
                    (click_y - layout.thumb_top).clamp(0.0, layout.thumb_height)
                } else {
                    let (target_scroll_y, grab) = layout.jump_for_track_click(click_y);
                    handle.set_offset(point(px(0.0), px(-target_scroll_y)));
                    let _ = scroller.update(cx, |sc, cx| sc.note_external_scroll(cx));
                    grab
                };
                st.borrow_mut()
                    .begin_drag(grab_offset, now, layout.at_bottom, animated);
                cx.notify(view);
            });
        }

        {
            let st = prepaint.state.clone();
            let hb = hitbox.clone();
            let handle = self.handle.clone();
            let scroller = self.scroller.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                let now = Instant::now();
                let animated = animations_enabled();
                let now_hovered = hb.is_hovered(window);
                let drag_grab = st.borrow().dragging;

                if let Some(grab_offset) = drag_grab {
                    // 防御性兜底：若鼠标在窗口外松开左键未收到 MouseUp，移动回来时立即收场
                    if event.pressed_button != Some(MouseButton::Left) {
                        handle.end_drag();
                        let mut guard = st.borrow_mut();
                        guard.hovered = now_hovered;
                        guard.finish_drag(now, animated);
                        cx.notify(view);
                        return;
                    }
                    let target_top = f32::from(event.position.y) - grab_offset;
                    let target_scroll_y = layout.scroll_y_for_thumb_top(target_top);
                    handle.set_offset(point(px(0.0), px(-target_scroll_y)));
                    let _ = scroller.update(cx, |sc, cx| sc.note_external_scroll(cx));
                    st.borrow_mut().hovered = now_hovered;
                    cx.notify(view);
                    return;
                }

                if st
                    .borrow_mut()
                    .set_hovered(now_hovered, now, layout.at_bottom, animated)
                {
                    cx.notify(view);
                }
            });
        }

        {
            let st = prepaint.state.clone();
            let handle = self.handle.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
                if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                    return;
                }
                let ended = st
                    .borrow_mut()
                    .finish_drag(Instant::now(), animations_enabled());
                if ended {
                    handle.end_drag();
                    cx.notify(view);
                }
            });
        }

        {
            let st = prepaint.state.clone();
            window.on_mouse_event(move |_: &MouseExitEvent, phase, _window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                let mut guard = st.borrow_mut();
                if guard.dragging.is_none()
                    && guard.set_hovered(
                        false,
                        Instant::now(),
                        layout.at_bottom,
                        animations_enabled(),
                    )
                {
                    cx.notify(view);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vp(w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(0.0), px(0.0)), size(px(w), px(h)))
    }

    #[test]
    fn 内容未超出视口时不显示滚动条() {
        assert!(ChatScrollbarLayout::compute(vp(800.0, 600.0), 600.0, 600.0, 0.0, true).is_none());
        assert!(ChatScrollbarLayout::compute(vp(800.0, 600.0), 420.0, 600.0, 0.0, false).is_none());
    }

    #[test]
    fn 几何避让顶栏与右侧导航rail互不重叠() {
        let b = vp(900.0, 600.0);
        let layout = ChatScrollbarLayout::compute(b, 2400.0, 600.0, 900.0, true).unwrap();
        // 顶部避开 24px 透明顶栏按钮
        assert!(layout.track_top >= PANE_HEADER_HEIGHT_PX + 4.0 - 1e-3);
        // 有 rail 时命中区严格落在右缘 10px 内，不侵入 right: 10..34px 的 nav_rail
        let hit_left = f32::from(layout.hit_bounds.origin.x);
        assert!((900.0 - hit_left - HIT_WIDTH_WITH_RAIL_PX).abs() < 1e-3);
        // 静息 4px 宽，展开 7px 宽，左沿仍 >= 900 - 10
        let idle = layout.thumb_bounds(b, 0.0);
        let active = layout.thumb_bounds(b, 1.0);
        assert!((f32::from(idle.size.width) - IDLE_WIDTH_PX).abs() < 1e-3);
        assert!((f32::from(active.size.width) - ACTIVE_WIDTH_PX).abs() < 1e-3);
        assert!(f32::from(active.origin.x) >= 900.0 - HIT_WIDTH_WITH_RAIL_PX - 1e-3);
    }

    #[test]
    fn 滑块拖动与轨道点击坐标往返精确() {
        let b = vp(800.0, 600.0);
        let layout = ChatScrollbarLayout::compute(b, 3000.0, 600.0, 1200.0, false).unwrap();
        // 顶部 -> 0，底部 -> max_scroll_y，中间精确还原
        assert_eq!(layout.scroll_y_for_thumb_top(layout.track_top), 0.0);
        assert!(
            (layout.scroll_y_for_thumb_top(layout.track_top + layout.track_height)
                - layout.max_scroll_y)
                .abs()
                < 1e-3
        );
        assert!((layout.scroll_y_for_thumb_top(layout.thumb_top) - 1200.0).abs() < 1e-2);

        // 点击轨道顶部附近：grab_offset 自动贴合实际钳制后的滑块，拖拽零跳变
        let click_y = layout.track_top + 4.0;
        let (target_y, grab) = layout.jump_for_track_click(click_y);
        assert_eq!(target_y, 0.0);
        assert!((grab - 4.0).abs() < 1e-3);
    }

    #[test]
    fn 流式贴底追尾不误唤醒_历史回看停手保留余影_贴底淡出归零() {
        let t0 = Instant::now();
        let mut st = ScrollbarState::default();
        // 初始贴底：静默不可见
        st.sync_scroll(1000.0, true, t0, true);
        assert_eq!(st.effective_visibility(t0, true, true), 0.0);

        // 流式输出贴底追加：scroll_y 变大但始终贴底 -> 不唤醒
        let t1 = t0 + Duration::from_millis(50);
        st.sync_scroll(1080.0, true, t1, true);
        assert_eq!(st.effective_visibility(t1, true, true), 0.0);

        // 向上滚出底部 -> 立刻唤醒并平滑淡入
        let t2 = t1 + Duration::from_millis(50);
        st.sync_scroll(700.0, false, t2, true);
        assert_eq!(st.schedule(t2, true), FadeSchedule::Animate);
        let t_awake = t2 + FADE_IN_DURATION + Duration::from_millis(10);
        assert!((st.effective_visibility(t_awake, false, true) - 1.0).abs() < 1e-4);
        assert!(matches!(st.schedule(t_awake, true), FadeSchedule::Wait(_)));

        // 超过停驻 + 淡出时长后：历史态保留轻盈余影且彻底停止调度
        let t_rest = t2 + FADE_DELAY + FADE_DURATION + Duration::from_millis(20);
        assert!(
            (st.effective_visibility(t_rest, false, true) - RESTING_HISTORY_VISIBILITY).abs()
                < 1e-4
        );
        assert_eq!(st.schedule(t_rest, true), FadeSchedule::Idle);

        // 滚回底部并静置 -> 彻底淡出归零
        let t_back = t_rest + Duration::from_millis(50);
        st.sync_scroll(1080.0, true, t_back, true);
        let t_gone = t_back + FADE_DELAY + FADE_DURATION + Duration::from_millis(20);
        assert_eq!(st.effective_visibility(t_gone, true, true), 0.0);
        assert_eq!(st.schedule(t_gone, true), FadeSchedule::Idle);
    }

    #[test]
    fn 半路淡出时再次悬停平滑接续不跳变() {
        let t0 = Instant::now();
        let mut st = ScrollbarState::default();
        st.sync_scroll(500.0, false, t0, true);
        st.sync_scroll(300.0, false, t0 + Duration::from_millis(10), true);
        // 进入淡出中段
        let t_mid = t0 + Duration::from_millis(10) + FADE_DELAY + FADE_DURATION / 2;
        let vis_before = st.effective_visibility(t_mid, false, true);
        assert!(vis_before > RESTING_HISTORY_VISIBILITY && vis_before < 1.0);
        // 半路移入悬停：当前帧透明度严格连续不跳变
        assert!(st.set_hovered(true, t_mid, false, true));
        let vis_after = st.effective_visibility(t_mid, false, true);
        assert!((vis_after - vis_before).abs() < 1e-4);
    }
}
