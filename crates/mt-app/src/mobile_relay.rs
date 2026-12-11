//! 移动端中转的 GPUI 壳层接线：将 [`mt_service::relay::RelayEngine`] 装进 GPUI 实体。
//!
//! 跨线程 `RelayHost`/`RelayEvents` 实现、[`HostMirror`]、快照组装与去重、配对链接/二维码几何、
//! 启动器纯逻辑全部已下沉至 [`mt_service::relay`]；这里原样再导出并仅保留：
//! - `AppStore` 事件订阅与 150ms 去抖调度；
//! - `RelaySignal` 落地到 `AppStore`（改名 / 发起会话 / 恢复会话 / 写穿 / 附件落盘）；
//! - 面向 UI 的配对码回传与审计 Toast。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use futures::StreamExt;
use gpui::{App, AppContext, Context, Entity, Global, Subscription, Task, WeakEntity};
use mt_config::AiLauncher;
use mt_relay::{
    MobileRelayManager, ResumeSessionPayload, StartGuiSessionPayload, StartSessionFailReason,
    StartSessionPayload, UploadReceivedPayload,
};

pub use mt_service::relay::{
    HostMirror, PaneFacet, QR_CANVAS_PX, QR_QUIET_MODULES, QrMatrix, RelayEngine, RelaySignal,
    SYNC_DEBOUNCE, collect_active_sessions, command_warning, effective_desktop_name, encode_qr,
    launcher_draft_valid, launcher_subtitle, ordered_projects, pair_url, pane_url,
    relay_desktop_url, to_relay_launcher, to_relay_project, upsert_launcher,
};

use crate::clipboard;
use crate::i18n::tr;
use crate::store::{AppStore, StoreEvent};
use crate::tree::AiSessionRef;

struct GlobalRelay(Entity<RelayBridge>);
impl Global for GlobalRelay {}

/// 取全局的中转桥。[`install`] 之前（或纯单测里）返回 `None`。
pub fn bridge(cx: &App) -> Option<Entity<RelayBridge>> {
    cx.try_global::<GlobalRelay>().map(|g| g.0.clone())
}

/// 唤醒指定 PC 原生 GUI 会话的移动端实时镜像推送（无中转或未订阅时 no-op）。
pub fn kick_agent_mirror(pane_id: &str, cx: &App) {
    if let Some(b) = bridge(cx) {
        b.read(cx).engine.kick_agent_mirror(pane_id);
    }
}

pub struct RelayBridge {
    engine: RelayEngine,
    store: Entity<AppStore>,
    /// 开着的「移动端」面板。配对码到达时用它；面板关着直接丢弃。
    panel: Option<WeakEntity<crate::mobile_panel::MobilePanel>>,
    sync_generation: u64,
    _sync_task: Option<Task<()>>,
    _pump: Task<()>,
    /// store 事件订阅（结构同步的触发源）。
    _store_events: Subscription,
}

impl RelayBridge {
    pub fn manager(&self) -> Arc<MobileRelayManager> {
        self.engine.manager()
    }

    /// 面板打开 / 关闭时登记自己（配对码的去处）。
    pub fn set_panel(&mut self, panel: Option<WeakEntity<crate::mobile_panel::MobilePanel>>) {
        self.panel = panel;
    }

    /// 保存中转地址、密钥与本机展示名并重建连接。
    pub fn apply_settings(
        &self,
        url: &str,
        key: &str,
        desktop_name: &str,
        cx: &mut App,
    ) -> Result<(), String> {
        let (url, key, desktop_name) = (
            url.trim().to_string(),
            key.trim().to_string(),
            desktop_name.trim().to_string(),
        );
        let saved = self.store.update(cx, |store, cx| {
            store.set_mobile_relay_endpoint(&url, &key, &desktop_name, cx)
        });
        let desktop_id = self.store.read(cx).mobile_relay().desktop_id;
        self.engine
            .apply_connection(&url, &key, desktop_id, &desktop_name);
        saved
    }

