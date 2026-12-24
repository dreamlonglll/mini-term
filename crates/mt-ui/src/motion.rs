//! 全局「减少动画」闸 + 一次性过渡基件(跑完自停)。
//!
//! # 1. 闸:`prefers-reduced-motion` 的等价物
//!
//! 原版是 WebView2 里的 `@media (prefers-reduced-motion: reduce)`
//! (`src/styles.css:388-478`),它在 Windows 上由**系统设置 → 辅助功能 →
//! 视觉效果 → 动画效果**驱动(Win32 侧就是 `SPI_GETCLIENTAREAANIMATION`)。
//! GPUI 没有媒体查询,于是把同一件事收成一个进程级布尔量:宿主启动时探测一次
//! 写进 [`set_reduce_motion`],所有动画消费方读 [`reduce_motion`]。
//!
//! **探测代码不在这里**:全仓的 Win32 调用统一住在 mt-app(`tray.rs` /
//! `notify.rs` / `i18n.rs` 都是),mt-ui 不引 `windows` crate。
//! 落点见 `crates/mt-app/src/motion.rs`。
//!
//! # 2. 原版哪些停、哪些豁免(逐条对照,别一刀切)
//!
//! `styles.css` 的 reduce 段先用通配规则把**所有** animation/transition 压到
//! 0.01ms、循环次数压到 1,然后逐条开豁免。照抄的结论:
//!
//! | 原版类名 | reduce 下 | 本模块对应 |
//! |---|---|---|
//! | `.animate-blink`(状态灯闪烁 / 更新红点 / 中转连接中) | **停** | [`blinks`] |
//! | `.animate-pulse`(骨架屏) | **停** | [`blinks`] |
//! | `.animate-glow` | **停** | (GPUI 侧无消费方) |
//! | `.done-tag` 的 `tagFadeIn` | 原版**停**(压成瞬时);**2026-11-21 起豁免**,理由见常量注释 | [`TAG_FADE_IN`] |
//! | `.toast-card` 的 `toastSlideIn` | 原版**停**(压成瞬时);**2026-09-19 起豁免**,理由见常量注释 | [`TOAST_SLIDE_IN`] |
//! | `.animate-status-spin` / `.animate-spin`(**进行中**指示器) | 继续转,周期放慢到 2.4s | [`spin_period`] |
//! | 浮层进出场(`.overlay-*` / `.ctx-menu` / `.prompt-*`) | **豁免**,原速播完 | [`OVERLAY_IN`] 等 |
//! | `.terminal-swap-in` / `.panel-swap-in` / `.pane-enter` | **豁免** | [`PANE_ENTER`] 等 |
//! | `.drawer-tab-indicator` / `.git-section-*` | **豁免** | [`TAB_INDICATOR`] / [`SECTION_TOGGLE`] |
//! | `.usage-fade-in` / `.usage-rank-bar` | **豁免** | [`USAGE_FADE_IN`] / [`RANK_BAR`] |
//!
//! 豁免面这么大是有原文依据的(`styles.css:415-421`):Windows 上把视觉效果调成
//! 「最佳性能」的人也会落进 reduce 分支,他们要的是别卡,不是「界面凭空跳变」。
//! 所以**转场照播,闪烁全停**。本模块把这条口径固化成 [`TransitionSpec`] 的
//! `respects_reduce` 位:豁免的那些一律 `false`。
//!
//! # 3. 一次性过渡基件:为什么不用 `gpui::with_animation`
//!
//! `AnimationElement` 的状态 key 是 **ElementId**(存在 window 的 element state
//! 表里),这带来三个够呛的性质:
//!
//! 1. id 必须逐处唯一且跨帧稳定,否则要么共享进度、要么每帧从头播;
//! 2. 元素离开一帧树再回来 = 状态没了 = 重播(切项目、滚动出可视区都会碰);
//! 3. 它包装的是**元素**,而我们有些补间要的是**数值**(排行条的宽度、
//!    面积图的高度)——那些得先算出数再喂给布局。
//!
//! 于是照搬 K 批终端滚动条那套手法:**记起始时刻,绘制时按 elapsed 插值,
//! 到终态就不再请求帧**。状态挂在**视图**(Entity)上而不是元素上,所以
//! 「被打断重启」是显式调用 [`Transition::restart`],不靠 id 变化去骗。
//!
//! # 4. 怎么用
//!
//! ```ignore
//! // 视图字段
//! fade: mt_ui::motion::Transition,
//!
//! // 需要重播时(例如面板刚进入 Ready 相位)
//! self.fade.restart();
//!
//! // render 里:一句话拿到进度,并在没跑完时自动要下一帧
//! let p = self.fade.drive(window);
//! div().opacity(p).mt(px(6.0 * (1.0 - p)))
//! ```
//!
//! 值补间(旧值 → 新值,值不变就不动)用 [`TweenMap`]:
//!
//! ```ignore
//! let w = self.bars.value("rank-项目A", ratio);   // 目标变了才起补间
//! …
//! if self.bars.drive(window) { /* 还有条目在跑,已自动请求下一帧 */ }
//! self.bars.sweep();   // 本帧没读到的条目丢掉(等价于 DOM 里那行没了)
//! ```

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use gpui::{AnyWindowHandle, App, EntityId, Subscription, Window, WindowVisibility};

// ─── 闸 ──────────────────────────────────────────────────────
//
// 两道闸,来源与粒度都不同:
//
// | 闸 | 来源 | 管什么 |
// |---|---|---|
// | [`reduce_motion`] | 系统「动画效果」开关(宿主探测写入) | 只管**没被豁免**的那几条([`TransitionSpec::respects_reduce`])+ 闪烁 + spinner 放慢 |
// | [`animations_enabled`] | 设置页「启用动画」(`terminalAnimations`,宿主同步写入) | **全部**动画:关掉时一次性过渡一律直达终态,闪烁停,spinner 放慢 |
//
// 2026-11-21 用户拍板「启用动画开关管全部动画」:此前它只闸终端区换场与三处浮层开合,
// 抽屉 / 菜单 / 弹窗 / toast / 用量面板各说各话。现在它是全仓唯一的用户口径 ——
// 走本模块基件([`Transition`] / [`ValueTween`] / [`TweenMap`])的天然服从;
// 走 `gpui::with_animation` 的那些由宿主把 gpui 自己那道 `App::reduce_motion`
// 闸跟着它拧(`mt-app::motion::sync_switch`),同样服从。
//
// **spinner 关了也只放慢不停**:停住的「进行中」指示器读作卡死,与 reduce 同一口径。

/// 进程级「减少动画」开关。默认 `false`(= 不减少)——非 Windows 平台没有探测
/// 实现,也就恒定按「系统没开减弱动效」处理。
static REDUCE_MOTION: AtomicBool = AtomicBool::new(false);

/// 用户的「启用动画」总开关。默认 `true`(配置缺省就是开)。
static ANIMATIONS_ENABLED: AtomicBool = AtomicBool::new(true);

/// 系统是否要求减少动画。
pub fn reduce_motion() -> bool {
    REDUCE_MOTION.load(Ordering::Relaxed)
}

/// 写入闸的新值,返回**是否发生了变化**(宿主据此决定要不要 `refresh_windows`)。
pub fn set_reduce_motion(reduce: bool) -> bool {
    REDUCE_MOTION.swap(reduce, Ordering::Relaxed) != reduce
}

/// 用户开没开「启用动画」。关掉 = 全部动画直达终态(spinner 例外,只放慢)。
pub fn animations_enabled() -> bool {
    ANIMATIONS_ENABLED.load(Ordering::Relaxed)
}

/// 写入总开关,返回**是否发生了变化**。只该由宿主的同步点调(见模块注释)。
pub fn set_animations_enabled(enabled: bool) -> bool {
    ANIMATIONS_ENABLED.swap(enabled, Ordering::Relaxed) != enabled
}

/// 闪烁类动画这一帧该不该动。reduce 或总开关关掉时恒 `false` —— 状态本身由
/// 形状+颜色编码,不靠闪烁传达(原版通配规则把 `.animate-blink` /
/// `.animate-pulse` 停在第一帧)。
pub fn blinks() -> bool {
    blinks_with(reduce_motion(), animations_enabled())
}

/// [`blinks`] 的纯函数本体(单测不碰进程级闸:别的用例在并发读它)。
fn blinks_with(reduced: bool, enabled: bool) -> bool {
    !reduced && enabled
}

/// reduce 下「进行中」指示器的旋转周期(`styles.css:409-413` 的 2.4s)。
pub const REDUCED_SPIN_PERIOD: Duration = Duration::from_millis(2400);

/// 旋转周期过闸。**不会返回 0** —— 一个停住的 spinner 不是「安静」,是在说谎
/// (看上去就是卡死),所以 reduce / 总开关关掉时只放慢不停。
pub fn spin_period(base: Duration) -> Duration {
    spin_period_with(base, reduce_motion(), animations_enabled())
}

/// [`spin_period`] 的纯函数本体。
fn spin_period_with(base: Duration, reduced: bool, enabled: bool) -> Duration {
    if reduced || !enabled {
        REDUCED_SPIN_PERIOD
    } else {
        base
    }
}

// ─── 永续动画低频泵 ──────────────────────────────────────────
//
// spinner 旋转/状态点闪烁这类**永不停**的动画,原先走
// `gpui::with_animation(Animation::new(..).repeat())` —— `AnimationElement`
// 只要没播完就每帧 `request_animation_frame()`,而 `.repeat()` 意味着永不完:
// 一颗 8px 的点足以把整窗按满帧率连续重绘,**前后台通吃**,`mt-app::redraw`
// 的 30fps/后台 5fps 节拍完全被架空。实测(2026-08-31 GPU 悬崖诊断)在显存
// 吃紧、整窗纹理被驱动挤进共享内存的机器上,这条帧率就是「挂着 AI 时 GPU
// 80~99%」的直接来源。
//
// 换成两半:
// - **相位**从进程级墙钟推导([`pulse_phase`]),不做逐元素状态 —— 终端有
//   输出时动画搭 PTY 重绘的便车,平滑度与从前无差,额外代价为零;
// - **保底节拍**由一条共享低频泵兜住「终端静默时动画也得走」:前台
//   [`PULSE_TICK`] 一拍,后台每 [`PULSE_INACTIVE_EVERY`] 拍才刷一次(同时把
//   动画周期放慢 [`PULSE_INACTIVE_SLOWDOWN`] 倍,免得 500ms 的拍距在 0.8~1s
//   的周期上踩出「看着没动」的走样)。窗口一个刷新周期内没有任何动画再来
//   登记就从泵上摘除,泵空转即停 —— 与 `mt-app::redraw::Pump` 同款
//   「空跑一拍就收摊」,不留常驻定时器。
//
// **窗口不可见(最小化 / 显示器休眠)时这条泵整个停掉**,一帧都不画:
// gpui 在 `WindowVisibility::Hidden` 下本来就不再向平台要帧,可 `cx.notify`
// 会走 `WindowInvalidator::wake_platform` 把它硬叫醒(gpui-pre
// `window.rs:229-237`,注释原文「so a frame request is delivered even if the
// platform stops requesting frames for idle windows」),所以只能由泵自己认。登记过的 view **原样留着**,
// 恢复可见时由每扇窗口自带的 `observe_window_visibility` 订阅
// ([`PulseWindow::_visibility`])把它们叫醒一帧 —— 它们一渲染就重新调
// [`pulse_phase`],泵随之起来。这一条与「失焦降频」是两档:失焦但看得见时
// 画面还在人眼前,只降到 2fps,不停。
//
// 泵触发用的是 **`cx.notify(挂动画的 view)`** 而不是 `window.refresh()`:
// refresh 会置 `refreshing` 位、绕过所有 view 级缓存做全量 CPU 重渲染
// (实测同尺寸下单帧 CPU 是 notify 路的 ~4.6 倍);notify 只弄脏登记过的
// view,其余面板照走缓存 —— 与上游 `request_animation_frame` 的
// 「notify 当前 view」同一语义,只是节拍从每帧换成了低频定时。
//
// **顺滑档**([`pulse_phase_smooth`]):10fps 对转圈够用(读的是「在转」),对
// 透明度呼吸、横扫的流光亮带不够 —— 2s 的周期只有 20 个台阶,流光每拍跳出
// 文字宽度的 7%,一眼看得出一顿一顿。这类动画登记成顺滑档:只要前台可见窗口里
// 有顺滑动画,泵就按 [`set_smooth_pulse_fps`] 给的帧率(跟随设置页的「前台
// 帧率」,默认 30、封顶 60)走,而且这些快拍**只 notify 登记了顺滑动画的
// view**;其余 view(项目树、标签页上的转圈灯)仍按 [`PULSE_TICK`] 刷。后台、
// 最小化两档口径不变。顺滑动画一离开树,下一拍就退回 10fps。

