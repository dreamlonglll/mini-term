//! 输入框控件行上几颗按钮弹出的浮层（模型·推理强度 / 权限档 / 「…」更多控件 / 上下文环详情）
//! 的开合动画。
//!
//! 口径与右键菜单一致（`crate::menu`）：从触发它的那颗按钮长出来（起点小框 20% 宽 × 10% 高，
//! 钳在卡片底边、贴着按钮那一侧），进场 [`MENU_IN`]、退场 [`OVERLAY_OUT`]；框体（底色 / 边框 /
//! 圆角 / 阴影）由 [`reveal_box`] 按插值矩形画，内容按最终尺寸排好、只被裁剪窗露出来 —— 全程
//! 不透明、不重排，测试量到的卡片尺寸与不包这一层相同；服从「启用动画」总开关；只在动画进行中
//! 要帧（一次性过渡，不是永续动画）。
//!
//! 开关状态仍是视图上那四个布尔位（散在几十处调用点，这里一处不改）；render 时按它们算出
//! 「想显示哪一个」交给 [`ComposerPopoverMotion::frame`] 推进：
//! - 同一个再开（含退场途中又点开）：从当前进度掉头，不跳变；
//! - 关掉：反向播完再从树上卸下，退场中不接鼠标（焦点由各关闭路径照旧还给输入框）；
//! - 直接换成另一个（模型弹层开着时点权限钮等）：旧的当场卸下、新的从零长出来 —— 两张卡在
//!   同一块地方一收一放只会显得乱。
//!
//! 原点在打开那一刻定下，整段开合都朝它收放：权限下拉从「…」菜单里点开时，权限钮下一帧才回到
//! 控件行，这时按「…」钮长出来、也收回「…」钮，半路不换原点。

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    AnyElement, App, Bounds, IntoElement, Pixels, Point, Styled as _, Window, canvas, point, px,
};
use mt_ui::motion::{MENU_IN, OVERLAY_OUT, animations_enabled};

use crate::overlay_motion::{Presence, RevealOrigin, chrome_style, reveal_box};

use super::theme::ChatTokens;

/// 起点小框占卡片终尺寸的比例（宽, 高），与右键菜单根面板同值。
const REVEAL_START: (f32, f32) = (0.2, 0.1);

/// 控件行上会弹出浮层的那几颗按钮（= 浮层本身）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ComposerPopover {
    /// 模型 · 推理强度 pill → 模型弹层（右对齐）。
    Model,
    /// 权限钮 → 权限下拉（左对齐）。
    Mode,
    /// 「…」钮 → 更多控件（左对齐）。
    More,
    /// 上下文环 → 用量详情浮卡（右对齐）。
    Context,
}

impl ComposerPopover {
    const ALL: [ComposerPopover; 4] = [Self::Model, Self::Mode, Self::More, Self::Context];

    fn index(self) -> usize {
        match self {
            Self::Model => 0,
            Self::Mode => 1,
            Self::More => 2,
            Self::Context => 3,
        }
    }

    /// 卡片圆角（与改造前卡片自己画的那一圈同值）。
    fn radius(self) -> f32 {
        match self {
            Self::Context => 10.0,
            _ => 8.0,
        }
    }

    /// 拿不到触发钮位置时（首帧还没画过）退到卡片底边靠对齐那一侧的角上。
    fn fallback_origin(self) -> RevealOrigin {
        match self {
            Self::Model | Self::Context => RevealOrigin::Fraction(1.0, 1.0),
            Self::Mode | Self::More => RevealOrigin::Fraction(0.0, 1.0),
        }
    }
}

/// 四颗触发钮上一帧画在哪（窗口坐标）。这一帧没画的那颗记 `None`（见
/// [`ComposerPopoverMotion::forget_triggers`]），免得拿很久以前的旧位置当原点。
type TriggerBounds = [Option<Bounds<Pixels>>; 4];

/// 原点取触发钮的顶边中点（卡片在按钮正上方，原点会被钳到卡片底边上）。权限下拉从「…」菜单里
/// 点开的那一帧权限钮还没画过，退到「…」钮。
fn trigger_origin(kind: ComposerPopover, bounds: &TriggerBounds) -> Option<Point<Pixels>> {
    let found = bounds[kind.index()].or_else(|| match kind {
        ComposerPopover::Mode => bounds[ComposerPopover::More.index()],
        _ => None,
    })?;
    Some(point(found.center().x, found.top()))
}

