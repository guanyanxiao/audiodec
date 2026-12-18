//! `bench-report`：把 criterion 的原始估计值归档成 `bench_results/<cpu>-<date>.json`。
//!
//! 03 第七编 7.3 要求结果带硬件指纹、且**不跨硬件比较**，所以文件名以 CPU 型号打头，
//! JSON 里再存一份完整指纹（CPU/核数/OS/Rust/commit），方便日后核对"是不是同一台机器"。
//!
//! criterion 只把结果写在自己的 `target/criterion/` 目录里，格式属于其内部实现；
//! 这里只读取最小值集合（`*/new/estimates.json` 的 `median.point_estimate`），
//! 读不到就视为未产出，不会编造数字。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use std::fmt::Write as _;

/// criterion 结果根目录。
fn criterion_dir() -> PathBuf {
    super::repo_root().join("target/criterion")
}

/// 硬件指纹：CPU 型号、物理核数、OS、Rust 版本、commit。
struct Fingerprint {
    cpu: String,
    cores: usize,
    os: String,
    rustc: String,
    commit: String,
}

fn read_first_line_matching(path: &str, key: &str) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    text.lines()
        .find(|l| l.trim_start().starts_with(key))
        .and_then(|l| l.split_once(':'))
        .map(|(_, v)| v.trim().to_string())
}

fn command_line(program: &str, args: &[&str]) -> String {
    std::process::Command::new(program)
        .args(args)
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map_or_else(|| "unknown".to_string(), |s| s.trim().to_string())
}

/// 跑一段 PowerShell：主基线机是 Windows，`wmic` 在新系统上已被移除，CIM 最稳。
fn powershell(script: &str) -> String {
    command_line(
        "powershell",
        &["-NoProfile", "-NonInteractive", "-Command", script],
    )
}

/// `rustc -vV` 的 `host:` 行：同一台机器上 MSVC 与 GNU 工具链的产物性能会差，指纹要记。
fn host_triple() -> String {
    command_line("rustc", &["-vV"])
        .lines()
        .find_map(|l| l.strip_prefix("host:").map(|v| v.trim().to_string()))
        .unwrap_or_else(|| "unknown-host".to_string())
}

fn fingerprint() -> Fingerprint {
    // `cfg!` 而不是 `#[cfg]`：两条分支都要过类型检查，Linux 上也不会被删掉。
    let (cpu, cores, os) = if cfg!(windows) {
        let cpu = powershell("(Get-CimInstance Win32_Processor).Name");
        // 与 Linux 侧口径一致：都数逻辑处理器（Linux 数 `processor` 行）。
        let cores = std::env::var("NUMBER_OF_PROCESSORS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        (
            cpu,
            cores,
            powershell("[Environment]::OSVersion.VersionString"),
        )
    } else {
        let cpu = read_first_line_matching("/proc/cpuinfo", "model name")
            .unwrap_or_else(|| "unknown-cpu".to_string());
        // 直接数 `processor` 行：`cpu cores` 在同一物理封装的多核上会给"每颗核数"，
        // 容器里也可能缺字段，数行最不容易错。
        let cores = fs::read_to_string("/proc/cpuinfo").map_or(0, |t| {
            t.lines().filter(|l| l.starts_with("processor")).count()
        });
        // /etc/os-release 的 PRETTY_NAME 带引号，去掉首尾引号便于文件名与 JSON 使用。
        let os = read_first_line_matching("/etc/os-release", "PRETTY_NAME")
            .map(|v| v.trim_matches('"').to_string())
            // 精简镜像里没有 os-release：退回内核版本，至少能区分 Linux 版本线。
            .unwrap_or_else(|| command_line("uname", &["-sr"]));
        (cpu, cores, os)
    };
    Fingerprint {
        cpu,
        cores,
        os,
        rustc: format!("{} host={}", command_line("rustc", &["-V"]), host_triple()),
        commit: command_line("git", &["rev-parse", "--short", "HEAD"]),
    }
}

