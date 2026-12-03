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

/// 构造「打开某台桌面上某个 pane」的原生深链（系统通知的点击目标）。
///
/// 内层直接用规范化后的 WS 端点（[`normalize_relay_endpoint`] 认 `ws/wss` 并剥掉 `/ws/mobile`），
/// 解析回来的 `relay_ws_url` 与本地存储键逐字一致，不必经过展示串反推 scheme 与子路径。
/// 不带配对码：按 [`parse_pairing_link`] 的口径只会切到本机已保存的桌面，不会触发配对确认。
pub fn pane_open_link(relay_ws_url: &str, desktop_id: &str, pane_id: &str) -> String {
    let inner = format!("{relay_ws_url}?desktop={desktop_id}#pane={pane_id}");
    let encoded: String = url::form_urlencoded::byte_serialize(inner.as_bytes()).collect();
    format!("miniterm://open?url={encoded}")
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

/// 解析桌面端生成的配对链接或通知深链（兼容 `http`/`https`/`ws`/`wss` 及原生 `miniterm://` 深链）。
///
/// `miniterm://` 支持两种形态：
/// 1. 包装链接：`miniterm://open?url=<百分号编码的 http/https/ws/wss 配对或通知链接>`（`pair` / `link` host 同理）；
/// 2. 直写中转：`miniterm://<relay-host>[:port][/path]?desktop=...#pair=...`（默认 `wss://`，带 `scheme=http` / `tls=0` 时走 `ws://`）。
pub fn parse_pairing_link(raw: &str) -> Result<ParsedPairingLink, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Relay URL is empty".into());
    }
    let parsed = Url::parse(trimmed).map_err(|e| format!("Invalid URL: {e}"))?;
    if parsed.scheme() == "miniterm" {
        return parse_custom_scheme_link(&parsed);
    }
    parse_standard_link(trimmed, &parsed)
}

fn parse_custom_scheme_link(parsed: &Url) -> Result<ParsedPairingLink, String> {
    let mut wrapped_url: Option<String> = None;
    let mut explicit_http = false;
    let mut outer_desktop: Option<String> = None;
    let mut outer_pair: Option<String> = None;
    let mut outer_pane: Option<String> = None;

    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "url" | "relay" if wrapped_url.is_none() && !v.trim().is_empty() => {
                wrapped_url = Some(v.into_owned());
            }
            "scheme" if v.eq_ignore_ascii_case("http") || v.eq_ignore_ascii_case("ws") => {
                explicit_http = true;
            }
            "tls" if v == "0" || v.eq_ignore_ascii_case("false") => {
                explicit_http = true;
            }
            "insecure" if v == "1" || v.eq_ignore_ascii_case("true") => {
                explicit_http = true;
            }
            "desktop" if outer_desktop.is_none() && is_valid_desktop_id(&v) => {
                outer_desktop = Some(v.into_owned());
            }
            "pair" if outer_pair.is_none() && is_valid_pairing_code(&v) => {
                outer_pair = Some(v.into_owned());
            }
            "pane" if outer_pane.is_none() && is_valid_pane_id(&v) => {
                outer_pane = Some(v.into_owned());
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
                    outer_pair = Some(v.to_string());
                }
                "desktop" if outer_desktop.is_none() && is_valid_desktop_id(v) => {
                    outer_desktop = Some(v.to_string());
                }
                "pane" if is_valid_pane_id(v) => {
                    outer_pane = Some(v.to_string());
                }
                _ => {}
            }
        }
    }

    if let Some(inner_raw) = wrapped_url {
        let inner_trimmed = inner_raw.trim();
        let inner_parsed = Url::parse(inner_trimmed).map_err(|e| format!("Invalid URL: {e}"))?;
        if inner_parsed.scheme() == "miniterm" {
            return Err("Unsupported URL scheme: nested miniterm".into());
        }
        let mut out = parse_standard_link(inner_trimmed, &inner_parsed)?;
        if out.desktop_id.is_none() {
            out.desktop_id = outer_desktop;
        }
        if out.pairing_code.is_none() {
            out.pairing_code = outer_pair;
        }
        if out.pane_id.is_none() {
            out.pane_id = outer_pane;
        }
        return Ok(out);
    }

    let host = parsed
        .host_str()
        .ok_or_else(|| "Relay URL missing host".to_string())?;
    if matches!(host.to_ascii_lowercase().as_str(), "open" | "pair" | "link")
        && parsed.port().is_none()
        && parsed.path().trim_matches('/').is_empty()
    {
        return Err("Invalid URL: miniterm link missing url parameter".into());
    }

    let target_scheme = if explicit_http { "http" } else { "https" };
    let port_part = match parsed.port() {
        Some(p) => format!(":{p}"),
        None => String::new(),
    };
    let host_for_url = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let rebuilt_base = format!(
        "{target_scheme}://{host_for_url}{port_part}{}",
        parsed.path()
    );
    let (relay_ws_url, relay_display_url) = normalize_relay_endpoint(&rebuilt_base)?;

    Ok(ParsedPairingLink {
        relay_ws_url,
        relay_display_url,
        pairing_code: outer_pair,
        desktop_id: outer_desktop,
        pane_id: outer_pane,
    })
}

