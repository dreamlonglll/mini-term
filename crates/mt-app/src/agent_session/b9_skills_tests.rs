//! B9 技能加载状态（R1#24）的视图测试：`/` 与 `$` 菜单里的「Loading skills…」、
//! 「Couldn't load skills」+ Retry、「Checking for new skills…」与三种空文案。
//!
//! 技能扫描换成测试一次次放行的假扫描（`AgentSessionManager::set_skill_scanner`），不碰真实家目录。

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Entity, Focusable as _, px};
use mt_app_core::agent_session::{
    AgentDriverKind, AgentSessionId, PermissionMode, PickerEmptyText, SkillMenuStatusRow,
    SkillOption, SkillPickerStatus,
};
use mt_service::agent_session::{AgentSessionManager, CreateSessionRequest, SkillScanner};

use super::{AgentSessionView, CompletionGroup, CompletionKind, CompletionPopup};
use crate::store::AppStore;

type ScanGate = mpsc::Sender<Option<Vec<SkillOption>>>;

fn skill(name: &str) -> SkillOption {
    SkillOption {
        name: name.into(),
        description: format!("{name} skill"),
        scope: "project".into(),
        ..Default::default()
    }
}

/// 装配一个会话视图；技能扫描每次都等测试放行一个结果（`None` = 扫描任务 panic）。
fn open_view(
    cx: &mut gpui::TestAppContext,
    driver: AgentDriverKind,
) -> (
    Entity<AgentSessionView>,
    &mut gpui::VisualTestContext,
    Arc<AgentSessionManager>,
    AgentSessionId,
    ScanGate,
) {
    cx.background_executor.allow_parking();
    cx.update(gpui_component::init);
    cx.update(crate::toast::init);
    cx.update(crate::menu::init);
    cx.update(crate::hotkeys::bind_keys);
    let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
    cx.update(|cx| AppStore::set_global(store.clone(), cx));
    let mgr = store.read_with(cx, |s, _| s.agent_manager());

    let (tx, rx) = mpsc::channel::<Option<Vec<SkillOption>>>();
    let rx = Arc::new(Mutex::new(rx));
    let scanner: SkillScanner = Arc::new(move |_, _| {
        // 先放开锁再 panic，免得把接收端毒掉
        let next = rx.lock().unwrap().recv().unwrap_or(Some(Vec::new()));
        next.unwrap_or_else(|| panic!("假扫描：模拟扫描崩溃"))
    });
    mgr.set_skill_scanner(scanner);

    let created = mgr.create_session(CreateSessionRequest {
        project_id: "p1".into(),
        driver,
        cwd: std::env::temp_dir(),
        worktree_branch: None,
        model: None,
        effort: None,
        permission_mode: PermissionMode::Manual,
        warm_connect: false,
        ephemeral: true,
    });
    let id = created.id.clone();
    let (view, vcx) = cx.add_window_view(|window, cx| {
        AgentSessionView::new(created.id.clone(), store.clone(), mgr.clone(), window, cx)
    });
    vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
    (view, vcx, mgr, id, tx)
}

fn wait_status(mgr: &AgentSessionManager, id: &AgentSessionId, want: SkillPickerStatus) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while mgr.skill_picker_status(id) != want {
        assert!(
            Instant::now() < deadline,
            "等 {want:?} 超时，现在是 {:?}",
            mgr.skill_picker_status(id)
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn draw(vcx: &mut gpui::VisualTestContext) {
    for _ in 0..2 {
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
    }
}

/// 在输入框里打字（光标放末尾）并重算补全菜单，同真机 `InputEvent::Change` 那条路。
fn type_text(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>, text: &str) {
    let text = text.to_string();
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.composer_input.update(cx, |inp, cx| {
                inp.set_value(text.clone(), window, cx);
                inp.set_selected_range(text.len()..text.len(), cx);
            });
            v.focus_composer(window, cx);
            v.refresh_completion(window, cx);
        });
    });
    draw(vcx);
}