    /// 启动器名单变化后：落盘 + 立刻刷新镜像 + 让中转重发一次全量快照。
    pub fn save_launchers(&mut self, launchers: Vec<AiLauncher>, cx: &mut Context<Self>) {
        self.store
            .update(cx, |store, cx| store.set_launchers(launchers, cx));
        self.refresh_mirror(cx);
        self.engine.launchers_changed();
    }

    fn deliver_pairing_code(&mut self, code: String, cx: &mut Context<Self>) {
        if !crate::overlay::contains(crate::overlay::key(crate::overlay::kind::MOBILE_RELAY)) {
            return;
        }
        let Some(panel) = self.panel.as_ref().and_then(|p| p.upgrade()) else {
            return;
        };
        let relay = self.store.read(cx).mobile_relay();
        let url = pair_url(&relay.relay_url, &relay.desktop_id, &code);
        panel.update(cx, |panel, cx| panel.set_pair_link(url, cx));
    }

    /// 移动端发起会话：**外层统一回执**，结构上杜绝漏回执（坑 5）。
    fn start_session(&mut self, payload: StartSessionPayload, cx: &mut Context<Self>) {
        let request_id = payload.request_id.clone();
        match self.try_start_session(&payload, cx) {
            Ok((pane_id, spawned)) => {
                let manager = self.engine.manager();
                let project_id = payload.project_id.clone();
                let launcher_name = payload.launcher_name.clone();
                cx.spawn(async move |_, cx| {
                    if !spawned.await.unwrap_or(false) {
                        manager.start_session_result(
                            request_id,
                            false,
                            None,
                            Some(StartSessionFailReason::SpawnFailed),
                        );
                        return;
                    }
                    cx.update(|cx| {
                        let project_name = AppStore::global(cx)
                            .read(cx)
                            .project(&project_id)
                            .map(|p| p.name.clone())
                            .unwrap_or_default();
                        crate::toast::push_message(
                            crate::notify::ToastKind::MobileSession,
                            project_id,
                            project_name,
                            tr!("app", "mobileStartSession", launcher = launcher_name),
                            cx,
                        );
                    });
                    manager.start_session_result(request_id, true, Some(pane_id), None);
                })
                .detach();
            }
            Err(reason) => {
                self.engine
                    .manager()
                    .start_session_result(request_id, false, None, Some(reason))
            }
        }
    }

    fn try_start_session(
        &mut self,
        payload: &StartSessionPayload,
        cx: &mut Context<Self>,
    ) -> Result<(String, futures::channel::oneshot::Receiver<bool>), StartSessionFailReason> {
        let shell = {
            let store = self.store.read(cx);
            if store.project(&payload.project_id).is_none() {
                return Err(StartSessionFailReason::ProjectNotFound);
            }
            store
                .resolve_shell(payload.shell_name.as_deref())
                .ok_or(StartSessionFailReason::SpawnFailed)?
        };

        let pane_id = self
            .store
            .update(cx, |store, cx| {
                store.append_pane_background(
                    &payload.project_id,
                    shell,
                    Some(payload.launcher_name.clone()),
                    cx,
                )
            })
            .ok_or(StartSessionFailReason::SpawnFailed)?;

        let data = format!("{}\r", payload.command);
        let (written, spawned) = self.store.update(cx, |store, cx| {
            let written = store.write_to_pane(&payload.project_id, &pane_id, &data, cx);
            let pty_id = store
                .project_state(&payload.project_id)
                .and_then(|s| s.pane(&pane_id))
                .and_then(|p| p.pty_id);
            (
                written,
                pty_id.map(|pty_id| store.pane_spawn_settled(pty_id, cx)),
            )
        });
        let Some(spawned) = spawned.filter(|_| written) else {
            return Err(StartSessionFailReason::SpawnFailed);
        };
        Ok((pane_id, spawned))
    }

