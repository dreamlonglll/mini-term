//! 无 GPUI 进程内服务层的端到端集成测试。
//!
//! 不链接任何 GUI / 窗口 / `mt-ui` 依赖，直接验证 `mt-service` 可作为独立无头后端运行：
//! 1. 真实 PTY `TerminalSession` 在无窗口环境下运行，支持渲染订阅者中途卸载（模拟关窗）与
//!    重新附着（模拟重开窗），底层进程与 VT 画面持续运行不中断；
//! 2. `DoneTracker` + `StoreEvent` + `ProjectState` + `RelayEngine` + `TerminalEmulator`
//!    全链路无头协同（AI 完成计数递增、快照组装与内容去重、中转镜像直读终端 VT 模式位）。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use mt_app_core::ai::AiBridge;
use mt_app_core::tree::{PaneState, PaneStatus, ProjectPanel, SplitNode};
use mt_config::{AppConfig, ProjectConfig};
use mt_pty::PtySpawn;
use mt_service::notify::{DoneTracker, NotifyPrefs, StatusTransition, ToastKind};
use mt_service::relay::{
    HostMirror, PaneFacet, RelayEngine, collect_active_sessions, ordered_projects, to_relay_project,
};
use mt_service::store::{ConfigSection, ProjectState, StoreEvent};
use mt_service::terminal_session::{
    PreparedLaunch, SessionConfig, SessionEvent, SessionStart, TerminalSession,
};
use mt_terminal::TerminalPalette;

fn test_data_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "mt-service-headless-{tag}-{}-{nanos}",
        std::process::id()
    ))
}

fn echo_exit_spec(marker: &str) -> PtySpawn {
    #[cfg(windows)]
    let (program, args) = (
        "cmd.exe".to_string(),
        vec!["/C".into(), format!("echo {marker}")],
    );
    #[cfg(not(windows))]
    let (program, args) = (
        "/bin/sh".to_string(),
        vec!["-c".into(), format!("printf '{marker}\\n'")],
    );
    PtySpawn {
        program,
        args,
        cwd: Some(std::env::temp_dir().to_string_lossy().into_owned()),
        env: Vec::new(),
        rows: 24,
        cols: 80,
    }
}

/// 渲染视图热插拔（模拟关窗释放视图、底层会话继续运行、重开窗重新附着）：
/// 无任何 GPUI 窗口参与，PTY 输出持续落入 VT 状态机，完整内容与退出码均无损收敛。
#[test]
fn 无头终端会话在视图卸载与重新附着期间持续运行() {
    let ai = AiBridge::for_git_test(test_data_dir("detach-reattach"));
    let spec = echo_exit_spec("SERVICE_DETACH_REATTACH_OK");
    let (session, mut events) = TerminalSession::start(SessionConfig {
        pty_id: 42,
        start: SessionStart::Pty(Box::new(move || {
            Ok(PreparedLaunch {
                spec,
                ssh_password: None,
                resume_cwd: None,
            })
        })),
        user_env: Vec::new(),
        scrollback: 1_000,
        remote: false,
        palette: TerminalPalette::default(),
        osc52_write: false,
        osc52_read: false,
        ai,
    });

    // 模拟第一个窗口的 TerminalPane 挂载后再销毁（drop redraw 接收端）
    let first_view_rx = session.subscribe_redraw();
    drop(first_view_rx);

    // 底层会话继续跑完并上报退出码
    let rt = mt_remote::shared_runtime_handle().expect("共享 tokio 运行时可用");
    let settled = rt.block_on(async {
        let mut exit_code = None;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), events.next()).await {
                Ok(Some(SessionEvent::Exited(code))) => {
                    exit_code = Some(code);
                    break;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) => {}
            }
        }
        exit_code
    });

    // 模拟第二个窗口重新打开并附着到同一条后端会话
    let _second_view_rx = session.subscribe_redraw();
    let screen = session.emulator().screen_snapshot(50);
    let text: String = screen
        .lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|s| s.text.as_str())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");

    assert_eq!(settled, Some(Some(0)), "无头 PTY 应正常退出并返回 0");
    assert!(
        text.contains("SERVICE_DETACH_REATTACH_OK"),
        "重挂视图后应完整读到离线期间的终端画面: {text:?}"
    );

    session.shutdown();
}