/// 前台保底节拍毫秒数:100ms(10fps)。AI 思考中无输出时 spinner 靠它步进。
const PULSE_TICK_MS: u64 = 100;
const PULSE_TICK: Duration = Duration::from_millis(PULSE_TICK_MS);

/// 顺滑档的缺省帧率:与 `mt-app::redraw` 的前台缺省 30fps 一致。
pub const DEFAULT_SMOOTH_PULSE_FPS: u32 = 30;

/// 顺滑档帧率的取值区间。下限与普通档同为 10fps;上限 60 —— 呼吸 / 流光在 60fps
/// 以上肉眼无差,而每一拍都是整个会话视图的一次重建。
pub const SMOOTH_PULSE_FPS: RangeInclusive<u32> = 10..=60;

static SMOOTH_FPS: AtomicU32 = AtomicU32::new(DEFAULT_SMOOTH_PULSE_FPS);

/// 设顺滑档帧率(宿主跟着设置页的「前台帧率」下发,越界钳进 [`SMOOTH_PULSE_FPS`])。
/// 下一拍起生效,不必重启泵。水波纹(`crate::wave`)的重绘帧率以同一个值为上限。
pub fn set_smooth_pulse_fps(fps: u32) {
    SMOOTH_FPS.store(clamp_smooth_fps(fps), Ordering::Relaxed);
}

fn clamp_smooth_fps(fps: u32) -> u32 {
    fps.clamp(*SMOOTH_PULSE_FPS.start(), *SMOOTH_PULSE_FPS.end())
}

/// 顺滑档一拍的时长。点击 / 移入水波纹的限帧也按它走(见 `crate::wave` 的「限帧重绘」)。
pub(crate) fn smooth_tick() -> Duration {
    smooth_tick_of(SMOOTH_FPS.load(Ordering::Relaxed))
}

/// 把一拍的下限 `cap` 对齐成屏幕刷新间隔的整数倍(不短于 `cap` 的最小那个)。
///
/// 60 除不尽 144:硬按 60 出帧,上屏是 14 / 21ms 交替;对齐成 48 每帧都停 3 次刷新。水波纹的节拍
/// 与悬停出帧限速(`mt-app::hover_pace`)必须用同一个结果,两把尺子长短不一会互相错位。
///
/// 取不到刷新率就用 `cap`;对齐要掉两成半以上帧率的(60fps 上限配 75Hz 屏,对齐是 37.5)也不对齐。
pub fn align_to_refresh(cap: Duration, refresh: Option<Duration>) -> Duration {
    let Some(refresh) = refresh.filter(|r| !r.is_zero()) else {
        return cap;
    };
    // 59.94 / 60 这类标称误差不该多算一次刷新
    let vsyncs = (cap.as_secs_f64() / refresh.as_secs_f64() - 0.1)
        .ceil()
        .max(1.0);
    let aligned = refresh.mul_f64(vsyncs);
    if aligned.as_secs_f64() * 0.75 > cap.as_secs_f64() {
        cap
    } else {
        aligned
    }
}

fn smooth_tick_of(fps: u32) -> Duration {
    Duration::from_micros(1_000_000 / u64::from(clamp_smooth_fps(fps)))
}

/// 判「到没到拍」时的宽限:定时器醒得比约定早几毫秒、或顺滑档 3 拍(99ms)凑一个
/// 100ms 普通拍时,不至于整整错过一拍。
const PULSE_SLACK: Duration = Duration::from_millis(10);

/// 后台每几拍刷一次(5 × 100ms = 500ms)。后台窗口上的 spinner 只是「还活着」
/// 的信号,2fps 足够传达,代价是前台满帧档的 1/30。
const PULSE_INACTIVE_EVERY: u64 = 5;

/// 纯后台可见时的单拍睡眠时长:直接睡满 500ms,免去每 100ms 无效切回主线程。
const PULSE_INACTIVE_TICK: Duration = Duration::from_millis(PULSE_TICK_MS * PULSE_INACTIVE_EVERY);

/// 后台把动画周期放慢的倍数。500ms 拍距若踩在 0.9s 周期上,相邻两帧相位差
/// 过半圈,旋转会走样成来回抖;放慢到 3.6s 后每拍走约 1/7 圈,方向清晰。
const PULSE_INACTIVE_SLOWDOWN: u32 = 4;

thread_local! {
    static PULSE: RefCell<PulsePump> = RefCell::new(PulsePump::default());
}

/// 连续推进的虚拟相位时钟:记录累计有效毫秒数,前台 1:1 推进,后台按 `1 / PULSE_INACTIVE_SLOWDOWN`
/// 推进。切焦点时只改变后续流速、不重算历史,彻底消除相位瞬间跳变。
#[derive(Clone, Copy, Debug)]
struct PhaseClock {
    last: Instant,
    last_active: bool,
    accum_ms: f64,
}

impl PhaseClock {
    fn new(now: Instant, active: bool) -> Self {
        Self {
            last: now,
            last_active: active,
            accum_ms: 0.0,
        }
    }

    fn advance(&mut self, now: Instant, active: bool) -> f64 {
        let dt_ms = now.saturating_duration_since(self.last).as_secs_f64() * 1000.0;
        let scale = if self.last_active {
            1.0
        } else {
            1.0 / PULSE_INACTIVE_SLOWDOWN as f64
        };
        self.accum_ms += dt_ms * scale;
        self.last = now;
        self.last_active = active;
        self.accum_ms
    }
}

/// 泵一觉睡多久。按快慢排序:要换到更快的一档时换一代任务接管(见 [`pulse_phase`]),
/// 不等慢档那一觉睡完。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum PulseSleep {
    /// 前台有顺滑动画:[`smooth_tick`]。
    Smooth,
    /// 前台只有普通动画:[`PULSE_TICK`]。
    #[default]
    Normal,
    /// 只剩后台可见窗口:[`PULSE_INACTIVE_TICK`]。
    Slow,
}

impl PulseSleep {
    fn delay(self) -> Duration {
        match self {
            Self::Smooth => smooth_tick(),
            Self::Normal => PULSE_TICK,
            Self::Slow => PULSE_INACTIVE_TICK,
        }
    }
}

/// 距上次刷新够不够一拍(`None` = 还没刷过,算到拍)。
fn pulse_due(last: Option<Instant>, now: Instant, period: Duration) -> bool {
    last.is_none_or(|t| now.saturating_duration_since(t) + PULSE_SLACK >= period)
}

/// 保底泵本体。状态全在主线程,`thread_local` 零通知 —— 与全局闸同款朴素做法。
#[derive(Default)]
struct PulsePump {
    /// 泵在跑吗。同一时刻只有最新 `generation` 的任务有效。
    running: bool,
    /// 任务代号:换到更快的一档时递增,旧任务醒来自退。
    generation: u64,
    /// 当前运行中的任务睡的是哪一档。
    sleep: PulseSleep,
    /// 上次按普通档([`PULSE_TICK`])刷前台窗口的时刻。顺滑档的快拍之间按它凑普通拍。
    last_normal: Option<Instant>,
    /// 上次按后台档([`PULSE_INACTIVE_TICK`])刷后台窗口的时刻。
    last_inactive: Option<Instant>,
    windows: Vec<PulseWindow>,
}

struct PulseWindow {
    handle: AnyWindowHandle,
    /// 自上次泵触发以来,窗口里登记过动画的 view(= [`pulse_phase`] 的调用方),
    /// 第二项 = 它登记过顺滑档。触发即取走;一轮下来还是空的,说明动画都卸载了,
    /// 该摘除这个窗口。
    views: Vec<(EntityId, bool)>,
    /// 本窗口的连续相位时钟:同窗内所有同周期指示灯共用,天然同相且切焦点不跳。
    clock: PhaseClock,
    /// 可见性订阅。**一 drop 就退订**,所以必须存住;窗口被摘除时随之失效,
    /// 下次有动画登记会连订阅一起重建。回调见 [`on_pulse_visibility`]。
    _visibility: Subscription,
}

/// 一拍里对单个窗口的处置。纯判定,单测钉它。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PulseAction {
    /// 到拍且上轮有登记:notify 登记过的 view,开始新一轮观察。
    Refresh,
    /// 前台窗口没到普通拍,但有顺滑动画:只 notify 登记了顺滑档的 view,其余登记留着。
    RefreshSmooth,
    /// 还没到这扇窗口的拍:什么都不做,登记记录保留。
    Wait,
    /// 窗口不可见:一帧都不画,登记原样留着,而且**不替这条泵续命** ——
    /// 全部窗口都在睡就连定时器一起收摊,恢复由订阅叫醒。
    Sleep,
    /// 到拍但上轮没人登记:动画已从树上消失,把窗口从泵上摘掉。
    Drop,
}

/// `normal_due` / `inactive_due`:这一拍够不够前台普通档 / 后台档的一拍;
/// `painted` / `smooth_painted`:上轮有没有 view 登记过(顺滑档的)动画。
fn pulse_action(
    window_visible: bool,
    window_active: bool,
    normal_due: bool,
    inactive_due: bool,
    painted: bool,
    smooth_painted: bool,
) -> PulseAction {
    // 可见性先判:最小化的窗口连「该不该摘」都不该下结论 —— 它只是没人看,
    // 不代表动画从树上消失了
    if !window_visible {
        return PulseAction::Sleep;
    }
    let due = if window_active {
        normal_due
    } else {
        inactive_due
    };
    if due {
        if painted {
            PulseAction::Refresh
        } else {
            PulseAction::Drop
        }
    } else if window_active && smooth_painted {
        // 没到普通拍不下「摘不摘」的结论:观察窗口以普通拍为界
        PulseAction::RefreshSmooth
    } else {
        PulseAction::Wait
    }
}

