//! audiodec 门面 crate。
//!
//! 纯 Rust 使用者从这里进入；C 使用者走 `audiodec-ffi` + `include/audio_decoder.h`。

pub use audiodec_core as core;
pub use audiodec_io as io;
