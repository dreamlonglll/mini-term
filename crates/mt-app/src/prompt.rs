//! 命令式弹窗:prompt / confirm / alert。对应 `src/utils/prompt.ts`。
//!
//! # 与 `modal.rs` 的分工
//!
//! [`crate::modal`] 里那几个是**有自己表单的**弹窗(终端配置、添加项目);这里是
//! 三个**通用**弹窗 —— 调用点只给标题与文案,不关心怎么画。原版同样是这么分的
//! (`components/*Modal.tsx` vs `utils/prompt.ts`)。
//!
//! 全仓弹窗都走 [`crate::dialog_host`](自建的弹窗外壳:栈 / 焦点链 / 进出场动画,
//! 构造器与 `gpui_component::dialog::Dialog` 同名同方法)。窗口根视图仍是
//! `gpui_component::Root`(Tab 焦点陷阱、通知层、Input 都要它在场)。
//!
//! # 防叠开([`open_guarded`])
//!
//! 审计记的「同一 modal 可叠开(缺 isOpen 守卫)」就修在这儿:弹窗宿主是**栈**,
//! 连按两次 Ctrl+, 会摞出两个一模一样的设置框(下面那个永远关不掉,
//! 因为 Esc 只关栈顶)。守卫走 [`crate::overlay`] 那个统一的覆盖物栈:同种类第二次
//! 直接忽略,**不同**种类照样能叠(设置框里再弹确认框是合法的,原版 `prompt.ts`
//! 也专门为此写了栈顶判定)。P 批把右键菜单与三件新浮层一并并进那个栈,
//! 全局快捷键的让路判据从此只有它一处。
//!
//! 摘表放在 `Dialog::on_close` 里 —— 它在确定 / 取消 / Esc / 遮罩**四条路**上都会被
//! 调到(见 `dialog_host::render_one`;上游那颗右上角 ✕ 宿主不画,见 [`dialog_title`]),
//! 不会漏掉某一条把种类永久钉在表里。**第五条路是程序化关闭**([`close_guarded`]):
//! `dialog_host::close` 只收起那一层、**不会**触发 `on_close`(与上游
//! `window.close_dialog` 同一语义),所以那条路要自己摘表,否则该种类再也开不出来。

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    App, AppContext, ClickEvent, Entity, Focusable as _, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::dialog::{Cancel, DialogFooter};
use gpui_component::input::{Input, InputState, SelectAll};

use crate::dialog_host::{self, Dialog};
use crate::git::ui as git_ui;
use crate::i18n::{t, tr};
use crate::overlay;
use crate::ui;

// ─── 页脚按钮 ─────────────────────────────────────────────────

/// 通用弹窗(prompt / confirm / alert)的宽度。原版 `.prompt-dialog` 是 360px,
/// 中文确认语一长,末尾就剩「回。」「状态。」一两个字单独成行;420 与 Git 弹窗的
/// `git_ui::DIALOG_W_SM` 同档。
pub const DIALOG_W: f32 = 420.0;

/// 页脚按钮的文字字号:与正文(`body` 的 13)一致。
///
/// 组件库 `Button` 的 Medium 档把标签写成 `text_base`(1rem),比弹窗正文大一档,
/// 「取消 / 删除」两个字压过整段说明。标签改走 child、自带字号,按钮高度不变。
const FOOTER_TEXT: f32 = 13.0;

/// 输入框聚焦环的外扩宽度(gpui-component `styled.rs` 的 `FOCUS_RING_WIDTH`,
/// crate 私有拿不到,对齐着写)。弹窗正文区是裁剪容器,环画在输入框边框**外面**,
/// 输入框贴着正文区上下边时要垫出这么多,否则那一边的环被切掉。
pub const FOCUS_RING_ROOM: f32 = 3.0;

/// 页脚里的一颗按钮:标签字号与正文一致([`FOOTER_TEXT`]),手型光标。
///
/// 组件库的 `Button` 只给 link / text 两种变体手型光标,其余一律 `cursor_default`;
/// 实例上设的样式最后合并(`refine_style(&instance_style)`),所以这里的
/// `cursor_pointer` 盖得过它。
pub fn footer_button(id: &'static str, label: impl Into<SharedString>) -> Button {
    let label: SharedString = label.into();
    Button::new(id)
        .accessibility_label(label.clone())
        .child(div().text_size(ui::font_px(FOOTER_TEXT)).child(label))
        .cursor_pointer()
}

