//! MP3 bit-exact 回归（09 C-27 的可执行形态）。
//!
//! 用法：
//! ```text
//! mp3bitexact [目录] [--emit]
//! ```
//! 默认目录 `fuzz/seeds/mp3_decode`，其中 `expected.tsv` 每行
//! `<文件名>\t<可播放帧数>\t<FNV-1a-64 十六进制>`。
//! 逐个解码为 f32 小端交织字节流，用 FNV-1a-64 与期望值比对；
//! 全绿 exit 0，任一不符打印差异并 exit 1。`--emit` 只打印实测值，用于重算清单。
//!
//! 为什么不用 MD5：09 里记录的 MD5 由 `md5sum` 独立核算，是**人读证据**；
//! 本工具要能在无外部命令的环境自证，故用 8 行实现的 FNV-1a-64，
//! 不引入新依赖（08 协作规程：新增依赖需单独授权）。

use std::io::Write;
use std::path::{Path, PathBuf};

use audiodec::core::{Decoder, Mp3Decoder};
use audiodec::io::FileSource;

/// FNV-1a-64：偏移基与质数取规范值。
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

fn fnv1a64(bytes: &[u8], mut h: u64) -> u64 {
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// 解码一个文件，返回（可播放帧数，f32 字节流哈希）。
fn digest(path: &Path) -> Result<(u64, u64), String> {
    let src = FileSource::open(path).map_err(|e| format!("{}: {e:?}", path.display()))?;
    let mut dec = Mp3Decoder::new();
    dec.open(Box::new(src))
        .map_err(|e| format!("{}: {e:?}", path.display()))?;
    let nch = usize::from(dec.get_pcm_format().channels).max(1);
    let mut buf = vec![0.0f32; 1152 * nch];
    let mut hash = FNV_OFFSET;
    let mut frames = 0u64;
    loop {
        let n = dec
            .read_f32(&mut buf)
            .map_err(|e| format!("{}: {e:?}", path.display()))?;
        if n == 0 {
            break;
        }
        frames += (n / nch) as u64;
        let mut bytes = Vec::with_capacity(n * 4);
        for v in buf.iter().take(n) {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        hash = fnv1a64(&bytes, hash);
    }
    Ok((frames, hash))
}

/// 读 `expected.tsv`：`文件名 \t 帧数 \t 哈希`。
fn load_expected(path: &Path) -> Result<Vec<(String, u64, u64)>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut rows = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut it = line.split('\t');
        let name = it.next().ok_or("清单行缺文件名")?.to_string();
        let frames = it.next().ok_or("清单行缺帧数")?;
        let hash = it.next().ok_or("清单行缺哈希")?;
        rows.push((
            name,
            frames.parse::<u64>().map_err(|e| e.to_string())?,
            u64::from_str_radix(hash.trim_start_matches("0x"), 16).map_err(|e| e.to_string())?,
        ));
    }
    Ok(rows)
}

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let mut dir = PathBuf::from("fuzz/seeds/mp3_decode");
    let mut emit = false;
    for a in args.by_ref() {
        if a == "--emit" {
            emit = true;
        } else {
            dir = PathBuf::from(a);
        }
    }

    if emit {
        let mut out = std::io::stdout().lock();
        for entry in std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))? {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("mp3") {
                continue;
            }
            let (frames, hash) = digest(&path)?;
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or("非法文件名")?;
            let _ = writeln!(out, "{name}\t{frames}\t{hash:016x}");
        }
        return Ok(());
    }

    let rows = load_expected(&dir.join("expected.tsv"))?;
    let mut bad = 0usize;
    for (name, want_frames, want_hash) in &rows {
        let (frames, hash) = digest(&dir.join(name))?;
        let ok = frames == *want_frames && hash == *want_hash;
        if !ok {
            bad += 1;
            println!(
                "FAIL {name}: frames {frames}（期望 {want_frames}）hash {hash:016x}（期望 {want_hash:016x}）"
            );
        } else {
            println!("ok   {name}  frames={frames}  {hash:016x}");
        }
    }
    if bad > 0 {
        return Err(format!("{bad} 个样本与 C-27 基线不符"));
    }
    println!("---\n{} 个样本全部 bit-exact（09 C-27）", rows.len());
    Ok(())
}
