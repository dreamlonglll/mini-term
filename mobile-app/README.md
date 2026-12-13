# mini-term Native Mobile App (`mobile-app/`)

基于 **Flutter + `flutter_rust_bridge` (v2)** 的原生移动端应用，替代浏览器 PWA 提供完全可控的原生手势、软键盘联动、实时终端渲染与原生深链体验，同时直接复用仓库内 [relay-server/protocol](../relay-server/protocol/Cargo.toml) 的强类型 v2 中转协议定义。

## 架构概览

- **Rust Core (`rust/`, crate `mt_mobile_core`)**：独立 Cargo 工作区（已加入根 `Cargo.toml` 的 `exclude`，不影响桌面端工作区构建与测试）。
  - 直接跨工作区 path 依赖 `../../relay-server/protocol` 与 `../../crates/mt-terminal`，与桌面端/中转共享同一份协议定义与终端 VT 模拟器（覆盖全部 v2 上/下行消息）。
  - 单 Actor Tokio 运行时驱动 WebSocket 连接（`tokio-tungstenite` + `rustls` + `webpki-roots`）、10s 握手超时、指数退避重连、前后台切回探活重连（保护活跃附件上传不误断）、多中转/多桌面配对管理、项目快照/增量合并、对话镜像归并、工具调用分组、流式终端模拟器（5000 行本地回滚、Ack 窗口流控、FNV-1a 摘要自愈、断线按游标续接、30Hz tick 合帧与旧桌面快照自动降级）、单槽安全指令状态机（断线/超时落「结果未知」不自动重发）、256 KiB 停等流式分块上传状态机。
- **原生通道（Android `NativeHost.kt`，引擎级、由 `MainActivity.kt` 挂载 / iOS `AppDelegate.swift` + `SceneDelegate.swift`）**：
  - `MethodChannel('com.miniterm.mini_term_mobile/native')` & `EventChannel('com.miniterm.mini_term_mobile/events')`；
  - 零额外第三方插件实现：外链白名单唤起、硬件图片按需压缩（长边 2048 / JPEG 85 / EXIF 校正 / 透明垫白）、冷/热启动深链接收（`miniterm://` 与 http/https）、系统级网络通断与 Wi-Fi/蜂窝切网监听（Android `ConnectivityManager` / iOS `NWPathMonitor`）、应用内在线更新所需的版本/ABI 探测、硬件加速文件 SHA-256 及 Android 私有 `FileProvider` 系统包安装器唤起。
- **Flutter UI (`lib/`)**：
  - 原生导航与返回手势、`RefreshIndicator` 下拉刷新、双向锚定零跳动分页滚动（`CustomScrollView(center: ...)` + 滚顶自动加载更早历史）、紧贴软键盘自适应输入栏；
  - 原生相机扫码（`mobile_scanner`）+ 粘贴配对链接实时校验（兼容桌面端现有二维码与 `miniterm://` 深链）；
  - Android Keystore / iOS Keychain 安全保存多台桌面端凭证（`flutter_secure_storage`；启动读取偶发失败时短间隔重试，Android 关闭应用备份并排除云备份与设备迁移）；
  - 流式实时终端视图（`StreamingTerminalViewWidget`：本地 5000 行回滚惯性滑动与自定义滚动条、30Hz 按需重绘、alt screen 滚动回传桌面、文本重排 / 原屏网格双模式、ANSI 16 色与真彩色、完整缓冲复制、快捷确认条与 24 键应急栏；旧桌面/旧中转自动回退 `TerminalViewWidget` 快照视图）、项目历史会话浏览/搜索/预览/续接、`@` 文件与 `/` 技能补全、多源附件上传（拍照 / 相册 / 任意文件）及临时文件自动清理；
  - 亮/暗双主题、中/英双语即时切换、支持横向滚动 GFM 表格 / 外链唤起 / 一键复制代码块的 Markdown 渲染与大触控热区 AI 提问卡片。

## 系统通知与后台保持连接（Android）

