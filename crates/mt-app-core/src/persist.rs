//! 布局树 ↔ 磁盘格式(`SavedProjectLayout`)。
//!
//! 对照 `src/store.ts` 的 `serializeLayout` 与 `src/utils/layoutRestore.ts`。
//! **磁盘格式一个字都不改** —— 这份形状先后经历过两个信封:最早是
//! `config.json` 里的 `savedLayout` 字段,现在是 `layout.db` 的
//! `project_layout.layout_json`(见 `mt-layout`)。换信封时本模块一行没动,
//! 存量数据也是逐字节搬过去的。
//!
//! `tabs` 的每个元素对应一个**项目级终端面板**([`ProjectPanel`]):GPUI 迁移期
//! 这一层曾被收成单元素数组(彼时读到多元素会把后续 tab 的 pane 平铺进第一棵树),
//! 现按磁盘格式的原语义复活 —— 一个 tab 一个面板,`activeTabIndex` 指活动面板。
//! 迁移期落盘的单元素数据在新读法下就是「只有一个面板」,天然兼容。

use mt_config::{
    AppConfig, SavedAiSession, SavedPane, SavedProjectLayout, SavedSplitNode, SavedTab,
};

use crate::agent_session::AgentSessionId;
use crate::tree::{AiSessionRef, PaneState, ProjectPanel, SplitDirection, SplitNode};

/// 运行时布局 → 磁盘格式:每个面板一个 `SavedTab`(自定义名随之落盘)。
pub fn serialize_layout(panels: &[ProjectPanel], active_index: usize) -> SavedProjectLayout {
    SavedProjectLayout {
        tabs: panels
            .iter()
            .map(|panel| SavedTab {
                custom_title: panel.custom_title.clone(),
                split_layout: serialize_node(&panel.layout),
            })
            .collect(),
        active_tab_index: active_index.min(panels.len().saturating_sub(1)),
    }
}

fn serialize_node(node: &SplitNode) -> SavedSplitNode {
    match node {
        SplitNode::Leaf {
            panes,
            active_pane_id,
            ..
        } => SavedSplitNode::Leaf {
            pane: None,
            active_pane_index: panes
                .iter()
                .position(|p| &p.id == active_pane_id)
                .filter(|ix| *ix > 0),
            panes: panes
                .iter()
                .map(|p| SavedPane {
                    shell_name: p.shell_name.clone(),
                    cwd: p.cwd.clone(),
                    ai_session: p.ai_session.as_ref().map(|s| SavedAiSession {
                        agent: s.agent.clone(),
                        cwd: s.cwd.clone(),
                        session_id: s.session_id.clone(),
                    }),
                    agent_session_id: p.agent_session_id.as_ref().map(|id| id.0.clone()),
                })
                .collect(),
        },
        // 节点 id 是运行时的(见 tree.rs 的模块注释),不落盘
        SplitNode::Split {
            direction,
            children,
            sizes,
            ..
        } => SavedSplitNode::Split {
            direction: direction.as_str().to_string(),
            children: children.iter().map(serialize_node).collect(),
            sizes: sizes.clone(),
        },
    }
}

/// 磁盘格式 → 运行时面板列表 + 活动面板 id。shell 名对不上(用户删了某个 shell)
/// 时按 `defaultShell` → 列表首项回落;一个都没有则这个 pane 丢弃,pane 全丢的
/// tab 整个不还原(`activeTabIndex` 随之按「幸存前的原始下标」重新对位)。
pub fn restore_layout(
    saved: &SavedProjectLayout,
    config: &AppConfig,
) -> (Vec<ProjectPanel>, Option<String>) {
    let mut panels = Vec::new();
    let mut active_id: Option<String> = None;
    for (i, tab) in saved.tabs.iter().enumerate() {
        let Some(layout) = restore_node(&tab.split_layout, config) else {
            continue;
        };
        let mut panel = ProjectPanel::new(layout);
        panel.custom_title = tab.custom_title.clone();
        if i == saved.active_tab_index {
            active_id = Some(panel.id.clone());
        }
        panels.push(panel);
    }
    // 指着的那个 tab 没能还原(或下标越界)→ 回落第一个幸存面板
    if active_id.is_none() {
        active_id = panels.first().map(|p| p.id.clone());
    }
    (panels, active_id)
}