/// 决定下一拍睡哪一档:`None` = 停泵;前台有顺滑动画走顺滑档;有前台活跃窗走普通档;
/// 全为后台可见窗直接睡满后台档。
fn next_pulse_sleep(
    has_windows: bool,
    any_awake: bool,
    any_active: bool,
    any_smooth: bool,
) -> Option<PulseSleep> {
    if !has_windows || !any_awake {
        None
    } else if any_active && any_smooth {
        Some(PulseSleep::Smooth)
    } else if any_active {
        Some(PulseSleep::Normal)
    } else {
        Some(PulseSleep::Slow)
    }
}

/// 窗口可见性变了。恢复可见时整条移出条目并把登记过的 view 叫醒一帧:
/// 若动画仍在树上,它们一渲染就重新调 [`pulse_phase`],条目、订阅与泵随之重建;
/// 若动画在最小化期间已卸载,不会带着空 views 与可见性订阅残留在泵里。
fn on_pulse_visibility(visibility: WindowVisibility, window: &mut Window, cx: &mut App) {
    if !visibility.is_visible() {
        return;
    }
    let id = window.window_handle().window_id();
    let removed = PULSE.with(|pump| {
        let mut pump = pump.borrow_mut();
        pump.windows
            .iter()
            .position(|w| w.handle.window_id() == id)
            .map(|pos| pump.windows.swap_remove(pos))
    });
    if let Some(mut entry) = removed {
        let views = std::mem::take(&mut entry.views);
        // 延迟到当前回调返回后再 drop Subscription,避免在订阅分派中重入退订
        cx.defer(move |_| drop(entry));
        for (view, _) in views {
            cx.notify(view);
        }
    }
}

/// 把累计有效毫秒数折成 `period` 周期里的相位(0..1)。
fn phase_of_ms(accum_ms: f64, period: Duration) -> f32 {
    let period_ms = period.as_secs_f64() * 1000.0;
    if period_ms <= 0.0 {
        return 0.0;
    }
    (accum_ms.rem_euclid(period_ms) / period_ms) as f32
}

/// 当前墙钟在 `period` 周期里的相位(0..1)。
#[cfg(test)]
fn phase_of(elapsed: Duration, period: Duration) -> f32 {
    phase_of_ms(elapsed.as_secs_f64() * 1000.0, period)
}

fn spawn_pulse_loop(generation: u64, initial: PulseSleep, cx: &mut App) {
    // gpui 的 `AsyncApp::update` 不会失败:App 退出时这个任务连同循环一起被丢弃。
    cx.spawn(async move |cx| {
        let mut sleep = initial;
        loop {
            cx.background_executor().timer(sleep.delay()).await;
            match cx.update(|cx| pulse_tick(generation, cx)) {
                Some(next) => sleep = next,
                None => return,
            }
        }
    })
    .detach();
}

/// 取一个永续动画这一帧的相位(0..1 一圈),并把窗口挂上保底泵。
///
/// **render 里替代 `with_animation(Animation::new(period).repeat())` 用**:
/// 拿返回值直接喂 `VectorIcon::rotation` / 闪烁曲线。窗口在后台时流速自动
/// 放慢 [`PULSE_INACTIVE_SLOWDOWN`] 倍且相位连续不跳变。
///
/// 减弱动效的口径由调用方把住(旋转过 [`spin_period`]、闪烁过 [`blinks`]),
/// 本函数不做判断 —— 谁都不挂树,泵自然就停。
pub fn pulse_phase(period: Duration, window: &Window, cx: &mut App) -> f32 {
    register_pulse(period, false, window, cx)
}

/// [`pulse_phase`] 的顺滑档:前台按 [`set_smooth_pulse_fps`] 的帧率步进(默认 30fps),
/// 给透明度呼吸、流光扫过这类「一顿一顿就看得出来」的连续动画用。转圈灯别用它 ——
/// 10fps 读得出「在转」就够了,每一拍都是调用方整个 view 的一次重建。
pub fn pulse_phase_smooth(period: Duration, window: &Window, cx: &mut App) -> f32 {
    register_pulse(period, true, window, cx)
}

fn register_pulse(period: Duration, smooth: bool, window: &Window, cx: &mut App) -> f32 {
    let active = window.is_window_active();
    let handle = window.window_handle();
    let view = window.current_view();
    let visible = window.is_visible();
    let id = handle.window_id();
    let now = Instant::now();
    // 订阅要在借出 PULSE 之前建好:`observe_window_visibility` 只登记不回调,
    // 但把它塞进 borrow_mut 的作用域里徒增一层嵌套借用的风险
    let fresh = PULSE
        .with(|pump| {
            !pump
                .borrow()
                .windows
                .iter()
                .any(|w| w.handle.window_id() == id)
        })
        .then(|| window.observe_window_visibility(on_pulse_visibility));
    let (spawn_args, accum_ms) = PULSE.with(|pump| {
        let mut pump = pump.borrow_mut();
        if let Some(visibility) = fresh {
            pump.windows.push(PulseWindow {
                handle,
                views: Vec::new(),
                clock: PhaseClock::new(now, active),
                _visibility: visibility,
            });
        }
        let entry = pump
            .windows
            .iter_mut()
            .find(|w| w.handle.window_id() == id)
            .expect("上面要么找到了要么刚 push 进去");
        match entry.views.iter_mut().find(|(v, _)| *v == view) {
            Some((_, was_smooth)) => *was_smooth |= smooth,
            None => entry.views.push((view, smooth)),
        }
        let accum_ms = entry.clock.advance(now, active);
        // 不可见时不起泵:登记留着,恢复可见由订阅叫醒。
        // 已在跑但睡在更慢的一档(后台 500ms / 普通 100ms)而现在要更快的一档:
        // 换一代任务接管,不等旧的那一觉睡完。
        let want = match (active, smooth) {
            (true, true) => PulseSleep::Smooth,
            (true, false) => PulseSleep::Normal,
            (false, _) => PulseSleep::Slow,
        };
        let spawn_args = if !visible || (pump.running && want >= pump.sleep) {
            None
        } else {
            pump.running = true;
            pump.generation = pump.generation.wrapping_add(1);
            pump.sleep = want;
            Some((pump.generation, want))
        };
        (spawn_args, accum_ms)
    });
    if let Some((generation, sleep)) = spawn_args {
        spawn_pulse_loop(generation, sleep, cx);
    }
    phase_of_ms(accum_ms, period)
}

/// 泵的一拍:按处置口径刷新/摘除各窗口。返回下一次该睡多久,`None` 表示停泵(停时已自收 `running`)。
///
/// 停泵有两条路:窗口全摘光(动画都卸载了),或**所有窗口都不可见**
/// ([`PulseAction::Sleep`])—— 后者是「最小化就一帧不画」那条,
/// 连定时器都不留,恢复由 [`on_pulse_visibility`] 接手。
fn pulse_tick(generation: u64, cx: &mut App) -> Option<PulseSleep> {
    let now = Instant::now();
    let (stale, normal_due, inactive_due, entries) = PULSE.with(|pump| {
        let mut pump = pump.borrow_mut();
        if !pump.running || pump.generation != generation {
            return (true, false, false, Vec::new());
        }
        let normal_due = pulse_due(pump.last_normal, now, PULSE_TICK);
        if normal_due {
            pump.last_normal = Some(now);
        }
        let inactive_due = pulse_due(pump.last_inactive, now, PULSE_INACTIVE_TICK);
        if inactive_due {
            pump.last_inactive = Some(now);
        }
        let entries: Vec<(AnyWindowHandle, bool, bool)> = pump
            .windows
            .iter()
            .map(|w| {
                (
                    w.handle,
                    !w.views.is_empty(),
                    w.views.iter().any(|(_, smooth)| *smooth),
                )
            })
            .collect();
        (false, normal_due, inactive_due, entries)
    });
    if stale {
        return None;
    }

    // 有没有还活着的可见窗口。全睡了或全摘光就没必要再留定时器空转
    let mut any_awake = false;
    let mut any_active = false;
    // 前台窗口这一拍刷了顺滑档的 view:它们若还在树上,渲染时会重新登记,下一拍接着快拍
    let mut any_smooth = false;
    for (handle, painted, smooth_painted) in entries {
        // 窗口已关按 Drop 处理 —— 弱引用失效是正常生命周期
        let (action, active) = handle
            .update(cx, |_, window, _| {
                let visible = window.is_visible();
                let active = window.is_window_active();
                (
                    pulse_action(
                        visible,
                        active,
                        normal_due,
                        inactive_due,
                        painted,
                        smooth_painted,
                    ),
                    visible && active,
                )
            })
            .unwrap_or((PulseAction::Drop, false));
        if matches!(
            action,
            PulseAction::Refresh | PulseAction::RefreshSmooth | PulseAction::Wait
        ) {
            any_awake = true;
            any_active |= active;
        }
        if active
            && smooth_painted
            && matches!(action, PulseAction::Refresh | PulseAction::RefreshSmooth)
        {
            any_smooth = true;
        }
        let views = PULSE.with(|pump| {
            let mut pump = pump.borrow_mut();
            let id = handle.window_id();
            if action == PulseAction::Drop {
                pump.windows.retain(|w| w.handle.window_id() != id);
                return Vec::new();
            }
            let Some(w) = pump.windows.iter_mut().find(|w| w.handle.window_id() == id) else {
                return Vec::new();
            };
            match action {
                PulseAction::Refresh => std::mem::take(&mut w.views),
                PulseAction::RefreshSmooth => {
                    let (smooth, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut w.views)
                        .into_iter()
                        .partition(|(_, smooth)| *smooth);
                    w.views = rest;
                    smooth
                }
                // Sleep 与 Wait 一样什么都不动 —— 区别只在它不给泵续命
                PulseAction::Wait | PulseAction::Sleep | PulseAction::Drop => Vec::new(),
            }
        });
        // notify 已释放的 view 是无害 no-op(观察者表里查无此人)
        for (view, _) in views {
            cx.notify(view);
        }
    }

    PULSE.with(|pump| {
        let mut pump = pump.borrow_mut();
        if pump.generation != generation {
            return None;
        }
        match next_pulse_sleep(!pump.windows.is_empty(), any_awake, any_active, any_smooth) {
            Some(sleep) => {
                pump.sleep = sleep;
                Some(sleep)
            }
            None => {
                pump.running = false;
                pump.sleep = PulseSleep::default();
                None
            }
        }
    })
}

// ─── 缓动 ────────────────────────────────────────────────────

