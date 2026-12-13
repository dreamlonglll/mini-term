//! Flutter Rust Bridge 对外导出接口。
//!
//! Flutter 侧通过 `MobileRelayClient`（opaque 句柄）订阅实时状态快照流并派发用户指令，
//! 不直接处理任何 WebSocket / JSON 协议细节。

pub mod types;

use std::sync::Mutex;

use flutter_rust_bridge::frb;

use crate::api::types::{
    UiApprovalAction, UiHistorySession, UiMirrorViewMode, UiParsedLink, UiQuestionAnswerItem,
    UiSavedDesktop, UiState, UiTerminalKey, UiTerminalViewport, UiUploadFileInput,
};
use crate::client::MobileClientCore;
use crate::frb_generated::StreamSink;
use crate::pairing::parse_pairing_link;
use crate::state_elision::{elide_unchanged_rows, SentRows};

/// 预校验配对链接或深链（同步返回解析后的中转地址与配对码信息，供扫码/粘贴 UI 即时反馈）。
#[frb(sync)]
pub fn parse_pairing_url(raw_link: String) -> Result<UiParsedLink, String> {
    parse_pairing_link(&raw_link).map(Into::into)
}

/// 移动端中转客户端句柄（Drop 时自动终止后台 WebSocket 与定时器，热重启无泄漏）。
#[frb(opaque)]
pub struct MobileRelayClient {
    core: MobileClientCore,
}

impl MobileRelayClient {
    #[frb(sync)]
    pub fn new() -> Self {
        Self {
            core: MobileClientCore::new(),
        }
    }

    /// 订阅不可变状态快照流（立即推送当前状态，此后每次变更推送一份）。
    ///
    /// 对话行（`mirror.rows` / `history_preview.rows`）与上一份**成功送达**的同一 pane /
    /// 同一条历史会话完全相同时不重传：行清空并置 `rows_unchanged = true`，Dart 侧用
    /// `mergeElidedState` 沿用上一份行（见 `state_elision` 模块）。每次订阅都从空记忆开始，
    /// 首帧必是完整快照。
    pub fn subscribe_state(&self, sink: StreamSink<UiState>) {
        let sent_rows = Mutex::new(SentRows::default());
        self.core.set_listener(Box::new(move |state| {
            // 回调只在 Actor 任务里串行调用，锁不会争用；万一中毒也沿用里面的记忆继续推送。
            let mut sent = sent_rows.lock().unwrap_or_else(|e| e.into_inner());
            let (outgoing, next) = elide_unchanged_rows(&sent, state);
            // 送达失败时记忆保持不变：它必须始终等于 Flutter 手上最后一份状态的行。
            if sink.add(outgoing).is_ok() {
                *sent = next;
            }
        }));
    }

    /// 启动时从 Flutter 安全存储灌入已配对桌面端列表并自动连接上次活跃设备。
    #[frb(sync)]
    pub fn bootstrap(
        &self,
        saved_desktops: Vec<UiSavedDesktop>,
        active_desktop_key: Option<String>,
    ) {
        self.core.bootstrap(saved_desktops, active_desktop_key);
    }

    /// 扫码或粘贴链接发起配对（也兼容携带 `#pane=` 的深链）。
    pub async fn pair_with_link(&self, raw_link: String) -> Result<(), String> {
        self.core.pair_with_link(raw_link).await
    }

    /// 切换到另一台已配对桌面端。
    #[frb(sync)]
    pub fn switch_desktop(&self, desktop_key: String) {
        self.core.switch_desktop(desktop_key);
    }

    /// 从本机移除一台已配对桌面端。
    #[frb(sync)]
    pub fn remove_desktop(&self, desktop_key: String) {
        self.core.remove_desktop(desktop_key);
    }

    /// 立即重试连接（取消当前退避倒计时）。
    #[frb(sync)]
    pub fn retry_now(&self) {
        self.core.retry_now();
    }

    /// 下拉刷新：在保留主视图的前提下强制重连并重新同步完整快照。
    /// 已连接且有在途 / 排队上传时不拆连接（no-op），避免上传从头重传、待回执指令变「结果未知」。
    #[frb(sync)]
    pub fn refresh_sessions(&self) {
        self.core.refresh_sessions();
    }

    /// App 从后台回到前台时调用；后台时长超过 30 秒则主动探活重连。
    #[frb(sync)]
    pub fn on_app_resumed(&self, background_ms: i64) {
        self.core.on_app_resumed(background_ms);
    }

