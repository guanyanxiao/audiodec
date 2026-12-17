//! 脉冲数据（`pulse_data()`）：低频量化脉冲补正。
//!
//! 语法在 `scale_factor_data` 之后、`tns_data` 之前；即使本仓暂时不做"应用"，
//! 也必须按语法把位读掉，否则后续 `spectral_data` 会从错位的位置开始读（05 T73）。

use super::bits::BitReader;
use crate::error::DecodeError;

/// 脉冲补正点。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pulse {
    /// 起始比例因子带。
    pub start_sfb: u8,
    /// 补正点：`(band_offset, amplitude)`。
    pub points: [(u8, u8); 4],
    /// 实际点数（1..=4）。
    pub count: u8,
}

/// 解 `pulse_data()`。`pulse_data_present` 为 0 时返回 `None`。
pub fn parse(br: &mut BitReader<'_>) -> Result<Option<Pulse>, DecodeError> {
    if br.read(1)? == 0 {
        return Ok(None);
    }
    let count = br.read(2)? as u8 + 1;
    let start_sfb = br.read(6)? as u8;
    let mut points = [(0u8, 0u8); 4];
    for slot in points.iter_mut().take(usize::from(count)) {
        let offset = br.read(5)? as u8;
        let amplitude = br.read(4)? as u8;
        *slot = (offset, amplitude);
    }
    Ok(Some(Pulse {
        start_sfb,
        points,
        count,
    }))
}