/// 缓动曲线。取值范围与 CSS 同名关键字一致。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Easing {
    /// 匀速。
    Linear,
    /// CSS 关键字 `ease-out` = `cubic-bezier(0, 0, 0.58, 1)`。
    EaseOut,
    /// `--ease-overlay-in` = `cubic-bezier(0.16, 1, 0.3, 1)`(easeOutExpo,
    /// 起步快、尾段缓,收尾有「停稳」的手感)。
    EaseOutExpo,
    /// `--ease-overlay-out` = `cubic-bezier(0.4, 0, 0.9, 0.6)`。
    EaseOverlayOut,
    /// 大面板下滑入场 = `cubic-bezier(0.2, 0.88, 0.28, 1.0)`:比 `EaseOutExpo` 起步更舒展
    /// (前两帧不再猛冲大半屏),中段流畅推进,尾段温柔稳稳刹停。
    SheetIn,
    /// 大面板上滑退场 = `cubic-bezier(0.3, 0.08, 0.75, 0.25)`:保留供兼容测试。
    SheetOut,
    /// 强 UI 缓出 = `cubic-bezier(0.23, 1, 0.32, 1)`:起步零迟滞、中尾段丝滑收稳,
    /// 进出场与折叠通用(告别 `ease-in` 发粘迟钝)。
    EaseOutUi,
    /// 抽屉 / 侧边栏经典物理曲线 = `cubic-bezier(0.32, 0.72, 0, 1)`:舒展推进、柔和刹停。
    EaseDrawer,
    /// 弹窗 / 浮层 / 抽屉收回退场曲线 = `cubic-bezier(0.28, 0.15, 0.75, 0.45)`:
    /// 起步即刻响应(不似纯 ease-in 发粘),中后段顺滑加速收拢至终点,彻底消除
    /// 强 ease-out 退场在末尾 40% 停滞导致「最后一小块卡住再突然消失」的观感。
    EaseExit,
    /// 从鼠标点 / 触发钮往外弹出的浮层专用二阶欠阻尼弹簧:
    /// 阻尼比 ζ=0.655, ω=7.4, 初速 v0=1.05(配 400~440ms 等价 Apple response≈0.34~0.38s)→
    /// 柔和起步、中段舒展并在 t≈0.54 到达圆润峰值过冲约 **+6.6%**(稳落 5%~10% 甜区),
    /// 随后以自然钟形减速优雅回缩到 1.0。
    SpringPop,
    /// 滑块指示条 / 弹窗落位 / Toast / 折叠箭头用的柔和二阶弹簧:
    /// 阻尼比 ζ=0.815, ω=8.2, 初速 v0=2.5(配 480ms 等价 Apple response≈0.37s)→
    /// 即刻响应不迟滞、极克制气垫微过冲约 **+1.3%**,柔起柔停。
    SpringGentle,
    /// 开关圆球与清脆微交互用的紧致二阶弹簧:
    /// 阻尼比 ζ=0.70, ω=8.0, 初速 v0=1.5 → 干脆回弹约 **+4.7%**,落位利落不突兀。
    SpringSnappy,
}

impl Easing {
    /// 这条曲线的四个三次贝塞尔控制点(`Linear` 与物理弹簧返回 `None`)。
    pub const fn control_points(self) -> Option<(f32, f32, f32, f32)> {
        match self {
            Easing::Linear | Easing::SpringPop | Easing::SpringGentle | Easing::SpringSnappy => {
                None
            }
            Easing::EaseOut => Some((0.0, 0.0, 0.58, 1.0)),
            Easing::EaseOutExpo => Some((0.16, 1.0, 0.3, 1.0)),
            Easing::EaseOverlayOut => Some((0.4, 0.0, 0.9, 0.6)),
            Easing::SheetIn => Some((0.2, 0.88, 0.28, 1.0)),
            Easing::SheetOut => Some((0.3, 0.08, 0.75, 0.25)),
            Easing::EaseOutUi => Some((0.23, 1.0, 0.32, 1.0)),
            Easing::EaseDrawer => Some((0.32, 0.72, 0.0, 1.0)),
            Easing::EaseExit => Some((0.28, 0.15, 0.75, 0.45)),
        }
    }

    /// 这条曲线是否允许在途超过 `1.0`(过冲回弹)。
    pub const fn has_overshoot(self) -> bool {
        matches!(
            self,
            Easing::SpringPop | Easing::SpringGentle | Easing::SpringSnappy
        )
    }
}

/// 归一化欠阻尼二阶弹簧响应(`0.0 → 1.0`,带正初速 `initial_velocity` 消除起步迟滞,
/// 在途自然过冲后平滑回落到 `1.0`)。
///
/// 物理模型:`1 - e^(-ζωt) * (cos(ω_d t) + ((ζω - v0) / ω_d) * sin(ω_d t))`,
/// 尾部 `t ∈ [0.86, 1.0]`(弹簧已自然回落至 ~1.006 以内)经 smoothstep 无痕收敛到精确 `1.0`。
pub fn damped_spring(zeta: f32, omega: f32, initial_velocity: f32, t: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let z = zeta.clamp(0.1, 0.99);
    let sqrt_term = (1.0 - z * z).sqrt();
    let wd = omega * sqrt_term;
    let decay = (-z * omega * t).exp();
    let coeff = (z * omega - initial_velocity) / wd;
    let raw = 1.0 - decay * ((wd * t).cos() + coeff * (wd * t).sin());
    const SETTLE_START: f32 = 0.86;
    if t <= SETTLE_START {
        raw
    } else {
        let u = (t - SETTLE_START) / (1.0 - SETTLE_START);
        let blend = u * u * (3.0 - 2.0 * u);
        raw + (1.0 - raw) * blend
    }
}

/// 把 0..1 的线性进度映射成缓动后的进度。
///
/// 物理弹簧档位(`SpringPop` / `SpringGentle` / `SpringSnappy`)在 `0 < t < 1` 途中会
/// 自然超过 `1.0` 再回缩到精确 `1.0`;单调贝塞尔与 `Linear` 始终落在 `0.0..=1.0`。
pub fn ease(easing: Easing, t: f32) -> f32 {
    match easing {
        Easing::Linear => t.clamp(0.0, 1.0),
        Easing::SpringPop => damped_spring(0.655, 7.4, 1.05, t),
        Easing::SpringGentle => damped_spring(0.815, 8.2, 2.5, t),
        Easing::SpringSnappy => damped_spring(0.70, 8.0, 1.5, t),
        other => match other.control_points() {
            None => t.clamp(0.0, 1.0),
            Some((x1, y1, x2, y2)) => cubic_bezier_at(x1, y1, x2, y2, t),
        },
    }
}

/// CSS `cubic-bezier(x1, y1, x2, y2)` 在横坐标 `x` 处的取值。
///
/// 做法与浏览器一致:x(t) 与 y(t) 都是控制点为 `(0,0) (x1,y1) (x2,y2) (1,1)`
/// 的三次贝塞尔,给定 `x` 先**二分**反解 `t` 再取 `y(t)`。二分 20 次精度 1e-6,
/// 比牛顿法慢但恒收敛(控制点在 0..1 之外时牛顿法会跑飞)。
///
/// 全仓唯一一份:mt-app 原先那份 `ui::cubic_bezier` 已删,`with_animation` 的缓动由
/// [`TransitionSpec::animation`] 包这一个函数给出。
pub fn cubic_bezier_at(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    fn bezier(a: f32, b: f32, t: f32) -> f32 {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    }
    let x = x.clamp(0.0, 1.0);
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    let mut t = x;
    for _ in 0..20 {
        if bezier(x1, x2, t) < x {
            lo = t;
        } else {
            hi = t;
        }
        t = (lo + hi) * 0.5;
    }
    bezier(y1, y2, t)
}

// ─── 过渡规格 ────────────────────────────────────────────────

/// 一条一次性过渡的规格:多久、什么曲线、要不要过减弱动效那道闸。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransitionSpec {
    pub duration: Duration,
    pub easing: Easing,
    /// `true` = reduce 时直达终态(原版被通配规则压成 0.01ms 的那些);
    /// `false` = 原版在 reduce 段里被**点名豁免**,照常播完整动画。
    pub respects_reduce: bool,
}

impl TransitionSpec {
    /// 普通动画:reduce 时直达终态。
    pub const fn new(duration: Duration, easing: Easing) -> Self {
        Self {
            duration,
            easing,
            respects_reduce: true,
        }
    }

    /// 原版 reduce 段里被点名豁免的那些(浮层进出场 / 切终端 / 分屏 /
    /// 抽屉指示条 / 用量面板数据动效),照常播。
    pub const fn exempt(duration: Duration, easing: Easing) -> Self {
        Self {
            duration,
            easing,
            respects_reduce: false,
        }
    }

    /// 这条规格这一刻是否**直达终态**:总开关关掉(一律)、系统 reduce 且本条不豁免、
    /// 或时长为 0。两道闸的值由调用方给,便于单测。
    pub fn skipped(&self, reduced: bool, enabled: bool) -> bool {
        !enabled || (reduced && self.respects_reduce) || self.duration.is_zero()
    }

    /// 这一帧的进度(已缓动)。两道闸的值由调用方给,便于单测。
    pub fn progress_with(&self, elapsed: Duration, reduced: bool, enabled: bool) -> f32 {
        if self.skipped(reduced, enabled) {
            return 1.0;
        }
        let t = elapsed.as_secs_f32() / self.duration.as_secs_f32();
        if t >= 1.0 {
            1.0
        } else {
            ease(self.easing, t)
        }
    }

    /// 还在跑吗(= 还要不要请求下一帧)。终态之后恒 `false`,这是本基件存在的理由。
    pub fn running_with(&self, elapsed: Duration, reduced: bool, enabled: bool) -> bool {
        !self.skipped(reduced, enabled) && elapsed < self.duration
    }

    /// [`progress_with`](Self::progress_with) 的「总开关开着」特例(只看系统 reduce)。
    pub fn progress_at(&self, elapsed: Duration, reduced: bool) -> f32 {
        self.progress_with(elapsed, reduced, true)
    }

    /// [`running_with`](Self::running_with) 的「总开关开着」特例(只看系统 reduce)。
    pub fn running_at(&self, elapsed: Duration, reduced: bool) -> bool {
        self.running_with(elapsed, reduced, true)
    }

    /// 按**当前**两道闸取进度 —— 运行期的消费方一律走这个(或 [`Transition`])。
    pub fn progress_live(&self, elapsed: Duration) -> f32 {
        self.progress_with(elapsed, reduce_motion(), animations_enabled())
    }

    /// 按**当前**两道闸判还在不在跑。
    pub fn running_live(&self, elapsed: Duration) -> bool {
        self.running_with(elapsed, reduce_motion(), animations_enabled())
    }

    /// 换成 `gpui::Animation`(给仍走 `with_animation` 的调用点用:时长与曲线
    /// 只在本模块定义一次)。总开关由宿主拧 gpui 那道闸兜住,这里不判。
    pub fn animation(&self) -> gpui::Animation {
        let anim = gpui::Animation::new(self.duration);
        match self.easing {
            Easing::Linear => anim,
            easing => anim.with_easing(move |t| ease(easing, t)),
        }
    }
}