#[derive(Clone, Copy, Debug)]
struct MotionState {
    /// 正在树上的那一个（开着，或退场还没播完）。
    shown: Option<ComposerPopover>,
    /// 打开那一刻定下的原点（窗口坐标）；`None` = 走 [`ComposerPopover::fallback_origin`]。
    origin: Option<Point<Pixels>>,
    presence: Presence,
}

impl MotionState {
    fn hidden() -> Self {
        Self {
            shown: None,
            origin: None,
            presence: Presence::hidden(MENU_IN, OVERLAY_OUT),
        }
    }

    /// 朝 `wanted` 推进一步（规则见模块注释）。`trigger` 只在新打开一个时问。
    fn advance(
        mut self,
        wanted: Option<ComposerPopover>,
        trigger: impl FnOnce(ComposerPopover) -> Option<Point<Pixels>>,
        now: Instant,
        animate: bool,
    ) -> Self {
        match wanted {
            Some(kind) if self.shown == Some(kind) && self.presence.mounted_at(now) => {
                if !self.presence.target_open() {
                    self.presence.retarget(1.0, now, animate);
                }
            }
            Some(kind) => {
                let mut presence = Presence::hidden(MENU_IN, OVERLAY_OUT);
                presence.retarget(1.0, now, animate);
                self = Self {
                    shown: Some(kind),
                    origin: trigger(kind),
                    presence,
                };
            }
            None => {
                if self.shown.is_some() && self.presence.target_open() {
                    self.presence.retarget(0.0, now, animate);
                }
            }
        }
        if !self.presence.mounted_at(now) {
            self.shown = None;
            self.origin = None;
        }
        self
    }

    fn frame_at(&self, now: Instant) -> Option<PopoverFrame> {
        let kind = self.shown?;
        if !self.presence.mounted_at(now) {
            return None;
        }
        Some(PopoverFrame {
            kind,
            progress: self.presence.value_at(now),
            origin: self
                .origin
                .map_or(kind.fallback_origin(), RevealOrigin::Window),
            interactive: self.presence.target_open(),
        })
    }
}

/// 这一帧要画的那张浮层卡片与它的开合参数。
#[derive(Clone, Copy, Debug)]
pub(super) struct PopoverFrame {
    pub(super) kind: ComposerPopover,
    progress: f32,
    origin: RevealOrigin,
    /// `false` = 退场中（不接鼠标）。
    pub(super) interactive: bool,
}

impl PopoverFrame {
    /// 把卡片包进开合外壳。卡片本体只留版式与 `border_1()`，底色 / 边框色 / 圆角 / 阴影由
    /// 这里按插值矩形画（[`card_chrome`]）。
    pub(super) fn wrap(self, card: AnyElement, tokens: ChatTokens) -> AnyElement {
        reveal_box(card, self.progress)
            .origin(self.origin)
            .start(REVEAL_START.0, REVEAL_START.1)
            .chrome(card_chrome(self.kind.radius(), tokens))
            .interactive(self.interactive)
            .into_any_element()
    }
}

/// 浮层卡片的框体：与改造前卡片自己画的 `rounded + bg(popover_bg) + border(border_card) +
/// shadow_md` 同值。
fn card_chrome(radius: f32, tokens: ChatTokens) -> gpui::Style {
    chrome_style(|el| {
        el.rounded(px(radius))
            .border_1()
            .border_color(tokens.border_card)
            .bg(tokens.popover_bg)
            .shadow_md()
    })
}

/// 挂在 `AgentSessionView` 上的开合状态（render 只拿 `&self`，所以走 `Cell`）。
pub(super) struct ComposerPopoverMotion {
    state: Cell<MotionState>,
    triggers: Rc<Cell<TriggerBounds>>,
}

impl Default for ComposerPopoverMotion {
    fn default() -> Self {
        Self {
            state: Cell::new(MotionState::hidden()),
            triggers: Rc::new(Cell::new([None; 4])),
        }
    }
}

