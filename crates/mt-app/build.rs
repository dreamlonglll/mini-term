//! Windows 构建时做两件事:放大主线程的栈;把品牌图标与版本信息嵌进 mini-term.exe 的资源段。
//!
//! # 主线程的栈
//!
//! MSVC 链接器默认只给主线程留 1 MB,Linux / macOS 是 8 MB,这里拉到同一档。GPUI 的绘制按元素树
//! 逐层递归,一层嵌套约占 30 KB 栈(`paint_children_of_layers` 把两个大函数内联了进来,release 也
//! 一样),而会话正文外面本来就套着三十来层:实测 release 下助手回复里一个两层的列表就用到
//! 992 KB,六层直接「main has overflowed its stack」退出 —— 没有 panic 可接,会话页签还会随启动
//! 恢复,等于一打开就再崩。8 MB 下 64 层列表用 5.7 MB。只是预留地址空间,用到哪提交到哪,不多占
//! 内存。
//!
//! # 图标与版本信息
//!
//! GPUI 不管 exe 资源,不嵌的话资源管理器 / 快捷方式 / 任务栏全是系统白板图标,
//! NSIS 安装版的开始菜单与桌面快捷方式直接引用 exe 图标,这里是唯一来源。
//!
//! 两道闸:`cfg(windows)` 判**宿主**(build script 跑在宿主上,Cargo.toml 里
//! winresource 也挂在 `cfg(windows)` 的 build-dependencies 下,mac/Linux 宿主
//! 连这个 crate 都不编译),`CARGO_CFG_TARGET_OS` 判**目标**,都过才嵌。

fn main() {
    let target = |key: &str| std::env::var(key).unwrap_or_default();
    if target("CARGO_CFG_TARGET_OS") == "windows" && target("CARGO_CFG_TARGET_ENV") == "msvc" {
        println!("cargo:rustc-link-arg-bins=/STACK:{}", 8 * 1024 * 1024);
    }
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // FILEVERSION/PRODUCTVERSION 资源只收纯数字四段(u16×4),1.0.0-beta 这类
        // 预发布号解析不动 —— 数字段手动拆出来喂,字符串档保留完整语义版本。
        let semver = std::env::var("CARGO_PKG_VERSION").unwrap();
        let numeric = semver.split(['-', '+']).next().unwrap();
        let mut parts = numeric.split('.').map(|p| p.parse::<u64>().unwrap_or(0));
        let (major, minor, patch) = (
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
        );
        let version_u64 = (major << 48) | (minor << 32) | (patch << 16);
        println!("cargo:rerun-if-changed=resources/icon.ico");
        println!("cargo:rerun-if-changed=resources/mini-term.manifest.xml");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("resources/icon.ico");
        // gpui-component 为 gpui-fast 开启了 `windows-manifest-provided-by-host`,
        // PerMonitorV2 / SegmentHeap / Common-Controls v6 清单统一由宿主在唯一一份 .res 里嵌入。
        res.set_manifest_file("resources/mini-term.manifest.xml");
        res.set("ProductName", "Mini-Term");
        res.set("FileDescription", "Mini-Term");
        res.set("ProductVersion", &semver);
        res.set("FileVersion", &semver);
        res.set_version_info(winresource::VersionInfo::FILEVERSION, version_u64);
        res.set_version_info(winresource::VersionInfo::PRODUCTVERSION, version_u64);
        res.compile().expect("嵌入 Windows exe 资源(图标/版本信息)失败");
    }
}