/// 浮层 / 图片灯箱从点击点弹出入场(豁免):440ms + [`Easing::SpringPop`]
/// (对齐 Apple response≈0.38s / Emil Spring 0.4~0.5s,舒展弹出超过约 6.6% 再优雅回缩)。
pub const OVERLAY_IN: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(440), Easing::SpringPop);
/// 浮层退场(豁免):240ms + [`Easing::EaseExit`],顺滑收拢不拖尾不卡顿。
pub const OVERLAY_OUT: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(240), Easing::EaseExit);
/// 右侧悬浮抽屉 / 提交详情栏 / Diff 吸附栏进场(豁免):400ms + [`Easing::EaseDrawer`],
/// 对齐 Skill 抽屉区间(350~500ms),单调舒展滑出并柔和刹停。
pub const DRAWER_IN: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(400), Easing::EaseDrawer);
/// 右侧悬浮抽屉 / 提交详情栏 / Diff 吸附栏退场(豁免):260ms + [`Easing::EaseExit`]。
pub const DRAWER_OUT: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(260), Easing::EaseExit);
/// 弹窗背景毛玻璃快照淡入(豁免):380ms + [`Easing::EaseOutUi`],与大弹窗进场同频舒展淡入。
pub const FROST_IN: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(380), Easing::EaseOutUi);
/// 页面中部的弹窗(用量统计 / 设置 / SSH / 移动端,以及确认框、输入框、搜索、Git 各对话框
/// 等全部弹窗)从窗口顶边整块滑落入场(豁免):
/// 460ms + [`Easing::EaseDrawer`](对齐 Skill Vaul/iOS Sheet 经典曲线 `cubic-bezier(0.32, 0.72, 0, 1)`),
/// 柔起顺推、超长阻尼丝滑刹停,不猛砸不反弹。
pub const SHEET_IN: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(460), Easing::EaseDrawer);
/// 页面中部的弹窗向上收回视口顶边退场(豁免):280ms + [`Easing::EaseExit`],起手即抬升并流畅加速
/// 完全收出视口顶边之上,不在顶边残留卡顿。
pub const SHEET_OUT: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(280), Easing::EaseExit);
/// 右键菜单 / 日期选择器 / 输入框浮层从鼠标点或触发钮弹出(豁免):
/// 400ms + [`Easing::SpringPop`](对齐 Apple response≈0.34s,舒展弹出超过约 6.6% 再优雅回缩)。
pub const MENU_IN: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(400), Easing::SpringPop);
/// 标题栏下拉 / 命令库 / 任务标记 / 查找条 / SSH 浮层 / 悬停预览卡等锚点浮层打开(豁免):
/// 420ms + [`Easing::SpringPop`](对齐 Apple response≈0.36s,从触发点饱满弹出超过约 6.6% 再回缩)。
pub const POPOVER_IN: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(420), Easing::SpringPop);
/// 锚点浮层收起(豁免):240ms + [`Easing::EaseExit`],顺滑收拢回触发点无末尾停滞。
pub const POPOVER_OUT: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(240), Easing::EaseExit);
/// 悬停提示气泡(Tooltip / 边条标签)弹出(豁免):
/// 340ms + [`Easing::SpringPop`](轻盈从容弹出超过约 6.6% 再柔和回缩)。
pub const TOOLTIP_IN: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(340), Easing::SpringPop);
/// 悬停提示气泡 / 边条标签收回退场(豁免):190ms + [`Easing::EaseExit`],顺滑缩回并淡出不硬切。
pub const TOOLTIP_OUT: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(190), Easing::EaseExit);
/// 叶内切 tab 整幅推进(豁免):190ms + [`Easing::EaseOutUi`]。
pub const TERMINAL_SWAP: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(190), Easing::EaseOutUi);
/// 选中滑块指示条(豁免):260ms + [`Easing::SpringGentle`],滑行到位带极柔微弹。
pub const TAB_INDICATOR: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(260), Easing::SpringGentle);
/// 新分出来的格子丝滑落位(豁免):260ms + [`Easing::EaseDrawer`](不越界不撞邻格)。
pub const PANE_ENTER: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(260), Easing::EaseDrawer);
/// 折叠展开(豁免):200ms + [`Easing::EaseOutUi`],干脆无滞后。
pub const SECTION_TOGGLE: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(200), Easing::EaseOutUi);
/// `.usage-fade-in` 0.35s ease-out(**豁免**,`styles.css:471-473`)。
pub const USAGE_FADE_IN: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(350), Easing::EaseOut);
/// `.usage-rank-bar` 的 `transition-[width] duration-500 ease-out`
/// (**豁免**,`styles.css:475-477`)。
pub const RANK_BAR: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(500), Easing::EaseOut);
/// `.toast-card` 进场(豁免):400ms + [`Easing::SpringGentle`](对齐 Skill Sonner 400ms)。
pub const TOAST_SLIDE_IN: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(400), Easing::SpringGentle);
/// `.done-tag` 的 `tagFadeIn 0.3s ease-out`(`styles.css:522`,豁免)。
pub const TAG_FADE_IN: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(300), Easing::EaseOut);

// ── 动画打磨规格(全部豁免 reduce,全部服从总开关) ──
//
// 新加动画一律从这里取,别再写毫秒字面量。

/// 终端区整块换场:切面板(上下推)/ 最大化开合 / 关分屏后邻居扩到位。
pub const AREA_SWAP: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(220), Easing::EaseDrawer);
/// 非终端内容的整幅换场:抽屉换面板、设置页切页、会话面板下钻、文件页「预览 / 源码」、
/// 日期翻月。
pub const PANEL_SWAP: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(190), Easing::EaseOutUi);
/// 左侧中栏(项目列表 + 文件树)推拉开合(豁免):220ms + [`Easing::EaseDrawer`]。
pub const SIDEBAR_TOGGLE: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(220), Easing::EaseDrawer);
/// 列表里的条目被挤动后补位(FLIP:tab chip 新建 / 关闭 / 拖拽落位,toast 叠放重排)。
pub const LIST_REFLOW: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(220), Easing::EaseOutUi);
/// 开关滑块左右走位 + 底色过渡(清脆微弹落位)。
pub const TOGGLE_KNOB: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(220), Easing::SpringSnappy);
/// 折叠箭头旋转(轻盈微弹到位)。
pub const CHEVRON_ROTATE: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(230), Easing::SpringGentle);
/// toast 退场:向右顺滑加速滑出屏外,不拖尾不卡顿。
pub const TOAST_SLIDE_OUT: TransitionSpec =
    TransitionSpec::exempt(Duration::from_millis(240), Easing::EaseExit);

/// 可点击控件的点击水波纹时长(对齐 Material Ripple 500~550ms 流体节奏,按下瞬间 0ms 起波,
/// 双层涟漪从容荡开并柔滑消散)。
pub const WAVE_CLICK_DURATION: Duration = Duration::from_millis(520);
/// 鼠标移入控件的选中波动扩散时长(从光标落点舒展荡开、清晰可见水波感又不显粘滞)。
pub const WAVE_HOVER_DURATION: Duration = Duration::from_millis(460);
/// 鼠标移入悬停底色平滑渐入时长(与移入波纹同频柔和点亮)。
pub const WAVE_HOVER_IN_DURATION: Duration = Duration::from_millis(220);
/// 鼠标移出悬停底色柔和淡出时长(快速划过列表留下柔滑尾韵)。
pub const WAVE_HOVER_OUT_DURATION: Duration = Duration::from_millis(240);

// ─── 关键帧的 gpui 近似 ──────────────────────────────────────

/// `menuPopIn` 的起始上移量:`styles.css:280` 的 `translateY(-6px)`。
pub const MENU_POP_RISE_PX: f32 = 6.0;

/// `menuPopIn` 这一帧的 **(不透明度, 上移像素)** —— 位移是负值,直接喂
/// `.mt(px(..))`(浮层都挂在 `anchored` 里,边距只挪自己)。
///
/// # 刻意丢掉 `scale(0.96)`
///
/// 原版关键帧是 `opacity 0 → 1` + `translateY(-6px) → 0` + `scale(0.96) → 1`
/// (`transform-origin: top left`)。gpui 没有 transform,能等价缩放的只有
/// **改内边距/尺寸**,而那是会改布局的:菜单项的文字会在这 160ms 里跟着挪,
/// 悬停缩略图卡里的 `MiniTerminalElement` 每帧按新框反解一次字号。与 pane
/// 进场同一条取舍(见 `terminal_area::wrap_pane_enter` 的注释)——淡入+位移
/// 是主信号,4% 缩放不值一次逐帧重排。
pub fn menu_pop_in(progress: f32) -> (f32, f32) {
    let p = progress.clamp(0.0, 1.0);
    (p, -MENU_POP_RISE_PX * (1.0 - p))
}

/// `tagFadeIn` 这一帧的 **(不透明度, 缩放)**。
///
/// 关键帧照抄 `styles.css:531-535`:`0% {opacity:0; scale(.6)}` /
/// `60% {opacity:1; scale(1.15)}` / `100% {scale(1)}` —— 60% 处**过冲**再回落,
/// 这一下是它区别于普通淡入的全部。`100%` 那帧没写 opacity,按 CSS 规则从 60%
/// 起保持元素本身的 1。
///
/// 缩放怎么用由调用方定(GPUI 侧的 DONE 标是拿它乘水平内边距 —— 只让药丸
/// 自己横向呼吸,不动字号、不动行高,免得整行在这 300ms 里抖)。
pub fn tag_fade_in(progress: f32) -> (f32, f32) {
    /// 过冲那一帧的时间位置。
    const PEAK_AT: f32 = 0.6;
    const START_SCALE: f32 = 0.6;
    const PEAK_SCALE: f32 = 1.15;
    let p = progress.clamp(0.0, 1.0);
    if p < PEAK_AT {
        let k = p / PEAK_AT;
        (k, START_SCALE + (PEAK_SCALE - START_SCALE) * k)
    } else {
        let k = (p - PEAK_AT) / (1.0 - PEAK_AT);
        (1.0, PEAK_SCALE + (1.0 - PEAK_SCALE) * k)
    }
}

// ─── 一次性过渡 ──────────────────────────────────────────────

/// 一条跑完自停的过渡。状态就是「起始时刻 + 规格」两个字段,挂在视图上。
#[derive(Clone, Copy, Debug)]
pub struct Transition {
    start: Instant,
    spec: TransitionSpec,
}

impl Transition {
    /// 从**现在**开始跑。
    pub fn new(spec: TransitionSpec) -> Self {
        Self {
            start: Instant::now(),
            spec,
        }
    }

    /// 建一条**已经跑完**的(视图初始化时用:不想让首帧就播)。
    pub fn settled(spec: TransitionSpec) -> Self {
        Self {
            // 减去时长即「起点在过去,现在已到终态」;时钟起点附近减不动就退到 now
            start: Instant::now()
                .checked_sub(spec.duration)
                .unwrap_or_else(Instant::now),
            spec,
        }
    }

    /// 被打断重启:起点重置成现在,**从头播**。
    ///
    /// 刻意不做「从当前进度接着播」——原版是 CSS animation 重新挂载,
    /// 语义就是从第一帧开始。数值类的接续补间请用 [`ValueTween`]。
    pub fn restart(&mut self) {
        self.start = Instant::now();
    }

    pub fn spec(&self) -> TransitionSpec {
        self.spec
    }

    pub fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }

    /// 这一帧的进度(已缓动、已过两道闸)。
    pub fn progress(&self) -> f32 {
        self.spec.progress_live(self.elapsed())
    }

    pub fn running(&self) -> bool {
        self.spec.running_live(self.elapsed())
    }

    /// 取进度 + 没跑完就请求下一帧。**render 里只调这一个**。
    ///
    /// `request_animation_frame` 只 notify 当前视图,所以必须在该视图的
    /// `render` 调用链里调 —— 这也正是「终态后不再请求帧」的落点。
    pub fn drive(&self, window: &Window) -> f32 {
        let p = self.progress();
        if self.running() {
            window.request_animation_frame();
        }
        p
    }
}

// ─── 数值补间 ────────────────────────────────────────────────

