//! 通用右键菜单基件。对应 `src/utils/contextMenu.ts` + `styles.css` 的 `.ctx-menu*`。
//!
//! # 为什么不用 gpui-component 的 `ContextMenu` / `PopupMenu`
//!
//! 组件库确实带了这两件(`menu/context_menu.rs`、`menu/popup_menu.rs`),四条硬伤
//! 逐条挡在原版观感前面:
//!
//! 1. **勾选与箭头是文本方案**。`PopupMenu` 的勾选项画 `Icon::new(IconName::Check)`、
//!    子菜单箭头画 `IconName::ChevronRight`(**2026-09-19 补记**:入口已挂
//!    `gpui_kit_assets::Assets`,原先记的「0.5.1 不带 svg 资产 → 渲染成空白」
//!    已作废,这两枚现在画得出来)。但原版的勾选恰恰是「`✓ ` / 全角空格前缀」
//!    文本方案,箭头是 CSS `::after` 的 `▸` —— 照抄文本才与原版一字不差。
//! 2. **没有 danger 态**,也没有右对齐的快捷键标签。要补只能逐项走
//!    `PopupMenuItem::element` 自绘,那时行渲染已经全是自己写的了。
//! 3. **配色取 `cx.theme()`**(组件库自己那套 token),而壳里其它每一处都取
//!    [`crate::ui`] 的 `Palette`。菜单是浮层,底色/边框/hover 与面板对不上最扎眼。
//! 4. **`ContextMenu` 是元素包装器,右键即弹**,而终端区的右键必须先问
//!    `prefers_local_handling`(应用抓鼠标时右键要上报给应用,不能弹本地菜单)。
//!    包装器没有这个闸门,只能自己挂 `on_mouse_down`。
//!
//! 于是照 `contextMenu.ts` 的语义自建:**命令式**入口 [`show`](自带「先关上一个」)、
//! 浮层定位在鼠标点、点外/Esc 关闭、hover 展开子菜单、分隔线/标题/danger/禁用/
//! 快捷键标签齐活。
//!
//! # 层级与定位
//!
//! ```text
//! deferred(priority MENU_PRIORITY)      ← 画在所有常规内容与 Dialog 之上
//!  └─ anchored(0,0)
//!      └─ 全窗口透明遮罩(occlude + on_mouse_down = 关闭)
//!          └─ anchored(鼠标点).snap_to_window_with_margin(4px)  ← 贴边自动收拢
//!              └─ 菜单面板(occlude —— 面板内的点击不算「点外」)
//!                  └─ 子菜单 absolute left:100%(挂在父项里,跟着父项走)
//!                      └─ deferred(同优先级) ← 逃出根面板开合动画的裁剪窗
//! ```
//!
//! 贴边翻转由 `snap_to_window_with_margin` 白拿(原版是自己算 `placeInViewport`);
//! **子菜单不翻转** —— 它挂在父项右缘,窗口右边缘外的那点差别留作已知缺口。
//!
//! # 开合动画
//!
//! 走 [`crate::overlay_motion::reveal_box`](裁剪窗展开,不做透明度):根面板从**光标点**
//! 那个角长出来(贴边收拢后光标不在角上时,原点钳进面板 —— 原点跟着换角),子面板从父项
//! 那一侧**横向**展开。收起反向播完才卸:点菜单项时动作立即执行、菜单自己播退场,退场中
//! 不接鼠标,焦点在退场开始时就还。「不接鼠标」对内置面板只拦主键:左键 / 中键 / 移动 /
//! 滚轮在框体内吞掉(双击菜单项的第二下不至于穿透下去点到底下的项目行 / 终端),**右键放过去**
//! —— 点完一项紧接着在原处再右键,要的是再弹一个菜单,退场那 140ms 里整块拦着就弹不出来
//! ([`crate::overlay_motion::RevealBox::pass_secondary_clicks`])。自绘子面板的内容自己挂着
//! 监听,退场时照旧全拦。子面板逐层各有一条在场度([`OpenMenu::panels`]):
//! 悬停换了父项时,刚收起的那层**连同它里面展开着的更深几层**一起反向收回去;上一层还没
//! 长全就展开下一层时,上一层照常长完;子面板的父项在另一层子面板里时,它贴着那层的
//! 裁剪窗右缘走([`submenu_anchor_x`])。
//! 子面板挂在父项里却 `deferred` 出去,是因为根面板的裁剪窗会把挂在它右缘外面的子面板
//! 整块裁掉;同优先级、后登记,照样画在根面板之上。
//!
//! # 高度上限与滚动
//!
//! `anchored` 的贴边只会**平移**面板:条目多到比视口还高时它把顶边钉在 margin 上,
//! 下半截直接溢出窗口外 —— 那些条目既看不见也点不到(项目多的机器上,用量面板的
//! 项目 scope 菜单就是这么丢项的)。所以条目列表另包一层带 [`panel_max_height`]
//! 上限的滚动容器,**但只给叶子层**(判据与理由见 [`is_scrollable`])。
//!
//! 那个上限是「不溢出窗口」的兜底,长列表照样会长到几乎顶满视口 —— 挂在弹窗里的
//! 下拉(用量面板的项目 scope)看着就像整屏被一列项目占了。调用方想要更紧的上限
//! 走 [`show_with`] + [`MenuOptions::max_height`],**只作用于根面板**(子菜单的
//! 版式与滚动另有一套顾虑,见 [`is_scrollable`])。
//!
//! 滚动条走 `gpui_component::scroll::Scrollbar`(常显档):它 absolute 铺满宿主,
//! 所以可滚的那层要多包一层 `relative` 的壳。配色不必操心 —— 主题桥已经把
//! `scrollbar.*` 三个 token 同步成本仓那套(`mt_ui::theme_bridge`),不会像模块
//! 开头列的第 3 条硬伤那样与面板脱节。
//!
//! ⚠️ **滚动条只给「调用方封了高」的根面板**(判据见 [`wants_scrollbar`]),不是
//! 给所有可滚层。「可滚」的判据宽得很 —— 只要这一层没有子菜单父项就算,右键菜单
//! 几乎全中(文件树那几个就是),它们套上壳之后右侧会多出一条轨道/让位边,而它们
//! 本来短得根本滚不动。下拉式菜单(封了高的那种)才是真会溢出、真需要一条能拖的
//! 轨道的那一类。
//!
//! 已知缺口:滚动位置不进视图状态,所以 ↑↓ 选到视口外的条目时不会自动滚过去
//! (鼠标滚轮与拖滚动条正常)。
//!
//! # 自定义元素子菜单([`MenuItem::submenu_element`])
//!
//! 原版 `MenuEntry.submenuRender(host) => cleanup` 的等价物:菜单项悬停时在旁侧
//! 挂**任意自绘面板**(会话分支家族树就是这么挂上去的)。与普通子菜单共用同一套
//! 坐标(父项右缘 `left:100% / top:-4px` + `anchored` 贴边收拢)、同一套展开互斥
//! (`open_path`)与同一套关闭语义(点外 / Esc / 悬停同层别的项),差别只在
//! 内容由调用方给一个 `Fn(&mut Window, &mut App) -> AnyElement`。
//!
//! **清理**:原版返回一个 `cleanup`(`root.unmount()`),这里靠**闭包本身的所有权**
//! —— 菜单收起时 `entries` 整份 drop,闭包捕获的东西(通常是个 `Entity`)随之释放。
//! 与原版的一处偏差:原版在子菜单**收起**时就 unmount(再悬停要重新拉数据),
//! 这里闭包活到整个菜单关闭为止,所以调用方缓存的实体在一次菜单生命周期内复用,
//! 反复悬停不重扫磁盘。
//!
//! **借焦点的面板**:自绘面板可以把焦点要走(终端右键「SSH 连接」的快速连接面板
//! [`crate::ssh_quick_connect`] 要给搜索框接输入法)。菜单为此守两条:焦点不在菜单
//! 容器上时容器的按键处理**只认 Esc**(其余键是那个输入框的 —— 否则空格 / ↵ 会被
//! 当成「点选中项」吃掉,见 [`ContextMenu::owns_focus`]);悬停让展开路径一变就把
//! 焦点收回容器([`ContextMenu::reclaim_focus`]),面板一收起焦点不至于落在没人画
//! 的元素上、Esc 冒不到菜单。面板要借就在每次画出来时自己再借,**但只在 `live` 时借**
//! ([`SubmenuRender`] 的第一个参数):收起途中与整个菜单退场时面板照样要画,那时再借,
//! 就把菜单关闭时刚还给终端的焦点又抢回一个正在消失的输入框 —— 关掉菜单后约 140ms 内
//! 敲的字(含 Ctrl+C)全丢。
//!
//! # 焦点与键盘导航
//!
//! 打开时把焦点收到菜单上(Esc 要有人接),关闭时**先还给打开前那个元素、再执行
//! 菜单项动作**。顺序照抄原版的注释:动作可能同步打开一个输入弹窗并聚焦输入框,
//! 反过来的话还原焦点会把光标从那个输入框上抢走。
//!
//! 原版的键盘导航靠**逐项 DOM 焦点**(每个 `.ctx-menu-item` 都 `tabIndex=-1`,
//! ↑↓ 直接 `.focus()` 下一项,高亮由 `:focus-visible` 与 `:hover` 共用同一条
//! CSS 规则)。这里焦点**只有菜单容器一个**(上面那条纪律的前提:关闭时要能把
//! 焦点原样还回去,逐项收焦点会让「打开前那个元素」记不准),所以选中项改成一份
//! **视图状态** [`OpenMenu::active`](逐层下标的完整路径),高亮自己画成与 hover
//! 同样的底色 —— 观感与原版的 `:focus-visible` 一致。
//!
//! 逐键对照 `contextMenu.ts::onKey`:↑↓ 在**焦点所在那一层**里绕圈(悬停展开了
//! 子菜单但焦点还在上层时,↓ 不会跳进子菜单)、→ 在子菜单父项上展开并进第一项、
//! ← 收起最深一层并把选中还给**展开它的那一项**、Enter/Space 等价于点击、
//! Esc 关闭。原版没有的键(Home/End/首字母跳转)这里也没有。
//!
//! # 覆盖物栈
//!
//! 菜单开着时全局快捷键要让路(原版把 `'menu'` 也压进 `overlayStack`),所以
//! [`show`] / [`ContextMenu::dismiss`] 各自压栈/摘栈,见 [`crate::overlay`]。

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, Global, Hsla, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement, Pixels, Point, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Window, anchored, deferred,
    div, point, prelude::FluentBuilder, px, relative,
};
use gpui_component::scroll::{Scrollbar, ScrollbarMode};
use mt_ui::motion::{MENU_IN, OVERLAY_OUT};
use mt_ui::tooltip::TooltipExt as _;

use crate::overlay;
use crate::overlay_motion::{Presence, RevealOrigin, chrome_style, reveal_box};
use crate::ui;

/// 菜单层的 `deferred` 优先级。
///
/// **必须压过 Dialog**:gpui-base 0.6 的 `Dialog` 自己也是 `deferred`,优先级
/// `10 + 层号`(`gpui-base/src/dialog.rs` 的 `with_priority(10 + self.layer)`),
/// 0.5.1 时代它是普通 `anchored`、不 deferred,菜单用 1 就够。升到 0.6 之后
/// 菜单还停在 1 的话,弹窗里弹出来的菜单(SSH 表单的分组 ▾、搜索结果右键、
/// 命令库编辑弹窗的分组 ▾ …)会**画在弹窗底下**:hover 态亮了、菜单却看不见,
/// 焦点还被它收走,下一发 Esc 关的是这个看不见的菜单而不是弹窗(真机截到过)。
/// 菜单是所有覆盖物里最后开、最先关的那层,永远画在最上面没有反例。
/// `paint_deferred_draws` 按 priority 稳定排序,与嵌套 deferred 的深度预算无关。
pub const MENU_PRIORITY: usize = 100;