AI 任务**完成**、或停下来**等你确认 / 回答**时弹系统通知，点开直达该会话的对话镜像（偏好设置 →「通知」）。

- **判据不在手机上猜**：「完成」看快照里 `MobilePane.doneSeq` 变大——桌面端 `DoneTracker` 按与本地 / 远程完成通知同一判据累加（打断、停摆、空闲重绘都不算）；「等你处理」看 `needsAttention` 由灭转亮。Rust 核心 `pane_alerts` 模块做边沿检测：首个全量快照只建基线，同一台桌面断线重连后的快照会补报断线期间的完成（标 `catchUp`），换桌面重置。告警以 `UiState.alerts`（按 `seq` 去重的滑动窗口）交给 Flutter，每条带一个 `miniterm://open?url=...#pane=...` 深链，点通知走与外部深链同一条路径。
- **什么时候弹**：后台 / 锁屏一律弹；前台时正看着该会话、或是重连补报的不弹。同一会话的新通知覆盖旧的；进入该会话镜像页时撤掉它的通知。首次连上桌面时自动申请一次通知权限（Android 13+），之后只能从设置页「去开启」。
- **后台保持连接（可选，默认关）**：打开后起一个 `specialUse` 前台服务（常驻一条最低优先级通知），把进程钉在前台优先级；FlutterEngine 由进程持有（`EngineHolder`），Activity 被从最近任务划掉后 Dart 与中转连接照常运行。关闭时只在 App 未被系统冻结前收得到。国产 ROM 建议同时允许忽略电池优化与自启动（设置页有入口）。
- **依赖**：「完成」通知需要桌面端与中转都更新到带 `doneSeq` 的版本（旧中转会丢掉这个字段，只剩「等你处理」通知）。iOS 端暂未实现（iOS 用户可继续用桌面端的 Bark 远程通知）。

## 应用内在线更新与独立发布（`mobile-v*`）

原生移动端采用**与桌面端 `v*` 解耦的独立发布 tag**：`mobile-v<semver>`（如 `mobile-v1.0.1`、`mobile-v1.1.0-beta.1`），由 [.github/workflows/mobile-release.yml](../.github/workflows/mobile-release.yml) 独立构建并发布到仓库 Releases：Android 是正式签名的 APK（按 ABI 分包 + 通用包），iOS 是**未签名**的 `Mini-Term-Mobile_<version>_ios-unsigned.ipa`（见下文「iOS 安装（未签名 ipa）」），全部产物列入同一份 `SHA256SUMS.txt`。两个平台都构建成功才发布，任一失败整版不出。

- **版本检查**：自动/手动查询 GitHub Releases 中非 draft 的 `mobile-v*` 发布（自动忽略桌面端 `v*` Release），按 SemVer §11 比较，支持正式版 / 预发布频道与「忽略此版本」；
- **按 ABI 匹配资产**：Android 按设备 `Build.SUPPORTED_ABIS` 优先匹配 `Mini-Term-Mobile_<version>_android-<abi>.apk`（`arm64-v8a` / `armeabi-v7a` / `x86_64`），缺失时回退 `Mini-Term-Mobile_<version>_android-universal.apk`；iOS 受系统限制展示更新说明并跳转发布页；
- **Fail-Closed 完整性校验**：安装包支持在偏好设置中配置自定义下载镜像模板（`{url}` / `{tag}` / `{asset}`），但**期望 SHA-256 强制直连官方 GitHub API `digest` 或官方 `SHA256SUMS.txt`**，缺失或不符即拒绝安装并删除临时文件；
- **点击重启安装并升级（Android）**：下载校验通过后，经 `getPackageArchiveInfo` 校验包名一致，通过仅暴露 `cache/updates/` 的私有 `FileProvider` 拉起系统包安装器完成覆盖升级并重启进入新版；首次未授权「安装未知应用」时自动引导至系统授权页，返回应用后自动续接安装；启动自动清理不大于当前版本的旧安装包缓存。

