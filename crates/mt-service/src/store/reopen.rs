//! 「重新打开已关闭的终端」的纯逻辑：已关闭栈维护、落点回落与 AI 续接判定。

use mt_app_core::tree::{AiSessionRef, PaneState, ProjectPanel, SplitNode};

use super::pure::resolve_auto_resume_command;

/// 每个项目最多记多少个已关闭的终端。
pub const CLOSED_PANES_LIMIT: usize = 10;

/// 已关闭栈里的一项：再开一个「像它的」终端所需的全部信息。
#[derive(Clone, Debug, PartialEq)]
pub struct ClosedPane {
    /// 页签主段（关闭那一刻的显示名），只给菜单说明用。
    pub label: String,
    pub shell_name: String,
    /// 工作目录覆盖（`None` = 项目根），与 [`PaneState::cwd`] 同口径。
    pub cwd: Option<String>,
    pub custom_title: Option<String>,
    pub ai_session: Option<AiSessionRef>,
    /// 原所在分组（叶子 id）与组内下标。
    pub leaf_id: String,
    pub index: usize,
}

/// 把一批关掉的终端压进栈。`batch` 按 tab 顺序给出（单个关闭就是一项）。
///
/// **倒着压**，栈顶是这批里最左的那个；超过 [`CLOSED_PANES_LIMIT`] 时丢最早关的（栈底）。
pub fn push_closed(stack: &mut Vec<ClosedPane>, batch: Vec<ClosedPane>) {
    stack.extend(batch.into_iter().rev());
    let overflow = stack.len().saturating_sub(CLOSED_PANES_LIMIT);
    stack.drain(..overflow);
}

/// 重开落在哪。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReopenSlot {
    /// 插进这个叶子；`index = None` 追加到末尾（回落的分组用不上原下标）。
    Leaf {
        leaf_id: String,
        index: Option<usize>,
    },
    /// 项目一个终端都没有了：新建面板。
    NewPanel,
}

/// 重开的落点：原分组（任一面板里）还在 → 原分组原下标；否则当前活动分组末尾；
/// 一个面板都没有了 → 新建面板。
pub fn reopen_slot(
    panels: &[ProjectPanel],
    active_panel_id: Option<&str>,
    focused_pane_id: Option<&str>,
    entry: &ClosedPane,
) -> ReopenSlot {
    let origin_alive = panels.iter().any(|panel| {
        matches!(
            panel.layout.node(&entry.leaf_id),
            Some(SplitNode::Leaf { .. })
        )
    });
    if origin_alive {
        return ReopenSlot::Leaf {
            leaf_id: entry.leaf_id.clone(),
            index: Some(entry.index),
        };
    }
    let active = active_panel_id
        .and_then(|id| panels.iter().find(|p| p.id == id))
        .or_else(|| panels.first());
    let Some(layout) = active.map(|p| &p.layout) else {
        return ReopenSlot::NewPanel;
    };
    let leaf = focused_pane_id
        .and_then(|id| layout.leaf_of_pane(id))
        .map(|leaf| leaf.id().to_string())
        .or_else(|| layout.first_leaf_id());
    match leaf {
        Some(leaf_id) => ReopenSlot::Leaf {
            leaf_id,
            index: None,
        },
        None => ReopenSlot::NewPanel,
    }
}

/// 把 pane 插进叶子 `leaf` 的第 `index` 位（越界钳到末尾，`None` 追加）并激活。
/// `leaf` 不是叶子时什么都不做，返回 `false`。
pub fn insert_into_leaf(leaf: &mut SplitNode, pane: PaneState, index: Option<usize>) -> bool {
    let SplitNode::Leaf {
        panes,
        active_pane_id,
        ..
    } = leaf
    else {
        return false;
    };
    let at = index.map_or(panes.len(), |i| i.min(panes.len()));
    *active_pane_id = pane.id.clone();
    panes.insert(at, pane);
    true
}

/// 这一项重开时要不要续接 AI 会话。
pub fn reopen_resumes(entry: &ClosedPane, auto_resume: bool, remote: bool) -> bool {
    resolve_auto_resume_command(auto_resume, true, entry.ai_session.as_ref(), remote).is_some()
}