/// 根面板开合的起点小框(宽, 高占终尺寸的比例):贴在光标那个角上的一小块。
const ROOT_REVEAL_START: (f32, f32) = (0.2, 0.1);
/// 子面板开合的起点:宽从 0 起、高一开始就是全高 —— 纯横向从父项那一侧飞出来。
const SUBMENU_REVEAL_START: (f32, f32) = (0.0, 1.0);

/// 菜单面板的框体(底色 / 边框 / 圆角 / 阴影)。由开合动画按插值矩形画,面板本体只留版式。
fn panel_chrome() -> gpui::Style {
    chrome_style(|el| {
        el.rounded(px(6.0))
            .border_1()
            .border_color(ui::border_default())
            .bg(ui::bg_overlay())
            .shadow_lg()
    })
}

/// 菜单项被点中时跑的动作。
pub type MenuHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// 自绘子菜单面板的内容构造器(原版 `submenuRender`)。
///
/// 子菜单展开期间**每次菜单重绘都会调一遍**,所以里面别做重活 —— 有状态的面板
/// (要拉数据那种)在闭包里懒建一次 `Entity` 缓存起来,之后只
/// `clone().into_any_element()`。
///
/// 第一个参数 `live`:这一层此刻接不接交互。收起途中(悬停换了父项)与整个菜单退场时
/// 是 `false` —— 面板照常画(退场动画要它),但**不许借焦点**:菜单关闭时已把焦点还给
/// 打开前的元素,退场那 140ms 里再借走,用户紧接着敲的字就进了一个正在消失的输入框
/// (见模块注释「借焦点的面板」)。
pub type SubmenuRender = Rc<dyn Fn(bool, &mut Window, &mut App) -> AnyElement>;

/// 菜单项左侧的领位图标构造器。
///
/// 菜单打开期间每次重绘都会调一遍,里面只画轻量的图标元素(如 `FileIcon` /
/// `VectorIcon`),不要建状态或做重活。
pub type MenuIcon = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

/// 菜单里的一条。与 `contextMenu.ts` 的 `MenuEntry` 一一对应。
pub enum MenuEntry {
    Item(MenuItem),
    Separator,
    /// 不可交互的分组标题(`.ctx-menu-header`)。
    ///
    /// 最早的消费方是终端右键的「SSH 连接」子菜单(连接按 group 分段),那里现已
    /// 换成自绘的快速连接面板;Git 面板的拉取方式、分支操作菜单与启动器段仍在用。
    Header(SharedString),
    /// 左标签、右侧弱化数值的标签行(不可交互)。聊天 ⚙ 菜单的「文字大小 … 13 px」
    /// (orca `DropdownMenuLabel` + 右侧 muted 数值)。
    HeaderValue(SharedString, SharedString),
    /// 自绘的不可交互行(聊天链接菜单的「路径 + 复制钮」头,orca `LinkActionPopover`)。
    /// 每次重绘调一遍,纪律同 [`MenuIcon`];行里自己挂的按钮照常可点(面板 `occlude` 只挡遮罩)。
    Custom(MenuIcon),
}

/// [`show_live`] 的条目构造器:菜单打开时调一次,之后每次「不关菜单」的项
/// ([`MenuItem::keep_open`])执行完再调一次,把禁用态 / 数值刷新成执行后的样子。
pub type MenuBuilder = Rc<dyn Fn(&mut App) -> Vec<MenuEntry>>;

/// 一个可点的菜单项。
pub struct MenuItem {
    label: SharedString,
    /// 标题左侧的领位图标(可选)。未设时不占槽宽,维持既有纯文本菜单的紧凑版式。
    icon: Option<MenuIcon>,
    /// 标题下面那行弱化的补充说明(路径/出处一类),**只展示不参与匹配**。
    ///
    /// 原版没有这一行 —— 它是给「光看标题分不出是哪一个」的列表补出处用的:
    /// Git 面板的仓库下拉里,仓库名取的是目录叶子名,monorepo 里
    /// `services/api`、`legacy/api` 会排出好几个一模一样的「api」。
    detail: Option<SharedString>,
    /// 悬停提示(不撑高行高,用于需要补充说明但保持单行紧凑的菜单项)。
    tooltip: Option<SharedString>,
    /// 右侧那串弱化的快捷键提示,**只展示不参与匹配**(与原版同)。
    shortcut: Option<SharedString>,
    danger: bool,
    disabled: bool,
    /// 非空 = 该项是子菜单父项:悬停展开,自身点击不触发动作。
    submenu: Vec<MenuEntry>,
    /// 自绘子菜单面板。与 [`submenu`](Self::submenu) 互斥(两者都给时以它为准),
    /// 展开/坐标/关闭语义完全相同,只是内容由调用方画。
    submenu_element: Option<SubmenuRender>,
    on_click: Option<MenuHandler>,
    /// 执行后不关菜单(orca 字号项的 `preventDefault`):连按「增大字号」不用反复打开。
    keep_open: bool,
}

impl MenuItem {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            icon: None,
            detail: None,
            tooltip: None,
            shortcut: None,
            danger: false,
            disabled: false,
            submenu: Vec::new(),
            submenu_element: None,
            on_click: None,
            keep_open: false,
        }
    }

    /// 点击 / 回车执行后菜单保持打开。由 [`show_live`] 打开的菜单随后按构造器重建条目。
    pub fn keep_open(mut self) -> Self {
        self.keep_open = true;
        self
    }

    /// 标题左侧挂一枚领位图标(每帧重绘调用,见 [`MenuIcon`])。
    ///
    /// 同一层菜单里只要有任意一项带图标,其余普通项会自动留出同等左槽宽以保持文字
    /// 左缘对齐;全层都没图标时不占任何额外宽度。
    pub fn icon(mut self, render: impl Fn(&mut Window, &mut App) -> AnyElement + 'static) -> Self {
        self.icon = Some(Rc::new(render));
        self
    }

    pub fn on_click(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }

    /// 右侧的快捷键列。**空串 = 不画**:键位表里被用户解绑的动作,
    /// `hotkeys::hotkey_label` 取到的就是空串,菜单项照常列、只是不再标键位。
    pub fn shortcut(mut self, label: impl Into<SharedString>) -> Self {
        let label = label.into();
        self.shortcut = (!label.is_empty()).then_some(label);
        self
    }

    /// 标题底下再挂一行弱化的补充说明(见 [`detail`](Self::detail) 字段注释)。
    ///
    /// 行高会因此变成两行 —— 只给「标题本身不足以认人」的列表用,别拿它当
    /// 通用的说明位铺满整个菜单。
    pub fn detail(mut self, text: impl Into<SharedString>) -> Self {
        self.detail = Some(text.into());
        self
    }

    /// 悬停提示文案(空串不挂)。
    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        self.tooltip = (!text.is_empty()).then_some(text);
        self
    }

    /// 破坏性动作(删除/移除):红字 + 红底 hover。
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn submenu(mut self, entries: Vec<MenuEntry>) -> Self {
        self.submenu = entries;
        self
    }

    /// 挂一块**自绘面板**当子菜单(原版 `submenuRender`)。
    ///
    /// 悬停展开、坐标、贴边、关闭全部走菜单机制,调用方只管内容。
    /// 有状态的面板(要拉数据的那种)在闭包外建 `Entity`,闭包里只 clone:
    ///
    /// ```ignore
    /// let panel = cx.new(|cx| BranchFamilyPanel::new(..., cx));
    /// MenuItem::new(label).submenu_element(move |_live, _window, _cx| panel.clone().into_any_element())
    /// ```
    ///
    /// `live` 的含义与纪律见 [`SubmenuRender`]。
    pub fn submenu_element(
        mut self,
        render: impl Fn(bool, &mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        self.submenu_element = Some(Rc::new(render));
        self
    }

    /// 这一项是子菜单父项吗(普通子菜单 / 自绘面板都算)。
    fn has_submenu(&self) -> bool {
        !self.submenu.is_empty() || self.submenu_element.is_some()
    }

    /// 这一项点得动吗(禁用 / 子菜单父项 / 没挂动作都点不动)。
    /// 渲染与测试共用同一个判据,免得两边漂移。
    pub fn is_actionable(&self) -> bool {
        !self.disabled && !self.has_submenu() && self.on_click.is_some()
    }
}

impl From<MenuItem> for MenuEntry {
    fn from(item: MenuItem) -> Self {
        MenuEntry::Item(item)
    }
}

/// `MenuItem::new(label).on_click(f)` 的简写 —— 菜单大半是这种项。
pub fn item(label: impl Into<SharedString>, f: impl Fn(&mut Window, &mut App) + 'static) -> MenuEntry {
    MenuEntry::Item(MenuItem::new(label).on_click(f))
}

pub fn separator() -> MenuEntry {
    MenuEntry::Separator
}

/// **不进键位表**的那些键的提示串(弹窗 / 面板内部键位:提交框的 Ctrl+Enter、diff 页签的
/// Alt+← 之类)。照抄 `src/utils/hotkeys.ts::comboLabel`:非 mac 是 `Ctrl+Shift+D`,
/// mac 是 `⌘⇧D`(符号直接拼、不加分隔符)。`with_mod` 在 mac 上画 ⌘,所以只用于 Ctrl 与
/// Cmd **两种都绑了**的键(`hotkeys::internal_bindings` 里那些 `ctrl-enter` / `cmd-enter`
/// 成对的)。
///
/// ⚠️ 键位表里的动作(新建终端、分屏……)一律走 `hotkeys::hotkey_label(id)`:那边取的是
/// 此刻真正绑着的键位,用户改键 / 解绑、mac 的换算都跟着走;在这里手写一份就又会与
/// 实际绑定对不上。
pub fn hotkey_label(with_mod: bool, shift: bool, alt: bool, key: &str) -> String {
    let mac = cfg!(target_os = "macos");
    let mut parts: Vec<&str> = Vec::new();
    if with_mod {
        parts.push(if mac { "⌘" } else { "Ctrl" });
    }
    if shift {
        parts.push(if mac { "⇧" } else { "Shift" });
    }
    if alt {
        parts.push(if mac { "⌥" } else { "Alt" });
    }
    parts.push(key);
    parts.join(if mac { "" } else { "+" })
}

// ─── 全局状态 ─────────────────────────────────────────────────

/// [`show_with`] 的可选参数。默认值等价于 [`show`]。
#[derive(Clone, Copy, Default)]
pub struct MenuOptions {
    /// 根面板高度上限。`None` = 只受视口约束([`panel_max_height`])。
    ///
    /// 给的值再大也超不过视口那道兜底 —— 两者取小。
    pub max_height: Option<Pixels>,
    /// `true` = `position` 是根面板的**右上角**(下拉菜单与触发钮右缘对齐,orca `align="end"`)。
    pub anchor_right: bool,
    /// 根面板最小宽度(缺省 160px)。
    pub min_width: Option<Pixels>,
    /// 根面板最大宽度(缺省不封)。长路径头靠它折行(聊天链接菜单 orca `max-w-[21rem]`)。
    pub max_width: Option<Pixels>,
    /// `true` = `position` 是根面板的**下沿**那个角(面板长在锚点上方,orca `side="top"`)。
    /// 上方放不下时照常由贴边平移收拢。
    pub anchor_bottom: bool,
}

impl MenuOptions {
    /// 只想封个高度时的简写。
    pub fn max_height(height: Pixels) -> Self {
        Self {
            max_height: Some(height),
            ..Self::default()
        }
    }
}