/// 「取消 / 确定」页脚(`cancel` 为 `None` 时只有「确定」)。
///
/// gpui-component 0.6 的 `Dialog` 不再有 `.confirm()` / `.alert()`——自动页脚
/// 只剩 `AlertDialog` 有,而它的 `build_surface` 是 crate 私有,套不进
/// [`open_guarded`] 的 `Dialog → Dialog` 签名。这里按 0.5.1 的原样自绘:
/// 按钮不直接调回调,而是派发 `Confirm` / `Cancel` 动作,由 Dialog 自己走
/// `on_ok` / `on_cancel` → 关闭的既有路径(Enter / Esc 也走同一条)。
pub fn confirm_footer<S: Into<SharedString>>(
    ok: impl Into<SharedString>,
    cancel: Option<S>,
) -> DialogFooter {
    footer(ok.into(), cancel.map(Into::into), false)
}

/// [`confirm_footer`] 的本体;`danger` = 确认键用危险色(删除 / 丢弃一类)。
fn footer(ok: SharedString, cancel: Option<SharedString>, danger: bool) -> DialogFooter {
    footer_with_alt(ok, cancel, None, danger)
}

/// [`footer`] 再在「取消」左边垫一颗第三选项(见 [`Confirm::alt_action`]):离确认键最远,
/// 回车照旧落在确认键上。
fn footer_with_alt(
    ok: SharedString,
    cancel: Option<SharedString>,
    alt: Option<Button>,
    danger: bool,
) -> DialogFooter {
    let ok_button = footer_button("ok", ok).on_click(|_, window, cx| {
        window.dispatch_action(
            Box::new(gpui_component::dialog::Confirm { secondary: false }),
            cx,
        )
    });
    DialogFooter::new()
        .children(alt)
        .children(cancel.map(|cancel| {
            footer_button("cancel", cancel)
                .on_click(|_, window, cx| window.dispatch_action(Box::new(Cancel), cx))
        }))
        .child(if danger {
            ok_button.danger()
        } else {
            ok_button.primary()
        })
}

// ─── 防叠开 ───────────────────────────────────────────────────

/// 弹窗种类标识。真身在 [`crate::overlay::kind`](crate::overlay::kind) ——
/// 弹窗只是覆盖物的一种,常量表和右键菜单/浮层共用一份。
pub use crate::overlay::kind;

