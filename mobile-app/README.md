# mini-term Native Mobile App (`mobile-app/`)

基于 **Flutter + `flutter_rust_bridge` (v2)** 的原生移动端应用，替代浏览器 PWA 提供完全可控的原生手势、软键盘联动、实时终端渲染与原生深链体验，同时直接复用仓库内 [relay-server/protocol](../relay-server/protocol/Cargo.toml) 的强类型 v2 中转协议定义。

## 架构概览

- **Rust Core (`rust/`, crate `mt_mobile_core`)**：独立 Cargo 工作区（已加入根 `Cargo.toml` 的 `exclude`，不影响桌面端工作区构建与测试）。
  - 直接跨工作区 path 依赖 `../../relay-server/protocol`，与桌面端/中转共享同一份协议定义，覆盖全部 v2 上/下行消息。
  - 单 Actor Tokio 运行时驱动 WebSocket 连接（`tokio-tungstenite` + `rustls` + `webpki-roots`）、10s 握手超时、指数退避重连、前后台切回探活重连（保护活跃附件上传不误断）、多中转/多桌面配对管理、项目快照/增量合并、对话镜像归并、工具调用分组、单槽安全指令状态机（断线/超时落「结果未知」不自动重发）、256 KiB 停等流式分块上传状态机。
- **原生通道（Android `MainActivity.kt` / iOS `AppDelegate.swift` + `SceneDelegate.swift`）**：
  - `MethodChannel('com.miniterm.mini_term_mobile/native')` & `EventChannel('com.miniterm.mini_term_mobile/events')`；
  - 零额外第三方插件实现：外链白名单唤起、硬件图片按需压缩（长边 2048 / JPEG 85 / EXIF 校正 / 透明垫白）、冷/热启动深链接收（`miniterm://` 与 http/https）、系统级网络通断与 Wi-Fi/蜂窝切网监听（Android `ConnectivityManager` / iOS `NWPathMonitor`）。
- **Flutter UI (`lib/`)**：
  - 原生导航与返回手势、`RefreshIndicator` 下拉刷新、双向锚定零跳动分页滚动（`CustomScrollView(center: ...)` + 滚顶自动加载更早历史）、紧贴软键盘自适应输入栏；
  - 原生相机扫码（`mobile_scanner`）+ 粘贴配对链接实时校验（兼容桌面端现有二维码与 `miniterm://` 深链）；
  - Android Keystore / iOS Keychain 安全保存多台桌面端凭证（`flutter_secure_storage`）；
  - 实时终端视图（文本重排 / 原屏网格双模式、ANSI 16 色与真彩色、长按复制文本、快捷确认条与 24 键应急栏）、项目历史会话浏览/搜索/预览/续接、`@` 文件与 `/` 技能补全、多源附件上传（拍照 / 相册 / 任意文件）及临时文件自动清理；
  - 亮/暗双主题、中/英双语即时切换、支持横向滚动 GFM 表格 / 外链唤起 / 一键复制代码块的 Markdown 渲染与大触控热区 AI 提问卡片。

## 深链协议（Deep Link）

已注册自定义 URL Scheme：`miniterm://`（Android `AndroidManifest.xml` 与 iOS `Info.plist` 均已启用，支持冷启动和热启动直达目标桌面/会话；同桌面已连接时秒切镜像页不断连）。支持以下形态：

```text
# 1. 包装任意桌面端配对链接或通知链接（推荐，完整保留 http/https 与子路径）
miniterm://open?url=https%3A%2F%2Frelay.example.com%2F%3Fdesktop%3Ddesk-1%23pane%3Dpane-7
miniterm://pair?url=http%3A%2F%2F192.168.1.5%3A8080%2F%3Fdesktop%3Ddesk-1%23pair%3DAB12

# 2. 直接指定中转主机（默认 wss://，局域网明文可加 ?scheme=http）
miniterm://relay.example.com/?desktop=desk-1#pane=pane-7
miniterm://192.168.1.5:8080/mt/?scheme=http#pair=AB12
```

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

# 5. 构建 Android 调试包 / 正式包
flutter build apk --debug --target-platform android-arm64
flutter build apk --release --target-platform android-arm64 -PrequireReleaseSigning=true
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

未配置密钥时，`flutter run --release` 会安全回退到 debug 签名；发布打包时请加 `-PrequireReleaseSigning=true` 强制校验正式签名配置，缺配置立即报错终止。

### iOS 构建说明

- **Bundle ID**：`com.miniterm.mini-term-mobile`（Android `applicationId` 为 `com.miniterm.mini_term_mobile`）；
- **权限配置**：`ios/Runner/Info.plist` 已配置相机（扫码/拍照）、相册、`NSLocalNetworkUsageDescription`（iOS 14+ 局域网自建中转必需）以及 `NSAppTransportSecurity.NSAllowsLocalNetworking = true`（允许局域网明文连接，保持公网 TLS 强制）；
- 在 macOS 上执行真机签名或归档前，需安装 `aarch64-apple-ios` Rust target 并在 Xcode 的 `Runner` Target 中选择自己的 Apple Development Team。

## 完成进度

- **阶段 1（已完成）**：FRB + Cargokit 双端骨架、扫码/粘贴链接配对、多中转多桌面切换、项目分组树与活跃 AI 会话列表、发起新会话与重命名、实时对话镜像（Markdown 代码块复制 / 工具调用折叠组 / 提问点选作答 / 单槽指令安全回执）。
- **阶段 2（已完成）**：实时终端画面视图与移动端专用快捷键栏（`TerminalKey` / 文本重排 / 原屏网格 / 长按复制）、历史会话列表/预览/续接、`@` 文件与 `/` 技能补全、Rust 流式 256 KiB 分块附件上传与大图硬件压缩及临时文件自动清理、零跳动双向锚定分页滚动、横向滚动 GFM 表格与外链唤起。
- **阶段 3（已完成）**：`miniterm://` 原生冷/热启动深链、Android/iOS 系统级断网/切网感知与即时重连、前后台与外部选择器/在途上传生命周期保护、mini-term 品牌图标与启动屏资产、Android 正式签名支持、iOS 局域网与 Bundle ID 就绪、CI 自动化检查集成。
