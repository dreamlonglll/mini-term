//! worktree 项目里的「关联」页签:别的项目(属主)的终端 / GUI 会话,AI 此刻正在本 worktree
//! 里干活(见 `store::worktree_link`)。属主那边的会话派到本 worktree 里干活的子代理也走这套
//! (见 `store::subagents`):徽标是「子代理」、副段是它的角色,正文是它自己的只读记录。
//!
//! 画的是**同一个视图实体**(`terminals` / `agent_views` 两张表与项目无关),所以打字、滚动、
//! 发消息都和在属主那边一模一样。关联页签只是「借来看」的:不能拖、没有关闭钮,页签里带一枚
//! 「关联」徽标、副段是属主项目名 —— 拖动 / 关闭归属主布局管,在这里做会把属主的树改乱。
//!
//! 两种摆法都走普通分组的渲染(`leaf.rs` / `tab_bar.rs`),而且是**同一个叶子**(store 保证
//! 两种摆法之间来回时叶子 id 不变),新建第一个终端 / 关掉最后一个时页签进出、切页签推移的
//! 动画与普通分组一模一样:
//! - worktree 自己一个终端都没有:整块只有关联页签,后面的「+」新建归本 worktree 项目;
//! - worktree 有自己的布局:关联页签排在它第一个分组的最前面,自己的页签跟在后面。
//!
//! 普通渲染里靠 [`linked_owners`] 认出关联页签,改用 [`linked_tab_chip`] 画;点了它这一组就临时
//! 显示它,右侧控件簇换成跳回属主的 `↗`([`TerminalArea::linked_jump_button`])。

use super::*;

/// 一个关联页签胶囊要的全部东西(显示数据先从 store 摘成 owned,点击回调要往闭包里搬)。
pub(super) struct LinkedChip<'a> {
    pub pane: &'a PaneState,
    /// 正显示它的 worktree 项目(点击时「摆到前面」记在这个项目上)
    pub project_id: &'a str,
    pub owner_id: String,
    pub badge: &'static str,
    pub primary: String,
    /// 副段:关联页签是属主项目名,子代理是它的角色。
    pub secondary: Option<String>,
    pub tip: String,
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
        let subagent = pane
            .agent_session_id
            .as_ref()
            .and_then(|sid| store.subagent_info(sid));
        let (badge, secondary, tip) = match subagent {
            // 名字常常比页签长,提示里给全
            Some(info) => (
                t("terminalArea", "subagentTabLabel"),
                info.agent_type.clone().filter(|role| *role != primary),
                tr!(
                    "terminalArea",
                    "subagentTabTip",
                    name = primary.as_str(),
                    project = owner_name.as_str(),
                    path = info.cwd.as_str()
                ),
            ),
            None => (
                t("terminalArea", "linkedGroupLabel"),
                Some(owner_name.clone()),
                tr!(
                    "terminalArea",
                    "linkedTabTip",
                    project = owner_name.as_str(),
                    path = store.pane_current_dir(pane).unwrap_or_default()
                ),
            ),
        };
        Self {
            pane,
            project_id,
            owner_id,
            badge,
            primary,
            secondary,
            tip,
            is_active: false,
            elevated: false,
            underline: false,
            status: None,
        }
    }
}

/// 关联页签归谁:属主项目,以及属主布局里对应的那个 pane(`↗` 跳过去)。关联页签就是它自己,
/// 子代理页签是派出它的那个终端。
#[derive(Clone, Debug, Default)]
pub(super) struct LinkedOwner {
    pub project_id: String,
    pub pane_id: String,
}

/// 这一组里拼进来的关联页签:pane id → 属主。
///
/// - 这一组在本项目活动布局里:显示的页签比树里这一组多出来的那几个(只有宿主组会有)。绝大多数
///   组一个都没有 —— 两边页签数一样就直接返回空表,不去算关联;
/// - 不在(本项目还没有布局、屏上只有关联页签的那一组,或切面板时出场的旧面板):不在本项目
///   任何面板里的那几个。出场的旧面板里的 pane 都在本项目里,一个也不算。
pub(super) fn linked_owners(
    store: &AppStore,
    project_id: &str,
    leaf_id: &str,
    panes: &[PaneState],
) -> HashMap<String, LinkedOwner> {
    let state = store.project_state(project_id);
    let extra: Vec<&str> = match state
        .and_then(|s| s.active_layout())
        .and_then(|l| l.node(leaf_id))
    {
        Some(SplitNode::Leaf { panes: own, .. }) => {
            if own.len() == panes.len() {
                return HashMap::new();
            }
            panes
                .iter()
                .filter(|p| !own.iter().any(|o| o.id == p.id))
                .map(|p| p.id.as_str())
                .collect()
        }
        Some(SplitNode::Split { .. }) => return HashMap::new(),
        None => panes
            .iter()
            .filter(|p| state.is_none_or(|s| s.pane(&p.id).is_none()))
            .map(|p| p.id.as_str())
            .collect(),
    };
    if extra.is_empty() {
        return HashMap::new();
    }
    let owners: HashMap<String, LinkedOwner> = store
        .linked_panes(project_id)
        .into_iter()
        .map(|l| {
            let owner = LinkedOwner {
                project_id: l.owner_project_id,
                pane_id: l.owner_pane_id,
            };
            (l.pane.id, owner)
        })
        .collect();
    // 属主取不到(上一帧算的关联、pane 刚关掉)记成空串:照样按关联页签画,不当本项目的页签
    extra
        .into_iter()
        .map(|id| (id.to_string(), owners.get(id).cloned().unwrap_or_default()))
        .collect()
}

/// 页签里那枚「关联」/「子代理」徽标。
fn linked_badge(label: &'static str) -> gpui::Div {
    div()
        .flex_none()
        .px(px(4.0))
        .rounded(px(3.0))
        .bg(ui::with_alpha(ui::accent(), 0.14))
        .text_color(ui::accent())
        .text_size(ui::font_px(10.0))
        .child(label)
}

/// 关联页签胶囊:图标槽 + 徽标 + 标题(副段见 [`LinkedChip::secondary`])。单击把它摆到前面并把焦点
/// 交给它(按属主定位 —— 它不在本项目的树里)。
pub(super) fn linked_tab_chip(
    spec: LinkedChip<'_>,
    cx: &Context<TerminalArea>,
) -> gpui::Stateful<gpui::Div> {
    let LinkedChip {
        pane,
        project_id,
        owner_id,
        badge,
        primary,
        secondary,
        tip,
        is_active,
        elevated,
        underline,
        status,
    } = spec;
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
        .child(linked_badge(badge))
        .child(tab_label(
            primary.into(),
            secondary.map(Into::into),
            is_active,
        ))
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
    /// `↗`:跳回属主项目、把这个页签在那边激活(子代理页签跳到派出它的那个终端)。
    pub(super) fn linked_jump_button(
        &self,
        key: &str,
        owner: &LinkedOwner,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let owner_name = self
            .store
            .read(cx)
            .project(&owner.project_id)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let (jump_owner, jump_pane) = (owner.project_id.clone(), owner.pane_id.clone());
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
}