/// 「旧值 → 新值」的补间(CSS `transition: <prop>` 的等价物)。
///
/// 与 [`Transition`] 的区别:目标值中途变了要**从当前显示值**接着补,
/// 不是从头。原版排行条 500ms 的宽度过渡就是这个语义。
#[derive(Clone, Copy, Debug)]
pub struct ValueTween {
    from: f32,
    to: f32,
    start: Instant,
    spec: TransitionSpec,
}

impl ValueTween {
    /// 建一条**停在 `value` 上**的(首次出现不补间 —— 浏览器同款:
    /// 新插入的元素带着最终样式,没有旧值可补)。
    pub fn settled(value: f32, spec: TransitionSpec) -> Self {
        Self {
            from: value,
            to: value,
            start: Instant::now()
                .checked_sub(spec.duration)
                .unwrap_or_else(Instant::now),
            spec,
        }
    }

    /// 换目标值。与当前目标相同则**什么都不做**(否则每帧都会重启补间,
    /// 结果是永远停在起点 —— recharts 那条 `useAnimationId` 注释踩的就是这个坑)。
    pub fn retarget_at(&mut self, target: f32, now: Instant) {
        if (target - self.to).abs() <= f32::EPSILON {
            return;
        }
        self.from = self.value_at(now);
        self.to = target;
        self.start = now;
    }

    pub fn value_at(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.start);
        let p = self.spec.progress_live(elapsed);
        self.from + (self.to - self.from) * p
    }

    pub fn running_at(&self, now: Instant) -> bool {
        self.spec
            .running_live(now.saturating_duration_since(self.start))
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    /// 起止同值的静止补间(首次 `settled` 建出来、从未变化目标)。
    pub fn is_constant(&self) -> bool {
        (self.to - self.from).abs() <= f32::EPSILON
    }
}

/// 一表多条 [`ValueTween`],按字符串 key 索引(排行条每行一条)。
///
/// 生命周期照抄 DOM:**本帧读到的条目留下,没读到的 [`sweep`](Self::sweep)
/// 掉** —— 行没了就等于元素被卸载,下次再出现按「首次出现」处理(不补间)。
#[derive(Debug)]
pub struct TweenMap {
    spec: TransitionSpec,
    /// 值 + 「最后一次被读到是第几轮」。
    entries: HashMap<String, (ValueTween, u64)>,
    epoch: u64,
}

impl TweenMap {
    pub fn new(spec: TransitionSpec) -> Self {
        Self {
            spec,
            entries: HashMap::new(),
            epoch: 0,
        }
    }

    /// 取这一行这一帧该画的值。首次见到某 key 直接落在目标值上。
    pub fn value_at(&mut self, key: &str, target: f32, now: Instant) -> f32 {
        let epoch = self.epoch;
        if let Some((tween, seen)) = self.entries.get_mut(key) {
            *seen = epoch;
            tween.retarget_at(target, now);
            return tween.value_at(now);
        }
        let tween = ValueTween::settled(target, self.spec);
        let value = tween.value_at(now);
        self.entries.insert(key.to_string(), (tween, epoch));
        value
    }

    /// 同上,时钟取 `Instant::now()`。
    pub fn value(&mut self, key: &str, target: f32) -> f32 {
        self.value_at(key, target, Instant::now())
    }

    /// 还有条目在跑吗。
    pub fn running_at(&self, now: Instant) -> bool {
        self.entries.values().any(|(t, _)| t.running_at(now))
    }

    /// 有条目在跑就请求下一帧,返回是否请求了。
    pub fn drive(&self, window: &Window) -> bool {
        let running = self.running_at(Instant::now());
        if running {
            window.request_animation_frame();
        }
        running
    }