/// 无头状态下应用状态模型、AI 通知状态机与移动端中转引擎全链路协同。
#[test]
fn 无头状态模型与移动端中转引擎全链路协同() {
    let dir = test_data_dir("relay-collab");
    let ai = AiBridge::for_git_test(dir.clone());
    let (mut engine, _signals) = RelayEngine::new(ai, dir.join("uploads"));

    // 1. 构造配置与项目布局状态
    let config = AppConfig {
        projects: vec![ProjectConfig::new("proj-1", "核心服务", "D:/repo/core")],
        ..Default::default()
    };
    let mut pane = PaneState::new("pwsh");
    pane.pty_id = Some(7);
    pane.status = PaneStatus::AiWorking;
    pane.custom_title = Some("Claude".into());
    let pane_id = pane.id.clone();

    let mut project_state = ProjectState::new();
    let panel = ProjectPanel::new(SplitNode::leaf(pane));
    project_state.active_panel_id = Some(panel.id.clone());
    project_state.panels.push(panel);

    // 2. 刷新跨线程中转镜像（直挂无头 TerminalEmulator，不依赖任何 GUI 视图）
    let emulator = std::sync::Arc::new(mt_terminal::TerminalEmulator::new(
        mt_terminal::TermSize::new(80, 24),
    ));
    emulator.advance(b"\x1b[?2004h"); // 开启 bracketed paste

    let mut projects_map = HashMap::new();
    projects_map.insert("proj-1".into(), to_relay_project(&config.projects[0]));
    let mut live_ptys = HashSet::from([7]);
    let mut live_sessions = HashMap::new();
    let mut pane_sessions = HashMap::new();
    collect_active_sessions(
        project_state.all_panes(),
        &mut live_sessions,
        &mut pane_sessions,
    );
    let mut emulators = HashMap::new();
    emulators.insert(7, emulator.clone());
    engine.replace_mirror(HostMirror {
        launchers: Vec::new(),
        projects: projects_map,
        live_ptys: std::mem::take(&mut live_ptys),
        emulators,
        live_sessions,
        pane_sessions,
    });

    // 3. 首次快照同步：工作中的 AI pane 进快照；重复同内容被去重拦截
    let ordered = ordered_projects(&config);
    let make_facets = |state: &ProjectState, tracker: &DoneTracker| {
        let mut map = HashMap::new();
        let facets = state
            .all_panes()
            .into_iter()
            .map(|p| PaneFacet {
                id: p.id.clone(),
                title: p.label().to_string(),
                status: p.status,
                pty_id: p.pty_id,
                attention: p.attention,
                done_seq: tracker.completion_count(&p.id),
                session_kind: None,
                driver: None,
            })
            .collect();
        map.insert("proj-1".to_string(), facets);
        map
    };

    let mut done_tracker = DoneTracker::default();
    let facets_working = make_facets(&project_state, &done_tracker);
    assert!(engine.sync_snapshot(&ordered, &facets_working), "首轮必推");
    assert!(
        !engine.sync_snapshot(&ordered, &facets_working),
        "内容未变应被去重挡住"
    );

    // 4. AI 任务完成（AiWorking → AiIdle）：触发提醒计划 + done_seq 递增 + 打破快照去重
    project_state.pane_mut(&pane_id).unwrap().status = PaneStatus::AiIdle;
    let plan = done_tracker.apply(
        &StatusTransition {
            pane_id: &pane_id,
            old_status: PaneStatus::AiWorking,
            new_status: PaneStatus::AiIdle,
            old_attention: false,
            cause: Some("Stop"),
            window_focused: false,
            pane_focused: false,
            project_active: false,
        },
        &NotifyPrefs {
            sound: true,
            flash: true,
            popup: true,
            remote: true,
        },
    );
    assert_eq!(plan.toast, Some(ToastKind::Completion));
    assert!(plan.sound && plan.flash && plan.remote.is_some());
    assert_eq!(done_tracker.completion_count(&pane_id), 1);

    let facets_done = make_facets(&project_state, &done_tracker);
    assert!(
        engine.sync_snapshot(&ordered, &facets_done),
        "状态与 done_seq 变化应打破去重重新推送"
    );

    // 5. 事件过滤口径验证：OSC 标题热路径静默且不惊动中转，状态/中转配置才放行
    assert!(StoreEvent::PaneTitleChanged.is_silent());
    assert!(!StoreEvent::PaneTitleChanged.touches_relay_sync());
    assert!(StoreEvent::PaneStatusChanged.touches_relay_sync());
    assert!(StoreEvent::Config(ConfigSection::MobileRelay).touches_relay_sync());
}
