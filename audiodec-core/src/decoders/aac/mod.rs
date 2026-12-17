//! AAC-LC 解码器（M3.5）。当前到比例因子 + 频谱码表：ADTS 切帧 + `ics_info` + 码本表 + 比例因子。

pub mod adts;
pub mod bits;
pub mod huffman;
pub mod hufftab_sf;
pub mod hufftab_spec;
pub mod ics;
pub mod pns;
pub mod pow43;
pub mod pulse;
pub mod scf;
pub mod sfb;
pub mod spec;
pub mod stereo;
pub mod tns;
