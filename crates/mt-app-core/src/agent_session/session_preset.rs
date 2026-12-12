//! 新建 GUI 会话沿用「这家驱动最后一次的配置」（模型 / 推理强度 / 权限档）。
//!
//! 用户在某个会话里切模型 / 强度 / 权限档时，管理器把该会话切换后的**整套**配置记成这家驱动的
//! 预设（[`DriverSessionPreset::updated_from`]），新开同一驱动的会话时按它起步
//! （[`DriverSessionPreset::new_session_defaults`]）。记整套而不是只记改动的那一项：模型与强度
//! 是一对（换模型时归约器会按新模型的档位表校正强度），拆开记会拼出新模型不支持的强度。
//!
//! Plan 不是权限档（它是独立的交互模式，由 Plan 芯片 / `/plan` 进出），不进预设：Plan 期间记的
//! 是退出 Plan 后回到的那一档。

use super::model::{AgentDriverKind, AgentThreadState, PermissionMode};

/// 这家驱动还没有记下过权限档（或记下的档它不支持）时，新会话的权限档（「代我审批」）。
pub const DEFAULT_NEW_SESSION_PERMISSION_MODE: PermissionMode = PermissionMode::Auto;

/// 某家驱动最后一次的会话配置。字段为 `None` = 没记下（模型 / 强度为 `None` 即交给 CLI 自己的默认）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DriverSessionPreset {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<PermissionMode>,
}

/// 新会话起步用的配置（[`DriverSessionPreset::new_session_defaults`] 解出来的）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewSessionDefaults {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: PermissionMode,
}

impl DriverSessionPreset {
    /// 用户刚在 `state` 这个会话里改了配置：取它此刻的整套配置作为新预设。
    ///
    /// Plan 期间取退出 Plan 后回到的那档；那档也不知道时沿用旧预设的权限档。
    pub fn updated_from(&self, state: &AgentThreadState) -> Self {
        let mode = if state.permission_mode == PermissionMode::Plan {
            state.pre_plan_mode
        } else {
            Some(state.permission_mode)
        }
        .filter(|m| *m != PermissionMode::Plan)
        .or(self.permission_mode);
        Self {
            model: non_blank(state.model.as_deref()),
            effort: non_blank(state.reasoning_effort.as_deref()),
            permission_mode: mode,
        }
    }

    /// 新开 `driver` 会话时的起步配置：权限档不在这家驱动的选择器里（含 Plan）就退回默认档。
    pub fn new_session_defaults(&self, driver: AgentDriverKind) -> NewSessionDefaults {
        let permission_mode = self
            .permission_mode
            .filter(|m| PermissionMode::modes_for(driver).contains(m))
            .unwrap_or_else(|| default_permission_mode(driver));
        NewSessionDefaults {
            model: self.model.clone(),
            effort: self.effort.clone(),
            permission_mode,
        }
    }
}

/// 这家驱动没有记下权限档时的起步档：「代我审批」；驱动的选择器里没有这一档（pi 只有完全访问）
/// 时取它唯一 / 第一档。
pub fn default_permission_mode(driver: AgentDriverKind) -> PermissionMode {
    let modes = PermissionMode::modes_for(driver);
    if modes.contains(&DEFAULT_NEW_SESSION_PERMISSION_MODE) {
        DEFAULT_NEW_SESSION_PERMISSION_MODE
    } else {
        modes
            .first()
            .copied()
            .unwrap_or(DEFAULT_NEW_SESSION_PERMISSION_MODE)
    }
}

