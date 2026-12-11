//! 版本自检与 GitHub release 查询。
//!
//! **与 UI 无关**:这里只有语义版本比较、频道过滤与 GitHub API 调用。
//! 两个消费方 —— `main.rs` 的启动自检([`newer_release`])与设置面板 about
//! 页的手动检查([`fetch_latest_release`])—— 共用同一套判据。
//!
//! 网络调用([`fetch_releases`] / [`fetch_latest_release`])经共享异步 HTTP 客户端
//! 跑在 `mt-async-io` 运行时上,调用方在后台任务中 `.await` 即可。

use mt_i18n::{t, tr};

/// 语义版本比较(原版 `src/utils/updateChecker.ts:11-19` 只做主干数值比较;
/// v1.0.0-beta 起 tag 带预发布段,这里按 SemVer 补齐精度):
/// 去掉前导 `v`,`+` 后的 build metadata 不参与排序;主干按 `.` 分段数值比较,
/// 缺段按 0;主干相同时无预发布段 > 有预发布段(`1.0.0 > 1.0.0-beta`),
/// 两侧都有则交给 [`compare_prerelease`]。
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    fn parse(s: &str) -> (Vec<u64>, Option<&str>) {
        let s = s.trim().trim_start_matches(['v', 'V']);
        let s = s.split('+').next().unwrap_or(s);
        let (core, pre) = match s.split_once('-') {
            Some((core, pre)) => (core, (!pre.is_empty()).then_some(pre)),
            None => (s, None),
        };
        let nums = core
            .split('.')
            .map(|seg| {
                seg.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
                    .parse()
                    .unwrap_or(0)
            })
            .collect();
        (nums, pre)
    }
    let ((a_num, a_pre), (b_num, b_pre)) = (parse(a), parse(b));
    for i in 0..a_num.len().max(b_num.len()) {
        let l = a_num.get(i).copied().unwrap_or(0);
        let r = b_num.get(i).copied().unwrap_or(0);
        if l != r {
            return l.cmp(&r);
        }
    }
    match (a_pre, b_pre) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (Some(_), None) => std::cmp::Ordering::Less,
        (Some(l), Some(r)) => compare_prerelease(l, r),
    }
}

/// 预发布段比较(SemVer §11.4):按 `.` 拆标识符逐个比,纯数字按数值且
/// 恒小于字母数字标识符,其余按 ASCII 字典序;前缀相同时段多者大
/// (`beta < beta.2 < beta.10 < rc`)。
fn compare_prerelease(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (mut a_ids, mut b_ids) = (a.split('.'), b.split('.'));
    loop {
        match (a_ids.next(), b_ids.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(l), Some(r)) => {
                let ord = match (l.parse::<u64>(), r.parse::<u64>()) {
                    (Ok(ln), Ok(rn)) => ln.cmp(&rn),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => l.cmp(r),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

/// tag / 版本号带预发布段(`-` 后缀,如 `v1.0.0-beta`)即视为预发布。
/// 频道规则的判定入口 —— 见 [`pick_latest`]。
pub fn is_prerelease(version: &str) -> bool {
    version
        .trim()
        .trim_start_matches(['v', 'V'])
        .split('+')
        .next()
        .unwrap_or("")
        .contains('-')
}

/// ISO 时间戳 → `2026/8/19`。
///
/// 原版是 `new Date(publishedAt).toLocaleDateString('zh-CN')`——**locale 写死**
/// (`SettingsModal.tsx:1635`),所以这里也不跟界面语言走。
pub fn format_published_at(iso: &str) -> String {
    let date = iso.split('T').next().unwrap_or(iso);
    let mut parts = date.split('-');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(y), Some(m), Some(d)) if y.len() == 4 && !m.is_empty() && !d.is_empty() => format!(
            "{y}/{}/{}",
            m.trim_start_matches('0'),
            d.trim_start_matches('0')
        ),
        _ => iso.to_string(),
    }
}

/// GitHub 上的仓库(`updateChecker.ts:3`)。
const GITHUB_REPO: &str = "dreamlonglll/mini-term";

/// release 里的单个附件(安装包 / 校验和文件等)。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub size: u64,
    pub download_url: String,
    /// GitHub REST API 返回的 `digest`(如 `"sha256:<64 hex>"`)解析出的小写 SHA256。
    /// 老版本或未返回时为 `None`,由在线更新模块回退到官方 `SHA256SUMS.txt`。
    pub sha256: Option<String>,
}

/// 一条 release 的关键信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub url: String,
    pub published_at: String,
    /// GitHub Release 上的 `prerelease` 标记。判定是否为预览版时还会结合
    /// [`is_prerelease`] 检查 tag(见 [`Self::is_prerelease`])。
    pub prerelease: bool,
    /// 发布说明(release 的 `body`,Markdown 原文;没写为空串)。与列表同一次响应带回来,
    /// 不另发请求。来自网络,渲染前要过一遍清洗(见 `update_dialog` 模块注释)。
    pub body: String,
    /// 该 release 下的资产清单(安装包、SHA256SUMS.txt 等)。
    pub assets: Vec<ReleaseAsset>,
}

