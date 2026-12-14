//! worktree 项目里的「关联」页签:别的项目(属主)的终端 / GUI 会话,AI 此刻正在本 worktree
//! 里干活(见 `store::worktree_link`)。
//!
//! 画的是**同一个视图实体**(`terminals` / `agent_views` 两张表与项目无关),所以打字、滚动、
//! 发消息都和在属主那边一模一样。关联页签只是「借来看」的:不能拖、没有关闭钮,页签里带一枚
//! 「关联」徽标、副段是属主项目名 —— 拖动 / 关闭归属主布局管,在这里做会把属主的树改乱。
//!
//! 两种摆法:
//! - worktree 自己一个终端都没有:整块只有关联页签,走这里的 [`TerminalArea::render_linked_leaf`]
//!   (页签后面的「+」新建归本 worktree 项目,右侧 `↗` 跳回属主);
//! - worktree 有自己的布局:关联页签排在它第一个分组的最前面,那一组走普通渲染,只是遇到关联
//!   页签改用 [`linked_tab_chip`] 画(见 `tab_bar.rs`),点了它这一组就临时显示它。

use super::leaf::{LeafBody, leaf_body_layer};
use super::*;

/// 一个关联页签胶囊要的全部东西(显示数据先从 store 摘成 owned,点击回调要往闭包里搬)。
pub(super) struct LinkedChip<'a> {
    pub pane: &'a PaneState,
    /// 正显示它的 worktree 项目(点击时「摆到前面」记在这个项目上)
    pub project_id: &'a str,
    pub owner_id: String,
    pub owner_name: String,
    pub primary: String,
    pub dir: String,
    pub is_active: bool,
    /// 激活胶囊铺 elevated 底(多分屏时非焦点组的激活胶囊不铺,与普通页签同口径)
    pub elevated: bool,
    /// 焦点组的激活胶囊:内底边一条 accent 底线
    pub underline: bool,
    pub status: Option<AnyElement>,
}

impl<'a> LinkedChip<'a> {
    /// 从 store 摘显示数据(属主取自 [`linked_owners`] 那张表)。
    pub fn collect(
        store: &AppStore,
        pane: &'a PaneState,
        project_id: &'a str,
        owner_id: String,
    ) -> Self {
        let owner_name = store
            .project(&owner_id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| owner_id.clone());
        let (primary, _) = store.pane_title_parts(&owner_id, pane);
        let dir = store.pane_current_dir(pane).unwrap_or_default().to_string();
        Self {
            pane,
            project_id,
            owner_id,
            owner_name,
            primary,
            dir,
            is_active: false,
            elevated: false,
            underline: false,
            status: None,
        }
    }
}

/// 这一组里拼进来的关联页签:pane id → 属主项目 id。
///
/// - 只有关联页签的合成组(`is_linked_leaf_id`):全部都是;
/// - 普通分组:显示的页签比本项目树里这一组多出来的那几个(只有宿主组会有)。绝大多数组一个都
///   没有 —— 两边页签数一样就直接返回空表,不去算关联。
pub(super) fn linked_owners(
    store: &AppStore,
    project_id: &str,
    leaf_id: &str,
    panes: &[PaneState],
) -> HashMap<String, String> {
    let extra: Vec<&str> = if crate::store::is_linked_leaf_id(leaf_id) {
        panes.iter().map(|p| p.id.as_str()).collect()
    } else {
        let own = store
            .project_state(project_id)
            .and_then(|s| s.active_layout())
            .and_then(|l| l.node(leaf_id));
        let Some(SplitNode::Leaf { panes: own, .. }) = own else {
            return HashMap::new();
        };
        if own.len() == panes.len() {
            return HashMap::new();
        }
        panes
            .iter()
            .filter(|p| !own.iter().any(|o| o.id == p.id))
            .map(|p| p.id.as_str())
            .collect()
    };
    let owners: HashMap<String, String> = store
        .linked_panes(project_id)
        .into_iter()
        .map(|l| (l.pane.id, l.owner_project_id))
        .collect();
    // 属主取不到(上一帧算的关联、pane 刚关掉)记成空串:照样按关联页签画,不当本项目的页签
    extra
        .into_iter()
        .map(|id| (id.to_string(), owners.get(id).cloned().unwrap_or_default()))
        .collect()
}

/// 页签里那枚「关联」徽标。
fn linked_badge() -> gpui::Div {
    div()
        .flex_none()
        .px(px(4.0))
        .rounded(px(3.0))
        .bg(ui::with_alpha(ui::accent(), 0.14))
        .text_color(ui::accent())
        .text_size(ui::font_px(10.0))
        .child(t("terminalArea", "linkedGroupLabel"))
}