/// 当前打开的那一个菜单。同时只可能有一个(原版靠模块级 `currentCleanup` 保证,
/// 这里靠「状态只有一份」天然保证)。
struct OpenMenu {
    /// 菜单左上角要贴的窗口坐标。右键菜单是鼠标点,下拉菜单是触发框的左下角。
    position: Point<Pixels>,
    options: MenuOptions,
    entries: Vec<MenuEntry>,
    /// 展开中的子菜单路径(逐层下标)。`[]` = 没展开任何子菜单。
    open_path: Vec<usize>,
    /// 键盘选中项的**完整路径**(末位是它在自己那层里的下标)。`None` = 还没用
    /// 键盘选过 —— 与原版「activeElement 还在菜单外」是同一个状态,此时 ↓ 从
    /// 第一项开始、↑ 从最后一项开始。
    active: Option<Vec<usize>>,
    /// 打开菜单前的焦点,关闭时还回去。
    prev_focus: Option<FocusHandle>,
    focus: FocusHandle,
    /// 根面板开合(进场 `MENU_IN`,退场 `OVERLAY_OUT`;半路掉头不跳变)。
    reveal: Presence,
    /// 子面板逐层的开合(键是面板路径,根面板不在里面)。展开着的、正在进场的、刚被收起
    /// 还在退场的都在表里,退场播完由 render 摘掉。每层各管各的:上一层还没长全时又展开
    /// 下一层,上一层照常长完;收起一层时它里面更深的几层同一刻一起收(见 [`retarget_panels`])。
    panels: HashMap<Vec<usize>, Presence>,
    /// [`show_live`] 打开的菜单的条目构造器(`keep_open` 项执行后重建条目用)。
    rebuild: Option<MenuBuilder>,
}

#[derive(Default)]
pub struct ContextMenu {
    open: Option<OpenMenu>,
    /// 关掉之后还在播退场的那个菜单(不接鼠标、不吃键盘)。新菜单弹出来时直接撤掉。
    closing: Option<OpenMenu>,
    /// 每个**配了滚动条**的层的滚动句柄(滚动条要拿它算 thumb)。配不配见
    /// [`wants_scrollbar`] —— 右键菜单不配,那些层这里根本不留条目。
    ///
    /// 键是层路径,与 [`panel_id`]
    /// 同一套编码。**换菜单即清空** —— 留着会把上一个菜单滚到一半的位置带进
    /// 新菜单(路径相同的层就会撞上)。
    ///
    /// 放在这里而不是 `OpenMenu` 里:`render_panel` 只有 `&self`,句柄得懒建。
    scrolls: RefCell<HashMap<Vec<usize>, ScrollHandle>>,
}

struct GlobalContextMenu(Entity<ContextMenu>);
impl Global for GlobalContextMenu {}

/// 建出菜单层并登记为全局。**必须早于任何视图** —— 视图的右键回调里要取它。
pub fn init(cx: &mut App) {
    let entity = cx.new(|_| ContextMenu::default());
    cx.set_global(GlobalContextMenu(entity));
}

/// 菜单层实体。宿主(`Workspace`)拿它当子视图画出来。
pub fn layer(cx: &App) -> Entity<ContextMenu> {
    cx.global::<GlobalContextMenu>().0.clone()
}

/// 在 `position` 处弹一个菜单。已经开着的那个先关掉(与原版 `showContextMenu`
/// 开头的 `currentCleanup()` 同语义)。
pub fn show(
    position: Point<Pixels>,
    entries: Vec<MenuEntry>,
    window: &mut Window,
    cx: &mut App,
) {
    show_with(position, entries, MenuOptions::default(), window, cx);
}

/// [`show`] 带参数的那一版(目前只有高度上限一个旋钮,见 [`MenuOptions`])。
pub fn show_with(
    position: Point<Pixels>,
    entries: Vec<MenuEntry>,
    options: MenuOptions,
    window: &mut Window,
    cx: &mut App,
) {
    open_menu(position, entries, options, None, window, cx);
}

/// 条目随状态刷新的菜单:`build` 现在调一次出条目,之后每个 [`MenuItem::keep_open`]
/// 项执行完再调一次(禁用态、标签行数值跟着变)。
pub fn show_live(
    position: Point<Pixels>,
    options: MenuOptions,
    build: impl Fn(&mut App) -> Vec<MenuEntry> + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let build: MenuBuilder = Rc::new(build);
    let entries = build(cx);
    open_menu(position, entries, options, Some(build), window, cx);
}

fn open_menu(
    position: Point<Pixels>,
    entries: Vec<MenuEntry>,
    options: MenuOptions,
    rebuild: Option<MenuBuilder>,
    window: &mut Window,
    cx: &mut App,
) {
    if entries.is_empty() {
        return;
    }
    let entity = layer(cx);
    entity.update(cx, |menu, cx| {
        // 换菜单时焦点不重新记:上一个菜单已经把焦点收走了,再记一次会把
        // 「打开前那个元素」覆盖成菜单自己,关闭后焦点就回不去终端了。
        let prev_focus = match menu.open.take() {
            Some(prev) => prev.prev_focus,
            None => window.focused(cx),
        };
        // 换菜单时这一步是空操作(已经在栈里),照调不误 —— 压栈是幂等的
        overlay::push(overlay::key(overlay::kind::MENU));
        // 上一个菜单还在播退场的话直接撤掉:新菜单要清滚动句柄,两份同时画会互相串
        menu.closing = None;
        // 上一个菜单的滚动位置不带进这一个(见 `scrolls` 的字段注释)
        menu.scrolls.borrow_mut().clear();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut reveal = Presence::hidden(MENU_IN, OVERLAY_OUT);
        reveal.show(Instant::now());
        menu.open = Some(OpenMenu {
            position,
            options,
            entries,
            open_path: Vec::new(),
            active: None,
            prev_focus,
            focus,
            reveal,
            // 还没有子面板:第一次真展开时才进表、起播
            panels: HashMap::new(),
            rebuild,
        });
        cx.notify();
    });
}

/// 当前开着的菜单的条目快照:每项一行(禁用项带 ` [disabled]`,标签行以 `# ` 起头)。测试探针。
#[cfg(test)]
pub fn open_entries_snapshot(cx: &App) -> Option<Vec<String>> {
    let menu = layer(cx).read(cx);
    let open = menu.open.as_ref()?;
    Some(
        open.entries
            .iter()
            .map(|entry| match entry {
                MenuEntry::Item(item) => format!(
                    "{}{}",
                    item.label,
                    if item.disabled { " [disabled]" } else { "" }
                ),
                MenuEntry::Separator => "---".to_string(),
                MenuEntry::Header(text) => format!("# {text}"),
                MenuEntry::HeaderValue(text, value) => format!("# {text} | {value}"),
                MenuEntry::Custom(_) => "[custom]".to_string(),
            })
            .collect(),
    )
}

/// 按标签执行当前根菜单里的一项,语义同鼠标点击(测试用)。找不到 / 点不动返回 `false`。
#[cfg(test)]
pub fn activate_open_item(label: &str, window: &mut Window, cx: &mut App) -> bool {
    let entity = layer(cx);
    entity.update(cx, |menu, cx| {
        let Some(index) = menu.open.as_ref().and_then(|open| {
            open.entries.iter().position(
                |entry| matches!(entry, MenuEntry::Item(item) if item.label.as_ref() == label),
            )
        }) else {
            return false;
        };
        menu.run_item(&[], index, window, cx)
    })
}

/// 菜单此刻开着吗(测试用)。
#[cfg(test)]
pub fn is_open(cx: &App) -> bool {
    layer(cx).read(cx).open.is_some()
}

/// 关掉当前菜单(幂等)。焦点还给打开菜单前的那个元素。
///
/// 基件的对称入口:菜单内部的三条关闭路径(点项 / 点外 / Esc)都走
/// [`ContextMenu::dismiss`],这个是留给**外部**主动收菜单用的。
///
/// 目前唯一的调用点是自绘子菜单面板里的可点节点([`crate::branch_family`]):
/// 面板嵌在菜单项里、被菜单面板的 `occlude` 挡着,点击冒泡不到全窗遮罩,
/// 只能自己把菜单收掉。
pub fn close(window: &mut Window, cx: &mut App) {
    let entity = layer(cx);
    entity.update(cx, |menu, cx| menu.dismiss(window, cx));
}

// ─── 纯逻辑(可测) ────────────────────────────────────────────

/// 悬停 `ancestors` 这一层的第 `index` 项之后,展开路径该变成什么。
///
/// - 悬停子菜单父项 → 在本层路径后追加自己(展开它);
/// - 悬停普通项 → 截到本层(收掉本层展开的子菜单,**祖先层不动**)。
///
/// 这正是原版 `closeSubmenusFrom(level)` 的两个分支。
fn next_open_path(ancestors: &[usize], index: usize, has_submenu: bool) -> Vec<usize> {
    let mut next = ancestors.to_vec();
    if has_submenu {
        next.push(index);
    }
    next
}

/// `ancestors` 这一层的第 `index` 项的子菜单当前是否展开。
///
/// 只看该层那一格:更深的层次由子菜单自己再判一次,所以孙菜单展开时
/// 祖先链上的每一层都算「展开」。
fn is_submenu_open(open_path: &[usize], ancestors: &[usize], index: usize) -> bool {
    open_path.len() > ancestors.len()
        && open_path.starts_with(ancestors)
        && open_path[ancestors.len()] == index
}

/// `ancestors` 这一层的面板现在画着吗。
///
/// 根层(`[]`)恒真;子面板要祖先链**整条**都展开。悬停别处会把子面板收掉,
/// 原版那一刻 `document.activeElement` 变成 `body`(节点没了),键盘作用域随之
/// 退回根菜单 —— 这个判定就是那件事的等价物。
fn panel_open(open_path: &[usize], ancestors: &[usize]) -> bool {
    open_path.starts_with(ancestors)
}

/// 展开路径换成 `next` 时,子面板在场度表(见 [`OpenMenu::panels`])怎么变。
///
/// - `next` 链上的每一层朝全开走:新出现的从零起播;还在收起的(悬停又回来了)从当前进度
///   掉头长回去;早就开着 / 正在进场的**不动** —— 收起最深一层时留下的那些面板没有重建,
///   原版也不重播(`closeSubmenusFrom` 只 `remove()` 深层的);
/// - 不在 `next` 链上、还朝全开走的一律开始收起:被收掉的那层**连同它里面更深的几层**同一刻
///   起收(更深的随它一起走,不当帧消失),各自从当前进度起步。
///
/// 收完的条目留在表里,由 render 按 `mounted_at` 摘掉。
fn retarget_panels(
    panels: &mut HashMap<Vec<usize>, Presence>,
    next: &[usize],
    now: Instant,
    animate: bool,
) {
    for depth in 1..=next.len() {
        let presence = panels
            .entry(next[..depth].to_vec())
            .or_insert_with(|| Presence::hidden(MENU_IN, OVERLAY_OUT));
        if !presence.target_open() {
            presence.retarget(1.0, now, animate);
        }
    }
    for (path, presence) in panels.iter_mut() {
        if !next.starts_with(path) && presence.target_open() {
            presence.retarget(0.0, now, animate);
        }
    }
}

/// 该层里**键盘选得中**的条目下标。
///
/// 判据照抄原版的选择器 `.ctx-menu-item:not(.disabled)`:分隔线与分组标题不是
/// 菜单项、禁用项排除;子菜单父项**算**(→ 要在它身上展开),没挂动作的普通项
/// 也算(与鼠标能不能点中是两回事,原版同)。
fn focusable_indices(entries: &[MenuEntry]) -> Vec<usize> {
    entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| match e {
            MenuEntry::Item(item) if !item.disabled => Some(i),
            _ => None,
        })
        .collect()
}

/// ↑↓ 之后选中项的新下标(在 `focusables` 里绕圈)。
///
/// `current` 不在表里(没选过 / 那一项刚被收掉)时:↓ 从头、↑ 从尾 ——
/// 原版 `moveFocus` 里 `idx < 0` 那一支。
fn step_active(focusables: &[usize], current: Option<usize>, forward: bool) -> Option<usize> {
    if focusables.is_empty() {
        return None;
    }
    let pos = current.and_then(|c| focusables.iter().position(|i| *i == c));
    let next = match pos {
        None => {
            if forward {
                0
            } else {
                focusables.len() - 1
            }
        }
        Some(p) => {
            if forward {
                (p + 1) % focusables.len()
            } else {
                (p + focusables.len() - 1) % focusables.len()
            }
        }
    };
    focusables.get(next).copied()
}

