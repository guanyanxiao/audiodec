//! 无 SEEKTABLE 时靠帧头锚点定位：落点必须与从头线性解码逐样本一致。
//!
//! 样本 `data/no_seektable.flac`（22.05 kHz / 单声道 / 20 秒，ffmpeg 转码产物，
//! 元数据只有 STREAMINFO + VORBIS_COMMENT，确认没有 SEEKTABLE）。

use std::sync::Arc;

use audiodec_core::{BytesSource, Decoder, FlacDecoder};

fn load() -> Arc<[u8]> {
    let path = format!(
        "{}/tests/data/no_seektable.flac",
        env!("CARGO_MANIFEST_DIR")
    );
    let bytes = std::fs::read(&path).expect("读取样本失败");
    Arc::from(bytes)
}

fn open(data: &Arc<[u8]>) -> FlacDecoder {
    let mut d = FlacDecoder::new();
    d.open(Box::new(BytesSource::new(Arc::clone(data))))
        .expect("打开失败");
    d
}

/// 从头把整首歌线性解出来，作为“绝对真相”。
fn linear_pcm(data: &Arc<[u8]>) -> Vec<f32> {
    let mut d = open(data);
    let mut all: Vec<f32> = Vec::new();
    let mut scratch = vec![0f32; 1024];
    loop {
        let n = d.read_f32(&mut scratch).expect("线性解码失败");
        if n == 0 {
            break;
        }
        all.extend_from_slice(scratch.get(..n).expect("越界"));
    }
    all
}

#[test]
fn anchor_seek_matches_linear_decode() {
    let data = load();
    let truth = linear_pcm(&data);
    let probe = open(&data);
    let total = probe.get_total_frames().expect("总帧数未知");
    // 样本没有 SEEKTABLE：pick_seekpoint 必然返回 None，走的正是锚点路径。
    assert!(!probe.has_seek_index(), "样本必须没有内建索引");

    let targets = [
        1,
        total / 9,
        total / 5,
        total / 3,
        total / 2,
        total * 7 / 10,
        total * 9 / 10,
        total.saturating_sub(257),
    ];

    for target in targets {
        let mut fast = open(&data);
        let landed = fast.seek(target).expect("锚点 seek 失败");
        let mut got = vec![0f32; 256];
        let n = fast.read_f32(&mut got).expect("锚点读取失败");
        got.truncate(n);

        // 落点必须精确：锚点只改变“从哪帧开始解”，不改变“解到哪”。
        assert_eq!(landed, target, "target={target} 落点不等于目标");
        let want = truth.get(target as usize..).expect("越界");
        assert_eq!(
            got[..],
            want[..got.len()],
            "target={target} PCM 与线性解码不一致"
        );
    }
}

#[test]
fn repeated_seeks_reuse_anchor_table() {
    // 同一实例连续跳：第二次起应当命中上次校准出的锚点，结果仍要逐样本一致。
    let data = load();
    let truth = linear_pcm(&data);
    let mut d = open(&data);
    let total = d.get_total_frames().expect("总帧数未知");
    let targets = [total / 4, total * 3 / 4, total / 8, total * 5 / 8];

    for target in targets {
        let landed = d.seek(target).expect("seek 失败");
        assert_eq!(landed, target, "target={target} 落点不等于目标");
        let mut got = vec![0f32; 256];
        let n = d.read_f32(&mut got).expect("读取失败");
        got.truncate(n);
        let want = truth.get(target as usize..).expect("越界");
        assert_eq!(got[..], want[..got.len()], "target={target} PCM 不一致");
    }
}
