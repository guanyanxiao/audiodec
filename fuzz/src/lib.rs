//! fuzz target 共用件：单次解码调用的挂起预算（09 C-35 R-01，05 T91）。
//!
//! 预算 = `max(floor_us, FRAME_BUDGET_US × 本次样点 / 1024)`。
//! `floor_us` 由各 target 按**格式的重同步成本模型**传入，不是全局常量：
//! flac 的重同步是逐字节扫描（最多 `MAX_RESYNC = 64 KiB` 次 header 尝试），
//! 工作量由输入字节数驱动、与本次产出的样点数无关，故用 `FLAC_FLOOR_US`；
//! 其余格式暂用 `FLOOR_US`，等各自的实测数据出来再按同一方法标定。
//!
//! 下限不是「为了让 fuzz 跑得更久而放宽」：真挂起是无穷耗时，1 s 与 100 ms
//! 的检测力等价；libFuzzer 的 `-timeout=30` 仍是第二道防线。
//!
//! **依赖关系**：`FLAC_FLOOR_US` 是当前"逐字节重同步"实现的产物，不是 FLAC
//! 格式的固有属性。将来若重同步改成非逐字节（SIMD 批量找同步字、连续失败后
//! 块级跳过等），必须重新标定这个下限，否则检测力被无谓削弱。

/// 下限吞吐（1024 采样 = 100 ms，44.1k/48k 基准），按样点等比。
pub const FRAME_BUDGET_US: u128 = 100_000;

/// 默认单次调用下限：容器层无逐字节重同步时的基准值（aac/mp3/wav 暂用）。
pub const FLOOR_US: u128 = 100_000;

/// flac 单次调用下限：覆盖「逐字节重同步扫完 64 KiB 垃圾仍几乎不产出样点」的
/// 最坏合法开销（64 KiB × ~1.6 µs/字节 ≈ 105 ms，留约 9 倍余量）。
pub const FLAC_FLOOR_US: u128 = 1_000_000;

/// `samples` 为本次 `read_*` 返回的**交错**样点数，`channels` 为声道数；
/// 无产出（`Ok(0)` / 错误）按 1024 采样计；`floor_us` 见模块文档。
pub fn call_budget_us(samples: usize, channels: usize, floor_us: u128) -> u128 {
    debug_assert!(
        floor_us >= FLOOR_US,
        "挂起预算下限不得低于基准值 {FLOOR_US} us，收到 {floor_us} us（否则所有输入都会立刻超时）"
    );
    let frames = (samples / channels.max(1)).max(1024) as u128;
    floor_us.max(FRAME_BUDGET_US * frames / 1024)
}