    /// 打开某个活跃 AI pane 的实时对话镜像并向桌面端订阅。
    #[frb(sync)]
    pub fn open_mirror(&self, pane_id: String, title: String) {
        self.core.open_mirror(pane_id, title);
    }

    /// 关闭当前对话镜像并退订。
    #[frb(sync)]
    pub fn close_mirror(&self) {
        self.core.close_mirror();
    }

    /// 上拉加载更早一页对话历史。
    #[frb(sync)]
    pub fn load_older_mirror(&self) {
        self.core.load_older_mirror();
    }

    /// 发送一条移动端指令（写穿桌面端 PTY），可附带已就绪附件的 `upload_id` 列表。
    /// 有附件时正文允许为空；返回本次 `command_id`，不可发送时返回 None。
    pub async fn send_command(&self, text: String, attachments: Vec<String>) -> Option<String> {
        self.core.send_command(text, attachments).await
    }

    /// 点选作答 AI 提问卡片（单题兼容接口）。
    pub async fn answer_question(
        &self,
        seq: i64,
        question_id: String,
        question_index: u32,
        option_index: u32,
    ) -> bool {
        self.core
            .answer_question(seq, question_id, question_index, option_index)
            .await
    }

    /// 整组提交 AI 提问卡片表单（支持单选、多选与自定义文本；旧桌面/中转下纯单选自动降级）。
    pub async fn answer_question_batch(
        &self,
        seq: i64,
        question_id: String,
        answers: Vec<UiQuestionAnswerItem>,
    ) -> bool {
        self.core
            .answer_question_batch(seq, question_id, answers)
            .await
    }

    /// 响应 PC 原生 GUI 会话的挂起审批卡片（工具权限审批 / 计划审批）。
    pub async fn reply_approval(
        &self,
        request_id: String,
        action: UiApprovalAction,
        reason: Option<String>,
        suggestion_payload: Option<String>,
    ) -> bool {
        self.core
            .reply_approval(request_id, action, reason, suggestion_payload)
            .await
    }

    /// 停止/打断当前 PC 原生 GUI 会话正在运行的回合。
    pub async fn interrupt_session(&self) -> bool {
        self.core.interrupt_session().await
    }

    /// 清除当前指令回执提示。
    #[frb(sync)]
    pub fn clear_command_receipt(&self) {
        self.core.clear_command_receipt();
    }

    /// 在对话视图与实时终端视图之间切换（自动按需订阅 / 退订终端快照流）。
    #[frb(sync)]
    pub fn set_mirror_view_mode(&self, mode: UiMirrorViewMode) {
        self.core.set_mirror_view_mode(mode);
    }

    /// 向当前活跃 AI pane 发送应急特殊按键（不占单槽指令锁，支持连点）。
    pub async fn send_terminal_key(&self, key: UiTerminalKey) -> bool {
        self.core.send_terminal_key(key).await
    }

    /// 订阅流式终端本地模拟器的轻量刷新信号（≤ 30Hz 合并推送 generation，不重传整份 `UiState`）。
    pub fn subscribe_terminal_ticks(&self, sink: StreamSink<i64>) {
        self.core.subscribe_terminal_ticks(Box::new(move |tick| {
            sink.add(tick).is_ok()
        }));
    }

    /// 同步读取流式终端当前视口切片（从当前视口底行往上取至多 `max_rows` 行）。
    #[frb(sync)]
    pub fn terminal_viewport(&self, max_rows: u32) -> Option<UiTerminalViewport> {
        self.core.terminal_viewport(max_rows)
    }

    /// 本地纵向滚动回看缓冲（`lines > 0` 向上翻历史，`lines < 0` 向下回新输出）。
    #[frb(sync)]
    pub fn terminal_scroll(&self, lines: i32) {
        self.core.terminal_scroll(lines);
    }

    /// 本地回看一键回到底部（`display_offset = 0`）。
    #[frb(sync)]
    pub fn terminal_scroll_to_bottom(&self) {
        self.core.terminal_scroll_to_bottom();
    }

    /// 提取整个本地缓冲（回滚 + 当前屏）的纯文本供复制面板使用。
    #[frb(sync)]
    pub fn terminal_text(&self, reflow: bool) -> String {
        self.core.terminal_text(reflow)
    }