/// 解析 `ancestors` 这一层的条目表。
///
/// 自绘面板([`MenuItem::submenu_element`])没有条目表,那一层返回 `None` ——
/// 键盘在它里面什么都选不中,与原版一致(自绘宿主里没有 `.ctx-menu-item`,
/// `querySelector` 落空,焦点留在父项上)。
fn entries_at<'a>(root: &'a [MenuEntry], ancestors: &[usize]) -> Option<&'a [MenuEntry]> {
    let mut level = root;
    for index in ancestors {
        match level.get(*index) {
            Some(MenuEntry::Item(item)) if !item.submenu.is_empty() => level = &item.submenu,
            _ => return None,
        }
    }
    Some(level)
}

/// 这一项是不是键盘选中的那一项(高亮判据)。
fn is_active_item(active: Option<&[usize]>, ancestors: &[usize], index: usize) -> bool {
    match active.and_then(<[usize]>::split_last) {
        Some((&last, head)) => last == index && head == ancestors,
        None => false,
    }
}

/// 这一层能不能装进滚动容器。
///
/// 判据是**该层没有子菜单父项**:gpui 的 `overflow_y_scroll` 会连同 x 轴一起裁
/// (`Style::overflow_mask` 对两轴都按元素 bounds 出 ContentMask),而子菜单是
/// `absolute left:100%` 挂在父项里的 —— 给带子菜单的层开滚动等于把子菜单整块
/// 裁没。含子菜单的层维持不裁不滚(它们条目都不多),长列表(项目/连接/分支)
/// 恰恰全是叶子层,正好覆盖。
fn is_scrollable(entries: &[MenuEntry]) -> bool {
    entries.iter().all(|entry| match entry {
        MenuEntry::Item(item) => !item.has_submenu(),
        _ => true,
    })
}

/// 面板高度上限:视口高减去贴边留白与面板自身的边框/内边距。
///
/// 不设上限时,条目多到比视口还高的菜单会被 `anchored` 钉住顶边、下半截溢出
/// 窗口外 —— 那些条目既看不见也点不到(`snap_to_window_with_margin` 只会平移,
/// 面板比视口高时它无能为力)。
///
/// 24 的账:贴边留白 4×2 + 面板 padding 4×2 + 边框 1×2 = 18,余 6px 冗余。
/// (`anchored` 还会把 `window.client_inset` 加进留白,但本壳没调
/// `set_client_inset` —— 哪天接了 `window_border` 这里要跟着放大。)
fn panel_max_height(viewport_height: Pixels) -> Pixels {
    (viewport_height - px(24.0)).max(px(120.0))
}

/// 这一层实际用的高度上限。
///
/// 调用方给的那道([`MenuOptions::max_height`])**只管根面板**,且与视口那道取小
/// —— 视口兜底是「别溢出窗口」的硬约束,调用方给多大都不该越过它。
fn effective_max_height(
    viewport_height: Pixels,
    requested: Option<Pixels>,
    is_root: bool,
) -> Pixels {
    let cap = panel_max_height(viewport_height);
    match requested {
        Some(height) if is_root => height.min(cap),
        _ => cap,
    }
}

/// 这一层配不配滚动条。
///
/// 判据与 [`effective_max_height`] 同源:**调用方主动封了高的根面板**才配 ——
/// 那是下拉式菜单(用量面板的项目 scope)的形状,长到必须滚,得给一条能拖的轨道。
///
/// 反过来,「可滚」([`is_scrollable`])这个判据宽得多:只要这一层没有子菜单父项
/// 就成立,于是几乎所有右键菜单都中招。给它们套上滚动条壳,换来的只有右侧一条
/// 轨道/让位边 —— 它们十来项、离视口封顶差得远,压根滚不动。
fn wants_scrollbar(requested: Option<Pixels>, is_root: bool) -> bool {
    requested.is_some() && is_root
}

/// 溢出多少才算「真溢出」(值来自上一帧的 `ScrollHandle::max_offset`)。
///
/// 不取 0:内容高与容器高是 taffy 分两路算出来的(容器走 `size`,内容走子元素
/// bounds 的并集),整行高度带小数时两边的取整可能差出零点几像素 —— 按 0 判就会
/// 给一个根本滚不动的菜单挂上一条永远在的轨道。
const SCROLLBAR_EPSILON: Pixels = px(1.0);

/// 滚动容器的元素 id(逐层稳定,与 [`entry_id`] 同一套路径编码)。
fn panel_id(ancestors: &[usize]) -> SharedString {
    let mut s = String::from("ctx-panel");
    for a in ancestors {
        s.push('-');
        s.push_str(&a.to_string());
    }
    SharedString::from(s)
}

/// 给滚动条让出来的右侧宽度。
///
/// 等于 `gpui_component::scroll::Scrollbar` 那个元素的整宽(`THUMB_ACTIVE_INSET`
/// ×2 + `THUMB_ACTIVE_WIDTH` = 16),它是 `pub(crate)` 拿不到,只能对齐着写。
/// 不让位的话,常显档的轨道底色会盖在条目右端 —— 选中行的高亮末尾看着像褪了色。
const SCROLLBAR_GUTTER: Pixels = px(16.0);

/// 滚动条的元素 id。
///
/// **必须显式给**:`Scrollbar` 默认拿 `Location::caller()` 当 id,而根面板与
/// 子面板走的是同一行代码 —— 两层同时可滚时 id 会撞在一起。
fn scrollbar_id(ancestors: &[usize]) -> SharedString {
    SharedString::from(format!("{}-bar", panel_id(ancestors)))
}

/// 元素 id:同一帧里逐项唯一,且跨帧稳定(路径 + 下标)。
fn entry_id(ancestors: &[usize], index: usize) -> SharedString {
    let mut s = String::from("ctx");
    for a in ancestors {
        s.push('-');
        s.push_str(&a.to_string());
    }
    s.push_str("-i");
    s.push_str(&index.to_string());
    SharedString::from(s)
}

/// 勾选项的前缀(文本方案,见模块注释第 1 条):勾上是 `✓ `,没勾是一个全角空格。
const CHECK_ON: &str = "✓ ";
const CHECK_OFF: &str = "　";

/// 勾选槽的宽度(约 1.2em)。
///
/// 调用方照原版拼前缀(`✓ ` / 全角空格),本以为两者等宽,实际 `✓` + 半角空格比
/// 全角空格宽一截(Windows 上 ✓ 回落到符号字体),勾上那项的文字整体右移约 5px。
/// 这里把前缀摘出来放进定宽槽,文字从同一条左缘起笔 —— 调用方一行不用改。
fn check_slot_width() -> Pixels {
    ui::font_px(14.0)
}

/// 拆出标签上的勾选前缀:`Some((勾没勾, 余下文字))`;不是勾选项为 `None`。
fn split_check(label: &str) -> Option<(bool, &str)> {
    if let Some(rest) = label.strip_prefix(CHECK_ON) {
        return Some((true, rest));
    }
    label.strip_prefix(CHECK_OFF).map(|rest| (false, rest))
}

/// 领位图标槽宽(居中容纳 13-14px 的行内图标)。
const ICON_SLOT_WIDTH: Pixels = px(14.0);

/// 这一层菜单里有没有任意条目带了领位图标。
///
/// 只要同层有一项带图标,整层普通项都会留出同等左槽宽,避免文字左缘参差不齐;
/// 全层都没图标时返回 `false`,不占任何额外宽度。
fn level_has_icons(entries: &[MenuEntry]) -> bool {
    entries.iter().any(|entry| match entry {
        MenuEntry::Item(item) => item.icon.is_some(),
        _ => false,
    })
}

/// 乘性改 alpha(与 `ui::alpha` 同语义,那个是私有的)。
fn with_alpha(color: Hsla, a: f32) -> Hsla {
    Hsla {
        a: a.clamp(0.0, 1.0),
        ..color
    }
}

// ─── 渲染 ─────────────────────────────────────────────────────

/// 菜单项左侧:可选勾选槽 + 可选领位图标槽 + 标题(+ 副标题)。
/// 勾选项的前缀摘进定宽槽([`check_slot_width`]),副标题跟着标题文字对齐 ——
/// 调用方给副标题垫的全角空格(对齐用的)一并摘掉。有副标题时文本侧变成两行一列;
/// 快捷键仍按整块垂直居中(行上的 `items_center`)。
fn render_label(
    label: &SharedString,
    detail: Option<&str>,
    icon: Option<AnyElement>,
    reserve_icon_slot: bool,
) -> gpui::Div {
    let (check, text) = match split_check(label) {
        Some((on, rest)) => (Some(on), SharedString::from(rest.to_string())),
        None => (None, label.clone()),
    };
    let detail = detail.map(|d| match check {
        Some(_) => d.strip_prefix(CHECK_OFF).unwrap_or(d).to_string(),
        None => d.to_string(),
    });
    let column = match detail {
        Some(detail) => div()
            .flex()
            .flex_col()
            .gap(px(1.0))
            .min_w(px(0.0))
            .child(div().child(text))
            .child(
                div()
                    .text_size(ui::font_px(11.0))
                    .text_color(ui::text_muted())
                    .child(detail),
            ),
        None => div().child(text),
    };
    let body = if reserve_icon_slot || icon.is_some() {
        div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .min_w(px(0.0))
            .child(
                div()
                    .flex_none()
                    .w(ICON_SLOT_WIDTH)
                    .h(ICON_SLOT_WIDTH)
                    .flex()
                    .items_center()
                    .justify_center()
                    .children(icon),
            )
            .child(column)
    } else {
        column
    };
    match check {
        Some(on) => div()
            .flex()
            .items_start()
            .min_w(px(0.0))
            .child(
                div()
                    .flex_none()
                    .w(check_slot_width())
                    .when(on, |el| el.child("✓")),
            )
            .child(body),
        None => body,
    }
}

