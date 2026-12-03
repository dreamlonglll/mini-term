# mini-term Native Mobile App (`mobile-app/`)

基于 **Flutter + `flutter_rust_bridge` (v2)** 的原生移动端应用，替代浏览器 PWA 提供完全可控的原生手势、软键盘联动与高性能对话交互，同时直接复用仓库内 [relay-server/protocol](../relay-server/protocol/Cargo.toml) 的强类型 v2 中转协议定义。

## 架构概览

- **Rust Core (`rust/`, crate `mt_mobile_core`)**：独立 Cargo 工作区（已加入根 `Cargo.toml` 的 `exclude`，不影响桌面端工作区构建与测试）。
  - 直接跨工作区 path 依赖 `../../relay-server/protocol`，与桌面端/中转共享同一份协议定义。
  - 单 Actor Tokio 运行时驱动 WebSocket 连接（`tokio-tungstenite` + `rustls` + `webpki-roots`）、10s 握手超时、指数退避重连、前后台切回探活重连、多中转/多桌面配对管理、项目快照/增量合并、对话镜像归并、工具调用分组、单槽安全指令状态机（断线/超时落「结果未知」不自动重发）。
- **Flutter UI (`lib/`)**：
  - 原生导航与返回手势、`RefreshIndicator` 下拉刷新、紧贴软键盘自适应输入栏；
  - 原生相机扫码（`mobile_scanner`）+ 粘贴配对链接实时校验（兼容桌面端现有二维码）；
  - Android Keystore / iOS Keychain 安全保存多台桌面端凭证（`flutter_secure_storage`）；
  - 亮/暗双主题、中/英双语即时切换、支持一键复制代码块的 GFM Markdown 渲染与大触控热区 AI 提问卡片。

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

# 4. 连接 Android 真机直接运行（首次需已安装 rustup target add aarch64-linux-android）
flutter run

# 5. 构建 Android arm64 调试包
flutter build apk --debug --target-platform android-arm64
```

## 阶段规划

- **阶段 1（已完成）**：FRB + Cargokit 双端骨架、扫码/粘贴链接配对、多中转多桌面切换、项目分组树与活跃 AI 会话列表、发起新会话与重命名、实时对话镜像（Markdown 代码块复制 / 工具调用折叠组 / 提问点选作答 / 单槽指令安全回执）。
- **阶段 2（规划中）**：实时终端画面视图与移动端专用快捷键栏（`TerminalKey`）、历史会话列表与续接、`@` 文件与 `/` 技能补全、Rust 流式 256KB 分块附件上传。
