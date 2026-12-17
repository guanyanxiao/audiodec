//! 侧信息零容差回归（09 C-30 第 7 项第 1 目）。
//!
//! 快照内容：每帧每声道的元素 id/tag、common_window、`ms_mask_present`、`ms_used`、
//! 窗序/窗形、`max_sfb`、窗组数与各组长度、逐带码本、逐带比例因子。
//! 只做"防退化"：正确性依据是一次性对参考实现核定的记录（05 T82-T86、09 C-30），
//! 现编参考实现逐采样对拍的活口径由 `.github/workflows/ci.yml` 的 `aac-pcm-tol` 承担。
//!
//! 重新生成：`AAC_STAGE_UPDATE=1 cargo test -p audiodec-core --test aac_stage_golden`

use audiodec_core::decoders::aac::adts::AdtsFrames;
use audiodec_core::decoders::aac::ics::{parse_block, BandCodebooks, ElementHead, IcsInfo};
use audiodec_core::decoders::aac::scf::ScaleFactors;

const GOLDEN: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/data/aac/stage_golden.tsv"
);

const SAMPLES: [(&str, &[u8]); 5] = [
    (
        "aac_44100_2_192k.aac",
        include_bytes!("data/aac/aac_44100_2_192k.aac"),
    ),
    (
        "aac_44100_2_128k.aac",
        include_bytes!("data/aac/aac_44100_2_128k.aac"),
    ),
    (
        "aac_48000_2_256k.aac",
        include_bytes!("data/aac/aac_48000_2_256k.aac"),
    ),
    (
        "aac_22050_1_64k.aac",
        include_bytes!("data/aac/aac_22050_1_64k.aac"),
    ),
    (
        "aac_16000_1_32k.aac",
        include_bytes!("data/aac/aac_16000_1_32k.aac"),
    ),
];

fn band_hex(cb: &BandCodebooks, ics: &IcsInfo) -> String {
    let (_, groups) = ics.group_lengths();
    let max_sfb = usize::from(ics.max_sfb);
    let mut out = String::new();
    for band_codes in cb.iter().take(groups) {
        for code in band_codes.iter().take(max_sfb) {
            out.push_str(&format!("{code:02x}"));
        }
    }
    out
}

fn scf_hex(scf: &ScaleFactors, ics: &IcsInfo) -> String {
    let (_, groups) = ics.group_lengths();
    let max_sfb = usize::from(ics.max_sfb);
    let mut out = String::new();
    for sfo in scf.sfo.iter().take(groups) {
        for band in sfo.iter().take(max_sfb) {
            out.push_str(&format!("{:04x}", *band as u16));
        }
    }
    out
}

fn snapshot(name: &str, head: &ElementHead, frame: usize, ch: usize, out: &mut String) {
    let Some(ics) = head.ics else { return };
    let pair = match ch {
        0 => (head.sections.as_ref(), head.scf.as_ref()),
        _ => (
            head.second.as_ref().map(|s| &s.sections),
            head.second.as_ref().map(|s| &s.scf),
        ),
    };
    let (Some(cb), Some(scf)) = pair else { return };
    let (group_lengths, groups) = ics.group_lengths();
    let glens = group_lengths
        .iter()
        .take(groups)
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let cbs = band_hex(cb, &ics);
    let scf_str = scf_hex(scf, &ics);
    out.push_str(&format!(
        "{name}\t{frame}\t{:?}\t{ch}\t{}\t{}\t{}\t{:x}\t{:?}\t{}\t{}\t{}\t{}\t{}\t{}\n",
        head.id,
        head.instance_tag,
        u8::from(head.common_window),
        head.ms_mask_present,
        head.ms_used,
        ics.window_sequence,
        u8::from(ics.window_shape),
        ics.max_sfb,
        groups,
        glens,
        if cbs.is_empty() { "-" } else { &cbs },
        if scf_str.is_empty() { "-" } else { &scf_str }
    ));
}

fn render() -> String {
    let mut out = String::new();
    out.push_str("# AAC 侧信息快照（09 C-30 第 7 项第 1 目）。列：样本 帧 元素 实例tag 声道 common_window ms_mask_present ms_used 窗序 窗形 max_sfb 窗组数 组长度 逐带码本 逐带比例因子\n");
    for (name, buf) in SAMPLES {
        for (i, (at, hdr)) in AdtsFrames::new(buf).expect("ADTS 切帧").enumerate() {
            let start = at + hdr.header_len();
            let payload = &buf[start..start + hdr.payload_len()];
            let Ok(heads) = parse_block(payload, hdr.sampling_index) else {
                continue;
            };
            let channels = if heads.iter().any(|h| h.second.is_some()) {
                2
            } else {
                1
            };
            for head in &heads {
                for ch in 0..channels {
                    snapshot(name, head, i, ch, &mut out);
                }
            }
        }
    }
    out
}

#[test]
fn stage_snapshot_matches_golden() {
    let got = render();
    if std::env::var_os("AAC_STAGE_UPDATE").is_some() {
        std::fs::write(GOLDEN, &got).expect("写快照");
        return;
    }
    let want = std::fs::read_to_string(GOLDEN).expect("读快照");
    assert_eq!(
        got.lines().count(),
        want.lines().count(),
        "快照行数不一致（样本帧数变了？）"
    );
    for (i, (a, b)) in got.lines().zip(want.lines()).enumerate() {
        assert_eq!(a, b, "第 {} 行侧信息与快照不符", i + 1);
    }
}
