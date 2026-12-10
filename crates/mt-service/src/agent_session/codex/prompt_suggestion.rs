//! Codex 的提示建议（R1#42，orca `codex-composer-predictions.ts`）：回合正常结束后发一次
//! `thread/sample`，回包的 `text` 就是 Codex 猜的下一句。
//!
//! - 只问活着的进程，不为一条建议拉起 app-server；
//! - Codex 0.164 之前没有这个方法（`-32600 unknown variant`），被拒后这个进程不再问；
//! - Codex 自己把一次采样限在 30s 内，这里多等一点，只兜「回包永远不来」。

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Result;
use mt_app_core::agent_session::{
    PromptSuggestion, codex_sample_params, is_codex_method_refusal, parse_codex_sample,
};

use super::{CodexProcess, CodexServerPool};

const SAMPLE_TIMEOUT: Duration = Duration::from_secs(45);

impl CodexServerPool {
    async fn live_process(&self) -> Option<Arc<CodexProcess>> {
        self.proc
            .lock()
            .await
            .as_ref()
            .filter(|p| p.is_alive())
            .cloned()
    }

    /// 问 Codex 猜一句下一条消息；进程没活着、不支持、没猜出来都是 `Ok(None)`。
    pub async fn sample_prompt_suggestion(
        &self,
        thread_id: &str,
        turn_id: &str,
    ) -> Result<Option<PromptSuggestion>> {
        let Some(proc_arc) = self.live_process().await else {
            return Ok(None);
        };
        if proc_arc.sample_unsupported.load(Ordering::SeqCst) {
            return Ok(None);
        }
        match proc_arc
            .request_with_timeout(
                "thread/sample",
                codex_sample_params(thread_id, turn_id),
                SAMPLE_TIMEOUT,
            )
            .await
        {
            Ok(res) => Ok(parse_codex_sample(&res)),
            Err(err) => {
                if is_codex_method_refusal(&format!("{err:#}")) {
                    proc_arc.sample_unsupported.store(true, Ordering::SeqCst);
                    return Ok(None);
                }
                Err(err)
            }
        }
    }
}