impl ContextMenu {
    /// 关菜单:当场摘覆盖物栈、还焦点,菜单本身播退场(不接鼠标、不吃键盘),播完才卸。
    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut open) = self.open.take() else {
            return;
        };
        overlay::pop(overlay::key(overlay::kind::MENU));
        if let Some(prev) = open.prev_focus.take() {
            window.focus(&prev, cx);
        }
        let now = Instant::now();
        open.reveal.hide(now);
        if open.reveal.mounted_at(now) {
            self.closing = Some(open);
        }
        cx.notify();
    }

    /// 焦点在菜单容器自己身上吗。`false` = 被自绘子面板借走了(见模块注释
    /// 「借焦点的面板」),此时容器的按键处理只认 Esc。
    fn owns_focus(&self, window: &Window) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| open.focus.is_focused(window))
    }

    /// 焦点被借走的话收回菜单容器。展开路径一变就调:借焦点的面板可能刚被收起。
    fn reclaim_focus(&self, window: &mut Window, cx: &mut App) {
        if let Some(open) = self.open.as_ref()
            && !open.focus.is_focused(window)
        {
            window.focus(&open.focus, cx);
        }
    }

    /// 换展开路径。变了才动;新出现的面板播进场,被收起的面板(连同更深的几层)播退场
    /// (见 [`retarget_panels`])。悬停与 →/← 都走这一条,免得两边对「什么时候算新面板」
    /// 有两套看法。
    fn set_open_path(&mut self, next: Vec<usize>) -> bool {
        let Some(open) = self.open.as_mut() else {
            return false;
        };
        if open.open_path == next {
            return false;
        }
        retarget_panels(
            &mut open.panels,
            &next,
            Instant::now(),
            mt_ui::motion::animations_enabled(),
        );
        open.open_path = next;
        true
    }

    /// 键盘选中项的 (所在层, 层内下标)。所在面板已经被收掉的话算没选中。
    fn active_pos(&self) -> Option<(Vec<usize>, usize)> {
        let open = self.open.as_ref()?;
        let (&index, ancestors) = open.active.as_deref()?.split_last()?;
        panel_open(&open.open_path, ancestors).then(|| (ancestors.to_vec(), index))
    }

    /// 这一层的滚动句柄(没有就建一个)。滚动容器与滚动条得共用同一个,
    /// 否则滚动条量不到内容高度、永远不画。
    fn scroll_handle(&self, ancestors: &[usize]) -> ScrollHandle {
        self.scrolls
            .borrow_mut()
            .entry(ancestors.to_vec())
            .or_insert_with(ScrollHandle::new)
            .clone()
    }

    /// 取某一项(层 + 下标)。
    fn item_at(&self, ancestors: &[usize], index: usize) -> Option<&MenuItem> {
        let open = self.open.as_ref()?;
        match entries_at(&open.entries, ancestors)?.get(index)? {
            MenuEntry::Item(item) => Some(item),
            _ => None,
        }
    }

    /// ↑↓:在**选中项所在那一层**里绕圈。
    ///
    /// 作用域刻意不取「最后展开的那一层」——子菜单是悬停展开的,鼠标划过父项后
    /// 再按 ↓,用户看着的还是上一层。原版 `focusableItems()` 那段注释说的就是这条。
    fn move_active(&mut self, forward: bool) -> bool {
        let (scope, current) = match self.active_pos() {
            Some((ancestors, index)) => (ancestors, Some(index)),
            None => (Vec::new(), None),
        };
        let next = {
            let Some(open) = self.open.as_ref() else {
                return false;
            };
            let Some(entries) = entries_at(&open.entries, &scope) else {
                return false;
            };
            step_active(&focusable_indices(entries), current, forward)
        };
        let Some(next) = next else {
            return false;
        };
        let mut path = scope;
        path.push(next);
        if let Some(open) = self.open.as_mut() {
            open.active = Some(path);
        }
        true
    }

    /// →:在子菜单父项上展开,并落进新那层的第一项(自绘面板没有项可落,
    /// 选中留在父项上 —— 原版同)。
    fn open_active_submenu(&mut self) -> bool {
        let Some((ancestors, index)) = self.active_pos() else {
            return false;
        };
        let first = {
            let Some(item) = self.item_at(&ancestors, index) else {
                return false;
            };
            if item.disabled || !item.has_submenu() {
                return false;
            }
            focusable_indices(&item.submenu).first().copied()
        };
        let mut path = ancestors;
        path.push(index);
        self.set_open_path(path.clone());
        if let Some(first) = first {
            path.push(first);
            if let Some(open) = self.open.as_mut() {
                open.active = Some(path);
            }
        }
        true
    }

    /// ←:只收起**最深一层**,选中还给展开它的那一项(一个菜单里可能有好几个
    /// 子菜单入口,不能笼统还给「第一个父项」)。
    fn close_deepest_submenu(&mut self) -> bool {
        let Some(open) = self.open.as_ref() else {
            return false;
        };
        if open.open_path.is_empty() {
            return false;
        }
        let owner = open.open_path.clone();
        let mut next = owner.clone();
        next.pop();
        self.set_open_path(next);
        if let Some(open) = self.open.as_mut() {
            open.active = Some(owner);
        }
        true
    }

    /// 一次按键。返回**这一下有没有被菜单吃掉**(吃掉了就 `stop_propagation`,
    /// 对应原版的 `preventDefault + stopPropagation`)。
    fn on_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match key {
            "escape" => {
                self.dismiss(window, cx);
                true
            }
            "down" | "up" => {
                if self.move_active(key == "down") {
                    cx.notify();
                }
                // 方向键无论有没有挪动都算菜单消费掉了(原版同:整个 case 都
                // preventDefault),否则会漏给底下的列表去滚
                true
            }
            "right" => {
                if self.open_active_submenu() {
                    cx.notify();
                    return true;
                }
                false
            }
            "left" => {
                if self.close_deepest_submenu() {
                    cx.notify();
                    return true;
                }
                false
            }
            "enter" | "space" => {
                let Some((ancestors, index)) = self.active_pos() else {
                    return false;
                };
                // 选中的是子菜单父项 / 禁用项时不做事,但这一下仍算菜单吃掉了
                // (原版:active 只要是 `.ctx-menu-item` 就 preventDefault)
                self.run_item(&ancestors, index, window, cx);
                true
            }
            _ => false,
        }
    }

    /// 执行一项(点击与回车共用)。普通项先收菜单(顺带还焦点)再跑动作 —— 动作可能同步开
    /// 一个输入弹窗并聚焦输入框,反过来的话还原焦点会把光标从那儿抢走;`keep_open` 项跑完
    /// 动作后菜单留着,条目按构造器重建。点不动的项返回 `false`。
    fn run_item(
        &mut self,
        ancestors: &[usize],
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((handler, keep_open)) = self
            .item_at(ancestors, index)
            .filter(|item| item.is_actionable())
            .and_then(|item| item.on_click.clone().map(|h| (h, item.keep_open)))
        else {
            return false;
        };
        if keep_open {
            handler(window, cx);
            self.rebuild_entries(cx);
            cx.notify();
        } else {
            self.dismiss(window, cx);
            handler(window, cx);
        }
        true
    }

    /// [`show_live`] 打开的菜单按构造器重建条目(展开路径与键盘选中项保留)。
    fn rebuild_entries(&mut self, cx: &mut App) {
        let Some(build) = self.open.as_ref().and_then(|open| open.rebuild.clone()) else {
            return;
        };
        let entries = build(cx);
        if let Some(open) = self.open.as_mut() {
            open.entries = entries;
        }
    }

    /// 一层面板(根面板或某个子面板),连同它的开合动画。
    ///
    /// `interactive = false`:整个菜单在播退场 —— 不挂任何监听,面板上盖拦鼠标的 hitbox。
    /// `window` 一路透传到项级 —— 自绘子菜单面板([`MenuItem::submenu_element`])
    /// 的构造器要它。
    fn render_panel(
        &self,
        menu: &OpenMenu,
        entries: &[MenuEntry],
        ancestors: Vec<usize>,
        interactive: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open_path = menu.open_path.clone();
        let active = menu.active.clone();
        let is_root = ancestors.is_empty();
        let (progress, live) = panel_motion(menu, &ancestors, interactive, window);

        let min_w = menu
            .options
            .min_width
            .filter(|_| is_root)
            .unwrap_or(px(160.0));
        let max_w = menu.options.max_width.filter(|_| is_root);
        let panel = div()
            .flex()
            .flex_col()
            .min_w(min_w)
            .when_some(max_w, |el, w| el.max_w(w))
            .p(px(4.0))
            // 框体(圆角 / 边框色 / 底色 / 阴影)由开合动画按插值矩形画(`panel_chrome`),
            // 这里只留版式:边框宽度照占位
            .border_1()
            // 面板内的按下不算「点外」—— 遮罩的 on_mouse_down 靠 hitbox 判定,
            // occlude 一挡,遮罩就收不到这一下了
            .when(live, |el| el.occlude());

        let reserve_icon_slot = level_has_icons(entries);
        let mut list = div().flex().flex_col();
        for (index, entry) in entries.iter().enumerate() {
            match entry {
                MenuEntry::Separator => {
                    list = list.child(
                        div()
                            .h(px(1.0))
                            .my(px(4.0))
                            .bg(ui::border_subtle()),
                    );
                }
                MenuEntry::Header(text) => {
                    list = list.child(
                        div()
                            .px(px(12.0))
                            .pt(px(6.0))
                            .pb(px(3.0))
                            .text_size(ui::font_px(10.0))
                            .text_color(ui::text_muted())
                            .child(text.clone()),
                    );
                }
                MenuEntry::Custom(render) => {
                    list = list.child(render(window, cx));
                }
                MenuEntry::HeaderValue(text, value) => {
                    // orca 的 `DropdownMenuLabel` 不留图标槽,标签贴左缘起笔
                    list = list.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(20.0))
                            .px(px(12.0))
                            .py(px(6.0))
                            .text_size(ui::font_px(12.0))
                            .child(div().text_color(ui::text_secondary()).child(text.clone()))
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(ui::font_px(11.0))
                                    .text_color(ui::text_muted())
                                    .child(value.clone()),
                            ),
                    );
                }
                MenuEntry::Item(item) => {
                    list = list.child(self.render_item(
                        menu,
                        item,
                        (&ancestors, index),
                        (&open_path, active.as_deref()),
                        (progress, live, reserve_icon_slot),
                        window,
                        cx,
                    ));
                }
            }
        }

        // 叶子层封顶 + 滚轮可滚(判据见 `is_scrollable`)。项目数上不封顶的那几个
        // 菜单(用量面板的项目 scope、SSH 连接、分支列表)全走这一支。**能滚 ≠ 配
        // 滚动条**,后者另有一道更窄的判据(见 `wants_scrollbar`)。
        let list = if is_scrollable(entries) {
            let requested = menu.options.max_height;
            let max_h = effective_max_height(window.viewport_size().height, requested, is_root);
            let list = list.id(panel_id(&ancestors)).max_h(max_h);
            // 滚动条只给下拉式菜单(判据见 `wants_scrollbar`)。右键菜单走这一支,
            // 与加滚动条之前逐字一致 —— 封高 + 滚轮,不套壳、不留边。
            if !wants_scrollbar(requested, is_root) {
                let body = panel.child(list.overflow_y_scroll());
                return reveal_panel(body, progress, is_root, menu.position, live);
            }
            let handle = self.scroll_handle(&ancestors);
            // 真溢出了才画滚动条、才给它让位:`max_offset` 是**上一帧**量的
            // (首帧为零,菜单进场动画会驱动下一帧补上)。阈值不取 0 的理由见
            // `SCROLLBAR_EPSILON`;`Scrollbar` 自己那道「不溢出就不画」比这道
            // 松,所以由这道说了算 —— 不满足时它压根不进元素树。
            let overflowing = handle.max_offset().y > SCROLLBAR_EPSILON;
            let list = list
                .track_scroll(&handle)
                .when(overflowing, |el| el.pr(SCROLLBAR_GUTTER))
                .overflow_y_scroll();
            // 滚动条要**自己再套一层 `absolute` + 四边贴 0** 的壳(与
            // `gpui_component::scroll::scrollable` 的包法一致)。`Scrollbar`
            // 元素自身虽是 absolute,却不带 inset —— 只给尺寸不给位置,taffy
            // 就按「静态位置」把它摆在列表**下方**,滚动条会掉到菜单外面去。
            //
            // 关动画模式下菜单不会自动跑第 2 帧,首帧 `overflowing` 为 false 时
            // 挂一片零开销探针在 `list` 之后:本帧 prepaint 后若发现真实溢出,
            // 约下一帧补刷一次把滚动条画出来(随后 `overflowing` 为 true,探针摘除)。
            div()
                .relative()
                .child(list)
                .when(!overflowing, |el| {
                    let probe_handle = handle.clone();
                    let menu_entity = cx.entity();
                    el.child(
                        gpui::canvas(
                            move |_bounds, window, _cx| {
                                if probe_handle.max_offset().y > SCROLLBAR_EPSILON {
                                    let entity = menu_entity.clone();
                                    window.on_next_frame(move |_, cx| {
                                        entity.update(cx, |_, cx| cx.notify());
                                    });
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .w_0()
                        .h_0(),
                    )
                })
                .when(overflowing, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .child(
                                Scrollbar::vertical(&handle)
                                    .id(scrollbar_id(&ancestors))
                                    .mode(ScrollbarMode::Always),
                            ),
                    )
                })
                .into_any_element()
        } else {
            list.into_any_element()
        };

        reveal_panel(panel.child(list), progress, is_root, menu.position, live)
    }

    /// 一行菜单项:`ancestors` 这一层的第 `index` 项。`(open_path, active)` 是这一帧的展开
    /// 路径与键盘选中项;`panel_progress` 是所在那层面板这一帧的开合进度;
    /// `interactive = false`(整个菜单在退场 / 这层在收起)时不挂任何监听、不画悬停态。
    #[allow(clippy::too_many_arguments)]
    fn render_item(
        &self,
        menu: &OpenMenu,
        item: &MenuItem,
        (ancestors, index): (&[usize], usize),
        (open_path, active): (&[usize], Option<&[usize]>),
        (panel_progress, interactive, reserve_icon_slot): (f32, bool, bool),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_submenu = item.has_submenu();
        let disabled = item.disabled;
        let danger = item.danger;
        let handler = item.on_click.clone();
        let icon = item.icon.as_ref().map(|render| render(window, cx));
        // 键盘选中项:原版靠 `:focus-visible`,而它与 `:hover` 共用同一条样式规则
        // (`styles.css:653-657`),所以这里画的底色与 hover 完全一致
        let key_active = !disabled && is_active_item(active, ancestors, index);

        let text_color = if danger {
            ui::color_error()
        } else {
            ui::text_secondary()
        };

        let hover_ancestors = ancestors.to_vec();
        let submenu_open = has_submenu && is_submenu_open(open_path, ancestors, index);
        // 子菜单展开期间父项**保持高亮**:鼠标一移进子面板,父项自己的 hover 就掉了,
        // 不亮着的话看不出旁边那块面板是谁展开的(系统菜单同款)
        let lit = key_active || (submenu_open && !disabled);

        let mut row = div()
            .id(entry_id(ancestors, index))
            .relative()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(20.0))
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(4.0))
            .text_size(ui::font_px(12.0))
            .text_color(text_color)
            // 禁用项:原版是 `opacity: .4` + hover 不变色
            .when(disabled, |el| el.opacity(0.4))
            .when(!disabled && interactive, |el| {
                el.cursor_pointer().hover(move |el| {
                    if danger {
                        el.bg(with_alpha(ui::color_error(), 0.15))
                    } else {
                        el.bg(with_alpha(ui::accent(), 0.2))
                            .text_color(ui::text_primary())
                    }
                })
            })
            .when(lit, |el| {
                if danger {
                    el.bg(with_alpha(ui::color_error(), 0.15))
                } else {
                    el.bg(with_alpha(ui::accent(), 0.2))
                        .text_color(ui::text_primary())
                }
            })
            .when(interactive, |el| {
                el.on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                    // 只认「进入」:子菜单是悬停展开的,移开并不收起(与原版一致 ——
                    // 收起发生在悬停同层的别的项、或整个菜单关闭时)
                    if !*hovered {
                        return;
                    }
                    let next = next_open_path(&hover_ancestors, index, has_submenu);
                    if this.set_open_path(next) {
                        // 借焦点的面板可能刚被收起(见模块注释「借焦点的面板」)
                        this.reclaim_focus(window, cx);
                        cx.notify();
                    }
                }))
            })
            .when_some(item.tooltip.clone(), |el, tip| el.tip(tip))
            .child(render_label(
                &item.label,
                item.detail.as_deref(),
                icon,
                reserve_icon_slot,
            ));

        if let Some(shortcut) = item.shortcut.clone() {
            row = row.child(
                div()
                    .flex_none()
                    .text_size(ui::font_px(11.0))
                    .text_color(ui::text_muted())
                    .opacity(0.8)
                    .child(shortcut),
            );
        }
        if has_submenu {
            // 原版是 `.has-submenu::after { content: '▸' }`
            row = row.child(
                div()
                    .flex_none()
                    .text_size(ui::font_px(10.0))
                    .text_color(ui::text_muted())
                    .child("▸"),
            );
        }

        // 子菜单:挂在父项里、绝对定位到父项右缘(原版是 `rect.right - 2, rect.top - 4`)。
        //
        // 外面再套一层不带 position 的 `anchored`:它默认以**自己的布局位置**为锚点,
        // 于是位置照旧、还白拿了贴边收拢 —— 「项目类型」那 15 项的子菜单在靠近
        // 屏幕下缘的项目行上展开时,不至于有一半掉到窗口外面去。再外面那层 `deferred`
        // 让它逃出根面板开合动画的裁剪窗(见模块注释「开合动画」)。
        //
        // 刚被收起、还在退场的那几层(收起的那层连同它里面更深的)照样画(不接鼠标),
        // 播完才撤 —— 在场度表里还挂着就画。
        let mut child_path = ancestors.to_vec();
        child_path.push(index);
        let mounted = has_submenu
            && menu
                .panels
                .get(&child_path)
                .is_some_and(|presence| presence.mounted_at(Instant::now()));
        if submenu_open || mounted {
            // 自绘面板优先:两者都给时以它为准(见 `submenu_element` 的字段注释)
            let submenu = match item.submenu_element.as_ref() {
                Some(render) => {
                    let (progress, live) = panel_motion(menu, &child_path, interactive, window);
                    // 自绘子面板与普通子菜单共用同一套外框(底色/边框/阴影随裁剪窗同步长出)
                    // 并抠出 WebView2 区域,避免展开途中右边框被裁切或被网页盖住
                    reveal_box(render(live, window, cx), progress)
                        .origin(RevealOrigin::Fraction(0.0, 0.5))
                        .start(SUBMENU_REVEAL_START.0, SUBMENU_REVEAL_START.1)
                        .chrome(panel_chrome())
                        .interactive(live)
                        .occlude_native(true)
                        .into_any_element()
                }
                None => self.render_panel(menu, &item.submenu, child_path, interactive, window, cx),
            };
            // 子面板贴在父项右缘。所在那层是子面板(从左缘横向展开 / 收起)且还在动时,
            // 右缘跟着它的裁剪窗走(见 [`submenu_anchor_x`]),子面板不悬在半空
            row = row.child(
                div()
                    .absolute()
                    .left(relative(submenu_anchor_x(ancestors, panel_progress)))
                    .top(px(-4.0))
                    .child(
                        // 同优先级、后登记 → 画在根面板之上(`paint_deferred_draws` 稳定排序)
                        deferred(
                            anchored()
                                .snap_to_window_with_margin(px(4.0))
                                .child(submenu),
                        )
                        .with_priority(MENU_PRIORITY),
                    ),
            );
        }

        if interactive {
            match (item.is_actionable(), handler) {
                (true, Some(_)) => {
                    let item_ancestors = ancestors.to_vec();
                    row = row.on_click(cx.listener(move |this, _event, window, cx| {
                        cx.stop_propagation();
                        // 顺序与 `keep_open` 的分支见 `run_item`
                        this.run_item(&item_ancestors, index, window, cx);
                    }));
                }
                // 子菜单父项 / 禁用项:点自己不触发动作、也不关菜单
                _ => row = row.on_click(|_event, _window, cx| cx.stop_propagation()),
            }
        }

        row.into_any_element()
    }
}