/// 同种类只允许开一个的开弹窗入口。`kind` 是种类标识,取值见
/// [`kind`] 模块里的常量 —— 写字面量容易打错,而打错的后果是守卫静默失效。
pub fn open_guarded<F>(kind: &'static str, window: &mut Window, cx: &mut App, build: F)
where
    F: Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
{
    open_guarded_with_close(kind, window, cx, build, |_window, _cx| {});
}

/// [`open_guarded`] 再带一个关窗回调:Esc / 点遮罩 / 确定 / 取消关掉时都调(守卫拦下没开成时
/// 也调一次)。**程序化关闭([`close_guarded`])不调** —— 那条路的调用方自己收尾。
pub(crate) fn open_guarded_with_close<F, C>(
    kind: &'static str,
    window: &mut Window,
    cx: &mut App,
    build: F,
    on_close: C,
) -> bool
where
    F: Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
    C: Fn(&mut Window, &mut App) + 'static,
{
    open_guarded_inner(kind, window, cx, build, on_close, None)
}

/// [`open_guarded`] 再带一个关窗收尾:**任何一条路**关掉(含程序化 [`close_guarded`])都在
/// 退场开始那一刻调一次;守卫拦下没开成时不调。
///
/// 关窗要收尾(提交草稿、记住停在哪一页)的弹窗走它,别把收尾挂在内容实体的 `on_release`
/// 上 —— 弹窗外壳有退场动画,实体要等退场播完才释放(判据见 `dialog_host::open_with_dismiss`)。
pub(crate) fn open_guarded_with_dismiss<F, D>(
    kind: &'static str,
    window: &mut Window,
    cx: &mut App,
    build: F,
    on_dismiss: D,
) -> bool
where
    F: Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
    D: FnOnce(&mut Window, &mut App) + 'static,
{
    open_guarded_inner(
        kind,
        window,
        cx,
        build,
        |_window, _cx| {},
        Some(Box::new(on_dismiss)),
    )
}

fn open_guarded_inner<F, C>(
    kind: &'static str,
    window: &mut Window,
    cx: &mut App,
    build: F,
    on_close: C,
    on_dismiss: Option<dialog_host::Dismiss>,
) -> bool
where
    F: Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
    C: Fn(&mut Window, &mut App) + 'static,
{
    if !overlay::push(overlay::key(kind)) {
        on_close(window, cx);
        return false;
    }
    let on_close = Rc::new(on_close);
    let build = move |dialog: Dialog, window: &mut Window, cx: &mut App| {
        let on_close = on_close.clone();
        // on_ok 垫在 build **之前**,设了自己 on_ok 的弹窗(prompt / confirm /
        // 重命名…)照常覆盖;没设的(设置 / SSH / 移动端这类面板)回车就什么都
        // 不发生。gpui-component 0.6 把 `on_ok` 的默认值从「无」改成了
        // 「返回 true」(`dialog.rs:46`,弹窗宿主照抄了这个默认),而 Enter 在 `Dialog`
        // 上下文里绑的是 `Confirm`、单行输入框的 enter 处理器又以 `cx.propagate()` 收尾 ——
        // 三条凑一起,0.5.1 靠「没 on_ok 就不处理」白嫖的行为在 0.6 变成
        // 「输入框里一回车整个面板关掉」(添加远程项目那条更糟:窗关了、
        // 回车标志等下一帧 builder 消费却再也没有下一帧,路径静默丢失)。
        // Esc 走 `on_cancel`,默认仍关窗,不受影响。
        //
        // on_close 与 close_button 都放在最后 —— 它们会覆盖 build 里设过的同名
        // 设置:on_close 漏了(摘不掉种类标记)就再也开不出同种类的弹窗;
        // close_button 一律关掉,判据见 [`dialog_title`] 的注释。
        build(dialog.on_ok(|_, _, _| false), window, cx)
            .close_button(false)
            .on_close(move |_: &ClickEvent, window, cx| {
                overlay::pop(overlay::key(kind));
                on_close(window, cx);
            })
    };
    dialog_host::open_with_dismiss(kind, window, cx, build, on_dismiss);
    true
}

/// 主动关掉某种弹窗(Ctrl+Shift+F 第二次按下要能把搜索框关回去)。
///
/// 只在它**正在覆盖物栈顶**时才动手:上面还压着别人(比如搜索框里又弹了确认框、
/// 或开着右键菜单)的话不关 —— 调用方据此判「关没关成」(冲突逐段解决、添加远程项目
/// 都靠这条返回值)。宿主按种类找层,关的一定是这一种。返回值 = 这次有没有真关。
pub fn close_guarded(kind: &'static str, window: &mut Window, cx: &mut App) -> bool {
    if !overlay::is_top(overlay::key(kind)) {
        return false;
    }
    overlay::pop(overlay::key(kind));
    dialog_host::close(kind, window, cx);
    true
}

// ─── 标题行 ───────────────────────────────────────────────────

/// 弹窗标题行:标题 + 右上角**自绘**的 ✕。
///
/// **为什么不用 `Dialog::close_button`**:它画的是 `IconName::Close` → `svg()`
/// → `AssetSource`。**2026-09-19 补记**:入口已挂 `gpui_kit_assets::Assets`
/// (见 `main.rs` 的 `with_assets`),原先记的「本仓没注册 asset source,渲染出来
/// 是空白但仍可点」已作废 —— 它现在画得出来,而这恰恰是必须继续关掉的理由:
/// 上游那颗是**绝对定位**在面板右上角的独立 Button(0.6.2 `dialog.rs:685`:
/// `top = max(padding.top - 10, 8)`、`right` 同理),而本函数把 ✕ 画在标题行
/// 右端并交给 `Dialog::title` —— 两颗都开就是两个 ×,且自绘这颗的配色与字号
/// 走 [`crate::ui`] 那套(随 `font_px` 的 UI 字号缩放)、关窗走 [`close_guarded`]
/// (自己摘覆盖物栈登记)。[`open_guarded`] 因此统一 `.close_button(false)`,
/// 需要 ✕ 的弹窗改用本函数。
///
/// 给**没有底部按钮**的弹窗用(移动端中转、worktree 这类):它们唯一的出口就是
/// 右上角(Esc 也行,但那是看不见的知识)。带「取消」的确认框不必用 —— 底部
/// 那颗就是出口。
///
/// 关窗走 [`close_guarded`](自己摘覆盖物栈的登记),与三个 SSH 弹窗的
/// `panel_header` 同一条路。
pub fn dialog_title(kind: &'static str, title: impl Into<SharedString>) -> impl IntoElement {
    let title = title.into();
    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(div().flex_1().truncate().child(title))
        .child(
            div()
                .id(SharedString::from(format!("{kind}-close")))
                .flex_none()
                .w(px(20.0))
                .h(px(20.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.0))
                .text_size(ui::font_px(12.0))
                .text_color(ui::text_muted())
                .cursor_pointer()
                .hover(|el| el.text_color(ui::text_primary()).bg(ui::bg_overlay()))
                .child("✕")
                .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    close_guarded(kind, window, cx);
                }),
        )
}

