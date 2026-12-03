//! Flutter Rust Bridge 对外导出接口。
//!
//! Flutter 侧通过 `MobileRelayClient`（opaque 句柄）订阅实时状态快照流并派发用户指令，
//! 不直接处理任何 WebSocket / JSON 协议细节。

pub mod types;

use flutter_rust_bridge::frb;

use crate::api::types::{UiParsedLink, UiSavedDesktop, UiState};
use crate::client::MobileClientCore;
use crate::frb_generated::StreamSink;
use crate::pairing::parse_pairing_link;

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
    pub fn subscribe_state(&self, sink: StreamSink<UiState>) {
        self.core.set_listener(Box::new(move |state| {
            let _ = sink.add(state);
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

    /// 发送一条移动端指令（写穿桌面端 PTY）。返回本次 `command_id`；不可发送时返回 None。
    pub async fn send_command(&self, text: String) -> Option<String> {
        self.core.send_command(text).await
    }

    /// 点选作答 AI 提问卡片。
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

    /// 清除当前指令回执提示。
    #[frb(sync)]
    pub fn clear_command_receipt(&self) {
        self.core.clear_command_receipt();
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

    /// 清除最近一次发起会话的错误提示。
    #[frb(sync)]
    pub fn clear_start_error(&self) {
        self.core.clear_start_error();
    }
}

impl Default for MobileRelayClient {
    fn default() -> Self {
        Self::new()
    }
}
