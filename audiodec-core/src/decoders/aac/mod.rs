//! AAC-LC 解码器（M3.5）。已打通 ADTS 切帧 → `ics_info` → section/比例因子 → 频谱 → PNS → M/S → 强度立体声 → TNS → IMDCT → 加窗/重叠 → PCM（整帧组装见 [`frame`]），真实样本对拍总 SNR 135 dB 以上。

pub mod adts;
pub mod bits;
mod cos_tab;
pub mod decoder;
pub mod frame;
pub mod huffman;
pub mod hufftab_sf;
pub mod hufftab_spec;
pub mod ics;
pub mod imdct;
pub mod latm;
pub mod pns;
pub mod pow43;
pub mod ps;
mod pstab;
pub mod pulse;
pub mod sbr;
mod sbrtab;
pub mod scf;
pub mod sfb;
pub mod spec;
pub mod stereo;
pub mod tns;
pub mod window;

pub use decoder::AacDecoder;
mod window_tab;
