//! audiodec 解码核心。
//!
//! `no_std + alloc`，不含文件系统、网络、线程等任何平台能力。
//! 分层与接口约束见 `docs/01-项目宪法.md`、`docs/02-架构与接口规范.md`；
//! 内存预算与热路径禁令见 `docs/03-性能与内存规范.md`。

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

extern crate alloc;

// L1 数据源 / L2 比特流 / L3 解码器 / L4 适配 / L5 探测，按 M1 顺序逐个落地（docs/00 第五编）。