/// 某一层面板这一帧的开合进度,以及它接不接鼠标。
///
/// 根面板走整个菜单的进出场;子面板走在场度表里自己那一条,且不比祖先链上任何一层
/// 更开(祖先先收完的话它跟着没了,不会悬在半空);祖先链上有一层在收起就不接鼠标。
/// 整个菜单在退场时(`interactive = false`)一律跟着收。只在动画进行中要帧(`Presence::drive`)。
fn panel_motion(
    menu: &OpenMenu,
    path: &[usize],
    interactive: bool,
    window: &Window,
) -> (f32, bool) {
    let whole = menu.reveal.drive(window);
    if path.is_empty() {
        return (whole, interactive);
    }
    let (own, live) = chain_motion(&menu.panels, path, |presence| presence.drive(window));
    let progress = if interactive { own } else { own.min(whole) };
    (progress, interactive && live)
}

/// 子面板 `path` 沿祖先链取的进度(链上各层取最小)与「链上每层都朝全开走」。`value`
/// 取某一层这一帧的进度。不在表里的层按早就开着算。**纯函数**,单测钉语义。
fn chain_motion(
    panels: &HashMap<Vec<usize>, Presence>,
    path: &[usize],
    value: impl Fn(&Presence) -> f32,
) -> (f32, bool) {
    (1..=path.len())
        .filter_map(|depth| panels.get(&path[..depth]))
        .fold((1.0f32, true), |(progress, live), presence| {
            (
                progress.min(value(presence)),
                live && presence.target_open(),
            )
        })
}

/// 子面板容器贴在父项的哪儿(占父项宽度的比例,`left: relative(..)`)。
///
/// 父项在根面板里:恒贴右缘(1.0)。父项在子面板里:那层面板从左缘横向展开 / 收起
/// (起点宽 0、高全高,见 [`SUBMENU_REVEAL_START`]),画出来的右缘在「左缘 + 宽 × 进度」,
/// 子面板跟着它走 —— 上一层还在长时就展开下一层、或者两层一起收起时,下一层贴着上一层的
/// 裁剪窗,不悬在半空。全开时(进度 1)就是原来的右缘。
fn submenu_anchor_x(ancestors: &[usize], panel_progress: f32) -> f32 {
    if ancestors.is_empty() {
        1.0
    } else {
        panel_progress.clamp(0.0, 1.0)
    }
}

/// 把一层面板包进开合动画:根面板从光标点那个角长出来,子面板从父项那一侧横向展开。
fn reveal_panel(
    panel: impl IntoElement,
    progress: f32,
    is_root: bool,
    position: Point<Pixels>,
    interactive: bool,
) -> AnyElement {
    let (origin, (start_w, start_h)) = if is_root {
        (RevealOrigin::Window(position), ROOT_REVEAL_START)
    } else {
        (RevealOrigin::Fraction(0.0, 0.5), SUBMENU_REVEAL_START)
    };
    reveal_box(panel, progress)
        .origin(origin)
        .start(start_w, start_h)
        .chrome(panel_chrome())
        .interactive(interactive)
        // 内置面板收起时一个监听都不挂(`render_item` 全按 `live` 判),右键放过去没有
        // 自己人会接:退场那一下在原处再右键,弹得出新菜单(见模块注释「开合动画」)。
        // 自绘面板不走这里 —— 它的内容自己挂着监听,退场时照旧全拦
        .pass_secondary_clicks(true)
        .occlude_native(true)
        .into_any_element()
}

