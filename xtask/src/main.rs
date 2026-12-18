//! 构建期工具：`abi-check`（00 第二编 G2、04 第八编）、`gen-assets`（03 7.1、C-15）、
//! `bench-report`（03 7.3）、`fuzz-budget`（03 8.2）。
//!
//! 用法：
//! ```text
//! cargo run -q -p xtask -- abi-check
//! cargo run -q -p xtask -- gen-assets
//! cargo run -q -p xtask -- bench-report
//! cargo run -q -p xtask -- fuzz-budget
//! ```
//!
//! 该工具**不是库的依赖**：没有任何 crate 依赖它，它只在开发机与 CI 里被调用。

mod assets;
mod bench;
mod fuzz;

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

/// C ABI 的符号命名空间。只有这个前缀的符号参与比对，
/// 借此刻意排除 `.cargo`/build script/编译器运行时等与契约无关的符号。
const SYMBOL_PREFIX: &str = "audio_decoder_";

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flags = args.get(1..).unwrap_or(&[]).to_vec();
    match args.first().map(String::as_str) {
        Some("abi-check") => match abi_check() {
            Ok(true) => std::process::ExitCode::SUCCESS,
            Ok(false) => std::process::ExitCode::FAILURE,
            Err(err) => {
                eprintln!("abi-check 无法完成：{err}");
                std::process::ExitCode::from(2)
            }
        },
        Some("gen-assets") => match assets::run() {
            Ok(n) => {
                println!("生成 {n} 份基准素材");
                std::process::ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("gen-assets 失败：{err}");
                std::process::ExitCode::from(2)
            }
        },
        Some("bench-report") => match bench::run(flags.iter().any(|f| f == "--reference-only")) {
            Ok(_) => std::process::ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("bench-report 失败：{err}");
                std::process::ExitCode::from(2)
            }
        },
        Some("fuzz-budget") => match fuzz::run() {
            Ok(true) => std::process::ExitCode::SUCCESS,
            Ok(false) => std::process::ExitCode::FAILURE,
            Err(err) => {
                eprintln!("fuzz-budget 无法完成：{err}");
                std::process::ExitCode::from(2)
            }
        },
        _ => {
            eprintln!(
                "用法：cargo run -q -p xtask -- <abi-check|gen-assets|bench-report|fuzz-budget>"
            );
            std::process::ExitCode::from(2)
        }
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// 比对 `include/audio_decoder.h` 的声明与 cdylib 的导出符号。
///
/// 返回 `Ok(true)` 表示双向差集均为空；`Ok(false)` 表示存在差异（已打印明细）。
fn abi_check() -> Result<bool, String> {
    let root = repo_root();

    let status = Command::new(env!("CARGO"))
        .args(["build", "--release", "-p", "audiodec-ffi"])
        .current_dir(&root)
        .status()
        .map_err(|e| format!("无法执行 cargo build：{e}"))?;
    if !status.success() {
        return Err("cargo build --release -p audiodec-ffi 失败".into());
    }

    let artifact = root.join("target").join("release").join(lib_name());
    if !artifact.is_file() {
        return Err(format!("找不到产物 {}", artifact.display()));
    }

    let declared = header_symbols(&root.join("include").join("audio_decoder.h"))?;
    let exported = exported_symbols(&artifact)?;

    let mut all: BTreeSet<String> = BTreeSet::new();
    all.extend(declared.iter().cloned());
    all.extend(exported.iter().cloned());

    let width = all.iter().map(|s| s.chars().count()).max().unwrap_or(0);
    let mut table = String::new();
    let _ = writeln!(table, "{:<width$}  头文件  nm", "符号", width = width);
    let mut only_header = 0usize;
    let mut only_artifact = 0usize;
    for name in &all {
        let in_header = declared.contains(name.as_str());
        let in_nm = exported.contains(name.as_str());
        if in_header && !in_nm {
            only_header += 1;
        } else if !in_header && in_nm {
            only_artifact += 1;
        }
        let _ = writeln!(
            table,
            "{:<width$}  {:<6}  {}",
            name,
            if in_header { "声明" } else { "缺失" },
            if in_nm { "有" } else { "无" },
            width = width
        );
    }

    print!("{table}");
    println!(
        "共 {} 个符号：头文件 {}、nm {}、仅头文件 {}、仅产物 {}",
        all.len(),
        declared.len(),
        exported.len(),
        only_header,
        only_artifact
    );

    if only_header > 0 || only_artifact > 0 {
        println!("结论：不一致（ABI 契约与导出符号必须双向对齐）");
        return Ok(false);
    }
    println!("结论：一致");
    Ok(true)
}