/// 这种弹窗现在开着吗。给「开之前/开之后要先做点别的」的调用方提前判一次用:
///
/// - 开之前(见 [`show_prompt`]):建输入框实体这类活儿被守卫拦下就白干了;
/// - 开之后(见 [`autofocus`]):[`open_guarded`] 拦下时**弹窗根本没开**,这时
///   再聚焦等于把焦点送给一个永远不会被画出来的输入框 —— 键盘从此落进虚空,
///   终端一个字也收不到。
///
/// 两头的活儿都靠调用点开头这一句提前 `return` 挡掉,所以它必须在**第一行**。
pub fn is_open(kind: &'static str) -> bool {
    overlay::contains(overlay::key(kind))
}

// ─── 自动聚焦 ─────────────────────────────────────────────────

/// 把焦点交给弹窗里的输入框。**必须排在 [`open_guarded`] 之后**调用。
///
/// # 为什么不能在开弹窗之前聚焦
///
/// `dialog_host::open_with_dismiss` 里有一句 `focus.focus(window, cx)`(照抄 gpui-component
/// `root.rs` 的 `open_dialog`)——**弹窗一开就把焦点抢到自己的面板上**。而 `Window::focus`
/// 只是把 `window.focus` 改写成新的 id、后来者无条件覆盖前者,所以「先聚焦输入框、
/// 再开弹窗」等于白聚焦:落地时焦点在 Dialog 面板上。
///
/// 这正是「弹出来整段是选中的、敲字却毫无反应,鼠标点一下才能打」的成因 ——
/// 全选走的是 `focus.dispatch_action(&SelectAll, ..)`,它沿 dispatch tree 找
/// handler、**不要求该节点持有焦点**,所以选区照样画得出来;键盘输入要的却是
/// 真焦点,那时还挂在 Dialog 面板上,键落进的是弹窗而不是输入框。
///
/// # 为什么还要再 defer 一层
///
/// 开弹窗的抢焦点与调用点同处一轮 effect;
/// 排在它后面直接 focus 虽然通常也能赢,但 `window.defer` 让这一手稳稳落在
/// **本轮 effect 全部跑完之后**,不必去推敲弹窗内部还会不会再动焦点。
/// 输入框元素这时尚未画出并不要紧:`window.focus` 只记 id,下一帧
/// `track_focus` 自会接上(`project_switcher` / `search_modal` 一直这么用)。
///
/// # 与 Dialog 键位的关系
///
/// 焦点落到输入框后,Esc / 回车照旧管用:单行 `InputState` 的 `escape` /
/// `enter` 处理器都以 `cx.propagate()` 收尾(注释原话 "e.g.: In a dialog to
/// confirm"),动作继续沿 dispatch tree 冒到外层 Dialog 的 `Cancel` / `Confirm`。
/// 唯一会吞掉 Esc 的是 `clean_on_escape`,本仓一处没用。回车冒上去之后
/// 关不关窗由 `on_ok` 说了算 —— 没设的一律不关([`open_guarded`] 垫的默认值),
/// 面板型弹窗里回车才不会把整个面板收掉。
pub fn autofocus(input: &Entity<InputState>, window: &mut Window, cx: &mut App) {
    let input = input.clone();
    window.defer(cx, move |window, cx| {
        input.update(cx, |state, cx| state.focus(window, cx));
    });
}

// ─── prompt ───────────────────────────────────────────────────