impl Render for ContextMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        // 退场播完的菜单 / 子面板撤掉
        if self
            .closing
            .as_ref()
            .is_some_and(|menu| !menu.reveal.mounted_at(now))
        {
            self.closing = None;
        }
        for menu in [self.open.as_mut(), self.closing.as_mut()]
            .into_iter()
            .flatten()
        {
            menu.panels.retain(|_, presence| presence.mounted_at(now));
        }
        // 开着的那个照常交互;只剩退场中的那个时,遮罩不拦点击、面板不接鼠标、不收键盘
        let interactive = self.open.is_some();
        let Some(menu) = self.open.as_ref().or(self.closing.as_ref()) else {
            return div();
        };
        let (position, focus) = (menu.position, menu.focus.clone());
        let corner = match (menu.options.anchor_bottom, menu.options.anchor_right) {
            (false, false) => gpui::Anchor::TopLeft,
            (false, true) => gpui::Anchor::TopRight,
            (true, false) => gpui::Anchor::BottomLeft,
            (true, true) => gpui::Anchor::BottomRight,
        };
        // 根面板开合(`overlay_motion::reveal_box`)。**浮层豁免面**:
        // 系统开着「减少动画」照播(见 `mt_ui::motion` 的豁免表)。
        let panel = self.render_panel(menu, &menu.entries, Vec::new(), interactive, window, cx);
        let size = window.viewport_size();

        div().child(
            deferred(
                anchored().position(point(px(0.0), px(0.0))).child(
                    div()
                        .w(size.width)
                        .h(size.height)
                        // 点菜单外任意处关闭(原版挂 document 的 click)。
                        // occlude 让这层吃掉点击 —— 否则关菜单那一下会同时点到
                        // 底下的终端/项目行,成了「关菜单顺便切了个项目」
                        .when(interactive, |el| {
                            el.occlude()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                                        this.dismiss(window, cx);
                                    }),
                                )
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                                        this.dismiss(window, cx);
                                    }),
                                )
                        })
                        .child(
                            anchored()
                                .position(position)
                                .anchor(corner)
                                .snap_to_window_with_margin(px(4.0))
                                .child(
                                    div()
                                        .when(interactive, |el| {
                                            el.track_focus(&focus)
                                                .key_context("ContextMenu")
                                                .on_key_down(cx.listener(
                                                    |this, event: &KeyDownEvent, window, cx| {
                                                        let key = event.keystroke.key.as_str();
                                                        // 焦点被自绘子面板借走时只认 Esc,其余键
                                                        // 是那个输入框的(见模块注释「借焦点的
                                                        // 面板」)
                                                        if key != "escape"
                                                            && !this.owns_focus(window)
                                                        {
                                                            return;
                                                        }
                                                        if this.on_key(key, window, cx) {
                                                            cx.stop_propagation();
                                                        }
                                                    },
                                                ))
                                        })
                                        .child(panel),
                                ),
                        ),
                ),
            )
            .with_priority(MENU_PRIORITY),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 悬停子菜单父项 = 展开它;悬停普通项 = 收掉本层的子菜单。
    #[test]
    fn 悬停展开路径按层收放() {
        assert_eq!(next_open_path(&[], 3, true), vec![3]);
        assert_eq!(next_open_path(&[], 3, false), Vec::<usize>::new());
        // 二层:祖先链保留,只动本层
        assert_eq!(next_open_path(&[3], 1, true), vec![3, 1]);
        assert_eq!(next_open_path(&[3], 1, false), vec![3]);
    }

    /// 展开判定只看本层那一格,孙菜单展开时祖先链每层都算展开。
    #[test]
    fn 子菜单展开判定() {
        assert!(is_submenu_open(&[2], &[], 2));
        assert!(!is_submenu_open(&[2], &[], 1));
        assert!(!is_submenu_open(&[], &[], 0));
        // 孙菜单:根层第 2 项与它下面第 1 项都算展开
        assert!(is_submenu_open(&[2, 1], &[], 2));
        assert!(is_submenu_open(&[2, 1], &[2], 1));
        assert!(!is_submenu_open(&[2, 1], &[2], 0));
        // 路径分叉:前缀对不上就不算
        assert!(!is_submenu_open(&[2, 1], &[3], 1));
    }

    /// 元素 id 逐项唯一、跨层不撞。
    #[test]
    fn 菜单项_id_逐项唯一() {
        assert_eq!(entry_id(&[], 0).to_string(), "ctx-i0");
        assert_eq!(entry_id(&[1], 0).to_string(), "ctx-1-i0");
        assert_ne!(entry_id(&[1], 0), entry_id(&[], 1));
        assert_ne!(entry_id(&[1, 2], 0), entry_id(&[1], 2));
    }

    /// 勾选前缀拆得出来:`✓ ` = 勾上、全角空格 = 没勾,余下是要画的文字;
    /// 普通项(没前缀、半角空格开头)不算勾选项。
    #[test]
    fn 勾选前缀拆进定宽槽() {
        assert_eq!(split_check("✓ main"), Some((true, "main")));
        assert_eq!(split_check("　dev"), Some((false, "dev")));
        assert_eq!(split_check("feature/x"), None);
        assert_eq!(split_check(" x"), None);
        // 只摘一层:文字本身以全角空格开头的照样留着
        assert_eq!(split_check("　　x"), Some((false, "　x")));
    }

    /// 快捷键串照 `comboLabel` 的规则拼(本机平台那一支)。
    #[test]
    fn 快捷键显示串() {
        let label = hotkey_label(true, true, false, "D");
        if cfg!(target_os = "macos") {
            assert_eq!(label, "⌘⇧D");
        } else {
            assert_eq!(label, "Ctrl+Shift+D");
            assert_eq!(hotkey_label(false, false, false, "F2"), "F2");
            assert_eq!(hotkey_label(true, false, true, "←"), "Ctrl+Alt+←");
        }
    }

    /// 自绘子菜单(`submenu_element`)与普通子菜单在**父项语义**上完全等价:
    /// 都算子菜单父项(画 `▸`、悬停展开),自身都点不动。
    #[test]
    fn 自绘子菜单与普通子菜单父项语义一致() {
        let plain = MenuItem::new("a").submenu(vec![separator()]);
        let custom = MenuItem::new("a").submenu_element(|_, _, _| div().into_any_element());
        assert!(plain.has_submenu());
        assert!(custom.has_submenu(), "自绘面板也算子菜单父项");
        assert!(!MenuItem::new("a").has_submenu());

        // 挂了动作也点不动 —— 悬停展开的项点自己不该触发动作
        let custom = MenuItem::new("a")
            .on_click(|_, _| {})
            .submenu_element(|_, _, _| div().into_any_element());
        assert!(!custom.is_actionable());

        // 展开路径的计算对两种父项同一套(`has_submenu` 是唯一入参)
        assert_eq!(next_open_path(&[], 2, custom.has_submenu()), vec![2]);
    }

    /// 键盘能选中的是「非禁用的菜单项」——分隔线、分组标题跳过,
    /// 子菜单父项算(→ 要落在它身上展开)。
    #[test]
    fn 可选项跳过分隔线与禁用项() {
        let entries = vec![
            MenuEntry::Header("组".into()),
            item("a", |_, _| {}),
            separator(),
            MenuItem::new("b").disabled(true).into(),
            MenuItem::new("c").submenu(vec![item("c1", |_, _| {})]).into(),
        ];
        assert_eq!(focusable_indices(&entries), vec![1, 4]);
        assert!(focusable_indices(&[]).is_empty());
        // 一项都选不中的菜单(全是分隔线)不该让 ↑↓ 选出东西来
        assert_eq!(step_active(&[], None, true), None);
    }

    /// ↑↓ 在同层里绕圈;没选中时 ↓ 从头、↑ 从尾(原版 `idx < 0` 那一支)。
    #[test]
    fn 方向键在同层里绕圈() {
        let f = vec![1, 4, 5];
        assert_eq!(step_active(&f, None, true), Some(1));
        assert_eq!(step_active(&f, None, false), Some(5));
        assert_eq!(step_active(&f, Some(1), true), Some(4));
        assert_eq!(step_active(&f, Some(5), true), Some(1), "末项 ↓ 绕回首项");
        assert_eq!(step_active(&f, Some(1), false), Some(5), "首项 ↑ 绕到末项");
        // 选中项已经不在可选表里(那一层被收掉了)→ 按「没选中」处理
        assert_eq!(step_active(&f, Some(9), true), Some(1));
        assert_eq!(step_active(&f, Some(9), false), Some(5));
    }

    /// 面板是否画着:根层恒真,子面板要祖先链整条展开。
    #[test]
    fn 层是否开着() {
        assert!(panel_open(&[], &[]), "根面板永远开着");
        assert!(panel_open(&[2], &[]));
        assert!(panel_open(&[2], &[2]));
        assert!(panel_open(&[2, 1], &[2]));
        assert!(!panel_open(&[2], &[3]), "开的是别人那一层");
        assert!(!panel_open(&[], &[2]), "子面板已收起");
    }

    /// 在场度表里某层这一刻的值(测试里按显式时刻取,不碰窗口)。
    fn panel_value(panels: &HashMap<Vec<usize>, Presence>, path: &[usize], now: Instant) -> f32 {
        panels
            .get(path)
            .map_or(0.0, |presence| presence.value_at(now))
    }

    /// 只有**新面板**出现才起播;收起最深一层时留下的那几层不动(没有重建,不能跟着闪一下)。
    #[test]
    fn 新面板出现才播进场() {
        let t0 = Instant::now();
        let mut panels = HashMap::new();
        retarget_panels(&mut panels, &[2], t0, true);
        assert!(panels[&vec![2]].running_at(t0) && panels[&vec![2]].target_open());
        let t1 = t0 + MENU_IN.duration;
        retarget_panels(&mut panels, &[2, 1], t1, true);
        assert!(!panels[&vec![2]].running_at(t1), "再深一层:上一层不重播");
        assert!(panels[&vec![2, 1]].running_at(t1));
        let t2 = t1 + MENU_IN.duration;
        retarget_panels(&mut panels, &[2], t2, true);
        assert_eq!(
            panel_value(&panels, &[2], t2),
            1.0,
            "收起最深一层:留下的那层不动"
        );
        assert!(!panels[&vec![2, 1]].target_open(), "最深那层开始收");
    }

    /// 收起一层时它里面展开着的更深几层**同一刻一起收**,不当帧消失;换父项时新的一层照常展开。
    #[test]
    fn 收起一层时更深的随它一起走() {
        let t0 = Instant::now();
        let mut panels = HashMap::new();
        retarget_panels(&mut panels, &[2], t0, true);
        retarget_panels(&mut panels, &[2, 1], t0 + MENU_IN.duration, true);
        let t1 = t0 + MENU_IN.duration * 2;
        // 悬停根层另一个带子菜单的项:[2] 连同 [2,1] 一起收,[3] 展开
        retarget_panels(&mut panels, &[3], t1, true);
        for path in [&[2][..], &[2, 1]] {
            let presence = &panels[path];
            assert!(
                !presence.target_open() && presence.mounted_at(t1),
                "{path:?} 在收"
            );
            assert_eq!(presence.value_at(t1), 1.0, "{path:?} 从全开起收,不跳");
        }
        assert!(panels[&vec![3]].target_open());
        // 两层同一刻起收、同一条规格:一路同步,同时收完
        let mid = t1 + OVERLAY_OUT.duration / 2;
        assert_eq!(
            panel_value(&panels, &[2], mid),
            panel_value(&panels, &[2, 1], mid)
        );
        let end = t1 + OVERLAY_OUT.duration;
        assert!(!panels[&vec![2]].mounted_at(end) && !panels[&vec![2, 1]].mounted_at(end));
    }

    /// 上一层还在进场(没长全)时悬停进它里面带子菜单的一项:上一层照常长完,不跳到全开。
    #[test]
    fn 上一层进场途中展开下一层不跳变() {
        let t0 = Instant::now();
        let mut panels = HashMap::new();
        retarget_panels(&mut panels, &[2], t0, true);
        let mid = t0 + MENU_IN.duration / 4;
        let before = panel_value(&panels, &[2], mid);
        assert!(before > 0.0 && before < 1.0);
        retarget_panels(&mut panels, &[2, 1], mid, true);
        assert_eq!(panel_value(&panels, &[2], mid), before, "上一层不跳");
        assert!(panels[&vec![2]].running_at(mid), "上一层照常往下播");
        assert_eq!(panel_value(&panels, &[2, 1], mid), 0.0, "新的一层从零起");
    }

    /// 收到一半又悬停回来:从当前进度掉头长回去,不从零起。
    #[test]
    fn 收起途中悬停回来从当前进度长回去() {
        let t0 = Instant::now();
        let mut panels = HashMap::new();
        retarget_panels(&mut panels, &[2], t0, true);
        let t1 = t0 + MENU_IN.duration;
        retarget_panels(&mut panels, &[], t1, true);
        let mid = t1 + OVERLAY_OUT.duration / 3;
        let before = panel_value(&panels, &[2], mid);
        assert!(before > 0.0 && before < 1.0);
        retarget_panels(&mut panels, &[2], mid, true);
        assert!(panels[&vec![2]].target_open());
        assert!(
            (panel_value(&panels, &[2], mid) - before).abs() < 1e-6,
            "掉头不跳"
        );
    }

    /// 子面板的进度沿祖先链取最小;链上有一层在收就不接鼠标;不在表里的层按全开算。
    #[test]
    fn 子面板进度不超过祖先() {
        let t0 = Instant::now();
        let mut panels = HashMap::new();
        retarget_panels(&mut panels, &[2, 1], t0, true);
        let at = |panels: &HashMap<Vec<usize>, Presence>, path: &[usize], now| {
            chain_motion(panels, path, |presence| presence.value_at(now))
        };
        let t1 = t0 + MENU_IN.duration;
        assert_eq!(at(&panels, &[2, 1], t1), (1.0, true));
        retarget_panels(&mut panels, &[], t1, true);
        let mid = t1 + OVERLAY_OUT.duration / 2;
        let (progress, live) = at(&panels, &[2, 1], mid);
        assert!(progress < 1.0 && !live, "跟着收、不接鼠标");
        assert_eq!(at(&HashMap::new(), &[4], t0), (1.0, true));
    }

    /// 子面板容器贴父项右缘:父项在根面板里恒为 1;在子面板里跟着那层的进度走。
    #[test]
    fn 子面板跟着上一层的右缘走() {
        assert_eq!(submenu_anchor_x(&[], 0.3), 1.0, "根面板是二维展开,不跟");
        assert_eq!(submenu_anchor_x(&[2], 1.0), 1.0, "全开时就是右缘");
        assert_eq!(submenu_anchor_x(&[2], 0.4), 0.4);
        assert_eq!(submenu_anchor_x(&[2, 1], 1.5), 1.0, "越界钳住");
    }

    /// 选中高亮只认「路径完全相同」的那一项。
    #[test]
    fn 选中高亮逐项判定() {
        assert!(is_active_item(Some(&[2]), &[], 2));
        assert!(!is_active_item(Some(&[2]), &[], 1));
        assert!(!is_active_item(Some(&[2]), &[2], 0), "父项不算选中子项");
        assert!(is_active_item(Some(&[2, 1]), &[2], 1));
        assert!(!is_active_item(Some(&[2, 1]), &[], 2), "祖先不跟着高亮");
        assert!(!is_active_item(None, &[], 0));
        assert!(!is_active_item(Some(&[]), &[], 0));
    }

    /// 逐层解析条目表;自绘面板那一层没有条目表。
    #[test]
    fn 按路径取到那一层的条目() {
        let entries = vec![
            item("a", |_, _| {}),
            MenuItem::new("sub")
                .submenu(vec![
                    item("s0", |_, _| {}),
                    MenuItem::new("deep")
                        .submenu(vec![item("d0", |_, _| {})])
                        .into(),
                ])
                .into(),
            MenuItem::new("custom")
                .submenu_element(|_, _, _| div().into_any_element())
                .into(),
        ];
        assert_eq!(entries_at(&entries, &[]).map(<[MenuEntry]>::len), Some(3));
        assert_eq!(entries_at(&entries, &[1]).map(<[MenuEntry]>::len), Some(2));
        assert_eq!(entries_at(&entries, &[1, 1]).map(<[MenuEntry]>::len), Some(1));
        // 自绘面板 / 普通项 / 越界下标:都没有下一层
        assert!(entries_at(&entries, &[2]).is_none(), "自绘面板没有条目表");
        assert!(entries_at(&entries, &[0]).is_none());
        assert!(entries_at(&entries, &[9]).is_none());
    }

    /// 滚动只给叶子层开:含子菜单父项的层一旦开滚动,`absolute left:100%` 的
    /// 子菜单会被 ContentMask 裁没。
    #[test]
    fn 只有叶子层可滚() {
        let leaf = vec![
            item("a", |_, _| {}),
            separator(),
            MenuEntry::Header("组".into()),
            MenuItem::new("b").disabled(true).into(),
        ];
        assert!(is_scrollable(&leaf));
        assert!(is_scrollable(&[]));

        let with_submenu = vec![
            item("a", |_, _| {}),
            MenuItem::new("sub").submenu(vec![item("s0", |_, _| {})]).into(),
        ];
        assert!(!is_scrollable(&with_submenu), "普通子菜单父项挡住滚动");

        let with_custom = vec![
            MenuItem::new("custom")
                .submenu_element(|_, _, _| div().into_any_element())
                .into(),
        ];
        assert!(!is_scrollable(&with_custom), "自绘子菜单父项同样挡住滚动");
    }

    /// 高度上限跟着视口走,并且不会被小窗口压成负数/一条缝。
    #[test]
    fn 面板高度上限跟随视口() {
        assert_eq!(panel_max_height(px(900.0)), px(876.0));
        // 视口比留白还小(极端拖窄)时兜到一个仍能翻的下限,不给出负高度
        assert_eq!(panel_max_height(px(100.0)), px(120.0));
        assert_eq!(panel_max_height(px(0.0)), px(120.0));
    }

    /// 调用方那道上限只封根面板,且封不过视口那道兜底。
    #[test]
    fn 调用方上限只作用于根面板() {
        // 根面板:两者取小
        assert_eq!(effective_max_height(px(900.0), Some(px(280.0)), true), px(280.0));
        assert_eq!(
            effective_max_height(px(200.0), Some(px(280.0)), true),
            px(176.0),
            "给的比视口兜底还大 → 仍按视口封顶"
        );
        // 子面板 / 没给上限:照旧只受视口约束
        assert_eq!(effective_max_height(px(900.0), Some(px(280.0)), false), px(876.0));
        assert_eq!(effective_max_height(px(900.0), None, true), px(876.0));
    }

    /// 滚动条只跟着「调用方封了高」的根面板走 —— 右键菜单(走 `show`,不带上限)
    /// 一律不配,否则它们右侧会白多一条轨道/让位边。
    #[test]
    fn 只有封了高的根面板才配滚动条() {
        assert!(wants_scrollbar(Some(px(280.0)), true), "下拉:配");
        assert!(!wants_scrollbar(None, true), "右键菜单的根面板:不配");
        assert!(!wants_scrollbar(Some(px(280.0)), false), "下拉的子面板:不配");
        assert!(!wants_scrollbar(None, false), "右键菜单的子面板:不配");
    }

    /// 滚动容器 id 逐层稳定、与条目 id 不撞。
    #[test]
    fn 滚动容器_id_逐层唯一() {
        assert_eq!(panel_id(&[]).to_string(), "ctx-panel");
        assert_eq!(panel_id(&[2, 1]).to_string(), "ctx-panel-2-1");
        assert_ne!(panel_id(&[1]), panel_id(&[2]));
        assert_ne!(panel_id(&[1]).to_string(), entry_id(&[1], 0).to_string());
    }

    /// 滚动条 id 同样逐层唯一,且不与它宿主那个滚动容器撞。
    #[test]
    fn 滚动条_id_逐层唯一() {
        assert_eq!(scrollbar_id(&[]).to_string(), "ctx-panel-bar");
        assert_eq!(scrollbar_id(&[2, 1]).to_string(), "ctx-panel-2-1-bar");
        assert_ne!(scrollbar_id(&[1]), scrollbar_id(&[2]));
        assert_ne!(scrollbar_id(&[1]), panel_id(&[1]));
    }

    /// 「点得动」的判据:禁用 / 子菜单父项 / 没挂动作都点不动。
    #[test]
    fn 可点判定() {
        assert!(MenuItem::new("a").on_click(|_, _| {}).is_actionable());
        assert!(!MenuItem::new("a").is_actionable());
        assert!(
            !MenuItem::new("a")
                .on_click(|_, _| {})
                .disabled(true)
                .is_actionable()
        );
        assert!(
            !MenuItem::new("a")
                .on_click(|_, _| {})
                .submenu(vec![separator()])
                .is_actionable()
        );
    }

    /// 领位图标槽按层判定:同层有任意项带图标才预留左槽,纯文本菜单不占额外宽度,
    /// 且挂图标不影响可点性与子菜单语义。
    #[test]
    fn 同层有图标才预留图标槽() {
        assert!(!level_has_icons(&[]));
        let plain = vec![
            MenuEntry::Header("组".into()),
            item("a", |_, _| {}),
            separator(),
        ];
        assert!(!level_has_icons(&plain));

        let with_icon = MenuItem::new("添加本地项目")
            .icon(|_, _| div().into_any_element())
            .on_click(|_, _| {});
        assert!(with_icon.is_actionable());
        assert!(!with_icon.has_submenu());

        let mixed = vec![item("plain", |_, _| {}), separator(), with_icon.into()];
        assert!(level_has_icons(&mixed));
    }

    /// 宿主:一块铺满窗口、能拿焦点的「终端」(记下落到它身上的左右键)+ 菜单层。
    struct MenuHost {
        menu: Entity<ContextMenu>,
        term: FocusHandle,
        hits: Rc<RefCell<Vec<MouseButton>>>,
    }

    impl Render for MenuHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let hit = |button: MouseButton| {
                let hits = self.hits.clone();
                move |_: &MouseDownEvent, _: &mut Window, _: &mut App| {
                    hits.borrow_mut().push(button)
                }
            };
            div()
                .size_full()
                .relative()
                .child(
                    div()
                        .absolute()
                        .size_full()
                        .track_focus(&self.term)
                        .on_mouse_down(MouseButton::Left, hit(MouseButton::Left))
                        .on_mouse_down(MouseButton::Right, hit(MouseButton::Right)),
                )
                .child(self.menu.clone())
        }
    }

    /// 关掉菜单后的退场期间:
    /// - 自绘子面板照样画,但拿到的 `live` 是 `false` —— 按「只在 live 时借焦点」的纪律,
    ///   菜单关闭时还给终端的焦点留在终端上(SSH 快速连接面板曾每帧把它抢回搜索框,
    ///   关掉菜单后约 140ms 内敲的字全丢);
    /// - 在根面板原处右键,落得到底下的终端上(再弹一个菜单);左键照旧吞掉。
    ///
    /// 退场时长手动拉到 600 秒,免得测试赶真实时钟的 140ms。
    #[gpui::test]
    fn 退场中自绘面板不借焦点且根面板放行右键(cx: &mut gpui::TestAppContext) {
        use gpui::Modifiers;
        use mt_ui::motion::{Easing, TransitionSpec};
        use std::time::Duration;

        let slow = TransitionSpec::exempt(Duration::from_secs(600), Easing::Linear);
        let opened = || {
            let mut presence = Presence::hidden(slow, slow);
            presence.retarget(1.0, Instant::now(), false);
            presence
        };
        let hits = Rc::new(RefCell::new(Vec::new()));
        let lives = Rc::new(RefCell::new(Vec::new()));
        let (host, cx) = cx.add_window_view(|_, cx| MenuHost {
            menu: cx.new(|_| ContextMenu::default()),
            term: cx.focus_handle(),
            hits: hits.clone(),
        });
        let (menu, term) = host.update(cx, |host, _| (host.menu.clone(), host.term.clone()));
        let panel_focus = cx.update(|_, cx| cx.focus_handle());

        let entries: Vec<MenuEntry> = {
            let (lives, panel_focus) = (lives.clone(), panel_focus.clone());
            vec![
                MenuItem::new("ssh")
                    .submenu_element(move |live, window, cx| {
                        lives.borrow_mut().push(live);
                        // 与 `SshQuickPanel::claim_focus` 同一手法:接交互时每画一次排一手聚焦
                        if live && !panel_focus.is_focused(window) {
                            let handle = panel_focus.clone();
                            window.defer(cx, move |window, cx| window.focus(&handle, cx));
                        }
                        div()
                            .track_focus(&panel_focus)
                            .w(px(80.0))
                            .h(px(24.0))
                            .into_any_element()
                    })
                    .into(),
            ]
        };
        cx.update(|window, cx| {
            window.focus(&term, cx);
            menu.update(cx, |menu, cx| {
                menu.open = Some(OpenMenu {
                    position: point(px(40.0), px(40.0)),
                    options: MenuOptions::default(),
                    entries,
                    open_path: vec![0],
                    active: None,
                    prev_focus: Some(term.clone()),
                    focus: cx.focus_handle(),
                    reveal: opened(),
                    panels: HashMap::from([(vec![0], opened())]),
                    rebuild: None,
                });
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert_eq!(lives.borrow().last(), Some(&true));
        cx.update(|window, _| {
            assert!(panel_focus.is_focused(window), "接交互时面板照常借焦点");
        });

        cx.update(|window, cx| menu.update(cx, |menu, cx| menu.dismiss(window, cx)));
        cx.run_until_parked();
        for _ in 0..3 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
        assert!(
            menu.update(cx, |menu, _| menu.open.is_none() && menu.closing.is_some()),
            "还在退场"
        );
        assert_eq!(
            lives.borrow().last(),
            Some(&false),
            "退场中画面板时 live = false"
        );
        cx.update(|window, _| {
            assert!(
                term.is_focused(window),
                "焦点留在终端上,没被退场中的面板抢回去"
            );
        });

        // 根面板贴着 (40, 40) 往右下长,(50, 50) 落在它里面
        let in_root = point(px(50.0), px(50.0));
        cx.simulate_mouse_move(in_root, None, Modifiers::none());
        for button in [MouseButton::Left, MouseButton::Right] {
            cx.simulate_mouse_down(in_root, button, Modifiers::none());
            cx.simulate_mouse_up(in_root, button, Modifiers::none());
        }
        assert_eq!(
            *hits.borrow(),
            vec![MouseButton::Right],
            "退场中的根面板只放右键过去"
        );
    }
}
