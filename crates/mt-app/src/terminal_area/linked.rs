//! worktree 项目里的「关联」页签组:别的项目(属主)的终端 / GUI 会话,AI 此刻正在本
//! worktree 里干活(见 `store::worktree_link`)。
//!
//! 画的是**同一个视图实体**(`terminals` / `agent_views` 两张表与项目无关),所以打字、滚动、
//! 发消息都和在属主那边一模一样。这一组只是「借来看」的:不能拖、不能分屏、不能最大化、
//! 没有关闭钮 —— 那些都归属主布局管,在这里做会把属主的树改乱。页签上标着属主项目,右侧
//! 一颗钮跳回属主。页签后面照样有「+」,但新建的终端 / 会话归**本 worktree 项目**,落在它
//! 自己的分组里(worktree 自己没开终端时屏上只有这一组,不给「+」就无处新建)。

use super::leaf::{LeafBody, leaf_body_layer};
use super::*;

impl TerminalArea {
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
        // 属主取自关联表本身(这组页签就是它拼出来的),不逐 pane 回扫全部项目的布局
        let owners: std::collections::HashMap<String, String> = store
            .linked_panes(project_id)
            .into_iter()
            .map(|l| (l.pane.id, l.owner_project_id))
            .collect();
        let owner_of = |pane_id: &str| owners.get(pane_id).cloned();
        let active_owner = owner_of(&active.id).unwrap_or_default();
        let active_owner_name = store
            .project(&active_owner)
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

        // 本 worktree 项目的名字(「+」的提示用)
        let project_name = store
            .project(project_id)
            .map(|p| p.name.clone())
            .unwrap_or_default();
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
            let is_active = pane.id == active.id;
            let owner = owner_of(&pane.id).unwrap_or_default();
            let owner_name = store
                .project(&owner)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| owner.clone());
            let (primary, _) = store.pane_title_parts(&owner, pane);
            let dir = store.pane_current_dir(pane).unwrap_or_default().to_string();
            let tip = tr!(
                "terminalArea",
                "linkedTabTip",
                project = owner_name.as_str(),
                path = dir.as_str()
            );
            let (pid, pane_id, owner_click) =
                (project_id.to_string(), pane.id.clone(), owner.clone());
            let chip = div()
                .id(SharedString::from(format!("linked-tab-{}", pane.id)))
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
                .border_1()
                .when(is_active, |el| {
                    el.text_color(ui::text_primary())
                        .border_color(ui::border_default())
                        .bg(ui::bg_elevated())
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
                    ui::bg_elevated(),
                ))
                .child(tab_label(
                    primary.into(),
                    Some(owner_name.into()),
                    is_active,
                ))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.store.update(cx, |store, cx| {
                        store.set_linked_active(&pid, &pane_id, cx);
                        store.focus_pane(&owner_click, &pane_id, window, cx);
                    });
                }));
            strip = strip.child(chip);
        }

        // 「+」:在**本 worktree 项目自己**的布局里新建终端 / AI 会话(与普通分组的「+」
        // 同一套胶囊菜单)。worktree 自己一个终端都没有时屏上只剩这一组,没有它就无处新建;
        // 新建的那个不进这一组(这一组只放别的项目借来的 pane),落在左侧本项目的分组里。
        // 不给锚点:这组的 pane 都归别的项目,按本项目的活动 pane 回落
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

        // 跳回属主项目、把这个页签在那边激活
        let (jump_owner, jump_pane) = (active_owner.clone(), active.id.clone());
        let jump_btn = div()
            .id(SharedString::from(format!("linked-jump-{leaf_id}")))
            .ml_auto()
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
                project = active_owner_name.as_str()
            ))
            .child("↗")
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.store.update(cx, |store, cx| {
                    store.set_active_project(&jump_owner, cx);
                    store.activate_pane(&jump_owner, &jump_pane, window, cx);
                });
            }));

        let bar = div()
            .id(SharedString::from(format!("linked-bar-{leaf_id}")))
            .flex()
            .items_center()
            .flex_none()
            .gap(px(6.0))
            .px(px(6.0))
            .h(px(TAB_BAR_H))
            .border_b_1()
            .border_color(ui::border_subtle())
            .text_size(ui::font_px(12.0))
            .child(
                div()
                    .id(SharedString::from(format!("linked-label-{leaf_id}")))
                    .flex_none()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(ui::radius_md())
                    .bg(ui::with_alpha(ui::accent(), 0.12))
                    .text_color(ui::accent())
                    .text_size(ui::font_px(11.0))
                    .tip(t("terminalArea", "linkedGroupTip"))
                    .child(t("terminalArea", "linkedGroupLabel")),
            )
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
