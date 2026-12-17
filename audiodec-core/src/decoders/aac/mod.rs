//! AAC-LC 解码器（M3.5）。当前到语法元素头：ADTS 切帧 + `ics_info`。

pub mod adts;
pub mod bits;
pub mod ics;