/// 关联页签胶囊:图标槽 +「关联」徽标 + 标题(副段是属主项目名)。单击把它摆到前面并把焦点
/// 交给它(按属主定位 —— 它不在本项目的树里)。
pub(super) fn linked_tab_chip(
    spec: LinkedChip<'_>,
    cx: &Context<TerminalArea>,
) -> gpui::Stateful<gpui::Div> {
    let LinkedChip {
        pane,
        project_id,
        owner_id,
        owner_name,
        primary,
        dir,
        is_active,
        elevated,
        underline,
        status,
    } = spec;
    let tip = tr!(
        "terminalArea",
        "linkedTabTip",
        project = owner_name.as_str(),
        path = dir.as_str()
    );
    let (pid, pane_id) = (project_id.to_string(), pane.id.clone());
    div()
        .id(SharedString::from(format!("linked-tab-{}", pane.id)))
        .relative()
        .h(px(TAB_CHIP_H))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.0))
        .px(px(8.0))
        .min_w(px(TAB_CHIP_MIN_W))
        .max_w(px(TAB_CHIP_MAX_W))
        .rounded(ui::radius_md())
        .cursor_pointer()
        .wave_rounded(ui::radius_md())
        .border_1()
        .when(is_active, |el| {
            el.text_color(ui::text_primary())
                .border_color(ui::border_default())
                .when(elevated, |el| el.bg(ui::bg_elevated()))
                .when(!elevated, |el| {
                    el.hover(|el| el.bg(ui::with_alpha(ui::text_muted(), 0.12)))
                })
        })
        .when(!is_active, |el| {
            el.text_color(ui::text_muted())
                .border_color(ui::with_alpha(ui::border_default(), 0.0))
                .hover(|el| el.bg(ui::with_alpha(ui::text_muted(), 0.12)))
        })
        .tip(tip)
        .child(tab_icon_slot(
            &pane.id,
            pane.light(),
            status,
            pane.ssh_connected.as_deref(),
            &pane.shell_name,
            pane.agent_session_id.is_some(),
            is_active,
            if elevated {
                ui::bg_elevated()
            } else {
                ui::bg_terminal()
            },
        ))
        .child(linked_badge())
        .child(tab_label(primary.into(), Some(owner_name.into()), is_active))
        // 与普通页签同理:别让这一下冒到 tab 栏的「双击空白处最大化」上
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.close_tab_preview(cx);
            this.store.update(cx, |store, cx| {
                store.set_linked_front(&pid, &pane_id, cx);
                store.focus_pane(&owner_id, &pane_id, window, cx);
            });
        }))
        .when(is_active && underline, |el| el.child(focus_underline()))
}