fn restore_node(saved: &SavedSplitNode, config: &AppConfig) -> Option<SplitNode> {
    match saved {
        SavedSplitNode::Leaf {
            pane,
            panes,
            active_pane_index,
        } => {
            // 旧格式(单 pane)兼容:`panes` 为空时看 `pane`
            let saved_panes: Vec<&SavedPane> = if panes.is_empty() {
                pane.iter().collect()
            } else {
                panes.iter().collect()
            };
            let mut restored: Vec<PaneState> = Vec::new();
            // 激活的那个 pane 还原后的 id（前面有 pane 没能还原时下标会错位，按原 pane 对位）
            let mut active: Option<String> = None;
            for (saved_ix, sp) in saved_panes.into_iter().enumerate() {
                let was_active = *active_pane_index == Some(saved_ix);
                if let Some(raw_agent_id) = sp.agent_session_id.as_deref()
                    && !raw_agent_id.trim().is_empty()
                {
                    let mut p = PaneState::new_agent(
                        AgentSessionId(raw_agent_id.to_string()),
                        sp.ai_session.as_ref().and_then(|s| s.agent.as_deref()),
                        sp.shell_name.clone(),
                        sp.cwd.clone(),
                    );
                    p.ai_session = sp.ai_session.as_ref().map(|s| AiSessionRef {
                        agent: s.agent.clone(),
                        session_id: s.session_id.clone(),
                        cwd: s.cwd.clone(),
                    });
                    if was_active {
                        active = Some(p.id.clone());
                    }
                    restored.push(p);
                    continue;
                }
                let Some(shell_name) = resolve_shell_name(&sp.shell_name, config) else {
                    continue;
                };
                let mut p = PaneState::new(shell_name);
                p.cwd = sp.cwd.clone();
                p.ai_session = sp.ai_session.as_ref().map(|s| AiSessionRef {
                    agent: s.agent.clone(),
                    session_id: s.session_id.clone(),
                    cwd: s.cwd.clone(),
                });
                // 上次退出时的 AI 会话身份 → 待续接标记(运行时派生,磁盘上没有这个
                // 字段)。`hydrate_project` 起 PTY 后据此写 resume 命令;写完只清标记、
                // **保留身份**(codex resume 不重报 SessionStart,清了第二次重启就断代)。
                //
                // 置位不看 `aiAutoResume`:标记是「这个 pane 还没续过」,开关在写命令
                // 那一刻才判(`src/utils/layoutRestore.ts` 同一口径)。
                p.resume_pending = p.ai_session.is_some();
                if was_active {
                    active = Some(p.id.clone());
                }
                restored.push(p);
            }
            if restored.is_empty() {
                return None;
            }
            let active = active.unwrap_or_else(|| restored[0].id.clone());
            Some(SplitNode::Leaf {
                id: crate::tree::gen_id("leaf"),
                panes: restored,
                active_pane_id: active,
            })
        }
        SavedSplitNode::Split {
            direction,
            children,
            sizes,
        } => {
            let children: Vec<SplitNode> = children
                .iter()
                .filter_map(|c| restore_node(c, config))
                .collect();
            match children.len() {
                0 => None,
                1 => children.into_iter().next(),
                n => Some(SplitNode::Split {
                    id: crate::tree::gen_id("split"),
                    direction: SplitDirection::from_str(direction),
                    sizes: if sizes.len() == n {
                        sizes.clone()
                    } else {
                        vec![100.0 / n as f64; n]
                    },
                    children,
                }),
            }
        }
    }
}

