//! 子代理页签：终端里的会话派到别的 worktree 去干活的子代理，用同一个会话视图**只读**地画它自己的
//! 记录（页签怎么来的见 `store::subagents`）。
//!
//! 与 GUI 会话的差别只有两处，都收在这里：
//!
//! - 内容从哪来（[`SessionSource`]）：不是管理器里的会话，是边长边读的记录文件；
//! - 没有输入框：原位置换成一行，说明走到哪一步了，右边一颗钮回派出它的那个终端。打字、粘贴、拖文件
//!   都没有去处，引用、回到此处、关闭标签这些动作也都不给。

use std::sync::Arc;

use gpui::{
    App, Context, Entity, InteractiveElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _, px,
};
use mt_ai::SubagentPhase;
use mt_app_core::agent_session::{AgentSessionId, AgentThreadState};
use mt_service::agent_session::{AgentSessionManager, SubagentTranscript};
use mt_ui::wave::WaveExt as _;

use crate::i18n::t;
use crate::store::AppStore;
use crate::ui;

use super::AgentSessionView;
use super::composer::composer_gutter_x;
use super::icons::{
    ICON_ARROW_UP_RIGHT, ICON_CHECK, ICON_CIRCLE_ALERT, ICON_CIRCLE_STOP, ICON_EYE, icon,
};
use super::theme::{ChatTokens, ChatTypography};

/// 视图画的内容从哪来。
pub(super) enum SessionSource {
    /// [`AgentSessionManager`] 里的 GUI 会话。
    Managed,
    /// 子代理的记录，只读。
    Subagent(Arc<SubagentTranscript>),
}

impl SessionSource {
    pub fn snapshot(
        &self,
        manager: &AgentSessionManager,
        id: &AgentSessionId,
    ) -> Option<AgentThreadState> {
        match self {
            Self::Managed => manager.snapshot(id),
            Self::Subagent(transcript) => Some(transcript.snapshot()),
        }
    }

    pub fn revision(&self, manager: &AgentSessionManager, id: &AgentSessionId) -> u64 {
        match self {
            Self::Managed => manager.session_revision(id),
            Self::Subagent(transcript) => transcript.revision(),
        }
    }

    pub fn is_read_only(&self) -> bool {
        matches!(self, Self::Subagent(_))
    }
}

impl AgentSessionView {
    /// 子代理页签的视图。在 `AppStore` 自己的更新里建，构造过程不许读它。
    pub fn for_subagent(
        id: AgentSessionId,
        store: Entity<AppStore>,
        manager: Arc<AgentSessionManager>,
        transcript: Arc<SubagentTranscript>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut watch = transcript.watch();
        // 视图没了记录也跟着放掉，`changed` 就返回 false
        cx.spawn_in(window, async move |this, cx| {
            while watch.changed().await {
                let alive = this.update_in(cx, |this, window, cx| {
                    this.on_store_agent_event(true, window, cx)
                });
                if alive.is_err() {
                    return;
                }
            }
        })
        .detach();
        let source = SessionSource::Subagent(transcript);
        Self::with_source(id, store, manager, source, window, cx)
    }

    pub(super) fn snapshot(&self, _cx: &App) -> Option<AgentThreadState> {
        self.source.snapshot(&self.manager, &self.id)
    }

    pub(super) fn revision(&self) -> u64 {
        self.source.revision(&self.manager, &self.id)
    }

    /// 只能看：没有输入框，也没有任何会改动会话的动作。
    pub(super) fn read_only(&self) -> bool {
        self.source.is_read_only()
    }

    /// 还没有内容时的标题与副标题；不是子代理页签返回 `None`（照 GUI 会话的空态）。
    pub(super) fn subagent_empty_words(&self) -> Option<(&'static str, &'static str)> {
        let SessionSource::Subagent(transcript) = &self.source else {
            return None;
        };
        Some(if transcript.is_missing() {
            (
                t("agentSession", "subagentMissingTitle"),
                t("agentSession", "subagentMissingSubtitle"),
            )
        } else {
            (
                t("agentSession", "subagentWaitingTitle"),
                t("agentSession", "subagentWaitingSubtitle"),
            )
        })
    }

