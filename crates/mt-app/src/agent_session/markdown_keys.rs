//! 输入框的 Markdown 行键（R1#41，orca `applyMarkdownKey`）：纯逻辑在
//! `mt_app_core::agent_session::markdown_line_edits`，这里只负责读输入框、写回替换与选区。
//!
//! 键位怎么到这里（gpui-component 的 Textarea 在 "Input" 上下文里把这些键绑成动作，处理完不再
//! 冒泡，所以都在输入卡的捕获阶段截）：
//! - Enter：应用快捷键 `AgentComposerSend` → `handle_composer_enter_action`，发送前先问这里；
//! - Shift+Enter：Textarea 的 `Enter { shift: true }`，捕获阶段截下（续写列表 / 代码块换行）；
//! - Tab / Shift+Tab：`IndentInline` / `OutdentInline`；
//! - ↓ / →：`MoveDown` / `MoveRight`（草稿末尾的闭合围栏上跳到块下面）。

use gpui::{Context, EntityInputHandler as _, Window};
use mt_app_core::agent_session::{MarkdownKey, markdown_key_edit};

use super::AgentSessionView;

impl AgentSessionView {
    /// 主输入框按下一个行键：命中 Markdown 行键就改写草稿并返回 `true`（按键到此为止），
    /// 否则返回 `false`，按键照常（发送 / 普通换行 / 移光标）。补全菜单开着、输入法组字中都不管。
    pub(super) fn try_markdown_key(
        &mut self,
        key: MarkdownKey,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.completion.is_some() {
            return false;
        }
        let composing = self
            .composer_input
            .update(cx, |inp, cx| inp.marked_text_range(window, cx))
            .is_some();
        if composing {
            return false;
        }
        let (text, range) = {
            let inp = self.composer_input.read(cx);
            (inp.value().to_string(), inp.selected_range())
        };
        let Some(edit) = markdown_key_edit(&text, range.start, range.end, key, shift) else {
            return false;
        };
        self.composer_input.update(cx, |inp, cx| {
            // 从后往前替换，前面的偏移不受影响
            for change in edit.changes.iter().rev() {
                inp.set_selected_range(change.from..change.to, cx);
                inp.replace(change.text.clone(), window, cx);
            }
            let (start, end) = edit.selection;
            inp.set_selected_range(start..end, cx);
        });
        self.schedule_draft_save(cx);
        cx.notify();
        true
    }
}
