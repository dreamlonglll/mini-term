//! 子代理页签的纯逻辑：会话标识的编解码、名字、合成的 pane。
//!
//! 主会话派出去的子代理各在自己的 worktree 里干活时，对应的 worktree 项目里合成一个页签，画的是
//! 它自己的记录（只读）。页签从不进任何项目的布局树、不落盘，与「关联」页签同一套显示口径
//! （`mt-app::store::worktree_link`），区别只在正文不是借来的视图。

use mt_ai::{SubagentInfo, SubagentPhase};

use crate::agent_session::{AgentDriverKind, AgentSessionId};
use crate::tree::{PaneState, PaneStatus};

/// 子代理页签的会话标识前缀。真会话的标识是 uuid，撞不上。
const ID_PREFIX: &str = "subagent:";

/// 子代理页签的会话标识：`subagent:{派出它的终端的 PTY 编号}:{子代理 id}`。
///
/// 与 GUI 会话同一个类型：终端区看到 `PaneState::agent_session_id` 就画会话视图，合成的页签走
/// 同一条渲染路。
pub fn subagent_session_id(pty_id: u32, agent_id: &str) -> AgentSessionId {
    AgentSessionId(format!("{ID_PREFIX}{pty_id}:{agent_id}"))
}

/// [`subagent_session_id`] 的反向；不是子代理页签的标识返回 `None`。
pub fn parse_subagent_session_id(id: &AgentSessionId) -> Option<(u32, &str)> {
    let (pty_id, agent_id) = id.0.strip_prefix(ID_PREFIX)?.split_once(':')?;
    Some((pty_id.parse().ok()?, agent_id))
}

/// 这个 pane id 是不是子代理页签的。
pub fn is_subagent_pane_id(pane_id: &str) -> bool {
    AgentSessionId::from_tracker_id(pane_id)
        .is_some_and(|id| parse_subagent_session_id(&id).is_some())
}

/// 页签上的名字：派它时写的说明，还没读到就用类型，都没有用 `fallback`。
pub fn subagent_title(info: &SubagentInfo, fallback: &str) -> String {
    info.description
        .as_deref()
        .or(info.agent_type.as_deref())
        .unwrap_or(fallback)
        .to_string()
}

/// 合成页签用的 pane。
///
/// 结束之后灯就灭：做完、被停、出错都由主会话接手，不另挂「完成」或红灯 —— 页签留着，正文还能看。
pub fn subagent_pane(pty_id: u32, info: &SubagentInfo, fallback_title: &str) -> PaneState {
    let mut pane = PaneState::new_agent(
        subagent_session_id(pty_id, &info.agent_id),
        Some(AgentDriverKind::ClaudeStream.key()),
        subagent_title(info, fallback_title),
        Some(info.cwd.clone()),
    );
    if info.phase.is_live() {
        pane.status = PaneStatus::AiWorking;
        pane.attention = info.phase == SubagentPhase::NeedsYou;
    }
    pane
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::StatusLight;

    fn info(phase: SubagentPhase) -> SubagentInfo {
        SubagentInfo {
            agent_id: "a0d7d69e493ec3d93".into(),
            session_id: "s".into(),
            agent_type: Some("general-purpose".into()),
            description: None,
            cwd: "/repo/wt/a".into(),
            isolated: true,
            transcript: None,
            phase,
        }
    }

    #[test]
    fn session_id_round_trips_and_never_matches_real_sessions() {
        let id = subagent_session_id(17, "a0d7");
        assert_eq!(parse_subagent_session_id(&id), Some((17, "a0d7")));
        assert!(is_subagent_pane_id(&id.tracker_id()));
        for other in [
            "5ecd6d8b-0000-4000-8000-000000000000",
            "subagent:x:a",
            "subagent:7",
        ] {
            assert_eq!(
                parse_subagent_session_id(&AgentSessionId(other.into())),
                None,
                "{other}"
            );
        }
        assert!(!is_subagent_pane_id("pane-3"));
    }

    #[test]
    fn title_prefers_the_task_description() {
        let mut sub = info(SubagentPhase::Running);
        assert_eq!(subagent_title(&sub, "子代理"), "general-purpose");
        sub.description = Some("实现登录页".into());
        assert_eq!(subagent_title(&sub, "子代理"), "实现登录页");
        sub.description = None;
        sub.agent_type = None;
        assert_eq!(subagent_title(&sub, "子代理"), "子代理");
    }

    #[test]
    fn light_is_on_only_while_it_runs() {
        use SubagentPhase::*;
        for (phase, light) in [
            (Running, StatusLight::AiWorking),
            (NeedsYou, StatusLight::Attention),
            (Done, StatusLight::Idle),
            (Stopped, StatusLight::Idle),
            (Failed, StatusLight::Idle),
        ] {
            let pane = subagent_pane(7, &info(phase), "子代理");
            assert_eq!(pane.light(), light, "{phase:?}");
            assert!(pane.pty_id.is_none(), "绝不触发起 PTY");
            assert_eq!(pane.ai_agent(), Some("claude"));
        }
    }
}