/// 输入框弹窗,替代 `window.prompt`。
///
/// `on_ok` 只在点「确定」/ 回车时调用,拿到的是**原样**的输入串:
/// 空串是有意义的输入(「清掉描述」),要不要 `trim` / 拒空由调用方决定 ——
/// 原版把这条写进了注释,因为曾经把空串和「取消」一起压成 null,导致
/// 重命名过的终端再也改不回默认名。
pub fn show_prompt(
    title: impl Into<SharedString>,
    placeholder: impl Into<SharedString>,
    default_value: impl Into<SharedString>,
    on_ok: impl Fn(String, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    // 守卫要在**建输入框之前**判:`open_guarded` 里那道判定拦下来的时候弹窗
    // 压根没开,底下那句 `autofocus` 会把焦点送给一个永远不会被画出来的输入框
    if is_open(kind::PROMPT) {
        return;
    }
    let title = title.into();
    let default_value = default_value.into();
    // 原版:`if (defaultValue) input.select()` —— 空默认值不全选(没东西可选)
    let select_all = Cell::new(!default_value.is_empty());
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder.into())
            .default_value(default_value)
    });
    let on_ok = Rc::new(on_ok);
    // 打开即可直接打字,不必先点一下输入框。真正的聚焦排在 `open_guarded`
    // **之后**(见 [`autofocus`]),这里只是先留一份引用
    let input_for_focus = input.clone();

    open_guarded(kind::PROMPT, window, cx, move |dialog, window, cx| {
        // 「有默认值就全选」(重命名多半是整个换掉)。`InputState::select_all`
        // 是 `pub(super)`,但它是 `input::SelectAll` 这个**公开 action** 的
        // handler —— 把动作派发到输入框的焦点节点就等价于用户按了 Ctrl+A。
        // 时机是唯一的坑:`dispatch_action` 查的是 `rendered_frame` 的 dispatch
        // tree,而输入框这一刻(builder 正在组装本帧的元素)还没画出来,所以挂
        // `on_next_frame` —— 它在下一帧开画前跑,那时 `rendered_frame` 正是含
        // 输入框的这一帧。手法与 `project_list::start_rename` 同一条。
        //
        // builder 每帧都会被 Root 调一遍,`Cell` 保证只派发**第一帧**那一次。
        if select_all.take() {
            let focus = input.read(cx).focus_handle(cx);
            window.on_next_frame(move |window, cx| {
                focus.dispatch_action(&SelectAll, window, cx);
            });
        }
        let input_for_ok = input.clone();
        let on_ok = on_ok.clone();
        dialog
            .title(title.clone())
            .w(px(DIALOG_W))
            // 遮罩点击 = 取消(原版 prompt-overlay 的点击行为)
            .overlay_closable(true)
            .footer(confirm_footer(
                t("prompt", "confirm"),
                Some(t("prompt", "cancel")),
            ))
            // 左右不另加内边距(与标题、页脚同一条左缘,见 `body`);上下留出
            // 聚焦环的 3px —— 正文区是裁剪容器,环画在输入框外,贴边就被切掉
            .child(div().py(px(FOCUS_RING_ROOM)).child(Input::new(&input)))
            .on_ok(move |_: &ClickEvent, window, cx| {
                let value = input_for_ok.read(cx).value().to_string();
                on_ok(value, window, cx);
                close_after_ok(kind::PROMPT, window, cx)
            })
    });

    autofocus(&input_for_focus, window, cx);
}

/// 「确定」(按钮 / 回车)收尾:回调跑完后**当场**关掉本弹窗、把焦点还回去,返回值直接
/// 交给 `on_ok`(`false` = 已经自己关了)。
///
/// 来历:gpui-component 的确认关闭走 `defer_close_dialog`(0.6.2 `root.rs:341`):弹窗当场
/// 出栈,焦点却要等动画时长(250ms)之后才还给开弹窗之前的焦点。回调里异步发起、恰在这
/// 250ms 内落地的焦点交接会被这次迟到的还原整个盖掉:新建文件后编辑器刚拿到焦点就被抢回
/// 文件树(键入无效);「保存并关闭」后焦点已交给相邻页,又被还原到刚关掉那页的编辑器上
/// —— 落进一个不再画出来的元素,键盘失灵到点一下为止。弹窗宿主([`crate::dialog_host`])
/// 自建之后四条关窗路一律在**退场开始那一刻**还焦点,这条坑已经不在了;这里仍先关框再
/// 返回 `false`,保住「回调先跑、框后关」的顺序,与第三颗钮([`Confirm::alt_action`])
/// 同一种还焦点时机。
///
/// 回调执行期间弹窗仍开着([`crate::dialog_host::has_open`] 等判据不变)。回调里同步又开了
/// 别的弹窗(本弹窗不在覆盖物栈顶)时关不了,退回默认关闭 —— 宿主按层关的就是本弹窗,
/// 焦点留给上面那层。
fn close_after_ok(kind: &'static str, window: &mut Window, cx: &mut App) -> bool {
    !close_guarded(kind, window, cx)
}

// ─── confirm ──────────────────────────────────────────────────

/// 确认框。参数够多,走 builder 而不是一长串位置参数。
pub struct Confirm {
    title: SharedString,
    message: SharedString,
    /// 正文下面的补充行(灰字,一行一条)。原版没有这一段;
    /// 「关整组」要在这里列出正在跑 AI 的终端名。
    detail: Vec<String>,
    ok_text: SharedString,
    cancel_text: SharedString,
    /// 确认键用危险色(删除 / 丢弃 / 强推这类不可逆操作)。
    danger: bool,
    /// 「不再询问」那一行;`None` = 不出(绝大多数确认框)。
    dont_ask_again: Option<DontAskAgain>,
    /// 确认 / 取消之外的第三颗钮;`None` = 两键确认框(绝大多数)。
    alt: Option<AltAction>,
}

/// 确认框的第三颗钮,见 [`Confirm::alt_action`]。
struct AltAction {
    label: SharedString,
    on_click: AltHandler,
}