impl ReleaseInfo {
    /// 按精确文件名查一条 release 资产。
    pub fn find_asset(&self, name: &str) -> Option<&ReleaseAsset> {
        self.assets.iter().find(|asset| asset.name == name)
    }

    /// 该 release 是否属于预览版:GitHub 标记为 `prerelease` 或版本号带预发布段都算。
    pub fn is_prerelease(&self) -> bool {
        self.prerelease || is_prerelease(&self.version)
    }
}

/// 解析 GitHub API 资产上的 `digest` 字段(`"sha256:<64 hex>"`)。
pub fn parse_sha256_digest(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("sha256:")
        .or_else(|| trimmed.strip_prefix("SHA256:"))?;
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(hex.to_ascii_lowercase())
}

/// 是不是桌面端 release 的 tag:可选的 `v` / `V` 前缀后**紧跟数字**(`v1.15.0` / `1.15.0`)。
///
/// 原生移动端以 `mobile-v<semver>` 独立发版,与桌面端共用同一个 GitHub Releases 列表。
/// 不显式挡掉的话,`mobile-v1.0.0` 只是碰巧被 [`is_prerelease`] 当成预发布(带 `-`)、
/// 又被 [`compare_versions`] 把主干解析成 0 才没被选中 —— 换个移动端 tag 形状就会把
/// 桌面端用户推去下载 APK。
pub fn is_desktop_release_tag(tag: &str) -> bool {
    let tag = tag.trim();
    let rest = tag.strip_prefix(['v', 'V']).unwrap_or(tag);
    rest.starts_with(|c: char| c.is_ascii_digit())
}

