//! AAC-LC 解码器（M3.5）。当前到比例因子：ADTS 切帧 + `ics_info` + 码本表 + 比例因子。

pub mod adts;
pub mod bits;
pub mod huffman;
pub mod hufftab_sf;
pub mod ics;
pub mod scf;
pub mod sfb;