/// 重开出来的 pane（还没有 PTY，由 `hydrate_project` 起）。
pub fn reopened_pane(entry: &ClosedPane, resume: bool) -> PaneState {
    let mut pane = PaneState::new(entry.shell_name.clone());
    pane.cwd = entry.cwd.clone();
    pane.custom_title = entry.custom_title.clone();
    if resume {
        pane.ai_session = entry.ai_session.clone();
        pane.resume_pending = true;
    }
    pane
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_app_core::tree::{SplitDirection, gen_id};

    fn entry(label: &str, leaf_id: &str, index: usize) -> ClosedPane {
        ClosedPane {
            label: label.to_string(),
            shell_name: "pwsh".to_string(),
            cwd: None,
            custom_title: None,
            ai_session: None,
            leaf_id: leaf_id.to_string(),
            index,
        }
    }

    fn labels(stack: &[ClosedPane]) -> Vec<&str> {
        stack.iter().map(|e| e.label.as_str()).collect()
    }

    #[test]
    fn 批量关闭按原顺序出栈() {
        let mut stack = Vec::new();
        push_closed(&mut stack, vec![entry("solo", "leaf-1", 0)]);
        push_closed(
            &mut stack,
            vec![
                entry("a", "leaf-1", 0),
                entry("b", "leaf-1", 2),
                entry("c", "leaf-1", 3),
            ],
        );
        let mut popped = Vec::new();
        while let Some(e) = stack.pop() {
            popped.push(e.label);
        }
        assert_eq!(popped, vec!["a", "b", "c", "solo"]);
    }

    #[test]
    fn 已关闭栈超限丢最早的() {
        let mut stack = Vec::new();
        for i in 0..8 {
            push_closed(&mut stack, vec![entry(&format!("t{i}"), "leaf", 0)]);
        }
        let batch: Vec<ClosedPane> = (0..5).map(|i| entry(&format!("g{i}"), "leaf", i)).collect();
        push_closed(&mut stack, batch);
        assert_eq!(stack.len(), CLOSED_PANES_LIMIT);
        assert_eq!(labels(&stack)[..2], ["t3", "t4"]);
        assert_eq!(stack.last().unwrap().label, "g0", "栈顶是这批最左的那个");
    }

    #[test]
    fn 逐个重开插回原位() {
        let mut leaf = SplitNode::leaf(PaneState::new("x"));
        let mut stack = Vec::new();
        push_closed(
            &mut stack,
            vec![entry("a", "", 0), entry("b", "", 2), entry("c", "", 3)],
        );
        while let Some(e) = stack.pop() {
            assert!(insert_into_leaf(
                &mut leaf,
                PaneState::new(e.label),
                Some(e.index)
            ));
        }
        let names: Vec<String> = leaf.panes().iter().map(|p| p.shell_name.clone()).collect();
        assert_eq!(names, vec!["a", "x", "b", "c"]);
        let SplitNode::Leaf {
            panes,
            active_pane_id,
            ..
        } = &leaf
        else {
            unreachable!()
        };
        assert_eq!(active_pane_id, &panes[3].id);
        assert!(insert_into_leaf(
            &mut leaf,
            PaneState::new("tail"),
            Some(99)
        ));
        assert!(insert_into_leaf(&mut leaf, PaneState::new("end"), None));
        let names: Vec<String> = leaf.panes().iter().map(|p| p.shell_name.clone()).collect();
        assert_eq!(names.last().map(String::as_str), Some("end"));
        assert_eq!(names[names.len() - 2], "tail");
    }

    fn panel(layout: SplitNode) -> ProjectPanel {
        ProjectPanel::new(layout)
    }

    #[test]
    fn 重开落点的回落选择() {
        let left = SplitNode::leaf(PaneState::new("l"));
        let right = SplitNode::leaf(PaneState::new("r"));
        let (left_id, right_id) = (left.id().to_string(), right.id().to_string());
        let right_pane = right.panes()[0].id.clone();
        let split = SplitNode::Split {
            id: gen_id("split"),
            direction: SplitDirection::Horizontal,
            sizes: vec![50.0, 50.0],
            children: vec![left, right],
        };
        let other = SplitNode::leaf(PaneState::new("o"));
        let other_id = other.id().to_string();
        let panels = vec![panel(split), panel(other)];
        let active = panels[0].id.clone();

        assert_eq!(
            reopen_slot(&panels, Some(&active), None, &entry("x", &other_id, 3)),
            ReopenSlot::Leaf {
                leaf_id: other_id,
                index: Some(3)
            }
        );
        let gone = entry("x", "leaf-已关", 1);
        assert_eq!(
            reopen_slot(&panels, Some(&active), Some(&right_pane), &gone),
            ReopenSlot::Leaf {
                leaf_id: right_id,
                index: None
            }
        );
        assert_eq!(
            reopen_slot(&panels, Some(&active), Some("pane-别处"), &gone),
            ReopenSlot::Leaf {
                leaf_id: left_id,
                index: None
            }
        );
        assert_eq!(reopen_slot(&[], None, None, &gone), ReopenSlot::NewPanel);
    }

    #[test]
    fn 只有能续接时才带会话身份() {
        let mut e = entry("claude", "leaf", 0);
        e.cwd = Some("D:/proj/sub".into());
        e.custom_title = Some("修 bug".into());
        e.ai_session = Some(AiSessionRef {
            agent: Some("claude".into()),
            session_id: "0199a1b2-c3d4-7e8f-9012-3456789abcde".into(),
            cwd: None,
        });

        assert!(reopen_resumes(&e, true, false));
        assert!(!reopen_resumes(&e, false, false), "自动续接关着");
        assert!(!reopen_resumes(&e, true, true), "远程项目");
        let mut no_session = e.clone();
        no_session.ai_session = None;
        assert!(!reopen_resumes(&no_session, true, false));
        let mut bad_id = e.clone();
        bad_id.ai_session.as_mut().unwrap().session_id = "x; rm -rf /".into();
        assert!(!reopen_resumes(&bad_id, true, false), "id 过不了白名单");

        let resumed = reopened_pane(&e, true);
        assert_eq!(resumed.ai_session, e.ai_session);
        assert!(resumed.resume_pending);
        assert_eq!(resumed.cwd.as_deref(), Some("D:/proj/sub"));
        assert_eq!(resumed.custom_title.as_deref(), Some("修 bug"));
        assert_eq!(resumed.pty_id, None, "PTY 由 hydrate_project 起");

        let plain = reopened_pane(&e, false);
        assert_eq!(plain.ai_session, None);
        assert!(!plain.resume_pending);
        assert_eq!(plain.shell_name, "pwsh");
        assert_eq!(plain.cwd.as_deref(), Some("D:/proj/sub"));
    }
}