/// CPU 型号 → 文件名片段：只保留字母数字与 `-`，其余压成 `-`。
fn slug(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_dash = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

/// 从 `days` 起算的 UTC 日期，格式 `YYYY-MM-DD`（不引入时间库，手算历法）。
fn date_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = (secs / 86_400) as i64;
    // Howard Hinnant 的 civil_from_days：以 1970-01-01 为原点的公历换算。
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

/// 从一个 `estimates.json` 里抽出 median 估计（纳秒）。
///
/// criterion 的 JSON 是 `{"median":{"point_estimate":<f64>,...},...}`，
/// 这里只做最小解析：找到 `"point_estimate"` 后的第一个数字。解析失败返回 `None`。
fn median_ns(json: &str) -> Option<f64> {
    let start = json.find("\"point_estimate\"")?;
    let tail = json.get(start + "\"point_estimate\"".len()..)?;
    let colon = tail.find(':')?;
    let rest = tail.get(colon + 1..)?;
    let end = rest
        .find(|c: char| {
            !(c.is_ascii_digit() || c == '.' || c == '-' || c == 'e' || c == 'E' || c == '+')
        })
        .unwrap_or(rest.len());
    rest.get(..end)?.trim().parse::<f64>().ok()
}

struct Entry {
    name: String,
    median_ns: f64,
}

fn collect(dir: &Path, prefix: &str, out: &mut Vec<Entry>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            let seg = entry.file_name().to_string_lossy().to_string();
            let name = if prefix.is_empty() {
                seg.clone()
            } else {
                format!("{prefix}/{seg}")
            };
            if seg == "new" {
                let est = path.join("estimates.json");
                if let Ok(text) = fs::read_to_string(&est) {
                    if let Some(ns) = median_ns(&text) {
                        // `prefix` 到这里正好是 criterion 里的 bench id。
                        out.push(Entry {
                            name: prefix.to_string(),
                            median_ns: ns,
                        });
                    }
                }
                continue;
            }
            collect(&path, &name, out)?;
        }
    }
    Ok(())
}

/// 归档当前 criterion 结果，返回写出的文件路径。
///
/// `reference_only`：非主基线机型（云主机、CI runner）跑出来的数字只能同机前后比较，
/// 明确写进 JSON，避免日后被当成 G6 验收证据。
pub fn run(reference_only: bool) -> io::Result<PathBuf> {
    let root = criterion_dir();
    if !root.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "target/criterion 不存在：先跑 cargo bench",
        ));
    }
    let mut entries = Vec::new();
    collect(&root, "", &mut entries)?;
    // criterion 会为每个 bench 保留 `base`/`new` 等历史目录；只认 `new`（本次运行）。
    if entries.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "没有读到任何 criterion 估计值",
        ));
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));

    let fp = fingerprint();
    let out_dir = super::repo_root().join("bench_results");
    fs::create_dir_all(&out_dir)?;
    let path = out_dir.join(format!("{}-{}.json", slug(&fp.cpu), date_utc()));

    let mut json = String::new();
    json.push_str("{\n");
    let _ = writeln!(json, "  \"cpu\": \"{}\",", fp.cpu.replace('"', "'"));
    let _ = writeln!(json, "  \"cores\": {},", fp.cores);
    let _ = writeln!(json, "  \"os\": \"{}\",", fp.os.replace('"', "'"));
    let _ = writeln!(json, "  \"rustc\": \"{}\",", fp.rustc.replace('"', "'"));
    let _ = writeln!(json, "  \"commit\": \"{}\",", fp.commit);
    let _ = writeln!(
        json,
        "  \"reference_only\": {},",
        if reference_only { "true" } else { "false" }
    );
    if reference_only {
        json.push_str("  \"note\": \"非主基线机型：仅可同机前后比较，不作 G6 验收\",\n");
    }
    let _ = writeln!(json, "  \"criterion\": \"median.point_estimate\",");
    json.push_str("  \"benches\": [\n");
    for (i, e) in entries.iter().enumerate() {
        let _ = writeln!(
            json,
            "    {{ \"id\": \"{}\", \"median_ms\": {:.4} }}{}",
            e.name,
            e.median_ns / 1.0e6,
            if i + 1 == entries.len() { "" } else { "," }
        );
    }
    json.push_str("  ]\n}\n");
    fs::write(&path, json)?;
    println!("归档 {} 个 bench → {}", entries.len(), path.display());
    Ok(path)
}