    /// 移动端发起新 PC 原生 GUI 会话：直接以默认「代我审批」挂到项目后台页签并立刻回执。
    fn start_gui_session(&mut self, payload: StartGuiSessionPayload, cx: &mut Context<Self>) {
        let request_id = payload.request_id.clone();
        let Some(driver) =
            mt_app_core::agent_session::AgentDriverKind::from_agent_key(&payload.driver)
        else {
            self.engine.manager().start_session_result(
                request_id,
                false,
                None,
                Some(StartSessionFailReason::LauncherNotFound),
            );
            return;
        };
        let pane_id = self.store.update(cx, |store, cx| {
            store.append_agent_pane_background(&payload.project_id, driver, cx)
        });
        let Some(pane_id) = pane_id else {
            self.engine.manager().start_session_result(
                request_id,
                false,
                None,
                Some(StartSessionFailReason::ProjectNotFound),
            );
            return;
        };
        self.sync_now(cx);
        let project_name = self
            .store
            .read(cx)
            .project(&payload.project_id)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        crate::toast::push_message(
            crate::notify::ToastKind::MobileSession,
            payload.project_id,
            project_name,
            tr!(
                "app",
                "mobileStartSession",
                launcher = format!("{} · GUI", payload.driver_name)
            ),
            cx,
        );
        self.engine
            .manager()
            .start_session_result(request_id, true, Some(pane_id), None);
    }

    /// 移动端基于历史会话继续对话：已在活跃终端或 GUI pane 运行则直接回执复用该 pane。
    fn resume_session(&mut self, payload: ResumeSessionPayload, cx: &mut Context<Self>) {
        let request_id = payload.request_id.clone();
        let live_pane_id = {
            let store = self.store.read(cx);
            store
                .find_live_session_pane(&payload.session_id)
                .map(|(_, pid, _)| pid)
                .or_else(|| {
                    store
                        .find_live_agent_session(&payload.session_id)
                        .map(|(_, sid, _)| sid.tracker_id())
                })
        };
        if let Some(live_pane_id) = live_pane_id {
            self.engine
                .manager()
                .start_session_result(request_id, true, Some(live_pane_id), None);
            return;
        }
        match self.try_resume_session(&payload, cx) {
            Ok((pane_id, spawned)) => {
                let manager = self.engine.manager();
                let project_id = payload.project_id.clone();
                let agent_label = payload.agent_label.clone();
                cx.spawn(async move |_, cx| {
                    if !spawned.await.unwrap_or(false) {
                        manager.start_session_result(
                            request_id,
                            false,
                            None,
                            Some(StartSessionFailReason::SpawnFailed),
                        );
                        return;
                    }
                    cx.update(|cx| {
                        let project_name = AppStore::global(cx)
                            .read(cx)
                            .project(&project_id)
                            .map(|p| p.name.clone())
                            .unwrap_or_default();
                        crate::toast::push_message(
                            crate::notify::ToastKind::MobileSession,
                            project_id,
                            project_name,
                            tr!("app", "mobileResumeSession", agent = agent_label),
                            cx,
                        );
                    });
                    manager.start_session_result(request_id, true, Some(pane_id), None);
                })
                .detach();
            }
            Err(reason) => {
                self.engine
                    .manager()
                    .start_session_result(request_id, false, None, Some(reason))
            }
        }
    }

