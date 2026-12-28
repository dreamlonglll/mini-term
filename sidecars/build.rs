//! 让同样的源码每次都编出**同样的 exe**。
//!
//! `mt-ssh-cli` / `mt-ssh-mcp` 作为扩展 `ssh-tools` 按内容寻址分发:哈希变了就是新的一份,用户
//! 升级主程序后得重新下载(约 5 MB)。MSVC 链接器默认往 exe 里写链接时刻与随机生成的 PDB GUID ——
//! v1.14.32 与 v1.14.33 的 mt-ssh-cli.exe 只差这 28 个字节,哈希却完全不同。`/Brepro` 让它们改由
//! 内容算出来。版本号本来就不跟随主程序发版(见 Cargo.toml),macOS / Linux 的产物已经可复现。
//!
//! 只保证**同一个目录里**重编结果相同(CI 每次都是同一个目录):换个目录,函数在 exe 里的排列
//! 顺序会变。语法高亮扩展包那一份见 `crates/mt-syntax-pack/build.rs`。

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo::rustc-link-arg-bins=/Brepro");
    }
}