    /// 顶替输入框的那一行；不是子代理页签返回 `None`。
    pub(super) fn render_subagent_footer(
        &self,
        state: &AgentThreadState,
        tokens: ChatTokens,
        typo: ChatTypography,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let SessionSource::Subagent(transcript) = &self.source else {
            return None;
        };
        let faint = tokens.text_subtle;
        let phase = transcript.phase();
        let (shape, ink, words) = match phase {
            SubagentPhase::Running => (ICON_EYE, faint, t("agentSession", "rosterStateRunning")),
            SubagentPhase::NeedsYou => (
                ICON_CIRCLE_ALERT,
                ui::color_attention(),
                t("agentSession", "subagentWaitsInMain"),
            ),
            SubagentPhase::Done => (ICON_CHECK, faint, t("agentSession", "rosterStateDone")),
            SubagentPhase::Stopped => (
                ICON_CIRCLE_STOP,
                faint,
                t("agentSession", "rosterStateStopped"),
            ),
            SubagentPhase::Failed => (
                ICON_CIRCLE_ALERT,
                tokens.error,
                t("agentSession", "rosterStateFailed"),
            ),
        };
        let role = self
            .store
            .read(cx)
            .subagent_info(&self.id)
            .and_then(|info| info.agent_type.clone());
        let about = [
            Some(t("agentSession", "subagentReadOnly").to_string()),
            role,
            state.model.clone(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        let to_main = div()
            .id("subagent-to-main")
            .debug_selector(|| "subagent-to-main".into())
            .flex_none()
            .h(px(24.0))
            .px(px(8.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .cursor_pointer()
            .text_color(tokens.text_body)
            .hover(move |s| s.bg(tokens.hover_bg).text_color(tokens.text_strong))
            .wave_rounded(px(6.0))
            .child(t("agentSession", "subagentToMain"))
            .child(icon(ICON_ARROW_UP_RIGHT, 12.0, faint))
            .on_click(cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                let id = this.id.clone();
                this.store
                    .update(cx, |store, cx| store.reveal_subagent_owner(&id, window, cx));
            }));
        let row = div()
            .w_full()
            .when_some(typo.max_width_px, |el, max_w| el.max_w(px(max_w)))
            .pl(px(12.0))
            .pr(px(4.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(tokens.border_card)
            .bg(tokens.task_dock_bg)
            .flex()
            .items_center()
            .gap(px(8.0))
            .text_size(typo.xs_size())
            .text_color(tokens.text_muted)
            .child(icon(shape, 14.0, ink))
            .child(
                div()
                    .flex_none()
                    .max_w(gpui::relative(0.6))
                    .truncate()
                    .when(phase == SubagentPhase::NeedsYou, |el| {
                        el.text_color(tokens.text_strong)
                    })
                    .child(words),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(faint)
                    .child(SharedString::from(about)),
            )
            .child(to_main);
        Some(
            div()
                .debug_selector(|| "subagent-footer".into())
                .flex_none()
                .w_full()
                .flex()
                .justify_center()
                .px(px(composer_gutter_x(self.panel_width_px)))
                .pt(px(8.0))
                .pb(px(10.0))
                .child(row),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use gpui::{AppContext as _, Modifiers, TestAppContext, VisualTestContext};
    use mt_ai::{PaneSubagents, SubagentInfo};
    use mt_app_core::agent_session::TimelineItem;
    use mt_app_core::ai::AiEvent;
    use mt_app_core::subagent_tabs::subagent_session_id;
    use mt_config::{AppConfig, ProjectConfig};

    use super::*;
    use crate::agent_session::STREAM_FLUSH_INTERVAL;
    use crate::agent_session::timeline::{MessageMenuTarget, show_message_context_menu};
    use crate::terminal_area::TerminalArea;
    use crate::tree::{PaneState, SplitNode};

    const PTY: u32 = 7;

    /// 主项目 p(开着主会话的终端)+ worktree 项目 w,子代理的记录写在同一个临时目录里。
    struct Bench {
        dir: PathBuf,
        store: Entity<AppStore>,
        main_pane: String,
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn bench(cx: &mut TestAppContext) -> (Bench, &mut VisualTestContext) {
        cx.background_executor.allow_parking();
        cx.update(gpui_component::init);
        cx.update(crate::toast::init);
        cx.update(crate::menu::init);
        let dir =
            std::env::temp_dir().join(format!("mt-subagent-view-{}", crate::tree::gen_id("t")));
        let worktree = dir.join(".claude/worktrees/agent-a");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(dir.join("bucket/sess/subagents")).unwrap();
        let mut w = ProjectConfig::new("w", "agent-a", worktree.to_string_lossy());
        w.parent_project_id = Some("p".into());
        let config = AppConfig {
            projects: vec![ProjectConfig::new("p", "repo", dir.to_string_lossy()), w],
            ..Default::default()
        };
        let store = cx.new(|cx| AppStore::git_test_store(config, cx));
        cx.update(|cx| AppStore::set_global(store.clone(), cx));
        let mut pane = PaneState::new("pwsh");
        pane.pty_id = Some(PTY);
        let main_pane = pane.id.clone();
        store.update(cx, |s, cx| {
            s.set_test_layout("p", SplitNode::leaf(pane), cx);
            s.set_active_project("p", cx);
        });
        let area_store = store.clone();
        let (_, vcx) = cx.add_window_view(|_, cx| TerminalArea::new(area_store, cx));
        vcx.run_until_parked();
        let bench = Bench {
            dir,
            store,
            main_pane,
        };
        (bench, vcx)
    }

    impl Bench {
        fn transcript(&self, agent_id: &str) -> PathBuf {
            self.dir
                .join(format!("bucket/sess/subagents/agent-{agent_id}.jsonl"))
        }

        fn sub(&self, agent_id: &str, phase: SubagentPhase) -> SubagentInfo {
            SubagentInfo {
                agent_id: agent_id.into(),
                session_id: "sess".into(),
                agent_type: Some("general-purpose".into()),
                description: Some(format!("任务 {agent_id}")),
                cwd: self
                    .dir
                    .join(".claude/worktrees/agent-a")
                    .to_string_lossy()
                    .into_owned(),
                isolated: true,
                transcript: Some(self.transcript(agent_id)),
                phase,
            }
        }

        /// hook 推来一份名册,走 `main.rs` 收事件的那条路。
        fn roster(&self, subagents: Vec<SubagentInfo>, vcx: &mut VisualTestContext) {
            vcx.update(|_, cx| {
                self.store.update(cx, |s, cx| {
                    s.apply_ai_event(
                        AiEvent::Subagents(PaneSubagents {
                            pty_id: PTY,
                            subagents,
                        }),
                        cx,
                    )
                })
            });
            draw(vcx);
        }

        fn view(
            &self,
            agent_id: &str,
            vcx: &VisualTestContext,
        ) -> Option<Entity<AgentSessionView>> {
            self.store.read_with(vcx, |s, _| {
                s.agent_view(&subagent_session_id(PTY, agent_id)).cloned()
            })
        }
    }

    fn draw(vcx: &mut VisualTestContext) {
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
    }

    /// 读记录的是真线程:等到条件成立,期间照常派发回主线程的事件。
    fn wait(
        vcx: &mut VisualTestContext,
        what: &str,
        cond: impl Fn(&mut VisualTestContext) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            // 流式刷新的节流走 gpui 的假时钟
            vcx.executor().advance_clock(STREAM_FLUSH_INTERVAL);
            draw(vcx);
            if cond(vcx) {
                return;
            }
            assert!(Instant::now() < deadline, "等不到:{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn append(path: &Path, line: serde_json::Value) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        writeln!(file, "{line}").unwrap();
    }

    fn prompt(text: &str) -> serde_json::Value {
        serde_json::json!({"type": "user", "uuid": "u1", "timestamp": "2026-12-28T06:00:00.000Z",
            "message": {"role": "user", "content": text}})
    }

    fn says(uuid: &str, text: &str) -> serde_json::Value {
        serde_json::json!({"type": "assistant", "uuid": uuid, "timestamp": "2026-12-28T06:00:05.000Z",
            "message": {"model": "claude-opus-5-6", "stop_reason": "end_turn",
                "content": [{"type": "text", "text": text}]}})
    }

    /// 时间线上此刻画着的助手正文(行投影之后的,不是记录里的)。
    fn replies(view: &Entity<AgentSessionView>, vcx: &VisualTestContext) -> usize {
        view.read_with(vcx, |v, _| {
            v.cached_rows
                .iter()
                .filter(|r| r.message_id().is_some_and(|id| !id.contains("user-")))
                .count()
        })
    }

    #[gpui::test]
    fn 点进worktree看到的是子代理自己的记录_只能看(cx: &mut TestAppContext) {
        let (bench, vcx) = bench(cx);
        let path = bench.transcript("a1");
        append(&path, prompt("把登录页做出来"));
        bench.roster(vec![bench.sub("a1", SubagentPhase::Running)], vcx);
        assert!(bench.view("a1", vcx).is_none(), "没点进去就不读它的记录");
        assert!(vcx.debug_bounds("subagent-footer").is_none());

        vcx.update(|_, cx| {
            bench
                .store
                .update(cx, |s, cx| s.set_active_project("w", cx))
        });
        draw(vcx);
        let view = bench.view("a1", vcx).expect("切过去就建视图");
        wait(vcx, "第一条消息", |vcx| {
            view.read_with(&*vcx, |v, _| !v.cached_rows.is_empty())
        });
        assert!(vcx.debug_bounds("subagent-footer").is_some());
        assert!(
            vcx.debug_bounds("agent-composer-card").is_none(),
            "没有输入框"
        );
        assert_eq!(replies(&view, vcx), 0);

        // 记录长了跟着长;正文就是它自己说的
        append(&path, says("m1", "登录页做好了"));
        wait(vcx, "跟着记录长", |vcx| replies(&view, vcx) == 1);
        let state = view.read_with(&*vcx, |v, cx| v.snapshot(cx)).unwrap();
        assert_eq!(state.title, "任务 a1");
        assert!(matches!(
            state.turns[0].items.last(),
            Some(TimelineItem::AssistantText { markdown, .. }) if markdown == "登录页做好了"
        ));

        // 键盘给它:落在时间线上,打字与粘贴都没有去处,也不存草稿
        vcx.update(|window, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("粘进来".into()));
            let pane = subagent_session_id(PTY, "a1").tracker_id();
            bench
                .store
                .update(cx, |s, cx| s.focus_pane("p", &pane, window, cx));
        });
        draw(vcx);
        vcx.simulate_keystrokes("x ctrl-v end");
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                assert!(v.timeline_focus.is_focused(window));
                v.attach_external_paths(std::slice::from_ref(&path), window, cx);
                assert!(v.attachments.is_empty());
                assert_eq!(v.composer_input.read(cx).value().as_ref(), "");
                assert!(v.draft_save_task.is_none());
            });
        });

        // 右键菜单只剩看得了的:查找、复制
        let menu = vcx.update(|window, cx| {
            let target = MessageMenuTarget {
                author: "assistant",
                raw_text: "登录页做好了".into(),
                message_id: None,
                rewind: Some((1, false)),
                chat_busy: false,
                fork_seq: None,
            };
            let at = gpui::point(px(10.0), px(10.0));
            show_message_context_menu(at, &target, &bench.dir, view.clone(), window, cx);
            crate::menu::open_entries_snapshot(cx).unwrap()
        });
        assert_eq!(
            menu,
            [
                t("agentSession", "copyMessageFull"),
                "---",
                t("agentSession", "findInChat"),
                t("agentSession", "copyContext"),
            ]
        );
        vcx.simulate_keystrokes("escape");
        draw(vcx);

        // 到主会话:切回主项目、停在派出它的那个终端上
        let button = vcx.debug_bounds("subagent-to-main").expect("回主会话的钮");
        vcx.simulate_click(button.center(), Modifiers::none());
        draw(vcx);
        bench.store.read_with(&*vcx, |s, _| {
            assert_eq!(s.active_project_id.as_deref(), Some("p"));
            assert_eq!(s.focused_pane_id.as_deref(), Some(bench.main_pane.as_str()));
        });
    }

    #[gpui::test]
    fn 键盘落空时给看得见的那一页(cx: &mut TestAppContext) {
        let (bench, vcx) = bench(cx);
        // w 自己也开着一个终端,被刚开跑的子代理盖住
        let mut own = PaneState::new("pwsh");
        own.pty_id = Some(8);
        let own_id = own.id.clone();
        vcx.update(|_, cx| {
            bench
                .store
                .update(cx, |s, cx| s.set_test_layout("w", SplitNode::leaf(own), cx))
        });
        bench.roster(vec![bench.sub("a1", SubagentPhase::Running)], vcx);
        vcx.update(|_, cx| {
            bench
                .store
                .update(cx, |s, cx| s.set_active_project("w", cx))
        });
        draw(vcx);
        let visible = |s: &AppStore| s.active_visible_pane().map(|(owner, p)| (owner, p.id));
        bench.store.read_with(&*vcx, |s, _| {
            assert_eq!(s.active_pane_id("w"), Some(own_id.clone()));
            let pane = subagent_session_id(PTY, "a1").tracker_id();
            assert_eq!(visible(s), Some(("p".into(), pane)));
        });
        // 点回自己的终端
        vcx.update(|window, cx| {
            bench
                .store
                .update(cx, |s, cx| s.activate_pane("w", &own_id, window, cx))
        });
        bench.store.read_with(&*vcx, |s, _| {
            assert_eq!(visible(s), Some(("w".into(), own_id.clone())));
        });
    }

    #[gpui::test]
    fn 视图只留最近看过的几个_会话结束全放掉(cx: &mut TestAppContext) {
        let (bench, vcx) = bench(cx);
        let ids: Vec<String> = (0..10).map(|i| format!("s{i}")).collect();
        let subs = |phase| {
            ids.iter()
                .map(|id| bench.sub(id, phase))
                .collect::<Vec<_>>()
        };
        bench.roster(subs(SubagentPhase::Running), vcx);
        vcx.update(|_, cx| {
            bench
                .store
                .update(cx, |s, cx| s.set_active_project("w", cx))
        });
        let show = |id: &str, vcx: &mut VisualTestContext| {
            let pane = subagent_session_id(PTY, id).tracker_id();
            vcx.update(|_, cx| {
                bench
                    .store
                    .update(cx, |s, cx| s.set_linked_front("w", &pane, cx))
            });
            draw(vcx);
            assert!(bench.view(id, vcx).is_some(), "{id} 正显示着");
        };
        for id in &ids[..8] {
            show(id, vcx);
        }
        // 回头看一眼最早的那个:它变成最近的,之后放掉的是第二个
        show("s0", vcx);
        show("s8", vcx);
        assert!(bench.view("s0", vcx).is_some());
        assert!(bench.view("s1", vcx).is_none());
        show("s1", vcx);

        // 没有记录文件:跑完之后说明找不到
        let last = bench.view("s1", vcx).unwrap();
        bench.roster(subs(SubagentPhase::Done), vcx);
        wait(vcx, "说明找不到记录", |vcx| {
            last.read_with(&*vcx, |v, _| {
                v.subagent_empty_words().unwrap().0 == t("agentSession", "subagentMissingTitle")
            })
        });
        assert!(vcx.debug_bounds("agent-empty-title").is_some());

        let weak = last.downgrade();
        drop(last);
        bench.roster(Vec::new(), vcx);
        assert!(bench.view("s1", vcx).is_none());
        assert!(weak.upgrade().is_none(), "页签撤掉,视图跟着释放");
        assert!(vcx.debug_bounds("subagent-footer").is_none());
    }
}