    /// 在 alt screen 下将纵向滑动转发给桌面端编码写入 PTY（`lines < 0` 向上，`lines > 0` 向下）。
    pub async fn send_terminal_scroll(&self, lines: i32) -> bool {
        self.core.send_terminal_scroll(lines).await
    }

    /// 重命名会话（空串清除自定义名称，不做乐观更新，等待桌面端结构增量回流）。
    pub async fn rename_pane(&self, pane_id: String, title: String) -> bool {
        self.core.rename_pane(pane_id, title).await
    }

    /// 在指定项目使用指定启动器新开一个 AI 会话。
    pub async fn start_ai_session(
        &self,
        project_id: String,
        project_name: String,
        launcher_id: String,
    ) -> bool {
        self.core
            .start_ai_session(project_id, project_name, launcher_id)
            .await
    }

    /// 在指定项目使用指定驱动新开一个 PC 原生 GUI 会话（Claude Code / Codex / Antigravity）。
    pub async fn start_gui_session(
        &self,
        project_id: String,
        project_name: String,
        driver: String,
    ) -> bool {
        self.core
            .start_gui_session(project_id, project_name, driver)
            .await
    }

    /// 基于历史会话发起继续对话（若该会话此刻正运行中则直接切入其实时镜像）。
    pub async fn resume_ai_session(
        &self,
        project_id: String,
        project_name: String,
        session: UiHistorySession,
    ) -> bool {
        self.core
            .resume_ai_session(project_id, project_name, session)
            .await
    }

    /// 清除最近一次发起/恢复会话的错误提示。
    #[frb(sync)]
    pub fn clear_start_error(&self) {
        self.core.clear_start_error();
    }

    /// 打开指定项目的历史会话列表并向桌面端拉取最新列表。
    #[frb(sync)]
    pub fn open_project_history(&self, project_id: String, project_name: String) {
        self.core.open_project_history(project_id, project_name);
    }

    /// 刷新当前打开项目的历史会话列表。
    #[frb(sync)]
    pub fn refresh_project_history(&self) {
        self.core.refresh_project_history();
    }

    /// 关闭历史会话列表与预览状态。
    #[frb(sync)]
    pub fn close_project_history(&self) {
        self.core.close_project_history();
    }

    /// 打开一条历史会话的只读预览页并请求最近一页正文。
    #[frb(sync)]
    pub fn open_history_preview(
        &self,
        project_id: String,
        project_name: String,
        session: UiHistorySession,
    ) {
        self.core
            .open_history_preview(project_id, project_name, session);
    }

    /// 上拉加载更早一页历史会话正文。
    #[frb(sync)]
    pub fn load_older_history_preview(&self) {
        self.core.load_older_history_preview();
    }

    /// 关闭历史会话预览页，返回历史列表。
    #[frb(sync)]
    pub fn close_history_preview(&self) {
        self.core.close_history_preview();
    }

    /// `@` 文件引用补全：按查询词检索目标 pane 所属项目的文件相对路径。
    #[frb(sync)]
    pub fn request_project_files(&self, pane_id: String, query: String) {
        self.core.request_project_files(pane_id, query);
    }

    /// `/` 技能补全：拉取目标 pane 所属项目与当前 agent 的可用技能列表（同 pane 缓存复用）。
    #[frb(sync)]
    pub fn request_project_skills(&self, pane_id: String, force: bool) {
        self.core.request_project_skills(pane_id, force);
    }

    /// 将选中的本机文件加入指定 pane 的附件上传队列（Rust 按路径流式 256KiB 停等分块上传）。
    #[frb(sync)]
    pub fn add_attachments(&self, pane_id: String, files: Vec<UiUploadFileInput>) {
        self.core.add_attachments(pane_id, files);
    }

    /// 移除指定附件卡片（已向桌面端登记过的自动补发 `UploadCancel`）。
    #[frb(sync)]
    pub fn remove_attachment(&self, pane_id: String, id: String) {
        self.core.remove_attachment(pane_id, id);
    }

    /// 重试上传失败的附件（换新 `upload_id` 整份重传）。
    #[frb(sync)]
    pub fn retry_attachment(&self, pane_id: String, id: String) {
        self.core.retry_attachment(pane_id, id);
    }
}

impl Default for MobileRelayClient {
    fn default() -> Self {
        Self::new()
    }
}
