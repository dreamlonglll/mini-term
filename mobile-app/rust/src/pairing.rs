//! 配对二维码链接与深链解析（兼容桌面端 `mobile_relay::pair_url` / `pane_url` 生成的所有形态）。
//!
//! 原生 App 支持同时管理不同中转服务器上的多台桌面端，因此每台桌面端的本地唯一键由
//! 规范化后的中转 WS 地址与 `desktop_id` 共同构成。

use url::Url;

pub const DEFAULT_DESKTOP_ID: &str = "default";

/// 解析后的配对或深链结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPairingLink {
    /// 规范化后的移动端 WebSocket 端点，如 `wss://relay.example.com/ws/mobile`
    pub relay_ws_url: String,
    /// 用于界面展示的精简中转地址，如 `relay.example.com` 或 `192.168.1.5:8080`
    pub relay_display_url: String,
    /// 一次性配对码（来自 `#pair=...` 或 `?pair=...`）
    pub pairing_code: Option<String>,
    /// 目标桌面端标识（来自 `?desktop=...` 或 `#desktop=...`）
    pub desktop_id: Option<String>,
    /// 深链目标 pane（来自 `#pane=...` 或 `?pane=...`）
    pub pane_id: Option<String>,
}

/// 校验 desktopId 是否合法（与中转/PWA 保持一致：`^[A-Za-z0-9_-]{1,64}$`）。
pub fn is_valid_desktop_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// 校验配对码格式（ASCII 字母/数字/连字符，非空）。
fn is_valid_pairing_code(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 128
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// 校验 paneId 格式。
fn is_valid_pane_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 128
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// 构造多中转多桌面端的本地复合唯一键。
pub fn desktop_storage_key(relay_ws_url: &str, desktop_id: &str) -> String {
    format!("{relay_ws_url}::{desktop_id}")
}

/// 将任意中转基础地址（http/https/ws/wss，可带子路径）规范化为移动端 WebSocket 端点和展示串。
pub fn normalize_relay_endpoint(raw: &str) -> Result<(String, String), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Relay URL is empty".into());
    }
    let parsed = Url::parse(trimmed).map_err(|e| format!("Invalid URL: {e}"))?;
    let ws_scheme = match parsed.scheme() {
        "https" | "wss" => "wss",
        "http" | "ws" => "ws",
        other => return Err(format!("Unsupported URL scheme: {other}")),
    };
    let host = parsed
        .host_str()
        .ok_or_else(|| "Relay URL missing host".to_string())?;

    let mut base_path = parsed.path().trim_end_matches('/').to_string();
    if let Some(stripped) = base_path.strip_suffix("/ws/mobile") {
        base_path = stripped.trim_end_matches('/').to_string();
    } else if let Some(stripped) = base_path.strip_suffix("/ws/desktop") {
        base_path = stripped.trim_end_matches('/').to_string();
    }

    let port_part = match parsed.port() {
        Some(p) => format!(":{p}"),
        None => String::new(),
    };
    let host_for_url = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };

    let ws_url = format!("{ws_scheme}://{host_for_url}{port_part}{base_path}/ws/mobile");
    let display = if base_path.is_empty() {
        format!("{host}{port_part}")
    } else {
        format!("{host}{port_part}{base_path}")
    };
    Ok((ws_url, display))
}

/// 解析桌面端生成的配对链接或通知深链。
pub fn parse_pairing_link(raw: &str) -> Result<ParsedPairingLink, String> {
    let trimmed = raw.trim();
    let (relay_ws_url, relay_display_url) = normalize_relay_endpoint(trimmed)?;
    let parsed = Url::parse(trimmed).map_err(|e| format!("Invalid URL: {e}"))?;

    let mut desktop_id: Option<String> = None;
    let mut pairing_code: Option<String> = None;
    let mut pane_id: Option<String> = None;

    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "desktop" if desktop_id.is_none() && is_valid_desktop_id(&v) => {
                desktop_id = Some(v.into_owned());
            }
            "pair" if pairing_code.is_none() && is_valid_pairing_code(&v) => {
                pairing_code = Some(v.into_owned());
            }
            "pane" if pane_id.is_none() && is_valid_pane_id(&v) => {
                pane_id = Some(v.into_owned());
            }
            _ => {}
        }
    }

    if let Some(fragment) = parsed.fragment() {
        for part in fragment.split('&') {
            let Some((k, v)) = part.split_once('=') else {
                continue;
            };
            match k {
                "pair" if is_valid_pairing_code(v) => {
                    pairing_code = Some(v.to_string());
                }
                "desktop" if desktop_id.is_none() && is_valid_desktop_id(v) => {
                    desktop_id = Some(v.to_string());
                }
                "pane" if is_valid_pane_id(v) => {
                    pane_id = Some(v.to_string());
                }
                _ => {}
            }
        }
    }

    Ok(ParsedPairingLink {
        relay_ws_url,
        relay_display_url,
        pairing_code,
        desktop_id,
        pane_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_https_pairing_qr_with_desktop_and_code() {
        let link = parse_pairing_link("https://r.example.com/?desktop=desk-1#pair=AB12-CD34")
            .expect("should parse");
        assert_eq!(link.relay_ws_url, "wss://r.example.com/ws/mobile");
        assert_eq!(link.relay_display_url, "r.example.com");
        assert_eq!(link.desktop_id.as_deref(), Some("desk-1"));
        assert_eq!(link.pairing_code.as_deref(), Some("AB12-CD34"));
        assert_eq!(link.pane_id, None);
    }

    #[test]
    fn parses_lan_http_and_subpath_and_pane_deeplink() {
        let link = parse_pairing_link(
            "  http://192.168.1.5:8080/mt/#desktop=office_pc&pair=XYZ9&pane=pane-7  ",
        )
        .expect("should parse");
        assert_eq!(link.relay_ws_url, "ws://192.168.1.5:8080/mt/ws/mobile");
        assert_eq!(link.relay_display_url, "192.168.1.5:8080/mt");
        assert_eq!(link.desktop_id.as_deref(), Some("office_pc"));
        assert_eq!(link.pairing_code.as_deref(), Some("XYZ9"));
        assert_eq!(link.pane_id.as_deref(), Some("pane-7"));
    }

    #[test]
    fn strips_existing_ws_mobile_suffix_without_duplication() {
        let (ws, display) = normalize_relay_endpoint("wss://relay.local:9443/ws/mobile").unwrap();
        assert_eq!(ws, "wss://relay.local:9443/ws/mobile");
        assert_eq!(display, "relay.local:9443");
    }

    #[test]
    fn rejects_invalid_scheme_or_empty() {
        assert!(parse_pairing_link("").is_err());
        assert!(parse_pairing_link("ftp://example.com/#pair=AB12").is_err());
        assert!(parse_pairing_link("not a url").is_err());
    }
}
