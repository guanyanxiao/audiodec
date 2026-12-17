//! AAC-LC 解码器（M3.5）。当前到语法元素头：ADTS 切帧 + `ics_info` + 比例因子带表。

pub mod adts;
pub mod bits;
pub mod ics;
pub mod sfb;
