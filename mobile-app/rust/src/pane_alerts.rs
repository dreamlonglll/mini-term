//! 原生移动端系统通知的判据：从桌面端结构快照 / 增量里认出两种边沿。
//!
//! - **任务完成**：`MobilePane.done_seq` 比上次看到的大。计数由桌面端 `DoneTracker` 按与本地 /
//!   远程完成通知同一判据累加（打断、停摆、空闲重绘都不算），手机侧不自己从状态猜 ——
//!   `ai-working → ai-idle` 分不清完成与打断，猜就误报。
//! - **等你处理**：`MobilePane.needs_attention` 由灭转亮（桌面端黄灯的上升沿）。
//!
//! 口径：
//! - 每台桌面一份记账，换桌面 / 被吊销时 [`PaneAlertTracker::reset`]；同一台桌面断线重连**不**重置，
//!   重连后的全量快照与断线前的记账比较，断线期间发生的完成照样补报（标 `catch_up`，由界面层决定
//!   前台时要不要弹）。
//! - 首个全量快照只建基线、不报 —— App 刚启动 / 刚切到这台桌面时，已经亮着的灯不是「新消息」。
//!   基线之前到的增量（快照请求在途时桌面端恰好推了增量）只是半份列表，一律不记账，否则快照里
//!   其余 pane 会被当成「新出现」误报。
//! - 记账按 pane 留存、不随 pane 离开列表而删（AI 会话结束后 pane 会从快照消失，重开时同一个
//!   pane id 回来，计数接着比）；离开列表时把黄灯记成灭，回来时亮灯才能再报。
//! - 计数变小（桌面端重启归零）只更新记账、不报。

use std::collections::{HashMap, HashSet};