## 深链协议（Deep Link）

已注册自定义 URL Scheme：`miniterm://`（Android `AndroidManifest.xml` 与 iOS `Info.plist` 均已启用，支持冷启动和热启动直达已保存的目标桌面/会话；同桌面已连接时秒切镜像页不断连；带配对码的链接需先经用户确认，见下文「安全确认」）。支持以下形态：

```text
# 1. 包装任意桌面端配对链接或通知链接（推荐，完整保留 http/https 与子路径）
miniterm://open?url=https%3A%2F%2Frelay.example.com%2F%3Fdesktop%3Ddesk-1%23pane%3Dpane-7
miniterm://pair?url=http%3A%2F%2F192.168.1.5%3A8080%2F%3Fdesktop%3Ddesk-1%23pair%3DAB12

# 2. 直接指定中转主机（默认 wss://，局域网明文可加 ?scheme=http）
miniterm://relay.example.com/?desktop=desk-1#pane=pane-7
miniterm://192.168.1.5:8080/mt/?scheme=http#pair=AB12
```

**安全确认**：`miniterm://` 过滤器是 BROWSABLE，任何网页或 App 都能触发深链，因此：

- **不带配对码**的链接（如通知链接 `#pane=...`）只会切到本机已保存的桌面端或报错，不会把凭证交给未知中转，直接执行；
- **带配对码**（`#pair=` / `?pair=`）的链接不会自动配对，必须在弹出的确认框里核对后点「确认配对」：框内展示完整中转地址与是否加密、桌面标识、是否为本机从未用过的新中转，并提示确认后会离开当前连接的桌面端；取消即丢弃、不产生任何连接。冷启动时界面就绪后再弹，同一时间只有一个确认框，确认期间又收到新链接时以新链接为准。
- **明文中转**（`ws://` / `http://`，含 `?scheme=http`）：凭证与之后的指令、附件均以明文传输，仅建议在可信局域网使用。确认框与「粘贴配对链接」预览都会标出加密 / 未加密并给出警告；扫码扫到明文链接时也先弹同一个确认框，`wss://` 链接扫码后直接配对。

> 若希望点击自建中转域名的 `https://<your-relay-host>/#pane=...` 通知链接直接拉起本 App，请在本地编译前按自己部署的中转域名在 Android 添加 `android:autoVerify="true"` App Links（并在中转域名托管 `.well-known/assetlinks.json`）或在 iOS Xcode Signing & Capabilities 中配置 Associated Domains。

## 开发与构建命令

```bash
# 1. 运行 Rust 单元测试与进程内真实 relay-server 端到端集成测试
cargo test --manifest-path mobile-app/rust/Cargo.toml

# 2. 修改 mobile-app/rust/src/api/ 后重新生成 Dart <-> Rust 桥接代码
cd mobile-app
flutter_rust_bridge_codegen generate

# 3. Flutter 静态分析与测试
flutter analyze
flutter test

# 4. 连接 Android 真机或模拟器运行（首次需已安装对应 Rust target）
rustup target add aarch64-linux-android x86_64-linux-android
flutter run

# 5. 构建 Android 调试包 / 正式包（正式发布设置 MT_REQUIRE_RELEASE_SIGNING=true 强制校验签名）
flutter build apk --debug --target-platform android-arm64
MT_REQUIRE_RELEASE_SIGNING=true flutter build apk --release --target-platform android-arm64
```

## 发布签名与平台配置

### Android 正式签名

`android/app/build.gradle.kts` 支持两种不提交密钥到仓库的配置方式（环境变量优先）：

1. **环境变量（适合 CI）**：
   - `MT_ANDROID_KEYSTORE_PATH`
   - `MT_ANDROID_KEYSTORE_PASSWORD`
   - `MT_ANDROID_KEY_ALIAS`
   - `MT_ANDROID_KEY_PASSWORD`