fn lib_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "libaudiodec_ffi.dylib"
    } else if cfg!(target_os = "windows") {
        "audiodec_ffi.dll"
    } else {
        "libaudiodec_ffi.so"
    }
}

/// 解析头文件里所有以 `SYMBOL_PREFIX` 开头、后面紧跟 `(` 的标识符。
///
/// 先剥掉 `/* */` 与 `//` 注释，避免文档注释里提到的函数名被误算成声明。
fn header_symbols(path: &Path) -> Result<BTreeSet<String>, String> {
    let src =
        std::fs::read_to_string(path).map_err(|e| format!("读不了 {}：{e}", path.display()))?;
    let code = strip_comments(&src);

    let mut found = BTreeSet::new();
    let bytes = code.as_bytes();
    for (start, _) in code.match_indices(SYMBOL_PREFIX) {
        let mut end = start + SYMBOL_PREFIX.len();
        while let Some(b) = bytes.get(end) {
            if b.is_ascii_alphanumeric() || *b == b'_' {
                end += 1;
            } else {
                break;
            }
        }
        if bytes.get(end) == Some(&b'(') {
            if let Some(name) = code.get(start..end) {
                found.insert(name.to_owned());
            }
        }
    }
    if found.is_empty() {
        return Err(format!(
            "{} 里没有任何 `{SYMBOL_PREFIX}*(` 声明",
            path.display()
        ));
    }
    Ok(found)
}

fn strip_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    while let Some(ch) = chars.next() {
        match (ch, chars.peek().copied()) {
            ('/', Some('/')) => {
                chars.next();
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = '\0';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    if c == '\n' {
                        out.push('\n');
                    }
                    prev = c;
                }
                out.push(' ');
            }
            _ => out.push(ch),
        }
    }
    out
}

/// 取 cdylib 的动态符号表里已定义的符号。
///
/// 只保留 `SYMBOL_PREFIX` 命名空间内的名字；`.cargo`/build script 一类与
/// 契约无关的符号即使出现也一并剔除（用户要求：别把非目标符号算进差集）。
fn exported_symbols(artifact: &Path) -> Result<BTreeSet<String>, String> {
    let mut cmd = Command::new("nm");
    if cfg!(target_os = "macos") {
        cmd.args(["-gU"]);
    } else if cfg!(target_os = "windows") {
        return Err("Windows 上 nm 不可用：请在 Linux/macOS（或 CI 的 ubuntu job）上运行".into());
    } else {
        cmd.args(["-D", "--defined-only"]);
    }
    let out = cmd
        .arg(artifact)
        .output()
        .map_err(|e| format!("无法执行 nm：{e}"))?;
    if !out.status.success() {
        return Err(format!(
            "nm 退出码 {}：{}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    let text = String::from_utf8_lossy(&out.stdout);
    let mut symbols = BTreeSet::new();
    for line in text.lines() {
        let Some(name) = line.split_whitespace().last() else {
            continue;
        };
        if !name.starts_with(SYMBOL_PREFIX) {
            continue;
        }
        if name.starts_with("_ZN") || name.contains(".cargo") || name.contains("build_script") {
            continue;
        }
        symbols.insert(name.to_owned());
    }
    Ok(symbols)
}