    /// 一帧读完之后调:丢掉这一轮没被读到的条目,并进入下一轮。
    pub fn sweep(&mut self) {
        let epoch = self.epoch;
        self.entries.retain(|_, (_, seen)| *seen == epoch);
        self.epoch = epoch.wrapping_add(1);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// 闸是进程级全局量,测试之间会串味 —— **本 crate 里所有要动闸的用例统一走这个
/// 夹具**(`cargo test` 默认多线程,所以还得用同一把锁串行化;各模块自己造一把
/// 锁就白搭了)。
#[cfg(test)]
pub(crate) fn with_reduce<R>(on: bool, f: impl FnOnce() -> R) -> R {
    use std::sync::Mutex;
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let prev = reduce_motion();
    set_reduce_motion(on);
    let out = f();
    set_reduce_motion(prev);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 一拍对齐屏幕刷新率的整分频_不超过上限() {
        let fps = |cap: f64, hz: f64| {
            let tick = align_to_refresh(
                Duration::from_secs_f64(1.0 / cap),
                Some(Duration::from_secs_f64(1.0 / hz)),
            );
            (1.0 / tick.as_secs_f64() * 10.0).round() / 10.0
        };
        assert_eq!(fps(60.0, 60.0), 60.0);
        assert_eq!(fps(60.0, 59.94), 59.9, "标称误差不多算一次刷新");
        assert_eq!(fps(60.0, 61.0), 61.0);
        assert_eq!(fps(60.0, 120.0), 60.0);
        assert_eq!(fps(60.0, 144.0), 48.0);
        assert_eq!(fps(60.0, 165.0), 55.0);
        assert_eq!(fps(60.0, 240.0), 60.0);
        assert_eq!(fps(60.0, 320.0), 53.3);
        assert_eq!(fps(30.0, 144.0), 28.8);
        assert_eq!(fps(60.0, 75.0), 60.0, "对齐要掉到 37.5,不对齐");
        let cap = Duration::from_micros(16_666);
        assert_eq!(align_to_refresh(cap, None), cap);
        assert_eq!(align_to_refresh(cap, Some(Duration::ZERO)), cap);
    }

    #[test]
    fn 闸的读写与变化判定() {
        with_reduce(false, || {
            assert!(!reduce_motion());
            assert!(blinks());
            assert!(set_reduce_motion(true), "false→true 是一次变化");
            assert!(!set_reduce_motion(true), "同值写入不算变化");
            assert!(reduce_motion());
            assert!(!blinks(), "reduce 下闪烁必须停");
        });
    }

    /// 总开关关掉:闪烁停、spinner 只放慢不停(与 reduce 同口径)。
    /// 走纯函数 —— 进程级总开关别的用例在并发读,不在单测里拧它。
    #[test]
    fn 总开关关掉时闪烁停_spinner_放慢() {
        let base = Duration::from_millis(900);
        assert!(blinks_with(false, true));
        assert!(!blinks_with(false, false), "总开关关掉闪烁必须停");
        assert!(!blinks_with(true, true));
        assert_eq!(spin_period_with(base, false, true), base);
        assert_eq!(spin_period_with(base, false, false), REDUCED_SPIN_PERIOD);
        assert!(
            !spin_period_with(base, false, false).is_zero(),
            "关了也不许停转"
        );
    }

    /// 总开关关掉:豁免与否一律直达终态 —— 这正是它与系统 reduce 的区别。
    #[test]
    fn 总开关关掉时豁免的也直达终态() {
        let normal = TransitionSpec::new(Duration::from_millis(250), Easing::EaseOut);
        let exempt = TransitionSpec::exempt(Duration::from_millis(250), Easing::EaseOut);
        let half = Duration::from_millis(125);
        for spec in [normal, exempt] {
            for reduced in [false, true] {
                assert_eq!(spec.progress_with(half, reduced, false), 1.0, "{spec:?}");
                assert!(
                    !spec.running_with(Duration::ZERO, reduced, false),
                    "{spec:?}"
                );
                assert!(spec.skipped(reduced, false));
            }
        }
        // 开着时与只看 reduce 的旧入口同语义
        assert_eq!(
            exempt.progress_with(half, true, true),
            exempt.progress_at(half, true)
        );
        assert!(exempt.running_with(half, true, true));
        assert!(
            !normal.running_with(half, true, true),
            "不豁免的照旧过 reduce 闸"
        );
    }

    #[test]
    fn 旋转只放慢不停() {
        let base = Duration::from_millis(900);
        with_reduce(false, || assert_eq!(spin_period(base), base));
        with_reduce(true, || {
            // 停住的 spinner 看上去就是卡死 —— 原版为此专门开了豁免
            assert_eq!(spin_period(base), REDUCED_SPIN_PERIOD);
            assert!(!spin_period(base).is_zero());
        });
    }

    #[test]
    fn 相位按周期取模且不越界() {
        let p = Duration::from_millis(900);
        assert_eq!(phase_of(Duration::ZERO, p), 0.0);
        assert!((phase_of(Duration::from_millis(450), p) - 0.5).abs() < 1e-4);
        // 整圈归零,而不是停在 1.0
        assert_eq!(phase_of(Duration::from_millis(900), p), 0.0);
        assert!((phase_of(Duration::from_millis(2250), p) - 0.5).abs() < 1e-4);
        assert!(
            phase_of(Duration::from_secs(86400), p) < 1.0,
            "跑一天也不许越界"
        );
        // 零周期防护:不许除零
        assert_eq!(phase_of(Duration::from_secs(1), Duration::ZERO), 0.0);
    }

    #[test]
    fn 保底泵一拍的处置口径() {
        // 参数:可见, 前台, 普通拍到了, 后台拍到了, 有登记, 有顺滑登记
        // 前台到普通拍:登记过就刷、没登记就摘
        assert_eq!(
            pulse_action(true, true, true, false, true, false),
            PulseAction::Refresh
        );
        assert_eq!(
            pulse_action(true, true, true, false, false, false),
            PulseAction::Drop
        );
        // 后台没到拍:一律等,**不许**因 painted=false 提前摘 ——
        // 它的观察窗口以「刷新」为界,还没刷过下一次就没资格下结论
        assert_eq!(
            pulse_action(true, false, true, false, true, false),
            PulseAction::Wait
        );
        assert_eq!(
            pulse_action(true, false, true, false, false, false),
            PulseAction::Wait
        );
        // 后台到拍:与前台同口径
        assert_eq!(
            pulse_action(true, false, false, true, true, false),
            PulseAction::Refresh
        );
        assert_eq!(
            pulse_action(true, false, false, true, false, false),
            PulseAction::Drop
        );
    }

    /// 顺滑档的快拍:前台没到普通拍时只刷顺滑档的 view;没有顺滑登记就等,不下「摘」的结论。
    /// 后台窗口不吃快拍(后台一律 2fps)。
    #[test]
    fn 顺滑档快拍只刷顺滑登记且不据此摘窗口() {
        assert_eq!(
            pulse_action(true, true, false, false, true, true),
            PulseAction::RefreshSmooth
        );
        assert_eq!(
            pulse_action(true, true, false, false, true, false),
            PulseAction::Wait,
            "只有普通登记:等普通拍"
        );
        assert_eq!(
            pulse_action(true, true, false, false, false, false),
            PulseAction::Wait,
            "没到普通拍不摘"
        );
        assert_eq!(
            pulse_action(true, false, false, false, true, true),
            PulseAction::Wait,
            "后台窗口不吃快拍"
        );
        // 到了普通拍:整窗刷(顺滑与普通的一起)
        assert_eq!(
            pulse_action(true, true, true, false, true, true),
            PulseAction::Refresh
        );
    }

    #[test]
    fn 不可见的窗口一帧都不画也不被摘() {
        // 最小化压倒其余判据:既不刷(没人看)也不摘(动画并没从树上消失)
        for (active, normal_due, inactive_due, painted, smooth) in [
            (true, true, true, true, true),
            (true, false, false, false, false),
            (true, false, false, true, true),
            (false, true, true, true, false),
            (false, false, false, false, false),
        ] {
            assert_eq!(
                pulse_action(false, active, normal_due, inactive_due, painted, smooth),
                PulseAction::Sleep,
                "active={active} normal_due={normal_due} inactive_due={inactive_due} painted={painted} smooth={smooth}"
            );
        }
    }

    #[test]
    fn 后台放慢倍数要压住走样() {
        // 500ms 拍距 × 放慢后的最短常见周期(0.8s×4 = 3.2s):每拍相位差
        // 需明显小于半圈,旋转方向才不至于读反
        let tick_ms = (PULSE_TICK.as_millis() as u64 * PULSE_INACTIVE_EVERY) as f32;
        let slowest_ms = 800.0 * PULSE_INACTIVE_SLOWDOWN as f32;
        assert!(tick_ms / slowest_ms < 0.25, "后台每拍相位差应小于 1/4 圈");
    }

    #[test]
    fn 相位时钟切换前后台连续不跳变() {
        let period = Duration::from_millis(1000);
        let t0 = Instant::now();
        let mut clock = PhaseClock::new(t0, true);
        // 前台走 300ms → 相位 0.3
        let p1 = phase_of_ms(clock.advance(t0 + Duration::from_millis(300), true), period);
        assert!((p1 - 0.3).abs() < 1e-4, "{p1}");
        // 同一时刻切到后台:相位不得跳变
        let p2 = phase_of_ms(
            clock.advance(t0 + Duration::from_millis(300), false),
            period,
        );
        assert!((p2 - p1).abs() < 1e-6, "失焦瞬间跳变: {p1} -> {p2}");
        // 后台走 400ms(1/4 流速 = 有效 100ms)→ 相位 0.4
        let p3 = phase_of_ms(
            clock.advance(t0 + Duration::from_millis(700), false),
            period,
        );
        assert!((p3 - 0.4).abs() < 1e-4, "{p3}");
        // 同一时刻切回前台:相位同样连续不跳变
        let p4 = phase_of_ms(clock.advance(t0 + Duration::from_millis(700), true), period);
        assert!((p4 - p3).abs() < 1e-6, "聚焦瞬间跳变: {p3} -> {p4}");
        // 前台再走 200ms → 相位 0.6
        let p5 = phase_of_ms(clock.advance(t0 + Duration::from_millis(900), true), period);
        assert!((p5 - 0.6).abs() < 1e-4, "{p5}");
    }

    #[test]
    fn 保底泵按前后台动态决定睡眠间隔() {
        assert_eq!(next_pulse_sleep(false, false, false, false), None);
        assert_eq!(
            next_pulse_sleep(true, false, false, false),
            None,
            "全不可见即停泵"
        );
        assert_eq!(
            next_pulse_sleep(true, true, false, false),
            Some(PulseSleep::Slow),
            "全后台可见直接睡满 500ms"
        );
        assert_eq!(
            next_pulse_sleep(true, true, true, false),
            Some(PulseSleep::Normal),
            "有前台活跃窗口维持 100ms"
        );
        assert_eq!(
            next_pulse_sleep(true, true, true, true),
            Some(PulseSleep::Smooth),
            "前台有顺滑动画走顺滑档"
        );
        assert_eq!(
            next_pulse_sleep(true, true, false, true),
            Some(PulseSleep::Slow),
            "顺滑只看前台"
        );
        assert_eq!(PulseSleep::Normal.delay(), PULSE_TICK);
        assert_eq!(PulseSleep::Slow.delay(), PULSE_INACTIVE_TICK);
        // 排序 = 快慢:要换到更快的一档才换一代任务
        assert!(PulseSleep::Smooth < PulseSleep::Normal);
        assert!(PulseSleep::Normal < PulseSleep::Slow);
    }

    #[test]
    fn 顺滑档帧率钳在区间里且比普通档快() {
        assert_eq!(clamp_smooth_fps(0), 10);
        assert_eq!(clamp_smooth_fps(240), 60, "60fps 以上肉眼无差");
        assert_eq!(clamp_smooth_fps(45), 45);
        assert_eq!(
            smooth_tick_of(DEFAULT_SMOOTH_PULSE_FPS),
            Duration::from_micros(33_333)
        );
        assert_eq!(smooth_tick_of(240), Duration::from_micros(16_666));
        assert!(smooth_tick_of(DEFAULT_SMOOTH_PULSE_FPS) < PULSE_TICK);
        // 下限与普通档同速:不会比普通档还慢
        assert!(smooth_tick_of(1) <= PULSE_TICK);
    }

    #[test]
    fn 到拍判定带宽限_顺滑档三拍凑一个普通拍() {
        let t0 = Instant::now();
        assert!(pulse_due(None, t0, PULSE_TICK), "没刷过算到拍");
        assert!(!pulse_due(
            Some(t0),
            t0 + Duration::from_millis(33),
            PULSE_TICK
        ));
        assert!(!pulse_due(
            Some(t0),
            t0 + Duration::from_millis(66),
            PULSE_TICK
        ));
        assert!(
            pulse_due(Some(t0), t0 + Duration::from_millis(99), PULSE_TICK),
            "33ms × 3 = 99ms 也算一个普通拍"
        );
        assert!(
            pulse_due(Some(t0), t0 + Duration::from_millis(95), PULSE_TICK),
            "定时器早醒几毫秒不错过"
        );
        assert!(pulse_due(
            Some(t0),
            t0 + Duration::from_millis(500),
            PULSE_INACTIVE_TICK
        ));
    }

    #[test]
    fn 缓动端点与单调性() {
        for easing in [
            Easing::Linear,
            Easing::EaseOut,
            Easing::EaseOutExpo,
            Easing::EaseOverlayOut,
            Easing::SheetIn,
            Easing::SheetOut,
            Easing::EaseOutUi,
            Easing::EaseDrawer,
            Easing::EaseExit,
        ] {
            assert!(ease(easing, 0.0).abs() < 1e-4, "{easing:?} 起点应为 0");
            assert!((ease(easing, 1.0) - 1.0).abs() < 1e-4, "{easing:?} 终点应为 1");
            assert_eq!(ease(easing, -5.0), 0.0, "{easing:?} 越界要钳住");
            assert_eq!(ease(easing, 5.0), 1.0, "{easing:?} 越界要钳住");
            let mut prev = -1.0;
            for i in 0..=50 {
                let v = ease(easing, i as f32 / 50.0);
                assert!(v >= prev - 1e-4, "{easing:?} 在 t={i} 处回头了");
                prev = v;
            }
        }
    }

    #[test]
    fn ease_out_系前段快尾段缓() {
        // easeOutExpo 半程就该走完大半路程,linear 恰好一半
        assert!((ease(Easing::Linear, 0.5) - 0.5).abs() < 1e-4);
        assert!(ease(Easing::EaseOutExpo, 0.5) > 0.85, "{}", ease(Easing::EaseOutExpo, 0.5));
        assert!(ease(Easing::EaseOut, 0.5) > 0.5);
        // cubic-bezier(0,0,0.58,1) 在 x=0.5 处的标准值 ≈ 0.6836
        assert!((cubic_bezier_at(0.0, 0.0, 0.58, 1.0, 0.5) - 0.6836).abs() < 0.005);
    }

    #[test]
    fn 进度采样_到时长即终态且不再跑() {
        let spec = TransitionSpec::new(Duration::from_millis(400), Easing::Linear);
        assert_eq!(spec.progress_at(Duration::ZERO, false), 0.0);
        assert!((spec.progress_at(Duration::from_millis(100), false) - 0.25).abs() < 1e-4);
        assert!((spec.progress_at(Duration::from_millis(200), false) - 0.5).abs() < 1e-4);
        assert_eq!(spec.progress_at(Duration::from_millis(400), false), 1.0);
        assert_eq!(spec.progress_at(Duration::from_secs(30), false), 1.0);
        // 终态之后不许再请求帧 —— 这是选一次性方案的根本原因
        assert!(spec.running_at(Duration::from_millis(399), false));
        assert!(!spec.running_at(Duration::from_millis(400), false));
        assert!(!spec.running_at(Duration::from_secs(30), false));
    }

    #[test]
    fn reduce_下直达终态_豁免的照播() {
        let normal = TransitionSpec::new(Duration::from_millis(250), Easing::EaseOut);
        let exempt = TransitionSpec::exempt(Duration::from_millis(250), Easing::EaseOut);
        // 普通动画:reduce 时第一帧就是终态,且一帧都不请求
        assert_eq!(normal.progress_at(Duration::ZERO, true), 1.0);
        assert!(!normal.running_at(Duration::ZERO, true));
        // 豁免动画:reduce 与否行为完全一致
        assert_eq!(
            exempt.progress_at(Duration::from_millis(125), true),
            exempt.progress_at(Duration::from_millis(125), false)
        );
        assert!(exempt.running_at(Duration::ZERO, true));
    }

    #[test]
    fn 弹簧缓动端点精确且过冲落在目标区间() {
        let peak_of = |easing: Easing| -> f32 {
            (0..=400)
                .map(|i| ease(easing, i as f32 / 400.0))
                .fold(0.0_f32, f32::max)
        };
        for easing in [
            Easing::SpringPop,
            Easing::SpringGentle,
            Easing::SpringSnappy,
        ] {
            assert!(easing.has_overshoot());
            assert_eq!(ease(easing, 0.0), 0.0, "{easing:?} 起点必须严格为 0");
            assert_eq!(ease(easing, 1.0), 1.0, "{easing:?} 终点必须严格为 1");
            assert_eq!(ease(easing, -1.0), 0.0);
            assert_eq!(ease(easing, 2.0), 1.0);
        }
        // SpringPop: 弹出超过 5%~10% 再回缩,且首帧不猛炸(t=0.06 时不超过 0.16)
        let pop_peak = peak_of(Easing::SpringPop);
        assert!(
            (1.05..=1.10).contains(&pop_peak),
            "SpringPop 峰值过冲应在 5%~10% 之间,实际: {pop_peak}"
        );
        let early = ease(Easing::SpringPop, 0.06);
        assert!(
            early > 0.04 && early < 0.18,
            "SpringPop 首帧应柔和起步不突兀,实际 t=0.06 -> {early}"
        );
        // SpringGentle: 柔和气垫微弹 (1%~3%)
        let gentle_peak = peak_of(Easing::SpringGentle);
        assert!(
            (1.01..=1.03).contains(&gentle_peak),
            "SpringGentle 峰值过冲应在 1%~3% 之间,实际: {gentle_peak}"
        );
        // SpringSnappy: 清脆回弹 (4%~7%)
        let snappy_peak = peak_of(Easing::SpringSnappy);
        assert!(
            (1.04..=1.07).contains(&snappy_peak),
            "SpringSnappy 峰值过冲应在 4%~7% 之间,实际: {snappy_peak}"
        );
    }

    #[test]
    fn 动效常量规格与豁免口径() {
        assert_eq!(OVERLAY_IN.duration, Duration::from_millis(440));
        assert_eq!(OVERLAY_OUT.duration, Duration::from_millis(240));
        assert_eq!(DRAWER_IN.duration, Duration::from_millis(400));
        assert_eq!(DRAWER_OUT.duration, Duration::from_millis(260));
        assert_eq!(FROST_IN.duration, Duration::from_millis(380));
        assert_eq!(SHEET_IN.duration, Duration::from_millis(460));
        assert_eq!(SHEET_IN.easing, Easing::EaseDrawer);
        assert_eq!(SHEET_OUT.duration, Duration::from_millis(280));
        assert_eq!(MENU_IN.duration, Duration::from_millis(400));
        assert_eq!(POPOVER_IN.duration, Duration::from_millis(420));
        assert_eq!(POPOVER_OUT.duration, Duration::from_millis(240));
        assert_eq!(TOOLTIP_IN.duration, Duration::from_millis(340));
        assert_eq!(TOOLTIP_OUT.duration, Duration::from_millis(190));
        assert_eq!(TERMINAL_SWAP.duration, Duration::from_millis(190));
        assert_eq!(TAB_INDICATOR.duration, Duration::from_millis(260));
        assert_eq!(PANE_ENTER.duration, Duration::from_millis(260));
        assert_eq!(SECTION_TOGGLE.duration, Duration::from_millis(200));
        assert_eq!(USAGE_FADE_IN.duration, Duration::from_millis(350));
        assert_eq!(RANK_BAR.duration, Duration::from_millis(500));
        assert_eq!(TOAST_SLIDE_IN.duration, Duration::from_millis(400));
        assert_eq!(TAG_FADE_IN.duration, Duration::from_millis(300));
        for pop in [OVERLAY_IN, MENU_IN, POPOVER_IN, TOOLTIP_IN] {
            assert_eq!(
                pop.easing,
                Easing::SpringPop,
                "{pop:?} 应走 SpringPop 过冲曲线"
            );
        }
        // 退场曲线不得在末尾拖滞卡顿:t=0.80 时仍有 >=25% 路程干脆收拢
        assert!(
            ease(Easing::EaseExit, 0.80) < 0.75,
            "EaseExit 后段应保持收拢速度,避免末尾卡顿"
        );
        for exit in [
            OVERLAY_OUT,
            POPOVER_OUT,
            SHEET_OUT,
            DRAWER_OUT,
            TOOLTIP_OUT,
            TOAST_SLIDE_OUT,
        ] {
            assert_eq!(
                exit.easing,
                Easing::EaseExit,
                "{exit:?} 应走 EaseExit 退场曲线"
            );
        }
        assert!(!DRAWER_IN.easing.has_overshoot());
        assert!(!FROST_IN.easing.has_overshoot());
        for exempt in [
            OVERLAY_IN,
            OVERLAY_OUT,
            DRAWER_IN,
            DRAWER_OUT,
            FROST_IN,
            SHEET_IN,
            SHEET_OUT,
            MENU_IN,
            POPOVER_IN,
            POPOVER_OUT,
            TOOLTIP_IN,
            TOOLTIP_OUT,
            TERMINAL_SWAP,
            TAB_INDICATOR,
            PANE_ENTER,
            SECTION_TOGGLE,
            USAGE_FADE_IN,
            RANK_BAR,
            TOAST_SLIDE_IN,
            AREA_SWAP,
            PANEL_SWAP,
            LIST_REFLOW,
            TOGGLE_KNOB,
            CHEVRON_ROTATE,
            TOAST_SLIDE_OUT,
            TAG_FADE_IN,
        ] {
            assert!(!exempt.respects_reduce, "{exempt:?} 应属豁免面");
        }
    }

    /// `menuPopIn`:淡入 + 从上方 6px 落位,终点严丝合缝(残留位移会让菜单
    /// 永远偏一点、残留透明度会让它永远蒙一层)。
    #[test]
    fn 菜单进场从上方落位() {
        let (a0, dy0) = menu_pop_in(0.0);
        assert_eq!(a0, 0.0);
        assert_eq!(dy0, -MENU_POP_RISE_PX, "起点在终位上方 6px");
        let (a1, dy1) = menu_pop_in(1.0);
        assert_eq!(a1, 1.0);
        assert_eq!(dy1, 0.0);
        // 越界一律钳住
        assert_eq!(menu_pop_in(1.5), (1.0, 0.0));
        assert_eq!(menu_pop_in(-1.0), (0.0, -MENU_POP_RISE_PX));
        // 半程:位移与不透明度都过半
        let (a, dy) = menu_pop_in(0.5);
        assert!((a - 0.5).abs() < 1e-6);
        assert!((dy + 3.0).abs() < 1e-6, "{dy}");
    }

    /// `tagFadeIn` 的过冲:60% 处到 1.15 再回落到 1,不透明度**提前**到顶。
    #[test]
    fn 完成标进场先过冲再回落() {
        let (a0, s0) = tag_fade_in(0.0);
        assert_eq!(a0, 0.0);
        assert!((s0 - 0.6).abs() < 1e-6);
        let (a_peak, s_peak) = tag_fade_in(0.6);
        assert!((a_peak - 1.0).abs() < 1e-6, "60% 处已经全不透明");
        assert!((s_peak - 1.15).abs() < 1e-6, "60% 处是过冲顶点");
        let (a1, s1) = tag_fade_in(1.0);
        assert_eq!(a1, 1.0);
        assert!((s1 - 1.0).abs() < 1e-6, "终点必须正好回到 1,不许停在 1.15");
        // 越界钳住 + 前段单调涨、后段单调落
        assert_eq!(tag_fade_in(2.0), tag_fade_in(1.0));
        assert_eq!(tag_fade_in(-1.0), tag_fade_in(0.0));
        assert!(tag_fade_in(0.3).1 < tag_fade_in(0.5).1);
        assert!(tag_fade_in(0.7).1 > tag_fade_in(0.9).1);
        // 不透明度全程不回头
        let mut prev = -1.0;
        for i in 0..=40 {
            let a = tag_fade_in(i as f32 / 40.0).0;
            assert!(a >= prev - 1e-6, "在 {i} 处回头了");
            prev = a;
        }
    }

    #[test]
    fn 过渡建出来即在跑_settled_则已完成() {
        let spec = TransitionSpec::exempt(Duration::from_millis(300), Easing::Linear);
        let running = Transition::new(spec);
        assert!(running.running());
        assert!(running.progress() < 0.5, "刚建出来应接近 0");
        let done = Transition::settled(spec);
        assert!(!done.running());
        assert_eq!(done.progress(), 1.0);
    }

    #[test]
    fn 重启是从头播不是接着播() {
        let spec = TransitionSpec::exempt(Duration::from_millis(200), Easing::Linear);
        let mut tr = Transition::settled(spec);
        assert_eq!(tr.progress(), 1.0);
        tr.restart();
        assert!(tr.progress() < 0.2, "restart 之后必须回到起点附近");
        assert!(tr.running());
    }

    #[test]
    fn 值补间从当前显示值接着补() {
        let spec = TransitionSpec::exempt(Duration::from_millis(400), Easing::Linear);
        let t0 = Instant::now();
        let mut tween = ValueTween::settled(0.0, spec);
        assert_eq!(tween.value_at(t0), 0.0, "首次出现不补间");

        tween.retarget_at(1.0, t0);
        assert!((tween.value_at(t0 + Duration::from_millis(200)) - 0.5).abs() < 1e-4);
        // 半路改目标:起点是**当前显示值** 0.5,不是 0 也不是 1
        let mid = t0 + Duration::from_millis(200);
        tween.retarget_at(0.0, mid);
        assert!((tween.value_at(mid) - 0.5).abs() < 1e-4);
        assert!((tween.value_at(mid + Duration::from_millis(200)) - 0.25).abs() < 1e-4);
        assert_eq!(tween.value_at(mid + Duration::from_millis(400)), 0.0);
        assert!(!tween.running_at(mid + Duration::from_millis(400)));
    }

    #[test]
    fn 同值重设目标不重启补间() {
        // 每帧都拿同一个目标值调 retarget —— 若不去重会永远停在起点
        let spec = TransitionSpec::exempt(Duration::from_millis(400), Easing::Linear);
        let t0 = Instant::now();
        let mut tween = ValueTween::settled(0.0, spec);
        tween.retarget_at(1.0, t0);
        for step in [0u64, 50, 100, 150, 200] {
            let now = t0 + Duration::from_millis(step);
            tween.retarget_at(1.0, now);
            assert!(
                (tween.value_at(now) - step as f32 / 400.0).abs() < 1e-4,
                "第 {step}ms 的值被重启拖回去了"
            );
        }
    }

    #[test]
    fn 补间表首次落目标_变值才动_没读到就丢() {
        let t0 = Instant::now();
        let mut map = TweenMap::new(TransitionSpec::exempt(
            Duration::from_millis(500),
            Easing::Linear,
        ));
        assert_eq!(map.value_at("a", 0.8, t0), 0.8, "首次出现直接落目标值");
        assert_eq!(map.value_at("b", 0.2, t0), 0.2);
        assert_eq!(map.len(), 2);

        // 目标变了:从旧值补过去
        assert!((map.value_at("a", 0.4, t0) - 0.8).abs() < 1e-4);
        let mid = t0 + Duration::from_millis(250);
        assert!((map.value_at("a", 0.4, mid) - 0.6).abs() < 1e-4);
        assert!(map.running_at(mid));

        // 本轮 a、b 都读过 → sweep 一次两条都留着
        map.sweep();
        assert_eq!(map.len(), 2);
        // 下一轮只读了 a(b 那行从界面上没了)→ 再 sweep,b 被丢掉
        map.value_at("a", 0.4, mid);
        map.sweep();
        assert_eq!(map.len(), 1);
        // 重新出现按「首次出现」处理:直接落目标值,不从旧值补
        assert_eq!(map.value_at("b", 0.9, mid), 0.9);
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn 补间表跑完就不再需要帧() {
        let t0 = Instant::now();
        let mut map = TweenMap::new(TransitionSpec::exempt(
            Duration::from_millis(100),
            Easing::Linear,
        ));
        map.value_at("a", 0.0, t0);
        map.value_at("a", 1.0, t0);
        assert!(map.running_at(t0));
        assert!(!map.running_at(t0 + Duration::from_millis(100)));
        // 空表也不该要帧
        map.sweep();
        map.sweep();
        assert!(map.is_empty());
        assert!(!map.running_at(t0));
    }

    #[test]
    fn 侧栏推拉规格豁免减弱动效且端点单调() {
        const { assert!(!SIDEBAR_TOGGLE.respects_reduce) };
        assert_eq!(SIDEBAR_TOGGLE.duration, Duration::from_millis(220));
        assert_eq!(SIDEBAR_TOGGLE.progress_at(Duration::ZERO, true), 0.0);
        let mid = SIDEBAR_TOGGLE.progress_at(Duration::from_millis(110), true);
        assert!(mid > 0.7 && mid < 0.96, "中段应舒展推进且不过早发呆: {mid}");
        assert_eq!(
            SIDEBAR_TOGGLE.progress_at(SIDEBAR_TOGGLE.duration, true),
            1.0
        );
        assert_eq!(
            SIDEBAR_TOGGLE.progress_with(Duration::from_millis(50), false, false),
            1.0,
            "总开关关掉时直达终态"
        );
    }
}
