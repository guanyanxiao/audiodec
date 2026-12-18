//! `gen-assets`：确定性生成基准素材（03 第七编 7.1、裁定 C-15）。
//!
//! 素材不入库，一律生成到 `target/bench-assets/`（gitignore）。
//! 同一 seed + 同一代码 → 逐字节相同，所以只需把 seed 与文件哈希记进 `assets.json`。

use std::fs;
use std::io::{self, Write as _};
use std::path::PathBuf;

/// 全局 seed：改动它等于换一套素材，必须同步更新 `assets.json` 与结果归档里的记录。
const SEED: u64 = 0x5eed_2026_1218_0001;

/// FNV-1a-64：与 `audiodec` 的 bit-exact 工具同款，便于人读核对。
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

struct Lcg(u64);

impl Lcg {
    fn next_u32(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as u32
    }

    /// −1.0..1.0 的确定性抖动，避免生成纯周期信号。
    fn noise(&mut self) -> f32 {
        (self.next_u32() as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h = FNV_OFFSET;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// 生成 16bit PCM 的 WAV 字节流。
///
/// 内容：每声道两条正弦（基频 + 五度泛音）+ 低幅确定性噪声，
/// 既有可测的频谱结构，又不是纯周期信号。
fn wav_pcm16(channels: u16, rate: u32, seconds: u32) -> Vec<u8> {
    let frames = rate as usize * seconds as usize;
    let data_len = frames * usize::from(channels) * 2;
    let mut out = Vec::with_capacity(44 + data_len);
    let riff_len = 36 + data_len as u32;

    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // fmt 块长度
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    let byte_rate = rate * u32::from(channels) * 2;
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&(channels * 2).to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_len as u32).to_le_bytes());

    let mut rng = Lcg(SEED);
    let mut phases = [0.0f32; 8];
    for (i, p) in phases.iter_mut().enumerate() {
        *p = (i as f32) * 0.13;
    }
    for n in 0..frames {
        let t = n as f32 / rate as f32;
        for ch in 0..usize::from(channels) {
            // 每声道基频不同，声像与频谱都不对称，便于发现"只解了第一个声道"。
            let f0 = 220.0 * (1.0 + ch as f32 * 0.5);
            let phase = phases.get(ch).copied().unwrap_or(0.0);
            let s = 0.55 * (2.0 * std::f32::consts::PI * f0 * t + phase).sin()
                + 0.2 * (2.0 * std::f32::consts::PI * f0 * 1.5 * t).sin()
                + 0.02 * rng.noise();
            let v = (s.clamp(-1.0, 1.0) * 32_767.0) as i16;
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    out
}

/// 素材清单：名称、时长、格式参数都写进 `assets.json`，便于复现与对账。
struct Asset {
    name: &'static str,
    channels: u16,
    rate: u32,
    seconds: u32,
    purpose: &'static str,
}

const ASSETS: &[Asset] = &[
    Asset {
        name: "normal_44k_stereo_16bit.wav",
        channels: 2,
        rate: 44_100,
        seconds: 30,
        purpose: "常规素材：吞吐与首帧延迟的主用例",
    },
    Asset {
        name: "large_10min.wav",
        channels: 1,
        rate: 16_000,
        seconds: 600,
        purpose: "长时素材：无索引定位、长流读取路径；用 16k 单声道控制体积",
    },
];

/// 生成全部素材，返回摘要行数（供 CI 日志核对）。
pub fn run() -> io::Result<usize> {
    let dir = super::repo_root().join("target/bench-assets");
    fs::create_dir_all(&dir)?;
    let mut manifest = String::new();
    manifest.push_str("{\n");
    manifest.push_str(&format!("  \"seed\": \"{SEED:#x}\",\n"));
    manifest.push_str("  \"hash\": \"FNV-1a-64\",\n");
    manifest.push_str("  \"assets\": [\n");

    for (i, asset) in ASSETS.iter().enumerate() {
        let bytes = wav_pcm16(asset.channels, asset.rate, asset.seconds);
        let path: PathBuf = dir.join(asset.name);
        fs::write(&path, &bytes)?;
        let hash = fnv1a64(&bytes);
        println!(
            "{}  {} B  fnv1a64={hash:016x}  （{}）",
            path.display(),
            bytes.len(),
            asset.purpose
        );
        manifest.push_str(&format!(
            "    {{ \"name\": \"{}\", \"bytes\": {}, \"fnv1a64\": \"{hash:016x}\", \"channels\": {}, \"sample_rate\": {}, \"seconds\": {}, \"purpose\": \"{}\" }}{}\n",
            asset.name,
            bytes.len(),
            asset.channels,
            asset.rate,
            asset.seconds,
            asset.purpose,
            if i + 1 == ASSETS.len() { "" } else { "," }
        ));
    }
    manifest.push_str("  ]\n}\n");
    let manifest_path = dir.join("assets.json");
    let mut f = fs::File::create(&manifest_path)?;
    f.write_all(manifest.as_bytes())?;
    println!("清单：{}", manifest_path.display());
    Ok(ASSETS.len())
}
