//! 技能目录的扫描与加载状态（R1#24，纯逻辑见 `mt_app_core::agent_session::skill_catalog`）。
//!
//! - 每个会话一份 [`SkillCatalogScan`]（`SessionSlot::skill_scan`，只在内存里，不落盘）。
//! - [`AgentSessionManager::refresh_skills`]：建会话 / 续接 / 重开 / 分叉 / 启动还原 /
//!   `/reload-skills` 之后，以及每次打开 `/` 或 `$` 菜单时调（orca 每次打开都重新扫）。同一会话不并发扫：
//!   在跑时又要扫，收尾后补扫一次。
//! - 扫描在 blocking 线程池上跑（`mt_ai::skills`，三家 agent 各有来源），超过
//!   [`SKILL_SCAN_TIMEOUT`] 没扫完、或扫描任务 panic，都算这一次失败（orca 本机兜底 18s）。
//!   超时的那次线程照样跑完，结果丢掉。
//! - 扫描状态一变就推进版本号、发一条内容事件：视图据此重算补全菜单里的状态行
//!   （「Loading skills…」/「Couldn't load skills」+ Retry /「Checking for new skills…」）。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use mt_ai::AgentKind;
use mt_app_core::agent_session::{
    AgentDriverKind, AgentSessionId, DriverEvent, SkillOption, SkillPickerStatus, SkillScanFailure,
    skill_picker_status,
};

use super::{AgentManagerEvent, AgentSessionManager, SessionSlot};

/// 扫一个工作目录、给一家 agent 用的技能（生产实现是 `mt_ai::skills::discover_skills`）。
pub type SkillScanner = Arc<dyn Fn(&Path, AgentKind) -> Vec<SkillOption> + Send + Sync>;

/// 一次扫描的时限（orca 本机兜底 `DISCOVERY_BACKSTOP_TIMEOUT_MS`）。
pub const SKILL_SCAN_TIMEOUT: Duration = Duration::from_secs(18);

/// 扫描实现与时限（进程里一份；测试换成可控的假扫描）。
pub(super) struct SkillScanConfig {
    scanner: SkillScanner,
    timeout: Duration,
}

impl Default for SkillScanConfig {
    fn default() -> Self {
        Self {
            scanner: Arc::new(|cwd, kind| {
                mt_ai::skills::discover_skills(cwd, Some(kind))
                    .iter()
                    .map(SkillOption::from_discovered)
                    .collect()
            }),
            timeout: SKILL_SCAN_TIMEOUT,
        }
    }
}

fn agent_kind(driver: AgentDriverKind) -> AgentKind {
    match driver {
        AgentDriverKind::ClaudeStream => AgentKind::Claude,
        AgentDriverKind::CodexAppServer => AgentKind::Codex,
        AgentDriverKind::AgyAcp => AgentKind::Agy,
        AgentDriverKind::PiRpc => AgentKind::Pi,
    }
}

impl AgentSessionManager {
    /// 换掉技能扫描的实现（测试 / 嵌入方用；之后开始的扫描生效）。
    pub fn set_skill_scanner(&self, scanner: SkillScanner) {
        self.skill_scan_config.write().scanner = scanner;
    }

    /// 改一次扫描的时限（测试用；之后开始的扫描生效）。
    pub fn set_skill_scan_timeout(&self, timeout: Duration) {
        self.skill_scan_config.write().timeout = timeout;
    }