/// shell 名解析:精确匹配 → `defaultShell` → 列表首项。都没有则 `None`。
fn resolve_shell_name(name: &str, config: &AppConfig) -> Option<String> {
    config
        .available_shells
        .iter()
        .find(|s| s.name == name)
        .or_else(|| {
            config
                .available_shells
                .iter()
                .find(|s| s.name == config.default_shell)
        })
        .or_else(|| config.available_shells.first())
        .map(|s| s.name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_config::ShellConfig;

    fn config() -> AppConfig {
        AppConfig {
            available_shells: vec![
                ShellConfig {
                    name: "PowerShell".into(),
                    command: "powershell.exe".into(),
                    args: None,
                },
                ShellConfig {
                    name: "cmd".into(),
                    command: "cmd.exe".into(),
                    args: None,
                },
            ],
            default_shell: "PowerShell".into(),
            ..AppConfig::default()
        }
    }

    fn leaf(shell: &str) -> SplitNode {
        SplitNode::leaf(PaneState::new(shell))
    }

    /// 单面板包一下(多数用例只关心一棵树)。
    fn one_panel(tree: SplitNode) -> Vec<ProjectPanel> {
        vec![ProjectPanel::new(tree)]
    }

    /// 还原并取第一个面板的树(单面板用例的捷径)。
    fn restore_first(saved: &SavedProjectLayout, config: &AppConfig) -> SplitNode {
        let (panels, _) = restore_layout(saved, config);
        panels.into_iter().next().expect("至少一个面板").layout
    }

    #[test]
    fn 单叶子往返() {
        let saved = serialize_layout(&one_panel(leaf("cmd")), 0);
        assert_eq!(saved.tabs.len(), 1);
        let back = restore_first(&saved, &config());
        assert_eq!(back.panes().len(), 1);
        assert_eq!(back.panes()[0].shell_name, "cmd");
    }

    #[test]
    fn 分屏树往返保留方向与尺寸() {
        let mut tree = leaf("cmd");
        let a = tree.panes()[0].id.clone();
        tree.insert_split(&a, SplitDirection::Vertical, leaf("PowerShell"));
        if let SplitNode::Split { sizes, .. } = &mut tree {
            *sizes = vec![30.0, 70.0];
        }

        let saved = serialize_layout(&one_panel(tree), 0);
        let back = restore_first(&saved, &config());
        let SplitNode::Split {
            direction, sizes, ..
        } = &back
        else {
            panic!("应还原成 split")
        };
        assert_eq!(*direction, SplitDirection::Vertical);
        assert_eq!(sizes, &vec![30.0, 70.0]);
        assert_eq!(back.panes().len(), 2);
    }

    /// 多面板往返:面板数、每个面板的树、自定义名、活动下标全数保留。
    #[test]
    fn 多面板往返保留自定义名与活动面板() {
        let mut second = ProjectPanel::new(leaf("PowerShell"));
        second.custom_title = Some("构建".into());
        let panels = vec![ProjectPanel::new(leaf("cmd")), second];

        let saved = serialize_layout(&panels, 1);
        assert_eq!(saved.tabs.len(), 2);
        assert_eq!(saved.active_tab_index, 1);
        assert_eq!(saved.tabs[1].custom_title.as_deref(), Some("构建"));

        let (back, active) = restore_layout(&saved, &config());
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].custom_title, None);
        assert_eq!(back[1].custom_title.as_deref(), Some("构建"));
        assert_eq!(
            active.as_deref(),
            Some(back[1].id.as_str()),
            "活动面板是第 1 个"
        );
    }

    /// 活动下标越界(手改/旧数据)→ 回落第一个面板,不 panic。
    #[test]
    fn 活动下标越界回落第一个面板() {
        let mut saved = serialize_layout(&one_panel(leaf("cmd")), 0);
        saved.active_tab_index = 9;
        let (back, active) = restore_layout(&saved, &config());
        assert_eq!(active.as_deref(), Some(back[0].id.as_str()));
    }

    #[test]
    fn 未知_shell_回落默认() {
        let saved = SavedProjectLayout {
            tabs: vec![SavedTab {
                custom_title: None,
                split_layout: SavedSplitNode::Leaf {
                    active_pane_index: None,
                    pane: None,
                    panes: vec![SavedPane {
                        shell_name: "nushell(已删)".into(),
                        cwd: None,
                        ai_session: None,
                        agent_session_id: None,
                    }],
                },
            }],
            active_tab_index: 0,
        };
        let back = restore_first(&saved, &config());
        assert_eq!(back.panes()[0].shell_name, "PowerShell");
    }

    /// 存量多 tab 数据按原语义恢复成多个面板,一个终端都不丢,
    /// `activeTabIndex` 指的那个成为活动面板。
    #[test]
    fn 多_tab_恢复为多个面板() {
        let mk = |name: &str| SavedTab {
            custom_title: None,
            split_layout: SavedSplitNode::Leaf {
                active_pane_index: None,
                pane: None,
                panes: vec![SavedPane {
                    shell_name: name.into(),
                    cwd: None,
                    ai_session: None,
                    agent_session_id: None,
                }],
            },
        };
        let saved = SavedProjectLayout {
            tabs: vec![mk("cmd"), mk("PowerShell"), mk("cmd")],
            active_tab_index: 1,
        };
        let (back, active) = restore_layout(&saved, &config());
        assert_eq!(back.len(), 3, "一个面板都不能丢");
        assert_eq!(back[1].layout.panes()[0].shell_name, "PowerShell");
        assert_eq!(active.as_deref(), Some(back[1].id.as_str()), "活动面板对位");
    }

    /// 旧格式的 `pane`(单数)字段仍读得进来。
    #[test]
    fn 旧格式单_pane_字段兼容() {
        let saved = SavedProjectLayout {
            tabs: vec![SavedTab {
                custom_title: None,
                split_layout: SavedSplitNode::Leaf {
                    active_pane_index: None,
                    pane: Some(SavedPane {
                        shell_name: "cmd".into(),
                        cwd: Some("D:/x".into()),
                        ai_session: None,
                        agent_session_id: None,
                    }),
                    panes: vec![],
                },
            }],
            active_tab_index: 0,
        };
        let back = restore_first(&saved, &config());
        assert_eq!(back.panes()[0].shell_name, "cmd");
        assert_eq!(back.panes()[0].cwd.as_deref(), Some("D:/x"));
    }

    /// AI 会话身份随布局落盘 —— 重启后据此续接。
    #[test]
    fn 会话身份随布局往返() {
        let mut tree = leaf("cmd");
        let id = tree.panes()[0].id.clone();
        tree.pane_mut(&id).unwrap().ai_session = Some(AiSessionRef {
            agent: Some("claude".into()),
            session_id: "sess-1".into(),
            cwd: Some("D:/proj".into()),
        });
        let saved = serialize_layout(&one_panel(tree), 0);
        let back = restore_first(&saved, &config());
        let s = back.panes()[0].ai_session.as_ref().unwrap();
        assert_eq!(s.session_id, "sess-1");
        assert_eq!(s.agent.as_deref(), Some("claude"));
        assert_eq!(s.cwd.as_deref(), Some("D:/proj"));
    }

    /// 恢复布局时按「落盘过 ai_session」置起待续接标记;没有身份的 pane 不置位。
    ///
    /// 置位**不看** `aiAutoResume` 开关 —— 标记的语义是「这个 pane 还没续过」,
    /// 开关在写 resume 命令那一刻才判(`src/utils/layoutRestore.ts` 同一口径)。
    #[test]
    fn 恢复布局按会话身份置起待续接标记() {
        let mut tree = leaf("cmd");
        let with_session = tree.panes()[0].id.clone();
        tree.pane_mut(&with_session).unwrap().ai_session = Some(AiSessionRef {
            agent: Some("claude".into()),
            session_id: "sess-1".into(),
            cwd: Some("D:/proj".into()),
        });
        tree.append_pane(None, PaneState::new("cmd")); // 没有会话身份的那个

        let saved = serialize_layout(&one_panel(tree), 0);
        // 关掉自动续接也照样置位
        let mut cfg = config();
        cfg.ai_auto_resume = Some(false);
        let back = restore_first(&saved, &cfg);

        let panes = back.panes();
        assert_eq!(panes.len(), 2);
        assert!(panes[0].resume_pending, "落盘过 ai_session 的 pane 要置位");
        assert!(!panes[1].resume_pending, "没有会话身份的不置位");

        // 开着开关时同样置位(置位与开关无关)
        let back = restore_first(&saved, &config());
        assert!(back.panes()[0].resume_pending);
    }

    /// 叶子里退出前激活的页签随布局往返（E2E：重启后激活的是第一个 GUI 会话页签，不是最后用的）。
    /// 第一个是激活的就不写这个键（旧数据形状不变）；前面有 pane 没能还原时按原 pane 对位。
    #[test]
    fn 叶子激活页签往返() {
        let agent = |n: &str| {
            PaneState::new_agent(
                crate::agent_session::AgentSessionId(n.into()),
                Some("claude"),
                n,
                None,
            )
        };
        let mut tree = leaf("cmd");
        tree.append_pane(None, agent("gui-a"));
        tree.append_pane(None, agent("gui-b"));
        let middle = tree.panes()[1].id.clone();
        assert!(tree.activate_pane(&middle));

        let saved = serialize_layout(&one_panel(tree.clone()), 0);
        let json = serde_json::to_string(&saved).unwrap();
        assert!(json.contains("\"activePaneIndex\":1"), "{json}");
        let back = restore_first(&saved, &config());
        let SplitNode::Leaf { active_pane_id, .. } = &back else {
            panic!("应还原成叶子");
        };
        assert_eq!(active_pane_id, &back.panes()[1].id);
        assert_eq!(
            back.panes()[1]
                .agent_session_id
                .as_ref()
                .map(|s| s.0.as_str()),
            Some("gui-a")
        );

        // 第一个激活：不写键
        let first = tree.panes()[0].id.clone();
        tree.activate_pane(&first);
        let json = serde_json::to_string(&serialize_layout(&one_panel(tree), 0)).unwrap();
        assert!(!json.contains("activePaneIndex"), "{json}");

        // 旧数据（没有这个键）照旧激活第一个；排在前面的终端 shell 已被删时按原 pane 对位
        let mut saved = saved;
        if let SavedSplitNode::Leaf { panes, .. } = &mut saved.tabs[0].split_layout {
            panes[0].shell_name = "已删的 shell".into();
        }
        let mut cfg = config();
        cfg.default_shell = "不存在".into();
        cfg.available_shells.clear();
        let back = restore_first(&saved, &cfg);
        let SplitNode::Leaf { active_pane_id, .. } = &back else {
            panic!("应还原成叶子");
        };
        assert_eq!(back.panes().len(), 2, "终端那格没能还原");
        assert_eq!(
            back.panes()
                .iter()
                .find(|p| &p.id == active_pane_id)
                .and_then(|p| p.agent_session_id.as_ref())
                .map(|s| s.0.as_str()),
            Some("gui-a")
        );
    }

    /// GUI Agent Session pane 与普通终端同叶/分屏混排持久化往返：
    /// 保留 `agent_session_id` 与稳定 `pane.id == tracker_id()`，绝不套用默认 shell 回落，
    /// 且不置位终端 PTY 的 `resume_pending`。
    #[test]
    fn gui_agent_pane_与终端混合布局往返且不触发续接() {
        let sid = crate::agent_session::AgentSessionId("sess-gui-42".into());
        let mut agent = PaneState::new_agent(
            sid.clone(),
            Some("claude"),
            "修复分屏布局",
            Some("D:/proj".into()),
        );
        agent.ai_session = Some(AiSessionRef {
            agent: Some("claude".into()),
            session_id: "cli-99".into(),
            cwd: Some("D:/proj".into()),
        });
        let mut tree = leaf("cmd");
        tree.append_pane(None, agent);

        let saved = serialize_layout(&one_panel(tree), 0);
        let back = restore_first(&saved, &config());
        let panes = back.panes();
        assert_eq!(panes.len(), 2);
        assert!(!panes[0].is_agent());
        assert_eq!(panes[0].shell_name, "cmd");

        let restored = panes[1];
        assert!(restored.is_agent());
        assert_eq!(restored.agent_session_id.as_ref(), Some(&sid));
        assert_eq!(restored.id, sid.tracker_id());
        assert_eq!(
            restored.shell_name, "修复分屏布局",
            "不应被回落为默认 PowerShell"
        );
        assert_eq!(restored.cwd.as_deref(), Some("D:/proj"));
        assert!(!restored.resume_pending, "GUI 会话不走终端 PTY 自动续接");
        assert!(restored.pty_id.is_none());
    }

    /// 待续接标记是运行时派生的,**磁盘格式一个字都不多** —— 序列化只写
    /// shellName/cwd/aiSession 三项。
    #[test]
    fn 待续接标记不进磁盘格式() {
        let mut tree = leaf("cmd");
        let id = tree.panes()[0].id.clone();
        tree.pane_mut(&id).unwrap().resume_pending = true;

        let saved = serialize_layout(&one_panel(tree), 0);
        let json = serde_json::to_string(&saved).unwrap();
        assert!(
            !json.contains("resume"),
            "磁盘格式里不许出现这个字段: {json}"
        );

        // 没有 ai_session 的 pane 转一圈回来标记必须是 false(不是被"记住"了)
        let back = restore_first(&saved, &config());
        assert!(!back.panes()[0].resume_pending);
    }

    #[test]
    fn 空布局序列化为空_tabs() {
        let saved = serialize_layout(&[], 0);
        assert!(saved.tabs.is_empty());
        let (panels, active) = restore_layout(&saved, &config());
        assert!(panels.is_empty());
        assert!(active.is_none());
    }
}