impl ComposerPopoverMotion {
    /// render 里调：朝 `wanted` 推进，返回这一帧要画的那一张（没有就 `None`）；动画进行中顺手
    /// 要下一帧（`request_animation_frame` 通知的是当前视图，所以必须在 `AgentSessionView`
    /// 的 render 调用链里调）。
    pub(super) fn frame(
        &self,
        wanted: Option<ComposerPopover>,
        window: &Window,
    ) -> Option<PopoverFrame> {
        let now = Instant::now();
        let triggers = self.triggers.get();
        let state = self.state.get().advance(
            wanted,
            |kind| trigger_origin(kind, &triggers),
            now,
            animations_enabled(),
        );
        self.state.set(state);
        if state.presence.running_at(now) {
            window.request_animation_frame();
        }
        state.frame_at(now)
    }

    /// 这一帧不画控件行（交互卡顶替了输入框）：直接收起，不留退场 —— 输入框回来时再按开关
    /// 重新长出来，不会冒出一段没人看见的退场。
    pub(super) fn dismiss(&self) {
        self.state.set(MotionState::hidden());
        self.triggers.set([None; 4]);
    }

    /// 这一帧没画出来的触发钮清掉上一帧记下的位置。在 [`Self::frame`] 之后调（打开那一帧
    /// 读的是上一帧的位置）。
    pub(super) fn forget_triggers(&self, rendered: impl Fn(ComposerPopover) -> bool) {
        let mut bounds = self.triggers.get();
        for kind in ComposerPopover::ALL {
            if !rendered(kind) {
                bounds[kind.index()] = None;
            }
        }
        self.triggers.set(bounds);
    }