impl TerminalArea {
    /// `↗`:跳回属主项目、把这个页签在那边激活。
    pub(super) fn linked_jump_button(
        &self,
        key: &str,
        owner_id: &str,
        pane_id: &str,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let owner_name = self
            .store
            .read(cx)
            .project(owner_id)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let (jump_owner, jump_pane) = (owner_id.to_string(), pane_id.to_string());
        div()
            .id(SharedString::from(format!("linked-jump-{key}")))
            .w(px(TAB_CHIP_H))
            .h(px(TAB_CHIP_H))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(ui::radius_md())
            .cursor_pointer()
            .text_color(ui::text_muted())
            .hover(|el| {
                el.bg(ui::with_alpha(ui::text_muted(), 0.12))
                    .text_color(ui::accent())
            })
            .tip(tr!(
                "terminalArea",
                "showInOwner",
                project = owner_name.as_str()
            ))
            .child("↗")
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.store.update(cx, |store, cx| {
                    store.set_active_project(&jump_owner, cx);
                    store.activate_pane(&jump_owner, &jump_pane, window, cx);
                });
            }))
    }

    /// worktree 自己一个终端都没有时,整块只有关联页签的那一组。
    pub(super) fn render_linked_leaf(
        &mut self,
        node: &SplitNode,
        project_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let SplitNode::Leaf {
            id: leaf_id,
            panes,
            active_pane_id,
        } = node
        else {
            return div().into_any_element();
        };
        let Some(active) = panes
            .iter()
            .find(|p| &p.id == active_pane_id)
            .or_else(|| panes.first())
            .cloned()
        else {
            return div().into_any_element();
        };

        // GUI 会话视图懒建(冷恢复后属主还没显示过它时,视图实体还不存在)
        if let Some(sid) = active.agent_session_id.as_ref()
            && self.store.read(cx).agent_view(sid).is_none()
        {
            let sid = sid.clone();
            self.store.update(cx, |store, cx| {
                store.ensure_agent_view(&sid, window, cx);
            });
        }

        // 状态灯先画好(转圈灯要可变借 `cx`,下面 store 一直借着 `*cx`)
        let status_dots: Vec<Option<AnyElement>> = panes
            .iter()
            .map(|p| {
                let light = p.light();
                (light != StatusLight::Idle).then(|| {
                    self.spin_dots
                        .dot(format!("linked-tab:{}", p.id), light, px(11.0), cx)
                })
            })
            .collect();

        let store = self.store.read(cx);
        let owners = linked_owners(store, project_id, leaf_id, panes);
        let active_owner = owners.get(&active.id).cloned().unwrap_or_default();
        let project_name = store
            .project(project_id)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let body = if let Some(sid) = active.agent_session_id.as_ref() {
            store.agent_view(sid).cloned().map(LeafBody::Agent)
        } else {
            active
                .pty_id
                .and_then(|id| store.terminal(id))
                .cloned()
                .map(LeafBody::Terminal)
        };

        // 不撑满:「+」要紧跟在最后一个页签后面(与普通分组同一个位置),页签多了再横向滚动
        let mut strip = div()
            .id(SharedString::from(format!("linked-strip-{leaf_id}")))
            .flex()
            .items_center()
            .gap(px(4.0))
            .h_full()
            .min_w(px(0.0))
            .overflow_x_scroll();
        for (pane, status) in panes.iter().zip(status_dots) {
            let owner = owners.get(&pane.id).cloned().unwrap_or_default();
            let mut spec = LinkedChip::collect(store, pane, project_id, owner);
            let is_active = pane.id == active.id;
            spec.is_active = is_active;
            spec.elevated = is_active;
            spec.status = status;
            strip = strip.child(linked_tab_chip(spec, cx));
        }

        // 「+」:在**本 worktree 项目自己**的布局里新建终端 / AI 会话(与普通分组的「+」同一套
        // 胶囊菜单)。没有它屏上就无处新建;建好后本项目有了自己的分组,关联页签并进那一组的最前面、
        // 新建的跟在后面。不给锚点:这组的 pane 都归别的项目,按本项目的活动 pane 回落
        let pid_new = project_id.to_string();
        let new_btn = div()
            .id(SharedString::from(format!("linked-new-{leaf_id}")))
            .w(px(TAB_CHIP_H))
            .h(px(TAB_CHIP_H))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(ui::radius_md())
            .cursor_pointer()
            .text_color(ui::text_muted())
            .hover(|el| {
                el.bg(ui::with_alpha(ui::text_muted(), 0.12))
                    .text_color(ui::accent())
            })
            .wave_rounded(ui::radius_md())
            .tip(tr!(
                "terminalArea",
                "linkedNewTip",
                project = project_name.as_str()
            ))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                cx.stop_propagation();
                open_new_item_menu(&this.store, &pid_new, None, event, window, cx);
            }))
            .child("+");

        let jump_btn = self
            .linked_jump_button(leaf_id, &active_owner, &active.id, cx)
            .ml_auto();

        let bar = div()
            .id(SharedString::from(format!("linked-bar-{leaf_id}")))
            .flex()
            .items_center()
            .flex_none()
            .gap(px(4.0))
            .px(px(6.0))
            .h(px(TAB_BAR_H))
            .border_b_1()
            .border_color(ui::border_subtle())
            .text_size(ui::font_px(12.0))
            .child(strip)
            .child(new_btn)
            .child(jump_btn);

        let focus_owner = active_owner;
        let focus_pane = active.id.clone();
        let is_agent = active.agent_session_id.is_some();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(bar)
            .child(
                div()
                    .id(SharedString::from(format!("linked-body-{leaf_id}")))
                    .flex_1()
                    .relative()
                    .overflow_hidden()
                    // 终端主体:点一下记逻辑焦点(键盘焦点终端视图自己会抢)。GUI 会话视图
                    // 自己管焦点,与普通分组同口径不挂
                    .when(!is_agent, |el| {
                        el.on_click(cx.listener(move |this, _event, window, cx| {
                            this.store.update(cx, |store, cx| {
                                store.focus_pane(&focus_owner, &focus_pane, window, cx)
                            });
                        }))
                    })
                    .child(leaf_body_layer(body, None, None)),
            )
            .into_any_element()
    }
}