fn parse_standard_link(trimmed: &str, parsed: &Url) -> Result<ParsedPairingLink, String> {
    let (relay_ws_url, relay_display_url) = normalize_relay_endpoint(trimmed)?;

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
    fn pane_open_link_round_trips_to_same_desktop_key() {
        for ws in [
            "wss://relay.example.com/ws/mobile",
            "ws://192.168.1.5:8080/mt/ws/mobile",
            "wss://relay.example.com:8443/ws/mobile",
        ] {
            let link = pane_open_link(ws, "desk_1", "pane-7");
            assert!(link.starts_with("miniterm://open?url="), "{link}");
            let parsed = parse_pairing_link(&link).expect("should parse own link");
            assert_eq!(parsed.relay_ws_url, ws);
            assert_eq!(parsed.desktop_id.as_deref(), Some("desk_1"));
            assert_eq!(parsed.pane_id.as_deref(), Some("pane-7"));
            assert_eq!(parsed.pairing_code, None, "通知深链绝不能带配对码");
            assert_eq!(
                desktop_storage_key(&parsed.relay_ws_url, "desk_1"),
                desktop_storage_key(ws, "desk_1")
            );
        }
    }

    #[test]
    fn rejects_invalid_scheme_or_empty() {
        assert!(parse_pairing_link("").is_err());
        assert!(parse_pairing_link("ftp://example.com/#pair=AB12").is_err());
        assert!(parse_pairing_link("not a url").is_err());
        assert!(parse_pairing_link("miniterm://open").is_err());
        assert!(parse_pairing_link("miniterm://open?url=miniterm%3A%2F%2Fexample.com").is_err());
    }

    #[test]
    fn parses_miniterm_wrapped_and_direct_deeplinks() {
        let wrapped = parse_pairing_link(
            "miniterm://open?url=http%3A%2F%2F192.168.1.5%3A8080%2Fmt%2F%3Fdesktop%3Ddesk-1%23pane%3Dpane-9",
        )
        .expect("should parse wrapped miniterm link");
        assert_eq!(wrapped.relay_ws_url, "ws://192.168.1.5:8080/mt/ws/mobile");
        assert_eq!(wrapped.relay_display_url, "192.168.1.5:8080/mt");
        assert_eq!(wrapped.desktop_id.as_deref(), Some("desk-1"));
        assert_eq!(wrapped.pane_id.as_deref(), Some("pane-9"));
        assert_eq!(wrapped.pairing_code, None);

        let wrapped_outer_pane = parse_pairing_link(
            "miniterm://pair?url=https%3A%2F%2Frelay.example.com%2F%3Fdesktop%3Dmac&pane=pane-2#pair=AB12",
        )
        .expect("should merge outer params");
        assert_eq!(
            wrapped_outer_pane.relay_ws_url,
            "wss://relay.example.com/ws/mobile"
        );
        assert_eq!(wrapped_outer_pane.desktop_id.as_deref(), Some("mac"));
        assert_eq!(wrapped_outer_pane.pairing_code.as_deref(), Some("AB12"));
        assert_eq!(wrapped_outer_pane.pane_id.as_deref(), Some("pane-2"));

        let direct_tls =
            parse_pairing_link("miniterm://relay.example.com/?desktop=desk-1#pane=pane-7")
                .expect("should parse direct tls miniterm link");
        assert_eq!(direct_tls.relay_ws_url, "wss://relay.example.com/ws/mobile");
        assert_eq!(direct_tls.relay_display_url, "relay.example.com");
        assert_eq!(direct_tls.desktop_id.as_deref(), Some("desk-1"));
        assert_eq!(direct_tls.pane_id.as_deref(), Some("pane-7"));

        let direct_lan =
            parse_pairing_link("miniterm://192.168.1.5:8080/mt/?scheme=http#pair=XYZ9")
                .expect("should parse direct lan miniterm link");
        assert_eq!(
            direct_lan.relay_ws_url,
            "ws://192.168.1.5:8080/mt/ws/mobile"
        );
        assert_eq!(direct_lan.relay_display_url, "192.168.1.5:8080/mt");
        assert_eq!(direct_lan.pairing_code.as_deref(), Some("XYZ9"));
    }
}
