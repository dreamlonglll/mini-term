//! GPUI 渲染层:终端 view/element、主题桥。不含业务逻辑。
//!
//! # 本 crate 产出什么
//!
//! ## 1. 终端渲染(`terminal` 模块)—— 整个改造的核心
//!
//! 把 [`mt_terminal::TerminalEmulator`] 的 grid 画成 GPUI 元素,替掉 xterm.js。
//! 自己实现的:字形绘制与列宽、光标、选择高亮、滚动回看、鼠标上报、IME 预编辑、
//! 行级 damage 追踪。
//!
//! 入口是 [`TerminalView`](terminal::TerminalView)(Entity,带焦点/键盘/IME);
//! [`TerminalElement`] 是它内部用的裸元素,一般不直接用。
//!
//! 背景图透出的关键:**背景色等于默认背景的 cell 不发 quad**。
//!
//! ## 2. 主题桥([`theme_bridge`])
//!
//! `themes/<id>/theme.json`(由 `mt_theme_packs::ThemePacks` 读出原文)→
//! 终端配色 [`TerminalTheme`] + `gpui_component` 的 `ThemeConfig`,
//! 外加「按主题包 id 切换」的运行时入口。
//!
//! ## 3. 图标体系([`icons`])
//!
//! 厂商图标 / 技术栈徽标 / 文件树图标 / 四态状态灯,全部**自绘矢量**
//! (无资产、无宿主接线、可多色、几何可单测)。替掉 mt-app 现有的
//! 「CL/CX/GK 两字母文本」与「三形圆点」两处占位 —— 接线总表见该模块注释。
//!
//! ## 3.5 终端内查找(`terminal::search` + `terminal::search_bar`)
//!
//! 替掉 xterm.js 的 `@xterm/addon-search`:引擎建在 alacritty 的
//! `RegexIter` 上,一次枚举完全 buffer 的命中,计数 / 跳转 / 高亮三件事共用一份
//! 结果集;查找条是普通的 `absolute` 子元素,旧版那条「rAF 每帧量 pane 矩形」
//! 的定位轮询整个删掉。宿主接线见 [`terminal::search_bar`] 的模块注释。
//!
//! ## 4. 背景图([`background`])
//!
//! 主题包背景图的 cover/focus 铺放 + 压暗纱罩。原版挂在 `#root`(窗口级),
//! 这里既可以窗口级铺,也可以只铺终端区([`TerminalView::set_background_art`])。
//!
//! ## 4.5 动效([`motion`])+ 趋势图([`chart`])
//!
//! [`motion`] 是全仓动画行为的**唯一闸门**:`prefers-reduced-motion` 的等价开关
//! (探测在 mt-app,这里只存结论)+ 一次性过渡基件(跑完自停,不走
//! `with_animation`)。谁停谁豁免的逐条对照表在该模块注释里。
//!
//! [`chart`] 是自绘的双轴趋势图(面积曲线 + 柱 + 网格),替 recharts;
//! 几何全是纯函数,轴标签由宿主摆。
//!
//! ## 4.6 tooltip([`tooltip`])
//!
//! 全仓 tooltip 的**唯一入口**(mt-app 也从这里取)。上游 gpui-component 那款
//! 字号是在 `refine_style` 之前钉的 `text_sm`,想降一档就得每个调用点都记得
//! 挂一次样式,所以气泡仍自绘;停留时长则由上游 API 给足(gpui-pre 0.3.5 的
//! `tooltip_show_delay`),挂 [`tooltip::TooltipExt`] 的方法即是全仓统一档
//! [`tooltip::SHOW_DELAY`]。曾经那套「二段延迟」已退役,记档见该模块注释。
//!
//! ## 4.7 单行省略文本 —— 已退役,用 `div().truncate()`
//!
//! 曾有一个自绘的 `TruncatedText`:gpui 0.2.2 的 `truncate()` 在**宽度随内容走**
//! 的 flex 项上只裁剪、画不出「…」(文本测量缓存按 `wrap_width` 命中,nowrap 时
//! 第一次 MaxContent 测量一锤定音),另有高 DPI 下「放得下也出…」的取整坑。
//! 这三条 gpui-pre 0.3.5 全部修在上游(`elements/text.rs:679-694` 的缓存判据
//! 新增 `truncate_width.is_none() && text_layout.truncate_width.is_none()`、
//! `:709-723` 的「老实整形后放得下就不截断」、`taffy.rs:45` 改 `disable_rounding()`
//! 且 `:412` 把测量宽度 ceil 到整设备像素),故整块删除。
//!
//! 现在一律 `div().truncate().child(text)`;需要保留头部/中段时还有
//! `text_ellipsis_start()` / `text_ellipsis_middle()`(0.2.2 时代没有)。
//!
//! ## 5. 布局复用件(尽量用 gpui-component,别自己造)
//!
//! | mini-term 现状 | GPUI 侧对应 |
//! |---|---|
//! | Allotment 三栏主布局 | `gpui_component::resizable` |
//! | 递归 SplitNode 树(分屏) | 同上,嵌套使用;树结构本身是业务,留在 `mt-app` |
//! | FileTree | `gpui_component::tree` |
//! | Tab 栏 | `gpui_component::tab` |
//! | 各种 Modal | `gpui_component::dialog` |
//!
//! # 进度
//!
//! - ✅ 逐 cell 绘制、ANSI/256/truecolor、bold/italic/underline/inverse、
//!   四态光标、滚轮回看、鼠标选择 + 剪贴板
//! - ✅ IME 预编辑([`TerminalView`](terminal::TerminalView) 实现 `EntityInputHandler`)
//! - ✅ 鼠标上报(1000/1002/1003 × X10/1005/1006)
//! - ✅ 行级 damage 追踪([`terminal::damage`])
//! - ✅ 主题桥([`theme_bridge`])+ 背景图渲染([`background`])
//! - ✅ 滚动条([`terminal::scrollbar`]):拖滑块 / 点轨道翻页 / 闲置淡出 / alt screen 不画
//! - ✅ 拖选停留自动复制([`terminal::selection_dwell`]),默认关闭以兼容旧语义
//! - ✅ 终端内查找([`terminal::search`] 引擎 + [`terminal::search_bar`] 浮动查找条):
//!   字面/大小写/正则三模式 × 整词、全 buffer 计数、环形上下一个、两档命中高亮
//! - ✅ 图标体系([`icons`])
//! - ⬜ 下划线花样(DOUBLE/DOTTED/DASHED 统一降级实线,gpui 只有 wavy 一种)
//! - ⬜ 回退字形溢出裁剪(宽字符回退到非等宽字体时可能糊出格子边界)