fn non_blank(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::agent_session::AgentSessionId;

    fn state(driver: AgentDriverKind) -> AgentThreadState {
        AgentThreadState::new(
            AgentSessionId("s".into()),
            "p".into(),
            driver,
            PathBuf::from("/w"),
            None,
            0,
        )
    }

    #[test]
    fn 没有预设时新会话沿用默认权限档且模型强度交给_cli() {
        for driver in AgentDriverKind::ALL {
            let d = DriverSessionPreset::default().new_session_defaults(driver);
            assert_eq!(d.model, None);
            assert_eq!(d.effort, None);
            assert_eq!(d.permission_mode, default_permission_mode(driver));
            assert!(
                PermissionMode::modes_for(driver).contains(&d.permission_mode),
                "{driver:?} 必须支持默认权限档"
            );
        }
    }

    #[test]
    fn 记下会话此刻的整套配置并原样用于新会话() {
        let mut st = state(AgentDriverKind::ClaudeStream);
        st.model = Some("opus".into());
        st.reasoning_effort = Some("xhigh".into());
        st.permission_mode = PermissionMode::Auto;
        let preset = DriverSessionPreset::default().updated_from(&st);
        assert_eq!(
            preset,
            DriverSessionPreset {
                model: Some("opus".into()),
                effort: Some("xhigh".into()),
                permission_mode: Some(PermissionMode::Auto),
            }
        );
        assert_eq!(
            preset.new_session_defaults(AgentDriverKind::ClaudeStream),
            NewSessionDefaults {
                model: Some("opus".into()),
                effort: Some("xhigh".into()),
                permission_mode: PermissionMode::Auto,
            }
        );
    }

    #[test]
    fn plan_期间记退出后回到的档_不知道时沿用旧预设() {
        let prev = DriverSessionPreset {
            permission_mode: Some(PermissionMode::AcceptEdits),
            ..DriverSessionPreset::default()
        };
        let mut st = state(AgentDriverKind::ClaudeStream);
        st.permission_mode = PermissionMode::Plan;
        st.pre_plan_mode = Some(PermissionMode::FullAccess);
        assert_eq!(
            prev.updated_from(&st).permission_mode,
            Some(PermissionMode::FullAccess)
        );

        st.pre_plan_mode = None;
        assert_eq!(
            prev.updated_from(&st).permission_mode,
            Some(PermissionMode::AcceptEdits),
            "Plan 不进预设"
        );
    }

    #[test]
    fn 空白模型与强度记成未设置() {
        let mut st = state(AgentDriverKind::CodexAppServer);
        st.model = Some("  ".into());
        st.reasoning_effort = Some(String::new());
        let preset = DriverSessionPreset::default().updated_from(&st);
        assert_eq!(preset.model, None);
        assert_eq!(preset.effort, None);
    }

    #[test]
    fn 驱动不支持的权限档退回默认档() {
        let accept_edits = DriverSessionPreset {
            permission_mode: Some(PermissionMode::AcceptEdits),
            ..DriverSessionPreset::default()
        };
        assert_eq!(
            accept_edits
                .new_session_defaults(AgentDriverKind::CodexAppServer)
                .permission_mode,
            DEFAULT_NEW_SESSION_PERMISSION_MODE,
            "codex 没有接受编辑档"
        );
        let full = DriverSessionPreset {
            permission_mode: Some(PermissionMode::FullAccess),
            ..DriverSessionPreset::default()
        };
        assert_eq!(
            full.new_session_defaults(AgentDriverKind::AgyAcp)
                .permission_mode,
            PermissionMode::FullAccess,
            "agy 已开放完全访问"
        );
        assert_eq!(
            full.new_session_defaults(AgentDriverKind::CodexAppServer)
                .permission_mode,
            PermissionMode::FullAccess
        );
        let plan = DriverSessionPreset {
            permission_mode: Some(PermissionMode::Plan),
            ..DriverSessionPreset::default()
        };
        assert_eq!(
            plan.new_session_defaults(AgentDriverKind::ClaudeStream)
                .permission_mode,
            DEFAULT_NEW_SESSION_PERMISSION_MODE
        );
    }

    #[test]
    fn pi_只有完全访问一档() {
        assert_eq!(
            default_permission_mode(AgentDriverKind::PiRpc),
            PermissionMode::FullAccess
        );
        let auto = DriverSessionPreset {
            permission_mode: Some(PermissionMode::Auto),
            ..DriverSessionPreset::default()
        };
        assert_eq!(
            auto.new_session_defaults(AgentDriverKind::PiRpc)
                .permission_mode,
            PermissionMode::FullAccess
        );
        assert!(!AgentDriverKind::PiRpc.has_permission_picker());
        assert!(AgentDriverKind::ClaudeStream.has_permission_picker());
    }
}
