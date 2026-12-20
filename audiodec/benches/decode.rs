//! 吞吐 / 延迟 / seek 基准（03 第七编）。
//!
//! 素材：`target/bench-assets/`（`cargo run -q -p xtask -- gen-assets` 生成，不入库）；
//! FLAC/MP3/AAC 用仓库内既有的小样本（单文件 <1MB，符合 03 9.2 入库规则）。
//!
//! 结果归档：`cargo run -q -p xtask -- bench-report` → `bench_results/<cpu>-<date>.json`。
//! 本轮只做"存基线"，不设阈值；G6 的达标判定只认主基线机型（AMD Ryzen 5 3500U，03 第一编）跑出来的数字。

use std::path::{Path, PathBuf};

use audiodec::core::{
    probe, AacDecoder, AlacDecoder, Decoder, FlacDecoder, Format, Mp3Decoder, Mp4AacDecoder,
    OggFlacDecoder, PcmFormat, WavDecoder,
};
use audiodec::io::FileSource;
use criterion::{criterion_group, criterion_main, BatchSize, Criterion, Throughput};

/// 一次读取的缓冲区：4096 采样（立体声即 2048 帧），与典型宿主一致。
const CHUNK: usize = 4096;

fn repo(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(rel)
}

fn bench_asset(name: &str) -> PathBuf {
    repo("target/bench-assets").join(name)
}

/// 按探测结果建解码器并打开。
fn open(path: &Path) -> (Box<dyn Decoder>, PcmFormat) {
    let mut src = FileSource::open(path).expect("素材必须可读：先跑 xtask gen-assets");
    let format = probe(&mut src).expect("素材必须可探测");
    let mut dec: Box<dyn Decoder> = match format {
        Format::Wav => Box::new(WavDecoder::new()),
        Format::Flac => Box::new(FlacDecoder::new()),
        Format::Mp3 => Box::new(Mp3Decoder::new()),
        Format::Aac => Box::new(AacDecoder::new()),
        Format::OggFlac => Box::new(OggFlacDecoder::new()),
        Format::Mp4 => Box::new(Mp4AacDecoder::new()),
        Format::Alac => Box::new(AlacDecoder::new()),
    };
    let src = FileSource::open(path).expect("素材必须可读");
    dec.open(Box::new(src)).expect("open 必须成功");
    let fmt = dec.get_pcm_format();
    (dec, fmt)
}

/// 从头解完整个文件，返回交付的交织采样数。
fn decode_all(dec: &mut Box<dyn Decoder>, pcm: &mut [f32]) -> usize {
    let mut total = 0usize;
    loop {
        match dec.read_f32(pcm) {
            Ok(0) => return total,
            Ok(n) => total += n,
            Err(err) => panic!("read_f32 失败：{err:?}"),
        }
    }
}

/// 素材缺失时给出明确指引后跳过（CI 没跑 gen-assets 时不该红，但也不能假装测过）。
fn missing(path: &Path) -> bool {
    if path.exists() {
        return false;
    }
    eprintln!(
        "跳过：{} 不存在，先跑 cargo run -q -p xtask -- gen-assets",
        path.display()
    );
    true
}

/// 逐格式整文件解码吞吐（03 7.1 `normal_44k_stereo_16bit` 的首用例 + 三格式扩展）。
fn throughput(c: &mut Criterion) {
    let normal = bench_asset("normal_44k_stereo_16bit.wav");
    let cases: [(&str, PathBuf); 4] = [
        ("wav_44k_stereo_16bit", normal),
        (
            "flac_16k_stereo_16bit",
            repo("fuzz/seeds/flac_decode/05_ramp_stereo16.flac"),
        ),
        ("mp3_44k_stereo", repo("fuzz/seeds/mp3_decode/t_a.mp3")),
        (
            "aac_44k_stereo",
            repo("audiodec-core/tests/data/aac/aac_44100_2_128k.aac"),
        ),
    ];

    let mut group = c.benchmark_group("throughput");
    for (name, path) in cases {
        if missing(&path) {
            continue;
        }
        // 先真解一遍拿实际交付的 PCM 字节数：AAC 没有 Xing/TOC 类索引，
        // `get_total_frames()` 为 None，不能用它算吞吐（否则 thrpt 恒为 0）。
        let pcm_bytes = {
            let (mut dec, _) = open(&path);
            let mut pcm = vec![0.0f32; CHUNK];
            decode_all(&mut dec, &mut pcm) as u64 * 4
        };
        // 吞吐按"每秒交付的 PCM 字节"报，便于横向比。
        group.throughput(Throughput::Bytes(pcm_bytes));
        group.bench_function(name, |b| {
            b.iter_batched(
                || open(&path),
                |(mut dec, _)| {
                    let mut pcm = vec![0.0f32; CHUNK];
                    decode_all(&mut dec, &mut pcm)
                },
                BatchSize::SmallInput,
            );
        });
    }
    group.finish();
}