/// [`AltAction`] 的回调(builder 每帧重调,要能克隆进按钮的点击闭包)。
type AltHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// 确认框里的「不再询问」行,见 [`Confirm::dont_ask_again`]。
struct DontAskAgain {
    label: SharedString,
    /// 复选框下面那行灰字:改回去的入口在哪儿。
    hint: SharedString,
    on_opt_out: Rc<dyn Fn(&mut App)>,
}

impl Confirm {
    pub fn new(title: impl Into<SharedString>, message: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            message: message.into(),
            detail: Vec::new(),
            ok_text: t("prompt", "confirm").into(),
            cancel_text: t("prompt", "cancel").into(),
            danger: false,
            dont_ask_again: None,
            alt: None,
        }
    }

    /// 加第三颗钮(「保存并关闭 / 不保存 / 取消」里的「不保存」这类)。点它先关框、再调
    /// `on_click`,**不经过 `on_ok`**,所以「不再询问」的勾选对它不算数;回车 / Esc 仍是
    /// 确认 / 取消。关框走 [`close_guarded`](自己摘覆盖物栈),与
    /// [`show_file_conflict_choice`] 的三颗钮同一条路。
    pub fn alt_action(
        mut self,
        label: impl Into<SharedString>,
        on_click: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.alt = Some(AltAction {
            label: label.into(),
            on_click: Rc::new(on_click),
        });
        self
    }

    /// 不可逆操作:确认键换危险色(与 `git_ui::dialog_footer` 的 danger 同一颗)。
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    pub fn detail(mut self, lines: Vec<String>) -> Self {
        self.detail = lines;
        self
    }

    pub fn ok_text(mut self, text: impl Into<SharedString>) -> Self {
        self.ok_text = text.into();
        self
    }

    pub fn cancel_text(mut self, text: impl Into<SharedString>) -> Self {
        self.cancel_text = text.into();
        self
    }

    /// 加一行「不再询问」复选框。每次打开都是没勾的;勾着点「确定」(或回车)时先调
    /// `on_opt_out` 记下偏好、再走 `on_ok`。取消 / Esc / 点遮罩都不经过 `on_ok`,
    /// 所以这几条路上勾了也不算数 —— 操作都没做,不能替用户把偏好改了。
    pub fn dont_ask_again(
        mut self,
        label: impl Into<SharedString>,
        hint: impl Into<SharedString>,
        on_opt_out: impl Fn(&mut App) + 'static,
    ) -> Self {
        self.dont_ask_again = Some(DontAskAgain {
            label: label.into(),
            hint: hint.into(),
            on_opt_out: Rc::new(on_opt_out),
        });
        self
    }

    /// 弹出来。`on_ok` 只在点「确定」时调用。
    pub fn open(
        self,
        on_ok: impl Fn(&mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        let on_ok = Rc::new(on_ok);
        // 勾选状态要活过重绘:builder 每帧都被 Root 重调一遍,写在里面就每帧复位。
        // 放实体(与 `git_worktree` 的 `RemoveForm` 同一手法)还顺带解决了重绘 ——
        // builder 在 Root 的 render 里读过它,`notify` 就会让 Root 重画
        let opted_out = cx.new(|_| false);
        open_guarded(kind::CONFIRM, window, cx, move |dialog, _window, cx| {
            let on_ok = on_ok.clone();
            let dont_ask_row = self
                .dont_ask_again
                .as_ref()
                .map(|row| dont_ask_again_row(row, &opted_out, cx));
            let on_opt_out = self
                .dont_ask_again
                .as_ref()
                .map(|row| row.on_opt_out.clone());
            let opted_out = opted_out.clone();
            let alt_button = self.alt.as_ref().map(|alt| {
                let on_click = alt.on_click.clone();
                footer_button("alt", alt.label.clone()).on_click(move |_, window, cx| {
                    close_guarded(kind::CONFIRM, window, cx);
                    on_click(window, cx);
                })
            });
            dialog
                .title(self.title.clone())
                // 三件套(prompt/confirm/alert)统一宽度,见 `DIALOG_W`
                .w(px(DIALOG_W))
                .overlay_closable(true)
                .footer(footer_with_alt(
                    self.ok_text.clone(),
                    Some(self.cancel_text.clone()),
                    alt_button,
                    self.danger,
                ))
                .child(body(&self.message, &self.detail))
                .children(dont_ask_row)
                .on_ok(move |_: &ClickEvent, window, cx| {
                    if *opted_out.read(cx)
                        && let Some(on_opt_out) = &on_opt_out
                    {
                        on_opt_out(cx);
                    }
                    on_ok(window, cx);
                    close_after_ok(kind::CONFIRM, window, cx)
                })
        });
    }
}