    fn try_resume_session(
        &mut self,
        payload: &ResumeSessionPayload,
        cx: &mut Context<Self>,
    ) -> Result<(String, futures::channel::oneshot::Receiver<bool>), StartSessionFailReason> {
        let shell = {
            let store = self.store.read(cx);
            if store.project(&payload.project_id).is_none() {
                return Err(StartSessionFailReason::ProjectNotFound);
            }
            store
                .resolve_shell(None)
                .ok_or(StartSessionFailReason::SpawnFailed)?
        };

        let pane_id = self
            .store
            .update(cx, |store, cx| {
                store.append_pane_background_with_cwd(
                    &payload.project_id,
                    shell,
                    Some(payload.title.clone()),
                    payload.cwd.clone(),
                    cx,
                )
            })
            .ok_or(StartSessionFailReason::SpawnFailed)?;

        let data = format!("{}\r", payload.command);
        let (written, spawned) = self.store.update(cx, |store, cx| {
            store.set_pane_ai_session(
                &payload.project_id,
                &pane_id,
                AiSessionRef {
                    agent: Some(payload.agent.clone()),
                    session_id: payload.session_id.clone(),
                    cwd: payload.cwd.clone(),
                },
                cx,
            );
            let written = store.write_to_pane(&payload.project_id, &pane_id, &data, cx);
            let pty_id = store
                .project_state(&payload.project_id)
                .and_then(|s| s.pane(&pane_id))
                .and_then(|p| p.pty_id);
            (
                written,
                pty_id.map(|pty_id| store.pane_spawn_settled(pty_id, cx)),
            )
        });
        self.refresh_mirror(cx);
        let Some(spawned) = spawned.filter(|_| written) else {
            return Err(StartSessionFailReason::SpawnFailed);
        };
        Ok((pane_id, spawned))
    }

    fn apply_signal(&mut self, signal: RelaySignal, cx: &mut Context<Self>) {
        match signal {
            RelaySignal::Status(status) => {
                self.store
                    .update(cx, |store, cx| store.set_mobile_relay_status(status, cx));
            }
            RelaySignal::PairingCode(code) => self.deliver_pairing_code(code, cx),
            RelaySignal::RenamePane(payload) => {
                self.store.update(cx, |store, cx| {
                    store.rename_pane_by_id(&payload.pane_id, &payload.title, cx)
                });
            }
            RelaySignal::StartSession(payload) => self.start_session(payload, cx),
            RelaySignal::StartGuiSession(payload) => self.start_gui_session(payload, cx),
            RelaySignal::ResumeSession(payload) => self.resume_session(payload, cx),
            RelaySignal::WritePty { pty_id, data } => {
                let Some((project_id, pane_id)) = self.store.read(cx).pane_of_pty(pty_id) else {
                    return;
                };
                self.store.update(cx, |store, cx| {
                    store.write_to_pane(&project_id, &pane_id, &data, cx);
                });
            }
            RelaySignal::UploadReceived(payload) => self.land_upload(payload, cx),
        }
    }