/// 长时素材：中点 seek 后连续读 30 秒，覆盖无索引定位与长流读取路径。
fn large_stream(c: &mut Criterion) {
    let path = bench_asset("large_10min.wav");
    if missing(&path) {
        return;
    }
    let (dec, fmt) = open(&path);
    let channels = u64::from(fmt.channels.max(1));
    let rate = u64::from(fmt.sample_rate.max(1));
    let total = dec.get_total_frames().unwrap_or(0);
    let middle = total / 2;
    const WINDOW_SECS: u64 = 30;
    let want_frames = rate * WINDOW_SECS;

    let mut group = c.benchmark_group("large_10min");
    group.throughput(Throughput::Bytes(want_frames * channels * 4));
    group.sample_size(10);
    group.bench_function("mid_seek_plus_30s", |b| {
        b.iter_batched(
            || open(&path),
            |(mut dec, _)| {
                dec.seek(middle).expect("seek 必须成功");
                let mut pcm = vec![0.0f32; CHUNK];
                let mut got = 0u64;
                while got < want_frames {
                    match dec.read_f32(&mut pcm) {
                        Ok(0) => break,
                        Ok(n) => got += n as u64 / channels,
                        Err(err) => panic!("read_f32 失败：{err:?}"),
                    }
                }
                got
            },
            BatchSize::SmallInput,
        );
    });
    group.finish();
}

/// 随机 seek 1000 次（03 7.1 `seek_random_1000`）。
///
/// 位置由固定 LCG 产生：跨机器、跨版本可比，不依赖系统随机源。
fn seek_random(c: &mut Criterion) {
    let wav = bench_asset("large_10min.wav");
    let mp3 = repo("fuzz/seeds/mp3_decode/t_a.mp3");

    let mut group = c.benchmark_group("seek_random_1000");
    group.sample_size(10);
    for (name, path) in [("wav_10min", wav), ("mp3_seed", mp3)] {
        if missing(&path) {
            continue;
        }
        let (dec, _) = open(&path);
        let total = dec.get_total_frames().unwrap_or(0).max(1);
        group.bench_function(name, |b| {
            b.iter_batched(
                || open(&path),
                |(mut dec, _)| {
                    let mut rng = 0x2026_1218u64;
                    let mut hits = 0u64;
                    for _ in 0..1000 {
                        rng = rng.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                        let target = rng % total;
                        match dec.seek(target) {
                            Ok(_) => hits += 1,
                            Err(err) => panic!("seek 失败：{err:?}"),
                        }
                    }
                    hits
                },
                BatchSize::SmallInput,
            );
        });
    }
    group.finish();
}

/// 首帧延迟（03 7.1 `first_frame_latency`）：open + 首次读到 ≥1024 帧。
fn first_frame_latency(c: &mut Criterion) {
    let cases: [(&str, PathBuf); 4] = [
        (
            "wav_44k_stereo_16bit",
            bench_asset("normal_44k_stereo_16bit.wav"),
        ),
        (
            "flac_16k_stereo_16bit",
            repo("fuzz/seeds/flac_decode/05_ramp_stereo16.flac"),
        ),
        ("mp3_44k_stereo", repo("fuzz/seeds/mp3_decode/t_a.mp3")),
        (
            "aac_44k_stereo",
            repo("audiodec-core/tests/data/aac/aac_44100_2_128k.aac"),
        ),
    ];
    let mut group = c.benchmark_group("first_frame_latency");
    group.sample_size(50);
    for (name, path) in cases {
        if missing(&path) {
            continue;
        }
        group.bench_function(name, |b| {
            b.iter_batched(
                || open(&path),
                |(mut dec, fmt)| {
                    let channels = usize::from(fmt.channels.max(1));
                    let mut pcm = vec![0.0f32; 1024 * channels];
                    dec.read_f32(&mut pcm).expect("首次读必须成功")
                },
                BatchSize::SmallInput,
            );
        });
    }
    group.finish();
}

criterion_group!(
    benches,
    throughput,
    large_stream,
    seek_random,
    first_frame_latency
);
criterion_main!(benches);
