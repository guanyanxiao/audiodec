//! 头文件 ↔ 实现 名称一致性检查（02 第九编）。
//!
//! M1 口径：按**源码**比对（`include/audio_decoder.h` 的声明 ↔ `src/lib.rs` 的
//! `extern "C" fn` 定义）。二进制级导出符号比对需要 `nm`/`dumpbin`，本机当前
//! 工具链没有 binutils，留到 M4 打包阶段接入（见 04 第八编 CI 门禁待接项）。

use std::collections::BTreeSet;

const HEADER: &str = include_str!("../../include/audio_decoder.h");
const IMPL: &str = include_str!("../src/lib.rs");

fn collect(text: &str, needle: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut rest = text;
    while let Some(idx) = rest.find(needle) {
        let tail = &rest[idx + needle.len()..];
        let end = tail
            .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
            .unwrap_or(tail.len());
        out.insert(format!("audio_decoder_{}", &tail[..end]));
        rest = &tail[end..];
    }
    out
}

#[test]
fn header_and_impl_declare_same_symbols() {
    let declared = collect(HEADER, "audio_decoder_");
    let defined = collect(IMPL, "extern \"C\" fn audio_decoder_");

    assert_eq!(declared, defined, "头文件与实现的导出名不一致");
    assert_eq!(declared.len(), 16, "ABI 函数表应为 16 项（02 7.2）");
}

#[test]
fn header_keeps_required_boilerplate() {
    // 只允许 stdint / stddef。
    assert!(HEADER.contains("#include <stdint.h>"));
    assert!(HEADER.contains("#include <stddef.h>"));
    assert!(!HEADER.contains("<stdio.h>"));
    assert!(!HEADER.contains("<stdbool.h>"));

    // extern "C" 保护与版本宏。
    assert!(HEADER.contains("extern \"C\""));
    assert!(HEADER.contains("#define AUDIO_DECODER_ABI_VERSION 1"));

    // 专利与许可声明必须在头文件里（02 第九编）。
    assert!(HEADER.contains("保留所有权利"));
    assert!(HEADER.contains("专利"));
    assert!(HEADER.contains("互操作"));

    // 已知 ABI 陷阱的注释必须在头文件里出现。
    assert!(HEADER.contains("known == 0"));
    assert!(HEADER.contains("交织元素数"));
    assert!(HEADER.contains("采样帧"));
}
