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

pub mod bitstream;
pub mod convert;
pub mod decoders;
pub mod error;
pub mod format;
pub mod probe;
pub mod source;

pub use decoders::aac::AacDecoder;
pub use decoders::alac::AlacDecoder;
pub use decoders::flac::{FlacDecoder, OggFlacDecoder, OggFlacSource};
pub use decoders::mp3::Mp3Decoder;
pub use decoders::mp4::Mp4AacDecoder;
pub use decoders::wav::WavDecoder;
pub use decoders::Decoder;
pub use error::{DecodeError, SourceError};
pub use format::{DecoderState, PcmFormat, SampleFormat};
pub use probe::{probe, Format};
pub use source::{AudioSource, BytesSource, SeekFrom, StreamSource};