    /// 挂进触发钮里的探针（绝对定位铺满按钮，按钮要 `.relative()`）：画的时候记下按钮的位置。
    pub(super) fn probe(&self, kind: ComposerPopover) -> impl IntoElement + use<> {
        let triggers = self.triggers.clone();
        canvas(
            move |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut App| {
                let mut all = triggers.get();
                all[kind.index()] = Some(bounds);
                triggers.set(all);
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    fn at(x: f32, y: f32) -> Point<Pixels> {
        point(px(x), px(y))
    }

    fn no_trigger(_: ComposerPopover) -> Option<Point<Pixels>> {
        None
    }

    /// 打开 → 进场播完；关掉 → 退场途中仍在树上且不接鼠标，播完才卸下。
    #[test]
    fn 开合各播一段_退场播完才卸下() {
        let t0 = Instant::now();
        let s = MotionState::hidden().advance(
            Some(ComposerPopover::Model),
            |_| Some(at(300.0, 500.0)),
            t0,
            true,
        );
        let f = s.frame_at(t0).expect("打开当帧就挂上");
        assert_eq!(f.kind, ComposerPopover::Model);
        assert!(f.interactive);
        assert!(f.progress < 1e-6, "从零长出来");
        assert_eq!(f.origin, RevealOrigin::Window(at(300.0, 500.0)));
        let open = t0 + MENU_IN.duration;
        assert_eq!(s.frame_at(open).unwrap().progress, 1.0);
        assert!(!s.presence.running_at(open), "播完不再要帧");

        let s = s.advance(None, no_trigger, open, true);
        let mid = open + OVERLAY_OUT.duration / 2;
        let f = s.frame_at(mid).expect("退场途中还在树上");
        assert!(!f.interactive, "退场中不接鼠标");
        assert!(f.progress > 0.0 && f.progress < 1.0);
        assert_eq!(
            f.origin,
            RevealOrigin::Window(at(300.0, 500.0)),
            "朝同一个原点收"
        );
        let end = open + OVERLAY_OUT.duration;
        let s = s.advance(None, no_trigger, end, true);
        assert!(s.frame_at(end).is_none());
        assert_eq!(s.shown, None, "播完卸下");
    }

    /// 退场途中又点开同一个：从当前进度掉头，不跳回零，原点不变（不再问触发钮）。
    #[test]
    fn 退场途中再开同一个从当前进度掉头() {
        let t0 = Instant::now();
        let open = t0 + MENU_IN.duration;
        let s = MotionState::hidden()
            .advance(
                Some(ComposerPopover::Mode),
                |_| Some(at(40.0, 600.0)),
                t0,
                true,
            )
            .advance(None, no_trigger, open, true);
        let mid = open + OVERLAY_OUT.duration / 3;
        let before = s.frame_at(mid).unwrap().progress;
        let s = s.advance(
            Some(ComposerPopover::Mode),
            |_| panic!("掉头不换原点"),
            mid,
            true,
        );
        let f = s.frame_at(mid).unwrap();
        assert!((f.progress - before).abs() < 1e-6, "掉头那一刻不跳变");
        assert!(f.interactive);
        assert_eq!(f.origin, RevealOrigin::Window(at(40.0, 600.0)));
    }

    /// 直接换成另一个：旧的当场卸下，新的从零、从新的触发钮长出来。
    #[test]
    fn 换成另一个弹层时旧的当场卸下() {
        let t0 = Instant::now();
        let open = t0 + MENU_IN.duration;
        let s = MotionState::hidden()
            .advance(
                Some(ComposerPopover::Model),
                |_| Some(at(300.0, 500.0)),
                t0,
                true,
            )
            .advance(
                Some(ComposerPopover::Mode),
                |kind| {
                    assert_eq!(kind, ComposerPopover::Mode);
                    Some(at(40.0, 500.0))
                },
                open,
                true,
            );
        let f = s.frame_at(open).unwrap();
        assert_eq!(f.kind, ComposerPopover::Mode);
        assert!(f.progress < 1e-6);
        assert_eq!(f.origin, RevealOrigin::Window(at(40.0, 500.0)));
    }

    /// 总开关关掉：开即全开、关即卸下，不留帧。
    #[test]
    fn 动画关掉时直接到位() {
        let t0 = Instant::now();
        let s = MotionState::hidden().advance(Some(ComposerPopover::More), no_trigger, t0, false);
        let f = s.frame_at(t0).unwrap();
        assert_eq!(f.progress, 1.0);
        assert!(!s.presence.running_at(t0));
        assert_eq!(
            f.origin,
            RevealOrigin::Fraction(0.0, 1.0),
            "没有触发钮位置时退到左下角"
        );
        let s = s.advance(None, no_trigger, t0, false);
        assert!(s.frame_at(t0).is_none());
        assert_eq!(s.shown, None);
    }

    /// 原点取触发钮顶边中点；权限钮这一帧还没画过（从「…」菜单里点开）时退到「…」钮。
    #[test]
    fn 原点取触发钮顶边中点_权限下拉可退到更多钮() {
        let more = Bounds::new(at(100.0, 400.0), size(px(24.0), px(24.0)));
        let mut bounds: TriggerBounds = [None; 4];
        bounds[ComposerPopover::More.index()] = Some(more);
        assert_eq!(
            trigger_origin(ComposerPopover::More, &bounds),
            Some(at(112.0, 400.0))
        );
        assert_eq!(
            trigger_origin(ComposerPopover::Mode, &bounds),
            Some(at(112.0, 400.0)),
            "权限钮没画过时按「…」钮"
        );
        assert_eq!(trigger_origin(ComposerPopover::Model, &bounds), None);
        let perm = Bounds::new(at(40.0, 402.0), size(px(28.0), px(28.0)));
        bounds[ComposerPopover::Mode.index()] = Some(perm);
        assert_eq!(
            trigger_origin(ComposerPopover::Mode, &bounds),
            Some(at(54.0, 402.0))
        );
    }

    /// 这一帧没画的触发钮清掉旧位置，画了的留着。
    #[test]
    fn 没画的触发钮清掉旧位置() {
        let motion = ComposerPopoverMotion::default();
        let b = Bounds::new(at(1.0, 2.0), size(px(3.0), px(4.0)));
        motion.triggers.set([Some(b); 4]);
        motion.forget_triggers(|kind| kind == ComposerPopover::Model);
        let all = motion.triggers.get();
        assert_eq!(all[ComposerPopover::Model.index()], Some(b));
        for kind in [
            ComposerPopover::Mode,
            ComposerPopover::More,
            ComposerPopover::Context,
        ] {
            assert_eq!(all[kind.index()], None);
        }
    }
}
