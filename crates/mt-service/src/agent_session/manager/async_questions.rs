//! 异步提问卡的「跳过」（R4#22）：只收起卡片、落盘，不发任何东西给 agent。

use std::sync::Arc;

use mt_app_core::agent_session::{AgentSessionId, DriverEvent};

use super::AgentSessionManager;

impl AgentSessionManager {
    /// 收起这个会话全部待答的异步提问（用户点了跳过，或已经从卡片上作答）。
    pub fn dismiss_async_questions(self: &Arc<Self>, id: &AgentSessionId) {
        self.apply_driver_event(id, DriverEvent::AsyncQuestionsDismissed);
    }
}