/// 从 GitHub `/releases` 接口返回的 JSON 数组解析出公开的**桌面端** release 列表
/// (其它 tag 形状的 release,如移动端 `mobile-v*`,直接跳过,见 [`is_desktop_release_tag`])。
pub fn parse_releases_json(json: &serde_json::Value) -> Vec<ReleaseInfo> {
    json.as_array()
        .map(|list| {
            list.iter()
                // 匿名请求本就看不到 draft,这层过滤只是防御性的
                .filter(|r| !r.get("draft").and_then(|v| v.as_bool()).unwrap_or(false))
                .filter(|r| {
                    r.get("tag_name")
                        .and_then(|v| v.as_str())
                        .is_some_and(is_desktop_release_tag)
                })
                .map(|r| {
                    let field = |name: &str| {
                        r.get(name)
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string()
                    };
                    let assets = r
                        .get("assets")
                        .and_then(|v| v.as_array())
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|item| {
                                    let name = item.get("name")?.as_str()?.trim();
                                    let download_url =
                                        item.get("browser_download_url")?.as_str()?.trim();
                                    let size = item.get("size")?.as_u64()?;
                                    if name.is_empty() || download_url.is_empty() || size == 0 {
                                        return None;
                                    }
                                    let sha256 = item
                                        .get("digest")
                                        .and_then(|v| v.as_str())
                                        .and_then(parse_sha256_digest);
                                    Some(ReleaseAsset {
                                        name: name.to_string(),
                                        size,
                                        download_url: download_url.to_string(),
                                        sha256,
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    ReleaseInfo {
                        version: field("tag_name"),
                        url: field("html_url"),
                        published_at: field("published_at"),
                        prerelease: r
                            .get("prerelease")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                        // 没写说明时 GitHub 给的是 null,`field` 一样落成空串
                        body: field("body"),
                        assets,
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 拉 release 列表(异步跑在共享 tokio 运行时上,不占 GPUI 后台线程)。
///
/// ⚠️ 不用 `/releases/latest`:那个端点**永远不含预发布**,v1.0.0-beta 起
/// beta 用户会两头落空 —— 看不到下一个 beta,也等不到它变 stable 前的任何
/// 通知。改拉列表,频道取舍在本地由 [`pick_latest`] 决定。
///
/// 复用共享异步 `zed-reqwest` 客户端(`crate::http`)。
/// GitHub API 强制要求 `User-Agent`,缺了直接 403。
async fn fetch_releases() -> Result<Vec<ReleaseInfo>, String> {
    enum FetchErr {
        Client(String),
        Transport(String),
        Status(u16),
        Body(String),
    }

    let url = format!("https://api.github.com/repos/{GITHUB_REPO}/releases?per_page=30");
    let text = match crate::http::run_async(async move {
        let client = crate::http::try_client().map_err(|e| FetchErr::Client(e.to_string()))?;
        let resp = client
            .get(url)
            .timeout(std::time::Duration::from_secs(15))
            .header("User-Agent", "mini-term")
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|e| FetchErr::Transport(e.to_string()))?;
        let status = resp.status().as_u16();
        if !resp.status().is_success() {
            return Err(FetchErr::Status(status));
        }
        resp.text().await.map_err(|e| FetchErr::Body(e.to_string()))
    })
    .await
    {
        Ok(Ok(text)) => text,
        Ok(Err(FetchErr::Client(e) | FetchErr::Body(e))) => return Err(e),
        Ok(Err(FetchErr::Transport(e))) => {
            // 传输层失败(断网 / DNS / TLS)的原文是英文且没什么可操作性,
            // 与原版一样收成一句「检查失败,请稍后重试」
            tracing::warn!("[settings] 检查更新失败: {e}");
            return Err(t("settings", "about.checkFailed").to_string());
        }
        Ok(Err(FetchErr::Status(404))) => {
            return Err(t("updateChecker", "noRelease").to_string());
        }
        Ok(Err(FetchErr::Status(status))) => {
            return Err(tr!("updateChecker", "requestFailed", status = status));
        }
        Err(e) => {
            tracing::warn!("[settings] 检查更新失败: {e}");
            return Err(t("settings", "about.checkFailed").to_string());
        }
    };
    let json: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let releases = parse_releases_json(&json);
    if releases.is_empty() {
        return Err(t("updateChecker", "noRelease").to_string());
    }
    Ok(releases)
}

/// 解析本次更新检查是否包含预览版。
///
/// - `Some(explicit)`:尊重用户在「设置 → 关于」里显式设置的偏好;
/// - `None`:跟随当前运行版本 —— 正式版用户默认只看正式版,已在运行预览版的
///   用户默认看预览版与转正正式版(与引入开关前的默认行为一致)。
pub fn resolve_include_prerelease(preference: Option<bool>, current: &str) -> bool {
    preference.unwrap_or_else(|| is_prerelease(current))
}

/// 从 release 列表里挑「本频道的最新版」:`include_prerelease == false` 时只看正式版,
/// `true` 时正式版与预览版一起按语义版本比大小 —— 跑着正式版却开启预览版升级的人可以
/// 升向最新的预览版,跑着预览版的人也能被引向下一个预览版或转正正式版。
///
/// 返回的是频道内版本最大者,**不保证比 `current` 新** —— 新旧由
/// [`pick_newer`] / 渲染端把关(与旧 `/releases/latest` 的语义一致:
/// about 页「已是最新」也要靠这条数据摆出来)。
pub fn pick_latest(releases: Vec<ReleaseInfo>, include_prerelease: bool) -> Option<ReleaseInfo> {
    releases
        .into_iter()
        .filter(|r| include_prerelease || !r.is_prerelease())
        .max_by(|x, y| compare_versions(&x.version, &y.version))
}

/// 拉列表 + 频道过滤后的「最新 release」,about 页手动检查用。
pub async fn fetch_latest_release(include_prerelease: bool) -> Result<ReleaseInfo, String> {
    pick_latest(fetch_releases().await?, include_prerelease)
        .ok_or_else(|| t("updateChecker", "noRelease").to_string())
}

/// 「比当前版本新才算数」的那道闸(`updateChecker.ts:30` 那行三元)。
///
/// 抽成纯函数只为可测 —— [`newer_release`] 的另一半是网络,测不了。
pub fn pick_newer(release: ReleaseInfo, current: &str) -> Option<ReleaseInfo> {
    compare_versions(&release.version, current)
        .is_gt()
        .then_some(release)
}

/// 启动自检查到的 `latest` 该不该在边条亮按钮:符合当前更新频道、比当前版本新
/// ([`pick_newer`] 同一道闸),且不是用户「忽略此版本」记下的那一版。
///
/// 只认**恰好**那一版(按 [`compare_versions`] 判等,`v` 前缀与 build metadata 不影响):
/// 忽略的是「这一版」,出现更新的版本照常提醒 —— 发布一周数版,用户跳过一版不等于不想
/// 再听到任何更新。设置 →「关于」的手动检查不过这道闸。
pub fn should_announce(
    latest: &ReleaseInfo,
    current: &str,
    ignored: Option<&str>,
    include_prerelease: bool,
) -> bool {
    (include_prerelease || !latest.is_prerelease())
        && compare_versions(&latest.version, current).is_gt()
        && !ignored.is_some_and(|ignored| compare_versions(&latest.version, ignored).is_eq())
}

/// **启动自检**用的一次性检查,等价于原版 `checkForUpdate(currentVersion)`
/// (`updateChecker.ts:21-31`):拉最新 release,比当前版本新才返回 `Some`,
/// 否则(含任何失败)返回 `None`。
///
/// 原版那边是 `checkForUpdate(ver).then(...).catch(() => {})` ——
/// **失败静默**,启动时联不上网 / GitHub 限流都不该弹任何东西给用户看。
/// 这里同样把错误吃掉(只留一行 stderr,`fetch_latest_release` 已经打了)。
pub async fn newer_release(current: &str, include_prerelease: bool) -> Option<ReleaseInfo> {
    pick_newer(
        fetch_latest_release(include_prerelease).await.ok()?,
        current,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 版本比较:去 `v` 前缀、缺段按 0。
    #[test]
    fn 版本比较() {
        use std::cmp::Ordering;
        assert_eq!(compare_versions("v0.13.2", "0.13.1"), Ordering::Greater);
        assert_eq!(compare_versions("0.13.1", "v0.13.1"), Ordering::Equal);
        assert_eq!(compare_versions("0.14", "0.13.9"), Ordering::Greater);
        // 缺段按 0:`1.0` == `1.0.0`
        assert_eq!(compare_versions("1.0", "1.0.0"), Ordering::Equal);
        assert_eq!(compare_versions("0.9.9", "0.10.0"), Ordering::Less);
    }

    /// 预发布序(v1.0.0-beta 起的新增精度):同主干下正式版 > 预发布,
    /// 预发布之间按 SemVer §11.4 逐标识符比较。
    #[test]
    fn 版本比较_预发布() {
        use std::cmp::Ordering;
        // 主干不同时预发布段不影响大小
        assert_eq!(compare_versions("v1.0.0-beta", "0.14.0"), Ordering::Greater);
        // 同主干:正式版胜出(旧实现这里判 Equal,升级红点会哑)
        assert_eq!(compare_versions("1.0.0-beta", "1.0.0"), Ordering::Less);
        assert_eq!(compare_versions("v1.0.0", "v1.0.0-beta"), Ordering::Greater);
        // beta < beta.2 < beta.10 < rc:数字标识符按数值,且小于字母数字标识符
        assert_eq!(
            compare_versions("1.0.0-beta", "1.0.0-beta.2"),
            Ordering::Less
        );
        assert_eq!(
            compare_versions("1.0.0-beta.2", "1.0.0-beta.10"),
            Ordering::Less
        );
        assert_eq!(
            compare_versions("1.0.0-beta.10", "1.0.0-rc"),
            Ordering::Less
        );
        assert_eq!(
            compare_versions("1.0.0-alpha", "1.0.0-beta"),
            Ordering::Less
        );
        assert_eq!(compare_versions("1.0.0-1", "1.0.0-alpha"), Ordering::Less);
        assert_eq!(
            compare_versions("v1.0.0-beta", "1.0.0-beta"),
            Ordering::Equal
        );
        // build metadata 不参与排序
        assert_eq!(compare_versions("1.0.0+5", "1.0.0"), Ordering::Equal);
        // 预发布判定入口
        assert!(is_prerelease("v1.0.0-beta"));
        assert!(!is_prerelease("v1.0.0"));
        assert!(!is_prerelease("1.0.0+build"));
    }

    /// 启动自检那道闸:只有**严格更新**才算数,同版本 / 更旧一律 `None`
    /// (原版 `updateChecker.ts:30` 的 `> 0 ? release : null`)。
    #[test]
    fn 启动自检只认更新的版本() {
        let release = |v: &str| ReleaseInfo {
            version: v.to_string(),
            url: "https://example.invalid/r".to_string(),
            published_at: "2026-08-19T00:00:00Z".to_string(),
            prerelease: is_prerelease(v),
            body: String::new(),
            assets: Vec::new(),
        };
        assert!(pick_newer(release("v0.14.0"), "0.13.1").is_some());
        // 带 `v` 前缀的 tag 与不带的当前版本要能对上(GitHub tag 是 `v0.13.1`)
        assert!(pick_newer(release("v0.13.1"), "0.13.1").is_none());
        assert!(pick_newer(release("0.13.0"), "0.13.1").is_none());
        assert_eq!(
            pick_newer(release("v1.0.0"), "0.13.1").map(|r| r.version),
            Some("v1.0.0".to_string())
        );
        // 预发布链路:同 beta 不算更新,beta.2 与转正 stable 都算
        assert!(pick_newer(release("v1.0.0-beta"), "1.0.0-beta").is_none());
        assert!(pick_newer(release("v1.0.0-beta.2"), "1.0.0-beta").is_some());
        assert!(pick_newer(release("v1.0.0"), "1.0.0-beta").is_some());
    }

    /// 频道规则与偏好解析:显式偏好优先,缺省跟随当前版本;关闭预览版时只看正式版,
    /// 开启预览版时正式版与预览版一起按语义版本比大小。
    #[test]
    fn 频道内挑最新与预览版偏好解析() {
        assert!(!resolve_include_prerelease(None, "1.14.21"));
        assert!(resolve_include_prerelease(None, "1.14.22-pre"));
        assert!(resolve_include_prerelease(Some(true), "1.14.21"));
        assert!(!resolve_include_prerelease(Some(false), "1.14.22-pre"));

        let release = |v: &str| ReleaseInfo {
            version: v.to_string(),
            url: "https://example.invalid/r".to_string(),
            published_at: "2026-08-20T00:00:00Z".to_string(),
            prerelease: is_prerelease(v),
            body: String::new(),
            assets: Vec::new(),
        };
        let all = || {
            vec![
                release("v0.14.0"),
                release("v1.0.0-beta"),
                release("v0.13.1"),
            ]
        };
        // 关闭预览版:无视 beta,挑到旧 stable(渲染端据此显示「已是最新」)
        assert_eq!(
            pick_latest(all(), false).map(|r| r.version),
            Some("v0.14.0".to_string())
        );
        // 开启预览版:正式版用户也能看到更高版本的预览版
        assert_eq!(
            pick_latest(all(), true).map(|r| r.version),
            Some("v1.0.0-beta".to_string())
        );
        // 遇到转正 stable:无论开不开预览版都是 stable 胜出
        assert_eq!(
            pick_latest(vec![release("v1.0.0-beta"), release("v1.0.0")], true).map(|r| r.version),
            Some("v1.0.0".to_string())
        );
        assert_eq!(
            pick_latest(vec![release("v1.0.0-beta"), release("v1.0.0")], false).map(|r| r.version),
            Some("v1.0.0".to_string())
        );
        // GitHub 手动勾选了 prerelease: true 但 tag 不带 `-` 的 release 也按预览版过滤
        let marked_pre = ReleaseInfo {
            version: "v1.15.0".to_string(),
            url: "https://example.invalid/r".to_string(),
            published_at: "2026-08-20T00:00:00Z".to_string(),
            prerelease: true,
            body: String::new(),
            assets: Vec::new(),
        };
        assert_eq!(
            pick_latest(vec![release("v1.14.0"), marked_pre.clone()], false).map(|r| r.version),
            Some("v1.14.0".to_string())
        );
        assert_eq!(
            pick_latest(vec![release("v1.14.0"), marked_pre], true).map(|r| r.version),
            Some("v1.15.0".to_string())
        );
        assert!(pick_latest(vec![], true).is_none());
    }

    /// 边条按钮:符合当前频道且比当前新才亮;忽略的恰好是这一版时不亮(`v` 前缀不影响判等),
    /// 出现更新的版本照常亮;关闭预览版开关后已缓存的预览版立刻不再亮。
    #[test]
    fn 忽略的版本不亮按钮_更新的版本照常亮() {
        let release = |v: &str| ReleaseInfo {
            version: v.to_string(),
            url: "https://example.invalid/r".to_string(),
            published_at: "2026-11-18T00:00:00Z".to_string(),
            prerelease: is_prerelease(v),
            body: "- 修复若干问题".to_string(),
            assets: Vec::new(),
        };
        let current = "1.13.32";
        assert!(should_announce(&release("v1.13.33"), current, None, false));
        assert!(!should_announce(
            &release("v1.13.33"),
            current,
            Some("v1.13.33"),
            false
        ));
        assert!(
            !should_announce(&release("v1.13.33"), current, Some("1.13.33"), false),
            "带不带 v 前缀都是同一版"
        );
        assert!(
            should_announce(&release("v1.13.34"), current, Some("v1.13.33"), false),
            "忽略的只是那一版,更新的版本照常提醒"
        );
        // 不比当前新的,忽不忽略都不亮
        assert!(!should_announce(&release("v1.13.32"), current, None, false));
        assert!(!should_announce(
            &release("v1.13.31"),
            current,
            Some("v1.13.33"),
            false
        ));
        // 正式版用户开启预览版开关时亮预览版,关掉后立刻不亮
        assert!(should_announce(
            &release("v1.14.0-pre"),
            current,
            None,
            true
        ));
        assert!(!should_announce(
            &release("v1.14.0-pre"),
            current,
            None,
            false
        ));
        // 预发布链路同样按 SemVer 判等
        assert!(!should_announce(
            &release("v1.14.0-pre.2"),
            "1.14.0-pre.1",
            Some("v1.14.0-pre.2"),
            true
        ));
        assert!(should_announce(
            &release("v1.14.0-pre.10"),
            "1.14.0-pre.1",
            Some("v1.14.0-pre.2"),
            true
        ));
        // 预览版用户关掉预览版开关后:不再亮更新的预览版,但转正正式版照常亮
        assert!(!should_announce(
            &release("v1.14.0-pre.2"),
            "1.14.0-pre.1",
            None,
            false
        ));
        assert!(should_announce(
            &release("v1.14.0"),
            "1.14.0-pre.1",
            None,
            false
        ));
    }

    /// 发布日期:ISO → `2026/8/19`(locale 写死,与原版一致)。
    #[test]
    fn 发布日期格式() {
        assert_eq!(format_published_at("2026-08-19T03:21:00Z"), "2026/8/19");
        assert_eq!(format_published_at("2026-12-01"), "2026/12/1");
        // 认不出的原样返回,不崩
        assert_eq!(format_published_at("nope"), "nope");
    }

    #[test]
    fn 解析_release_资产与_sha256_摘要() {
        let digest = "A".repeat(64);
        let raw = serde_json::json!([
            {
                "tag_name": "v1.15.0",
                "html_url": "https://github.com/dreamlonglll/mini-term/releases/tag/v1.15.0",
                "published_at": "2026-12-02T00:00:00Z",
                "draft": false,
                "body": "## 更新内容",
                "assets": [
                    {
                        "name": "Mini-Term_1.15.0_x64-setup.exe",
                        "size": 23594192,
                        "browser_download_url": "https://github.com/dreamlonglll/mini-term/releases/download/v1.15.0/Mini-Term_1.15.0_x64-setup.exe",
                        "digest": format!("sha256:{digest}")
                    },
                    {
                        "name": "SHA256SUMS.txt",
                        "size": 2048,
                        "browser_download_url": "https://github.com/dreamlonglll/mini-term/releases/download/v1.15.0/SHA256SUMS.txt",
                        "digest": null
                    },
                    {
                        "name": "empty.bin",
                        "size": 0,
                        "browser_download_url": "https://example.invalid/empty.bin"
                    }
                ]
            },
            {
                "tag_name": "v1.15.1",
                "draft": true,
                "assets": []
            }
        ]);
        let releases = parse_releases_json(&raw);
        assert_eq!(releases.len(), 1);
        let r = &releases[0];
        assert_eq!(r.version, "v1.15.0");
        assert_eq!(r.assets.len(), 2, "size=0 的异常资产过滤掉");
        let setup = r.find_asset("Mini-Term_1.15.0_x64-setup.exe").unwrap();
        assert_eq!(setup.size, 23_594_192);
        assert_eq!(setup.sha256.as_deref(), Some("a".repeat(64).as_str()));
        let sums = r.find_asset("SHA256SUMS.txt").unwrap();
        assert_eq!(sums.sha256, None);

        assert_eq!(parse_sha256_digest("sha256:short"), None);
        assert_eq!(
            parse_sha256_digest(&format!("md5:{}", "0".repeat(64))),
            None
        );
        assert_eq!(
            parse_sha256_digest(&format!("SHA256:{}", "f".repeat(64))),
            Some("f".repeat(64))
        );
    }

    /// 桌面端 tag 判定:可选 `v`/`V` 前缀后紧跟数字才算。
    #[test]
    fn 桌面端_tag_判定() {
        assert!(is_desktop_release_tag("v1.15.0"));
        assert!(is_desktop_release_tag("V1.15.0"));
        assert!(is_desktop_release_tag("1.15.0"));
        assert!(is_desktop_release_tag("v1.16.0-beta.1"));
        assert!(!is_desktop_release_tag("mobile-v1.0.0"));
        assert!(!is_desktop_release_tag("mobile-v1.1.0-beta.1"));
        assert!(!is_desktop_release_tag("v"));
        assert!(!is_desktop_release_tag(""));
        assert!(!is_desktop_release_tag("vv1.0.0"));
        assert!(!is_desktop_release_tag("nightly"));
    }

    /// 同一个 Releases 列表里混着移动端 `mobile-v*` 正式版与预发布版:解析时整条跳过,
    /// 正式版用户与预发布用户挑出来的都只会是桌面端版本。
    #[test]
    fn 混有移动端_release_时只认桌面端版本() {
        let entry = |tag: &str, prerelease: bool| {
            serde_json::json!({
                "tag_name": tag,
                "html_url": format!("https://github.com/dreamlonglll/mini-term/releases/tag/{tag}"),
                "published_at": "2026-12-03T00:00:00Z",
                "draft": false,
                "prerelease": prerelease,
                "body": "",
                "assets": []
            })
        };
        let raw = serde_json::json!([
            entry("mobile-v9.0.0", false),
            entry("mobile-v9.1.0-beta.1", true),
            entry("v1.15.0", false),
            entry("v1.16.0-beta.1", true),
            entry("mobile-v2.0.0", false),
            entry("v1.14.2", false),
        ]);
        let releases = parse_releases_json(&raw);
        let versions: Vec<&str> = releases.iter().map(|r| r.version.as_str()).collect();
        assert_eq!(versions, ["v1.15.0", "v1.16.0-beta.1", "v1.14.2"]);

        // 关闭预览版:只看桌面端正式版
        assert_eq!(
            pick_latest(releases.clone(), false).map(|r| r.version),
            Some("v1.15.0".to_string())
        );
        // 开启预览版:看得到桌面端预发布,但不会被移动端版本号带偏
        assert_eq!(
            pick_latest(releases.clone(), true).map(|r| r.version),
            Some("v1.16.0-beta.1".to_string())
        );
        assert!(!releases[0].is_prerelease());
        assert!(releases[1].is_prerelease());
        // 列表里只有移动端 release 时解析结果为空(由 fetch_releases 报「没有 release」)
        let mobile_only = serde_json::json!([
            entry("mobile-v1.0.0", false),
            entry("mobile-v1.1.0-beta.1", true),
        ]);
        assert!(parse_releases_json(&mobile_only).is_empty());
    }
}