/// 目录在后台变了之后重算一次菜单并重画（真机由管理器事件走 `on_store_agent_event`；测试里的视图
/// 不挂在 pane 上、算不上「显示着」，那条路会只标脏）。
fn recompute(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>) {
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.refresh_completion(window, cx);
            cx.notify();
        })
    });
    draw(vcx);
}

fn popup(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>) -> CompletionPopup {
    view.read_with(&*vcx, |v, _| v.completion.clone())
        .expect("补全菜单开着")
}

/// 首次加载：`/` 菜单照列命令，Skills 标题下一行「Loading skills…」，不给空文案、Enter 不被吞；
/// 扫完列出技能，状态行消失。打开菜单时让管理器重扫（在跑时合并成收尾后补扫一次）。
#[gpui::test]
fn r1_24_首次加载显示加载中_扫完列出技能(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id, gate) = open_view(cx, AgentDriverKind::ClaudeStream);
    assert_eq!(mgr.skill_picker_status(&id), SkillPickerStatus::Loading);

    type_text(vcx, &view, "/");
    let p = popup(vcx, &view);
    assert_eq!(p.kind, CompletionKind::Command);
    assert!(
        p.items
            .iter()
            .all(|it| it.group == Some(CompletionGroup::Commands)),
        "加载中只有命令"
    );
    assert_eq!(p.skill_menu.status_row, Some(SkillMenuStatusRow::Loading));
    assert_eq!(p.skill_menu.empty, None);
    assert!(!p.loading, "技能加载中不算文件那种加载：Enter 照常");
    assert!(
        super::completion_shows_group_headers(&p),
        "命令与技能状态行都在：画分组标题"
    );
    assert_eq!(
        super::completion_child_index(&p, 0),
        1,
        "首条命令在 Commands 标题下"
    );
    assert!(vcx.debug_bounds("agent-skills-loading").is_some());

    // 建会话那次 + 打开菜单要的补扫
    gate.send(Some(vec![skill("tdd")])).unwrap();
    gate.send(Some(vec![skill("tdd"), skill("review")]))
        .unwrap();
    wait_status(&mgr, &id, SkillPickerStatus::Ready { checking: false });
    recompute(vcx, &view);
    let p = popup(vcx, &view);
    assert_eq!(p.skill_menu.status_row, None);
    assert_eq!(p.skill_menu.empty, None);
    let mut skills: Vec<_> = p
        .items
        .iter()
        .filter(|it| it.group == Some(CompletionGroup::Skills))
        .map(|it| it.label.clone())
        .collect();
    skills.sort();
    assert_eq!(skills, vec!["review".to_string(), "tdd".to_string()]);
    assert!(vcx.debug_bounds("agent-skills-loading").is_none());
}

/// 扫描失败、手上没有目录：「Couldn't load skills」+ Retry；点 Retry 回到加载中并重扫，扫成了列出技能，
/// 焦点留在输入框。查询词滤掉了全部命令，状态行就在菜单顶上（否则排在一长串命令之后，要往下滚）。
#[gpui::test]
fn r1_24_扫描失败显示重试_点重试回到加载中再列出(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id, gate) = open_view(cx, AgentDriverKind::AgyAcp);
    type_text(vcx, &view, "/dep");
    // 建会话那次与打开菜单要的补扫都失败
    gate.send(None).unwrap();
    gate.send(None).unwrap();
    wait_status(&mgr, &id, SkillPickerStatus::Failed);
    recompute(vcx, &view);
    let p = popup(vcx, &view);
    assert_eq!(p.skill_menu.status_row, Some(SkillMenuStatusRow::Failed));
    assert_eq!(p.skill_menu.empty, None, "失败时不给空文案");
    assert!(vcx.debug_bounds("agent-skills-failed").is_some());
    let retry = vcx
        .debug_bounds("agent-skills-retry")
        .expect("Retry 钮画出来了");

    vcx.simulate_click(retry.center(), gpui::Modifiers::none());
    draw(vcx);
    assert_eq!(mgr.skill_picker_status(&id), SkillPickerStatus::Loading);
    let p = popup(vcx, &view);
    assert_eq!(p.skill_menu.status_row, Some(SkillMenuStatusRow::Loading));
    assert!(vcx.debug_bounds("agent-skills-retry").is_none());
    let focused = vcx.update(|window, cx| {
        view.read(cx)
            .composer_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    });
    assert!(focused, "点 Retry 后焦点留在输入框");

    gate.send(Some(vec![skill("deploy")])).unwrap();
    wait_status(&mgr, &id, SkillPickerStatus::Ready { checking: false });
    recompute(vcx, &view);
    let p = popup(vcx, &view);
    assert_eq!(p.skill_menu.status_row, None);
    assert!(p.items.iter().any(|it| it.label == "deploy"));
}