    /// 补全菜单看到的技能目录状态：手上没有目录时是加载中 / 失败，有目录时看后台在不在重扫。
    pub fn skill_picker_status(&self, id: &AgentSessionId) -> SkillPickerStatus {
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return SkillPickerStatus::Ready { checking: false };
        };
        let has_skills = !slot.state.read().available_skills.is_empty();
        let scan = *slot.skill_scan.lock();
        skill_picker_status(&scan, has_skills)
    }

    /// 在后台线程池刷新指定会话工作区的本地 Skills 清单（冷态也可即时提供 `/` 与 `$` 补全）。
    /// 已有一次在跑就不另开，收尾后补扫一次。
    pub fn refresh_skills(self: &Arc<Self>, id: &AgentSessionId) {
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
        };
        let start = slot.skill_scan.lock().begin();
        if start {
            self.notify_skill_scan_changed(id, &slot);
            self.spawn_skill_scan(id, slot);
        }
    }

    /// 补全菜单里点了 Retry（orca `retrySkills`）：清掉失败、立刻重扫。
    pub fn retry_skills(self: &Arc<Self>, id: &AgentSessionId) {
        let Some(slot) = self.sessions.read().get(id).cloned() else {
            return;
        };
        let start = slot.skill_scan.lock().retry();
        self.notify_skill_scan_changed(id, &slot);
        if start {
            self.spawn_skill_scan(id, slot);
        }
    }

    fn spawn_skill_scan(self: &Arc<Self>, id: &AgentSessionId, slot: Arc<SessionSlot>) {
        let mgr = Arc::clone(self);
        let sid = id.clone();
        self.runtime.spawn(async move {
            loop {
                let (driver, cwd) = {
                    let st = slot.state.read();
                    (st.driver, st.cwd.clone())
                };
                let (scanner, timeout) = {
                    let config = mgr.skill_scan_config.read();
                    (Arc::clone(&config.scanner), config.timeout)
                };
                let kind = agent_kind(driver);
                let task = tokio::task::spawn_blocking(move || scanner(&cwd, kind));
                let result = match tokio::time::timeout(timeout, task).await {
                    Ok(Ok(skills)) => Ok(skills),
                    Ok(Err(err)) => {
                        tracing::warn!(session = %sid, error = %err, "技能扫描任务异常结束");
                        Err(SkillScanFailure::Crashed)
                    }
                    Err(_) => {
                        tracing::warn!(session = %sid, ?timeout, "技能扫描超时");
                        Err(SkillScanFailure::TimedOut)
                    }
                };
                if let Ok(discovered) = &result {
                    // 仅在扫描非空，或当前非 Codex（Codex 可能已有 `skills/list` 拉回的列表）时覆盖
                    if !discovered.is_empty() || driver != AgentDriverKind::CodexAppServer {
                        mgr.apply_driver_event(
                            &sid,
                            DriverEvent::SkillsUpdated(discovered.clone()),
                        );
                    }
                }
                // 先换列表、再翻状态：视图不会在新列表到之前看到「就绪、没有匹配」
                let again = slot.skill_scan.lock().finish(result.map(|_| ()));
                if !mgr.sessions.read().contains_key(&sid) {
                    return;
                }
                mgr.notify_skill_scan_changed(&sid, &slot);
                if !again {
                    return;
                }
            }
        });
    }

    /// 扫描状态变了：推进版本号、发一条只唤醒视图的内容事件。
    fn notify_skill_scan_changed(&self, id: &AgentSessionId, slot: &SessionSlot) {
        slot.bump_revision();
        let project_id = slot.state.read().project_id.clone();
        self.emit_event(AgentManagerEvent {
            session_id: id.clone(),
            project_id,
            structural_changed: false,
            content_changed: true,
            status_notice: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::mpsc;
    use std::time::Instant;

    use mt_app_core::agent_session::PermissionMode;

    use crate::agent_session::{CreateSessionRequest, DriverBinaryConfig};

    fn skill(name: &str) -> SkillOption {
        SkillOption {
            name: name.into(),
            scope: "project".into(),
            ..Default::default()
        }
    }

    fn session(mgr: &Arc<AgentSessionManager>, driver: AgentDriverKind) -> AgentSessionId {
        mgr.create_session(CreateSessionRequest {
            project_id: "p1".into(),
            driver,
            cwd: std::env::temp_dir(),
            worktree_branch: None,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            warm_connect: false,
            ephemeral: true,
        })
        .id
    }

    fn wait_for(mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "等了 10s 还没到");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// 放行一次扫描：`Some(列表)` 扫成，`None` 让扫描任务 panic。
    type ScanGate = mpsc::Sender<Option<Vec<SkillOption>>>;

    /// 由测试一次次放行的扫描：每次扫描先等一个结果，并记下扫了几次。测试结束（发送端没了）时
    /// 还卡着的扫描按空列表收尾。
    fn gated_scanner() -> (SkillScanner, ScanGate, Arc<Mutex<u32>>) {
        let (tx, rx) = mpsc::channel::<Option<Vec<SkillOption>>>();
        let rx = Arc::new(Mutex::new(rx));
        let calls = Arc::new(Mutex::new(0u32));
        let calls_in = Arc::clone(&calls);
        let scanner: SkillScanner = Arc::new(move |_, _| {
            *calls_in.lock().unwrap() += 1;
            // 先放开锁再 panic，免得把接收端毒掉
            let next = rx.lock().unwrap().recv().unwrap_or(Some(Vec::new()));
            next.unwrap_or_else(|| panic!("假扫描：模拟扫描崩溃"))
        });
        (scanner, tx, calls)
    }

    /// 新会话先是加载中；扫完列出技能、算就绪；再打开菜单（重扫）时是「查新技能」，在跑时再要只补扫一次。
    #[test]
    fn 首次加载中_扫完就绪_重扫时在查新技能_在跑时不并发() {
        let mgr = AgentSessionManager::open_in_memory_shared(DriverBinaryConfig::default());
        let (scanner, tx, calls) = gated_scanner();
        mgr.set_skill_scanner(scanner);
        let id = session(&mgr, AgentDriverKind::ClaudeStream);
        assert_eq!(mgr.skill_picker_status(&id), SkillPickerStatus::Loading);

        tx.send(Some(vec![skill("tdd")])).unwrap();
        wait_for(|| mgr.skill_picker_status(&id) == SkillPickerStatus::Ready { checking: false });
        assert_eq!(
            mgr.snapshot(&id).unwrap().available_skills,
            vec![skill("tdd")]
        );

        mgr.refresh_skills(&id);
        assert_eq!(
            mgr.skill_picker_status(&id),
            SkillPickerStatus::Ready { checking: true }
        );
        mgr.refresh_skills(&id);
        mgr.refresh_skills(&id);
        tx.send(Some(vec![skill("tdd"), skill("review")])).unwrap();
        tx.send(Some(vec![skill("tdd"), skill("review")])).unwrap();
        wait_for(|| mgr.skill_picker_status(&id) == SkillPickerStatus::Ready { checking: false });
        assert_eq!(
            *calls.lock().unwrap(),
            3,
            "首扫 1 次 + 重扫 1 次 + 补扫 1 次"
        );
        assert_eq!(mgr.snapshot(&id).unwrap().available_skills.len(), 2);
    }

    /// 手上没有目录时扫描失败（panic / 超时）是「失败」；Retry 回到加载中并重扫，成了就就绪。
    /// 有目录后失败的重扫不打扰，留着上次的列表。
    #[test]
    fn 没有目录时失败可重试_有目录时失败的重扫留着上次的列表() {
        let mgr = AgentSessionManager::open_in_memory_shared(DriverBinaryConfig::default());
        let (scanner, tx, _) = gated_scanner();
        mgr.set_skill_scanner(scanner);
        let id = session(&mgr, AgentDriverKind::AgyAcp);
        tx.send(None).unwrap();
        wait_for(|| mgr.skill_picker_status(&id) == SkillPickerStatus::Failed);

        mgr.retry_skills(&id);
        assert_eq!(mgr.skill_picker_status(&id), SkillPickerStatus::Loading);
        tx.send(Some(vec![skill("deploy")])).unwrap();
        wait_for(|| mgr.skill_picker_status(&id) == SkillPickerStatus::Ready { checking: false });

        // 超时：有目录，失败的重扫不显示
        mgr.set_skill_scan_timeout(Duration::from_millis(50));
        mgr.refresh_skills(&id);
        wait_for(|| mgr.skill_picker_status(&id) == SkillPickerStatus::Ready { checking: false });
        assert_eq!(
            mgr.snapshot(&id).unwrap().available_skills,
            vec![skill("deploy")]
        );
        // 放掉卡住的那次扫描线程
        tx.send(Some(vec![])).unwrap();
    }

    /// 超时：没有目录时是失败。
    #[test]
    fn 扫描超时算失败() {
        let mgr = AgentSessionManager::open_in_memory_shared(DriverBinaryConfig::default());
        let (scanner, tx, _) = gated_scanner();
        mgr.set_skill_scanner(scanner);
        mgr.set_skill_scan_timeout(Duration::from_millis(50));
        let id = session(&mgr, AgentDriverKind::ClaudeStream);
        wait_for(|| mgr.skill_picker_status(&id) == SkillPickerStatus::Failed);
        tx.send(Some(vec![])).unwrap();
    }

    /// Codex：扫出来是空的不覆盖 `skills/list` 报上来的列表，但目录照样算就绪。
    #[test]
    fn codex_空扫描不覆盖已报的技能() {
        let mgr = AgentSessionManager::open_in_memory_shared(DriverBinaryConfig::default());
        let (scanner, tx, _) = gated_scanner();
        mgr.set_skill_scanner(scanner);
        let id = session(&mgr, AgentDriverKind::CodexAppServer);
        mgr.apply_driver_events_batch(&id, vec![DriverEvent::SkillsUpdated(vec![skill("pdf")])]);
        assert_eq!(
            mgr.skill_picker_status(&id),
            SkillPickerStatus::Ready { checking: true },
            "驱动报上来了技能：算有目录"
        );
        tx.send(Some(vec![])).unwrap();
        wait_for(|| mgr.skill_picker_status(&id) == SkillPickerStatus::Ready { checking: false });
        assert_eq!(
            mgr.snapshot(&id).unwrap().available_skills,
            vec![skill("pdf")]
        );
    }
}