/// 复选框 + 下面一行灰字(与复选框的文字左缘对齐,窄窗口 / 大字号下能自己折行)。
fn dont_ask_again_row(
    row: &DontAskAgain,
    opted_out: &Entity<bool>,
    cx: &App,
) -> impl IntoElement + use<> {
    let checked = *opted_out.read(cx);
    let opted_out = opted_out.clone();
    div()
        .mt(px(12.0))
        .flex()
        .flex_col()
        .child(
            git_ui::check_row("confirm-dont-ask-again", checked, row.label.clone(), false)
                .on_click(move |_: &ClickEvent, _window, cx| {
                    opted_out.update(cx, |opted_out, cx| {
                        *opted_out = !*opted_out;
                        cx.notify();
                    });
                }),
        )
        // 22 = 复选框 14 + 与文字的间距 8(`git_ui::check_row`)
        .child(ui::hint(row.hint.clone()).pl(px(22.0)))
}

// ─── alert ────────────────────────────────────────────────────

/// 只有一个「知道了」的提示框,替代 `window.alert`(原版失败提示走的
/// Tauri `message()`,这里统一收到自己的弹窗里)。
pub fn show_alert(
    title: impl Into<SharedString>,
    message: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
) {
    let title = title.into();
    let message = message.into();
    open_guarded(kind::ALERT, window, cx, move |dialog, _window, _cx| {
        dialog
            .title(title.clone())
            // 三件套(prompt/confirm/alert)统一宽度,见 `DIALOG_W`
            .w(px(DIALOG_W))
            .footer(confirm_footer(t("prompt", "ok"), None::<SharedString>))
            .child(body(&message, &[]))
            // 「知道了」按钮与回车都派发 `Confirm`,要它关窗就得显式说:
            // `open_guarded` 已把默认 on_ok 垫成「不关」(0.5.1 这条是靠
            // `has_footer` 分支关的)。关法与 prompt / confirm 同一条,见 [`close_after_ok`]
            .on_ok(|_, window, cx| close_after_ok(kind::ALERT, window, cx))
    });
}

const FILE_CONFLICT_PREVIEW_LIMIT: usize = 5;

fn file_conflict_preview(conflicts: &[String]) -> (Vec<String>, usize) {
    let preview = conflicts
        .iter()
        .take(FILE_CONFLICT_PREVIEW_LIMIT)
        .cloned()
        .collect::<Vec<_>>();
    let remaining = conflicts.len().saturating_sub(preview.len());
    (preview, remaining)
}

/// 上传/下载遇到同名目标时的三选一弹窗。点击遮罩或 Esc 等同取消。
pub fn show_file_conflict_choice(
    conflicts: Vec<String>,
    on_choice: impl Fn(mt_remote::FileConflictStrategy, &mut Window, &mut App) + 'static,
    on_cancel: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let (preview, remaining) = file_conflict_preview(&conflicts);
    let mut details = preview
        .into_iter()
        .map(|name| format!("• {name}"))
        .collect::<Vec<_>>();
    if remaining > 0 {
        details.push(tr!("fileTree", "conflict.remaining", count = remaining));
    }
    let message = t("fileTree", "conflict.message");
    let on_choice = Rc::new(on_choice);
    open_guarded_with_close(
        kind::FILE_CONFLICT,
        window,
        cx,
        move |dialog, _window, _cx| {
            let button = |id: &'static str,
                          label: SharedString,
                          strategy: mt_remote::FileConflictStrategy,
                          primary: bool| {
                let on_choice = on_choice.clone();
                let el = if primary {
                    ui::primary_button(id, label)
                } else {
                    ui::ghost_button(id, label)
                };
                el.debug_selector(move || id.to_string()).on_click(
                    move |_: &ClickEvent, window, cx| {
                        close_guarded(kind::FILE_CONFLICT, window, cx);
                        on_choice(strategy, window, cx);
                    },
                )
            };
            dialog
                .title(t("fileTree", "conflict.title"))
                .w(px(420.0))
                .overlay_closable(true)
                .child(
                    div()
                        .pb(px(16.0))
                        .flex()
                        .flex_col()
                        .gap(px(14.0))
                        .child(body(message, &details))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_end()
                                .gap(px(8.0))
                                .child(button(
                                    "file-conflict-skip",
                                    t("fileTree", "conflict.skip").into(),
                                    mt_remote::FileConflictStrategy::Skip,
                                    false,
                                ))
                                .child(button(
                                    "file-conflict-keep-both",
                                    t("fileTree", "conflict.keepBoth").into(),
                                    mt_remote::FileConflictStrategy::KeepBoth,
                                    false,
                                ))
                                .child(button(
                                    "file-conflict-overwrite",
                                    t("fileTree", "conflict.overwrite").into(),
                                    mt_remote::FileConflictStrategy::Overwrite,
                                    true,
                                )),
                        ),
                )
        },
        on_cancel,
    );
}