/// 目录就绪后没有匹配：`/` 菜单是「No matching commands or skills」；重开菜单的重扫跑满 150ms 才换成
/// 「Checking for new skills…」+ 转圈，重扫结束后再留 250ms。
#[gpui::test]
fn r1_24_空结果文案_查新技能跑满150ms才显示_结束后留250ms(
    cx: &mut gpui::TestAppContext,
) {
    let (view, vcx, mgr, id, gate) = open_view(cx, AgentDriverKind::ClaudeStream);
    gate.send(Some(Vec::new())).unwrap();
    wait_status(&mgr, &id, SkillPickerStatus::Ready { checking: false });

    // 打开菜单：重扫开始（卡在假扫描里），还没到 150ms
    type_text(vcx, &view, "/zzzqqq");
    assert_eq!(
        mgr.skill_picker_status(&id),
        SkillPickerStatus::Ready { checking: true }
    );
    let p = popup(vcx, &view);
    assert!(p.items.is_empty());
    assert_eq!(p.skill_menu.status_row, None);
    assert_eq!(
        p.skill_menu.empty,
        Some(PickerEmptyText::NoCommandsOrSkills)
    );
    assert!(vcx.debug_bounds("agent-completion-empty").is_some());

    vcx.executor().advance_clock(Duration::from_millis(150));
    draw(vcx);
    let p = popup(vcx, &view);
    assert_eq!(p.skill_menu.empty, Some(PickerEmptyText::CheckingSkills));
    assert!(p.skill_menu.empty_busy());

    // 重扫结束：还留 250ms
    gate.send(Some(Vec::new())).unwrap();
    wait_status(&mgr, &id, SkillPickerStatus::Ready { checking: false });
    recompute(vcx, &view);
    assert_eq!(
        popup(vcx, &view).skill_menu.empty,
        Some(PickerEmptyText::CheckingSkills)
    );
    vcx.executor().advance_clock(Duration::from_millis(250));
    draw(vcx);
    assert_eq!(
        popup(vcx, &view).skill_menu.empty,
        Some(PickerEmptyText::NoCommandsOrSkills)
    );

    // 同一个触发词里接着打字：不再重扫
    type_text(vcx, &view, "/zzzqqqx");
    assert_eq!(
        mgr.skill_picker_status(&id),
        SkillPickerStatus::Ready { checking: false }
    );
}

/// `$` 菜单（Codex）只列技能：没有匹配时是「No matching skills」。
#[gpui::test]
fn r1_24_技能菜单没有匹配时是no_matching_skills(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id, gate) = open_view(cx, AgentDriverKind::CodexAppServer);
    gate.send(Some(vec![skill("pdf")])).unwrap();
    wait_status(&mgr, &id, SkillPickerStatus::Ready { checking: false });

    type_text(vcx, &view, "use $zzzqqq");
    let p = popup(vcx, &view);
    assert_eq!(p.kind, CompletionKind::Skill);
    assert!(p.items.is_empty());
    assert_eq!(p.skill_menu.empty, Some(PickerEmptyText::NoSkills));
    assert!(!super::completion_shows_group_headers(&p));
    assert!(vcx.debug_bounds("agent-completion-empty").is_some());

    type_text(vcx, &view, "use $pd");
    let p = popup(vcx, &view);
    assert_eq!(p.skill_menu.empty, None);
    assert!(p.items.iter().any(|it| it.label == "pdf"));
    // 放掉打开 `$` 菜单要的那次重扫
    gate.send(Some(vec![skill("pdf")])).unwrap();
}