use mt_relay_protocol::MobileProject;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneAlertKind {
    /// AI 任务完成
    Completion,
    /// AI 停下来等你处理（提问待答 / 等待授权）
    Attention,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedAlert {
    pub kind: PaneAlertKind,
    pub project_name: String,
    pub pane_id: String,
    pub pane_title: String,
    /// 由重连后的全量快照补报（断线期间发生），而不是实时增量
    pub catch_up: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct Mark {
    done_seq: u64,
    attention: bool,
}

#[derive(Debug, Default)]
pub struct PaneAlertTracker {
    primed: bool,
    marks: HashMap<String, Mark>,
}

impl PaneAlertTracker {
    /// 换桌面 / 凭证被吊销：清空记账，下一份全量快照重新建基线。
    pub fn reset(&mut self) {
        self.primed = false;
        self.marks.clear();
    }

    /// 吃进合并后的**完整**项目列表（快照直接是它，增量是合并之后的 `projects`），
    /// 返回这一次新出现的告警。`from_snapshot` = 这次变化来自全量快照。
    pub fn observe(
        &mut self,
        projects: &[MobileProject],
        from_snapshot: bool,
    ) -> Vec<DetectedAlert> {
        if !self.primed {
            if from_snapshot {
                self.primed = true;
                self.record_all(projects);
            }
            return Vec::new();
        }

        let mut alerts = Vec::new();
        let mut present: HashSet<&str> = HashSet::new();
        for project in projects {
            for pane in &project.panes {
                present.insert(pane.pane_id.as_str());
                let prev = self.marks.get(&pane.pane_id).copied().unwrap_or_default();
                let completed = pane.done_seq > prev.done_seq;
                // 完成之后紧跟着又提问（落在桌面端同步去抖的同一窗口里）：以最新的「等你处理」为准
                let attention = pane.needs_attention && (!prev.attention || completed);
                // PTY 已经死掉的 pane（error）不再报：那是「出错了」而不是「做完了 / 等你」
                let kind = if pane.status == "error" {
                    None
                } else if attention {
                    Some(PaneAlertKind::Attention)
                } else if completed {
                    Some(PaneAlertKind::Completion)
                } else {
                    None
                };
                if let Some(kind) = kind {
                    alerts.push(DetectedAlert {
                        kind,
                        project_name: project.name.clone(),
                        pane_id: pane.pane_id.clone(),
                        pane_title: pane.title.clone(),
                        catch_up: from_snapshot,
                    });
                }
                self.marks.insert(
                    pane.pane_id.clone(),
                    Mark {
                        done_seq: pane.done_seq,
                        attention: pane.needs_attention,
                    },
                );
            }
        }
        for (pane_id, mark) in self.marks.iter_mut() {
            if !present.contains(pane_id.as_str()) {
                mark.attention = false;
            }
        }
        alerts
    }

    fn record_all(&mut self, projects: &[MobileProject]) {
        for project in projects {
            for pane in &project.panes {
                self.marks.insert(
                    pane.pane_id.clone(),
                    Mark {
                        done_seq: pane.done_seq,
                        attention: pane.needs_attention,
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_relay_protocol::MobilePane;

    fn pane(id: &str, status: &str, attention: bool, done_seq: u64) -> MobilePane {
        MobilePane {
            pane_id: id.into(),
            title: format!("t-{id}"),
            status: status.into(),
            needs_attention: attention,
            done_seq,
            session_kind: None,
            driver: None,
        }
    }

    fn projects(panes: Vec<MobilePane>) -> Vec<MobileProject> {
        vec![MobileProject {
            project_id: "p1".into(),
            name: "api".into(),
            panes,
            can_start_session: true,
            group_path: vec![],
        }]
    }

    fn kinds(alerts: &[DetectedAlert]) -> Vec<(String, PaneAlertKind, bool)> {
        alerts
            .iter()
            .map(|a| (a.pane_id.clone(), a.kind, a.catch_up))
            .collect()
    }

    #[test]
    fn 首个快照只建基线_之前的增量不记账() {
        let mut t = PaneAlertTracker::default();
        // 快照之前到的半份增量：不报、不记
        assert!(t
            .observe(&projects(vec![pane("a", "ai-idle", true, 5)]), false)
            .is_empty());
        // 首个快照：已经亮着的灯、已有的完成计数都只是基线
        let base = projects(vec![
            pane("a", "ai-idle", true, 5),
            pane("b", "ai-idle", false, 2),
        ]);
        assert!(t.observe(&base, true).is_empty());
        // 原样再来一份增量：没有变化
        assert!(t.observe(&base, false).is_empty());
    }

    #[test]
    fn 完成计数变大报完成_黄灯上升沿报待处理() {
        let mut t = PaneAlertTracker::default();
        t.observe(&projects(vec![pane("a", "ai-working", false, 1)]), true);

        let got = t.observe(&projects(vec![pane("a", "ai-idle", false, 2)]), false);
        assert_eq!(
            kinds(&got),
            vec![("a".into(), PaneAlertKind::Completion, false)]
        );
        assert_eq!(got[0].project_name, "api");
        assert_eq!(got[0].pane_title, "t-a");

        // 黄灯亮起
        let got = t.observe(&projects(vec![pane("a", "ai-working", true, 2)]), false);
        assert_eq!(
            kinds(&got),
            vec![("a".into(), PaneAlertKind::Attention, false)]
        );
        // 黄灯一直亮着不重复报
        assert!(t
            .observe(&projects(vec![pane("a", "ai-working", true, 2)]), false)
            .is_empty());
        // 灭了再亮，再报一次
        t.observe(&projects(vec![pane("a", "ai-working", false, 2)]), false);
        let got = t.observe(&projects(vec![pane("a", "ai-working", true, 2)]), false);
        assert_eq!(
            kinds(&got),
            vec![("a".into(), PaneAlertKind::Attention, false)]
        );
    }

    #[test]
    fn 状态从忙到闲但计数没变不报() {
        // 打断 / 停摆 / 空闲重绘：桌面端不 +1，手机侧不得自己从状态猜完成
        let mut t = PaneAlertTracker::default();
        t.observe(&projects(vec![pane("a", "ai-working", false, 3)]), true);
        assert!(t
            .observe(&projects(vec![pane("a", "ai-idle", false, 3)]), false)
            .is_empty());
    }

    #[test]
    fn 同一窗口里完成后又提问只报待处理() {
        let mut t = PaneAlertTracker::default();
        t.observe(&projects(vec![pane("a", "ai-working", true, 1)]), true);
        // 上一回合的黄灯还亮着（记账为亮），这一回合完成后马上又提问：计数变大 + 黄灯亮
        let got = t.observe(&projects(vec![pane("a", "ai-idle", true, 2)]), false);
        assert_eq!(
            kinds(&got),
            vec![("a".into(), PaneAlertKind::Attention, false)]
        );
    }

    #[test]
    fn 重连快照补报断线期间的完成并标记补报() {
        let mut t = PaneAlertTracker::default();
        t.observe(
            &projects(vec![
                pane("a", "ai-working", false, 1),
                pane("b", "ai-working", false, 0),
            ]),
            true,
        );
        let got = t.observe(
            &projects(vec![
                pane("a", "ai-idle", false, 2),
                pane("b", "ai-working", true, 0),
            ]),
            true,
        );
        assert_eq!(
            kinds(&got),
            vec![
                ("a".into(), PaneAlertKind::Completion, true),
                ("b".into(), PaneAlertKind::Attention, true),
            ]
        );
    }

    #[test]
    fn 基线之后新出现的_pane_按零起比() {
        let mut t = PaneAlertTracker::default();
        t.observe(&projects(vec![]), true);
        // 刚发起的新会话：计数 0、黄灯灭 → 不报
        assert!(t
            .observe(&projects(vec![pane("n", "ai-working", false, 0)]), false)
            .is_empty());
        // 断线期间新开并已完成过一次的会话：报完成
        let got = t.observe(
            &projects(vec![
                pane("n", "ai-working", false, 0),
                pane("m", "ai-idle", false, 1),
            ]),
            true,
        );
        assert_eq!(
            kinds(&got),
            vec![("m".into(), PaneAlertKind::Completion, true)]
        );
    }

    #[test]
    fn pane_离开列表后回来_计数接着比_黄灯可再报() {
        let mut t = PaneAlertTracker::default();
        t.observe(&projects(vec![pane("a", "ai-idle", true, 3)]), true);
        // AI 会话结束：pane 从快照消失
        assert!(t.observe(&projects(vec![]), false).is_empty());
        // 同一个 pane 重开 AI：计数没变不报完成；黄灯亮起要报
        let got = t.observe(&projects(vec![pane("a", "ai-working", true, 3)]), false);
        assert_eq!(
            kinds(&got),
            vec![("a".into(), PaneAlertKind::Attention, false)]
        );
    }

    #[test]
    fn 计数变小只更新记账_出错的_pane_不报() {
        let mut t = PaneAlertTracker::default();
        t.observe(&projects(vec![pane("a", "ai-idle", false, 5)]), true);
        // 桌面端重启：计数归零
        assert!(t
            .observe(&projects(vec![pane("a", "ai-working", false, 0)]), true)
            .is_empty());
        // 之后的第一次完成照常报
        let got = t.observe(&projects(vec![pane("a", "ai-idle", false, 1)]), false);
        assert_eq!(
            kinds(&got),
            vec![("a".into(), PaneAlertKind::Completion, false)]
        );
        // PTY 死掉的 pane 不报
        assert!(t
            .observe(&projects(vec![pane("a", "error", true, 2)]), false)
            .is_empty());
    }

    #[test]
    fn reset_后重新建基线() {
        let mut t = PaneAlertTracker::default();
        t.observe(&projects(vec![pane("a", "ai-idle", false, 1)]), true);
        t.reset();
        // 换到另一台桌面：首个快照仍只建基线
        assert!(t
            .observe(&projects(vec![pane("a", "ai-idle", true, 9)]), true)
            .is_empty());
    }
}