/// 正文 + 补充行。文案里的 `\n` 要真换行(确认框普遍用它排版),
/// 而 gpui 的文本不认转义符,得自己拆成多个 child。
///
/// 左右**不另加内边距**:Dialog 已给标题、正文、页脚同一份 16px,正文再套一层
/// 20px 就比标题右缩一截(看着像给图标留了位却没有图标)。
///
/// 「移除项目」这类自己拼弹窗、却只是「一句正文 + 几行灰字」的确认框也走这里
/// (见 `modal::open_confirm_remove_project`),左缘才与其它确认框对齐。
pub(crate) fn body(message: &str, detail: &[String]) -> gpui::AnyElement {
    let mut el = div().flex().flex_col().gap(px(4.0));
    for line in message.split('\n') {
        el = el.child(
            div()
                .text_size(ui::font_px(13.0))
                .text_color(ui::text_primary())
                // 空行也要占一行高,不然 `\n\n` 排版会塌掉
                .child(if line.is_empty() {
                    SharedString::from(" ")
                } else {
                    SharedString::from(line.to_string())
                }),
        );
    }
    if !detail.is_empty() {
        let mut list = div().mt(px(4.0)).flex().flex_col().gap(px(2.0));
        for line in detail {
            list = list.child(
                div()
                    .text_size(ui::font_px(11.0))
                    .text_color(ui::text_muted())
                    .child(line.clone()),
            );
        }
        el = el.child(list);
    }
    el.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_conflict_preview_lists_at_most_five_names() {
        let conflicts = (1..=7)
            .map(|index| format!("file-{index}.txt"))
            .collect::<Vec<_>>();
        let (preview, remaining) = file_conflict_preview(&conflicts);

        assert_eq!(preview.as_slice(), &conflicts[..5]);
        assert_eq!(remaining, 2);
    }

    /// 通用确认框与 Git 的确认类小弹窗同宽(360 时中文末尾一两个字单独成行)。
    #[test]
    fn 通用弹窗与_git_小弹窗同宽() {
        assert_eq!(DIALOG_W, crate::git::ui::DIALOG_W_SM);
    }

    /// 「确定」关框后,回调随后发起的焦点交接(新建文件后编辑器取焦点、「保存并关闭」后交给
    /// 相邻页)不会被迟到的焦点还原盖掉,见 [`close_after_ok`]。
    #[gpui::test]
    fn 确定关框后的焦点交接不被迟到的还原盖掉(cx: &mut gpui::TestAppContext) {
        use std::time::Duration;

        /// 只画弹窗层的宿主(弹窗层要由窗口根视图画,同 `main.rs`)。
        struct DialogHost;
        impl gpui::Render for DialogHost {
            fn render(
                &mut self,
                window: &mut Window,
                cx: &mut gpui::Context<Self>,
            ) -> impl IntoElement {
                div()
                    .size_full()
                    .children(crate::dialog_host::render_layer(window, cx))
            }
        }

        cx.update(gpui_component::init);
        let (_root, cx) = cx.add_window_view(|window, cx| {
            let host = cx.new(|_| DialogHost);
            gpui_component::Root::new(host, window, cx)
        });
        let before = cx.update(|_, cx| cx.focus_handle());
        let after = cx.update(|_, cx| cx.focus_handle());
        cx.update(|window, cx| {
            window.focus(&before, cx);
            let after = after.clone();
            Confirm::new("title", "message").open(
                move |window, cx| {
                    let after = after.clone();
                    window
                        .spawn(cx, async move |cx| {
                            cx.background_executor()
                                .timer(Duration::from_millis(50))
                                .await;
                            let _ = cx.update(|window, cx| window.focus(&after, cx));
                        })
                        .detach();
                },
                window,
                cx,
            );
        });
        cx.run_until_parked();
        assert!(is_open(kind::CONFIRM));

        cx.dispatch_action(gpui_component::dialog::Confirm { secondary: false });
        cx.executor().advance_clock(Duration::from_millis(400));
        cx.run_until_parked();

        assert!(!is_open(kind::CONFIRM));
        cx.update(|window, _| {
            assert!(after.is_focused(window), "焦点被还原回开弹窗前的元素");
        });
    }

    #[test]
    fn file_conflict_preview_keeps_short_lists_complete() {
        let conflicts = vec!["a.txt".to_string(), "b.txt".to_string()];
        let (preview, remaining) = file_conflict_preview(&conflicts);

        assert_eq!(preview, conflicts);
        assert_eq!(remaining, 0);
    }
}