2. **本机 `mobile-app/android/key.properties`（已被 `.gitignore` 忽略）**：
   ```properties
   storeFile=upload-keystore.jks
   storePassword=your-store-password
   keyAlias=upload
   keyPassword=your-key-password
   ```

未配置密钥时，`flutter run --release` 会安全回退到 debug 签名；发布打包时请设置环境变量 `MT_REQUIRE_RELEASE_SIGNING=true`（或 Gradle 参数 `-PrequireReleaseSigning=true`）强制校验正式签名配置，缺配置立即报错终止。

### iOS 构建说明

- **Bundle ID**：`com.miniterm.mini-term-mobile`（Android `applicationId` 为 `com.miniterm.mini_term_mobile`）；
- **权限配置**：`ios/Runner/Info.plist` 已配置相机（扫码/拍照）、相册、`NSLocalNetworkUsageDescription`（iOS 14+ 局域网自建中转必需）以及 `NSAppTransportSecurity.NSAllowsLocalNetworking = true`（允许局域网明文连接，保持公网 TLS 强制）；
- 在 macOS 上执行真机签名或归档前，需安装 `aarch64-apple-ios` Rust target 并在 Xcode 的 `Runner` Target 中选择自己的 Apple Development Team。

### iOS 安装（未签名 ipa）

Releases 里的 `Mini-Term-Mobile_<version>_ios-unsigned.ipa` 由 CI 在 macOS runner 上 `flutter build ios --release --no-codesign` 构建（只含 arm64 真机架构，最低 iOS 15），**不带任何签名**，项目不提供 Apple 开发者证书。使用者需要自己签名后安装：

- **AltStore / SideStore / Sideloadly / 爱思助手等**：用自己的 Apple ID 重签安装。免费 Apple ID 签出来的 App 7 天后过期、需要续签（AltStore / SideStore 可自动续签），同时最多装 3 个这类 App；付费开发者账号签的一年有效；
- **TrollStore**：系统版本受支持的设备可直接安装、不过期；
- 校验：下载后可对照同一 Release 的 `SHA256SUMS.txt`（重签会改变包内容，校验要在签名前做）；
- **iOS 端限制**：应用内更新只提示新版本并跳转发布页（无法自动安装）；AI 完成 / 待处理系统通知尚未实现，且 iOS 会很快挂起后台 App、断开中转，需要提醒的话用桌面端「设置 → AI → 远程通知」推送到 Bark。

## 完成进度

- **阶段 1（已完成）**：FRB + Cargokit 双端骨架、扫码/粘贴链接配对、多中转多桌面切换、项目分组树与活跃 AI 会话列表、发起新会话与重命名、实时对话镜像（Markdown 代码块复制 / 工具调用折叠组 / 提问点选作答 / 单槽指令安全回执）。
- **阶段 2（已完成）**：实时终端画面视图与移动端专用快捷键栏（`TerminalKey` / 文本重排 / 原屏网格 / 长按复制）、历史会话列表/预览/续接、`@` 文件与 `/` 技能补全、Rust 流式 256 KiB 分块附件上传与大图硬件压缩及临时文件自动清理、零跳动双向锚定分页滚动、横向滚动 GFM 表格与外链唤起。
- **阶段 3（已完成）**：`miniterm://` 原生冷/热启动深链、Android/iOS 系统级断网/切网感知与即时重连、前后台与外部选择器/在途上传生命周期保护、mini-term 品牌图标与启动屏资产、Android 正式签名支持、iOS 局域网与 Bundle ID 就绪、CI 自动化检查集成、以及基于独立 `mobile-v*` tag 的应用内检查更新 / 流式下载 / 官方 SHA-256 校验 / Android 一键重启安装升级与发布流水线。
- **阶段 4（已完成）**：流式实时终端（issue #116 方案 B）：跨工作区接入 `mt-terminal`，实现桌面 PTY 字节流增量同步、5000 行本地回滚惯性滚动、断线游标续接、alt screen 滚动回传与旧版桌面/中转无缝回退截屏视图。
