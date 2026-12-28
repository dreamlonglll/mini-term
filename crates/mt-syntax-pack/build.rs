//! 让同一份语法每次都编出**同样的字节**。
//!
//! 语法包按内容寻址分发:哈希变了就是新的一份,用户升级主程序后得重新下载。语法、查询与工具链
//! 都没变时,产物就不该变。MSVC 链接器默认往 DLL 里写链接时刻(COFF 头 + 调试目录共四处)和随机
//! 生成的 PDB GUID —— v1.14.33 与 v1.14.34 的 33 MB 只差这 27 个字节,哈希却完全不同。
//! `/Brepro` 让这几处改由内容算出来:换目录、换时间、换版本号编,结果逐字节相同。
//!
//! 只作用于 cdylib(发布的那个文件),rlib 与单测不受影响。另一半(版本号不跟随主程序)见
//! Cargo.toml。

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo::rustc-link-arg-cdylib=/Brepro");
    }
}
