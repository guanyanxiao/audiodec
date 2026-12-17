//! AAC-LC 解码器（M3.5）。已打通 ADTS 切帧 → `ics_info` → section/比例因子 → 频谱 → MS/PNS → TNS → IMDCT/加窗/重叠，尚缺整帧组装与 PCM 输出。

pub mod adts;
pub mod bits;
mod cos_tab;
pub mod huffman;
pub mod hufftab_sf;
pub mod hufftab_spec;
pub mod ics;
pub mod imdct;
pub mod pns;
pub mod pow43;
pub mod pulse;
pub mod scf;
pub mod sfb;
pub mod spec;
pub mod stereo;
pub mod tns;
pub mod window;
mod window_tab;
