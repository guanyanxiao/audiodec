//! 外部帧索引：扫描产出的索引点必须自洽，注入后 seek 结果必须与线性解码逐样本一致。

use std::sync::Arc;

use audiodec_core::{BytesSource, Decoder, FlacDecoder};

fn load(name: &str) -> Arc<[u8]> {
    let path = format!(
        "{}/../fuzz/seeds/flac_decode/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    let bytes = std::fs::read(&path).expect("读取种子失败");
    Arc::from(bytes)
}

fn open(data: Arc<[u8]>) -> FlacDecoder {
    let mut d = FlacDecoder::new();
    d.open(Box::new(BytesSource::new(data))).expect("打开失败");
    d
}

#[test]
fn index_points_are_monotonic_and_start_at_zero() {
    for name in ["05_ramp_stereo16.flac", "06_noise_stereo24.flac"] {
        let mut scanner = open(load(name));
        let points = scanner.build_seek_index().expect("扫描失败");
        assert!(!points.is_empty(), "{name} 未产出索引点");
        assert_eq!(points[0], (0, 0), "{name} 首点必须是 (0, 0)");
        for pair in points.windows(2) {
            let (prev_sample, prev_off) = pair[0];
            let (next_sample, next_off) = pair[1];
            assert!(next_sample > prev_sample, "{name} 采样号未严格递增");
            assert!(next_off > prev_off, "{name} 字节偏移未严格递增");
        }
    }
}

#[test]
fn indexed_seek_matches_linear_decode() {
    let data = load("06_noise_stereo24.flac");
    let mut scanner = open(Arc::clone(&data));
    let points = scanner.build_seek_index().expect("扫描失败");
    let total = scanner.get_total_frames().expect("总帧数未知");

    // 采样点覆盖：开头、每个索引点、索引点之间、末尾附近。
    let mut targets: Vec<u64> = Vec::new();
    for (sample, _) in points.iter().step_by(3) {
        targets.push(*sample);
        targets.push(sample + 1);
    }
    targets.push(total / 2);
    targets.push(total.saturating_sub(1));

    for target in targets {
        let mut plain = open(Arc::clone(&data));
        let landed_plain = plain.seek(target).expect("线性 seek 失败");
        let mut want = vec![0f32; 256];
        let n_plain = plain.read_f32(&mut want).expect("线性读失败");

        let mut indexed = open(Arc::clone(&data));
        indexed.set_seek_index(&points);
        let landed_indexed = indexed.seek(target).expect("索引 seek 失败");
        let mut got = vec![0f32; 256];
        let n_indexed = indexed.read_f32(&mut got).expect("索引读失败");

        assert_eq!(landed_plain, landed_indexed, "target={target} 落点不一致");
        assert_eq!(n_plain, n_indexed, "target={target} 读取长度不一致");
        assert_eq!(want, got, "target={target} PCM 不一致");
    }
}