    fn land_upload(&mut self, payload: UploadReceivedPayload, cx: &mut Context<Self>) {
        let manager = self.engine.manager();
        let upload_id = payload.upload_id;
        let staging = payload.local_path;
        let job = match crate::mobile_attach::land_job_for_pane(
            self.store.read(cx),
            &payload.pane_id,
            payload.pty_id,
        ) {
            Ok(job) => job,
            Err(err) => {
                manager.upload_landed(&upload_id, Err(err));
                return;
            }
        };
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { job.run(&staging) })
                .await;
            manager.upload_landed(&upload_id, result);
        })
        .detach();
    }

    /// 刷新 `RelayHost` 用的镜像快照（主线程写，tokio 线程读）。
    fn refresh_mirror(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let launchers = store
            .mobile_relay()
            .launchers
            .iter()
            .map(to_relay_launcher)
            .collect();
        let mut projects = HashMap::new();
        let mut live_ptys = HashSet::new();
        let mut live_sessions = HashMap::new();
        let mut pane_sessions = HashMap::new();
        for project in store.projects() {
            projects.insert(project.id.clone(), to_relay_project(project));
            if let Some(state) = store.project_state(&project.id) {
                live_ptys.extend(state.pty_ids());
                collect_active_sessions(state.all_panes(), &mut live_sessions, &mut pane_sessions);
            }
        }
        let emulators = live_ptys
            .iter()
            .filter_map(|&pty_id| Some((pty_id, store.session(pty_id)?.emulator())))
            .collect();
        self.engine.replace_mirror(HostMirror {
            launchers,
            projects,
            live_ptys,
            emulators,
            live_sessions,
            pane_sessions,
        });
    }

    /// 组装 + 内容去重 + 喂给 `mt-relay`。
    fn sync_now(&mut self, cx: &mut Context<Self>) {
        self.refresh_mirror(cx);

        let (ordered, panes) = {
            let store = self.store.read(cx);
            let ordered = ordered_projects(store.config());
            let mut panes: HashMap<String, Vec<PaneFacet>> = HashMap::new();
            for project in &ordered {
                let facets = store
                    .project_state(&project.id)
                    .map(|state| {
                        state
                            .all_panes()
                            .into_iter()
                            .map(|pane| PaneFacet {
                                id: pane.id.clone(),
                                // 身份段:远程项目的 pane 叫连接名(与桌面页签一致)
                                title: store.pane_primary_label(&project.id, pane),
                                status: pane.status,
                                pty_id: pane.pty_id,
                                attention: pane.attention,
                                done_seq: store.pane_done_count(&pane.id),
                                session_kind: pane.is_agent().then(|| "agent".to_string()),
                                driver: if pane.is_agent() {
                                    pane.detected_agent.clone()
                                } else {
                                    None
                                },
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                panes.insert(project.id.clone(), facets);
            }
            (ordered, panes)
        };

        self.engine.sync_snapshot(&ordered, &panes);
    }

    /// 去抖排期（用代号防旧任务晚到）。
    fn schedule_sync(&mut self, cx: &mut Context<Self>) {
        self.sync_generation += 1;
        let generation = self.sync_generation;
        self._sync_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SYNC_DEBOUNCE).await;
            let _ = this.update(cx, |this: &mut RelayBridge, cx| {
                if this.sync_generation == generation {
                    this.sync_now(cx);
                }
            });
        }));
    }
}

/// 建桥、登记全局、按配置建连一次（App 级生命周期，不绑定任何 GUI 窗口）。
pub fn install(store: Entity<AppStore>, cx: &mut App) -> Entity<RelayBridge> {
    let (ai, agent_manager) = {
        let s = store.read(cx);
        (s.ai(), s.agent_manager())
    };
    let (engine, mut rx) =
        RelayEngine::with_agent_manager(ai, Some(agent_manager), clipboard::temp_dir());
    let manager = engine.manager();

    let entity = cx.new(|cx: &mut Context<RelayBridge>| {
        let store_events = cx.subscribe(
            &store,
            |this: &mut RelayBridge, _, event: &StoreEvent, cx| {
                if event.touches_relay_sync() {
                    this.schedule_sync(cx);
                }
            },
        );
        let pump = cx.spawn(async move |this, cx| {
            while let Some(signal) = rx.next().await {
                if this
                    .update(cx, |this: &mut RelayBridge, cx| {
                        this.apply_signal(signal, cx)
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
        RelayBridge {
            engine,
            store: store.clone(),
            panel: None,
            sync_generation: 0,
            _sync_task: None,
            _pump: pump,
            _store_events: store_events,
        }
    });
    cx.set_global(GlobalRelay(entity.clone()));

    entity.update(cx, |this, cx| this.sync_now(cx));
    let relay = store.read(cx).mobile_relay();
    if !relay.relay_url.trim().is_empty() {
        let desktop_id = store.update(cx, |store, cx| store.ensure_mobile_relay_desktop_id(cx));
        let key = crate::secrets::reveal_relay_key(&relay.desktop_key).unwrap_or_else(|err| {
            tracing::warn!("[mobile-relay] 已存桌面密钥无法解密,按未填写处理: {err}");
            String::new()
        });
        let identity = mt_relay::DesktopIdentity {
            id: desktop_id,
            name: effective_desktop_name(&relay.desktop_name),
        };
        manager.apply(&relay.relay_url, &key, identity);
    }
    entity
}