pub mod background;
pub mod chart;
pub mod icons;
pub mod motion;
pub mod terminal;
pub mod theme_bridge;
pub mod tooltip;

pub use background::{BackgroundArtElement, Fit, background_art, fit_bounds};
pub use chart::{ChartCanvas, ChartColors, ChartKey, ChartModel, ChartStyle};
pub use icons::{AiVendor, BrandIcon, FileArt, FileIcon, StatusDot, StatusKind, TechIcon};
pub use motion::{Transition, TransitionSpec, TweenMap, reduce_motion, set_reduce_motion};
pub use terminal::{
    CopiedTip, DamageStats, DwellConfig, FlashLine, FrameGeometry, HighlightKind, HighlightSpan,
    InstallInputHandler, MINI_REFRESH_MS, MiniTerminalElement, OnGridResize, OnInput, OnPaste,
    OnSearchClose, OnSelectionCopied,
    PasteAction, PreeditText, ScrollbarStyle, SearchBarEvent, SearchBarLabels, SearchColors,
    SearchDirection,
    SearchHighlights, SearchLimits, SearchMatch, SearchOptions, TerminalElement, TerminalSearch,
    TerminalSearchBar, TerminalStyle, TerminalTheme, TerminalView, is_text_input_key,
    keystroke_to_bytes, paste_to_bytes, rgb8,
};
pub use theme_bridge::{
    Appearance, AppliedThemePack, BackgroundArt, ThemePackColors, ThemePackDef, ThemeTokens,
    switch_to_builtin, switch_to_theme_pack,
};

// OSC 4/10/11/12 调色板查询的应答不在渲染层:由会话层(`mt-service` 的 `TerminalSession`)
// 用 `mt_terminal::emulator_color_rgb` 答,GUI 换主题时经 `TerminalTheme::to_palette` 把纯
// RGB 调色板推过去。无头运行时也要能答,所以这件事不能依赖 gpui 的颜色类型。
