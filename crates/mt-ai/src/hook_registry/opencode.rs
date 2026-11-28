//! OpenCode 的 mini-term 插件注册/卸载。
//!
//! OpenCode 会自动发现 `~/.config/opencode/plugins/` 下的 `.ts` 文件，所以注册就是
//! 写一份自包含的插件源码，卸载就是删掉它；不需要改 opencode.json(c)。
//! 插件把 hook 事件 POST 到本地 hook server，并把会话导出成 JSONL 供移动端镜像。

use super::*;

pub(super) const OPENCODE_EXTENSION_SOURCE: &str = include_str!("../../assets/miniterm-opencode.ts");

/// 插件上报给 hook server 的事件名（PascalCase，与 Claude 同名）。
pub(super) const OPENCODE_HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "Stop",
    "StopFailure",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
];

const PLUGIN_FILE: &str = "miniterm.ts";
const MARKER: &str = "const AGENT = \"opencode\"";

pub(super) fn opencode_plugin_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".config").join("opencode").join("plugins"))
}

pub(super) fn opencode_plugin_path() -> Option<PathBuf> {
    opencode_plugin_dir().map(|d| d.join(PLUGIN_FILE))
}

fn owns(content: &str) -> bool {
    content.contains(MARKER)
}

pub(super) fn registered_opencode_events() -> std::collections::HashSet<String> {
    let mut set = std::collections::HashSet::new();
    let Some(path) = opencode_plugin_path() else {
        return set;
    };
    let Ok(content) = std::fs::read_to_string(path) else {
        return set;
    };
    if !owns(&content) {
        return set;
    }
    for event in OPENCODE_HOOK_EVENTS {
        if content.contains(&format!("\"{}\"", event)) {
            set.insert((*event).to_string());
        }
    }
    set
}

pub(super) fn register_opencode_hooks() -> Result<String, String> {
    let dir = opencode_plugin_dir().ok_or_else(|| "无法获取 home 目录".to_string())?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建 plugins 目录失败: {}", e))?;
    let path = dir.join(PLUGIN_FILE);
    if let Ok(content) = std::fs::read_to_string(&path) {
        if owns(&content) && content == OPENCODE_EXTENSION_SOURCE {
            return Ok(format!("OpenCode: 插件已是最新 ({} 个事件)", OPENCODE_HOOK_EVENTS.len()));
        }
    }
    crate::util::atomic_write(&path, OPENCODE_EXTENSION_SOURCE.as_bytes())
        .map_err(|e| format!("写入 OpenCode 插件失败: {}", e))?;
    Ok(format!(
        "OpenCode: 插件已写入 ~/.config/opencode/plugins/{} ({} 个事件)",
        PLUGIN_FILE,
        OPENCODE_HOOK_EVENTS.len()
    ))
}

pub(super) fn unregister_opencode_hooks() -> Result<String, String> {
    let Some(path) = opencode_plugin_path() else {
        return Ok("OpenCode: 未发现 mini-term 插件，无需卸载".to_string());
    };
    if !path.is_file() {
        return Ok("OpenCode: 未发现 mini-term 插件，无需卸载".to_string());
    }
    let content = std::fs::read_to_string(&path).unwrap_or_default();
    if !owns(&content) {
        return Ok("OpenCode: 该文件不是 mini-term 插件，未删除".to_string());
    }
    std::fs::remove_file(&path).map_err(|e| format!("删除 OpenCode 插件失败: {}", e))?;
    Ok("OpenCode: 已移除 mini-term 插件".to_string())
}

pub(super) fn remove_opencode_entries_at(path: &std::path::Path) -> Result<usize, String> {
    let Ok(content) = std::fs::read_to_string(path) else {
        return Ok(0);
    };
    if !owns(&content) {
        return Ok(0);
    }
    std::fs::remove_file(path).map_err(|e| format!("删除 OpenCode 插件失败: {}", e))?;
    Ok(1)
}

/// 启动期自愈：注册过且文件内容与当前模板不同时整份重写。
pub fn sync_opencode_hooks_if_registered() {
    let registered = registered_opencode_events();
    if registered.is_empty() {
        return;
    }
    if let Err(e) = register_opencode_hooks() {
        tracing::warn!("[hook-registry] OpenCode 插件自愈失败: {}", e);
    }
}
