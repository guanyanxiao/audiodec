//! audiodec 的 C ABI 层（02 第七编）。
//!
//! 只做参数校验、状态守护与边界防护，**不含解码逻辑**。
//! 每个入口都被 `catch_unwind` 包裹：捕获 panic → 置 poisoned → 返回 `INTERNAL`（裁定 C-02）。
//! 库不得跨 ABI 传递 Rust 类型；`last_error` 返回内部缓冲指针，调用方禁止 free。

#![deny(unsafe_op_in_unsafe_fn)]
// C ABI 的指针合法性由调用方契约保证（02 7.1）：入口先做 NULL 校验，再在 unsafe 块内使用。
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::ffi::{c_char, c_void, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::Arc;

use audiodec_core::{
    probe, AacDecoder, AlacDecoder, AudioSource, BytesSource, DecodeError, Decoder, DecoderState,
    FlacDecoder, Format, Mp3Decoder, Mp4AacDecoder, OggFlacDecoder, SourceError, StreamSource,
    WavDecoder,
};
use audiodec_io::FileSource;

mod error;

pub use error::{
    INTERNAL, INVALID_ARG, INVALID_DATA, IO_ERROR, LIMIT_EXCEEDED, NOT_OPEN, NULL_PTR, OK,
    OUT_OF_MEMORY, UNSUPPORTED,
};

/// ABI 版本号；每次不兼容变更必须加一。
pub const ABI_VERSION: i32 = 1;
/// `open_memory` 的入参上限：2GiB（C-04）。
const MAX_MEMORY_BYTES: usize = 2 << 30;

/// 不透明句柄。
pub struct AudioDecoderContext {
    /// 实际解码器由探测结果决定（WAV / FLAC），对外只暴露 trait 契约。
    decoder: Box<dyn Decoder>,
    /// 最近一次操作的格式名，用于错误串 `FORMAT` 段。
    format_label: &'static str,
    /// panic 或不可恢复错误后置位；置位后除 close/free 外一律 `INTERNAL`。
    poisoned: bool,
    /// `last_error` 的存储；`CString` 自带结尾 `\0` 且不含内部 `\0`。
    last_error: CString,
}

impl AudioDecoderContext {
    fn new() -> Self {
        Self {
            decoder: Box::new(WavDecoder::new()),
            format_label: error::FORMAT_ABI,
            poisoned: false,
            last_error: CString::new("").unwrap_or_default(),
        }
    }

    fn poison(&mut self) {
        self.poisoned = true;
        self.flag("internal", error::reason::POISONED, INTERNAL);
    }

    fn set_error(&mut self, format: &str, op: &str, reason: &str, detail: Option<&str>) {
        let text = match detail {
            Some(d) => format!("{format}:{op}:{reason} {d}"),
            None => format!("{format}:{op}:{reason}"),
        };
        self.last_error = CString::new(text).unwrap_or_default();
    }

    fn clear_error(&mut self) {
        self.last_error = CString::new("").unwrap_or_default();
    }

    /// 以当前格式名落一条错误串并返回给定错误码。
    fn flag(&mut self, op: &str, reason: &str, code: i32) -> i32 {
        let format = self.format_label;
        self.set_error(format, op, reason, None);
        code
    }

    /// 按 `DecodeError` 落错误串并返回 ABI 错误码。
    fn fail(&mut self, err: DecodeError, op: &str) -> i32 {
        let (code, reason) = error::map_decode(err);
        self.flag(op, reason, code)
    }

    fn is_open(&self) -> bool {
        self.decoder.get_state() == DecoderState::Opened
    }

    fn open_with<S: AudioSource + Send + 'static>(&mut self, mut src: S) -> i32 {
        self.clear_error();
        if self.is_open() {
            // 已打开：必须先 close（02 4.1 状态机）。
            return self.flag("open", error::reason::ALREADY_OPEN, INVALID_ARG);
        }
        self.format_label = "PROBE";
        let format = match probe(&mut src) {
            Ok(f) => f,
            Err(err) => {
                let (code, mapped_reason) = error::map_decode(err);
                let reason = match err {
                    DecodeError::InvalidData => error::reason::PROBE_TOO_SHORT,
                    DecodeError::AacProfileUnsupported
                    | DecodeError::HeAacSbrUnsupported
                    | DecodeError::HeAacPsUnsupported => mapped_reason,
                    _ => error::reason::PROBE_UNSUPPORTED,
                };
                let label = self.format_label;
                self.set_error(label, "probe", reason, None);
                return code;
            }
        };
        self.format_label = format.as_str();

        match format {
            Format::Wav => {
                let mut decoder = WavDecoder::new();
                match decoder.open(Box::new(src)) {
                    Ok(()) => {
                        self.decoder = Box::new(decoder);
                        OK
                    }
                    Err(err) => self.fail(err, "open"),
                }
            }
            Format::Flac => {
                let mut decoder = FlacDecoder::new();
                match decoder.open(Box::new(src)) {
                    Ok(()) => {
                        self.decoder = Box::new(decoder);
                        OK
                    }
                    Err(err) => self.fail(err, "open"),
                }
            }
            Format::OggFlac => {
                let mut decoder = OggFlacDecoder::new();
                match decoder.open(Box::new(src)) {
                    Ok(()) => {
                        self.decoder = Box::new(decoder);
                        OK
                    }
                    Err(err) => self.fail(err, "open"),
                }
            }
            Format::Aac => {
                let mut decoder = AacDecoder::new();
                match decoder.open(Box::new(src)) {
                    Ok(()) => {
                        self.decoder = Box::new(decoder);
                        OK
                    }
                    Err(err) => self.fail(err, "open"),
                }
            }
            Format::Mp3 => {
                let mut decoder = Mp3Decoder::new();
                match decoder.open(Box::new(src)) {
                    Ok(()) => {
                        self.decoder = Box::new(decoder);
                        OK
                    }
                    Err(err) => self.fail(err, "open"),
                }
            }
            Format::Mp4 => {
                let mut decoder = Mp4AacDecoder::new();
                match decoder.open(Box::new(src)) {
                    Ok(()) => {
                        self.decoder = Box::new(decoder);
                        OK
                    }
                    Err(err) => self.fail(err, "open"),
                }
            }
            Format::Alac => {
                let mut decoder = AlacDecoder::new();
                match decoder.open(Box::new(src)) {
                    Ok(()) => {
                        self.decoder = Box::new(decoder);
                        OK
                    }
                    Err(err) => self.fail(err, "open"),
                }
            }
        }
    }
}

/// 流式读回调：返回实际写入 `buf` 的字节数，`0` 表示 EOF。
pub type AudioDecoderReadFn = extern "C" fn(user: *mut c_void, buf: *mut u8, len: usize) -> usize;

/// 把裸回调包成 `Send` 载体（ctx 本身禁止跨线程使用，见 7.1）。
struct StreamPull {
    read_fn: AudioDecoderReadFn,
    user: *mut c_void,
}

// SAFETY: 指针只在回调调用时透传，库内不解引用；跨线程约束由 ctx 的可变性保证。
unsafe impl Send for StreamPull {}

impl StreamPull {
    fn call(&self, buf: &mut [u8]) -> Result<usize, SourceError> {
        let n = (self.read_fn)(self.user, buf.as_mut_ptr(), buf.len());
        if n > buf.len() {
            // 回调违约：宁可报 IO 错，也不越界相信返回值。
            return Err(SourceError::Io);
        }
        Ok(n)
    }
}

/// 入口统一守护：空指针 → `NULL_PTR`；poisoned → `INTERNAL`；panic → 置 poisoned 后 `INTERNAL`。
macro_rules! guard {
    ($ctx:expr, $c:ident => $body:block) => {{
        let Some($c) = (unsafe { $ctx.as_mut() }) else {
            return NULL_PTR;
        };
        if $c.poisoned {
            return INTERNAL;
        }
        match catch_unwind(AssertUnwindSafe(|| $body)) {
            Ok(code) => code,
            Err(_) => {
                $c.poison();
                INTERNAL
            }
        }
    }};
}

/// 构造句柄；失败返回 NULL。
#[no_mangle]
pub extern "C" fn audio_decoder_new() -> *mut AudioDecoderContext {
    match catch_unwind(|| Box::new(AudioDecoderContext::new())) {
        Ok(ctx) => Box::into_raw(ctx),
        Err(_) => ptr::null_mut(),
    }
}

/// 释放句柄；NULL 安全，内部先 close。
#[no_mangle]
pub extern "C" fn audio_decoder_free(ctx: *mut AudioDecoderContext) {
    if ctx.is_null() {
        return;
    }
    // 回收必须无条件完成：即使在析构中 panic，也要归还这块 Box。
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
        drop(Box::from_raw(ctx));
    }));
}

/// 打开本地文件（UTF-8、以 `\0` 结尾）。
#[no_mangle]
pub extern "C" fn audio_decoder_open_file(
    ctx: *mut AudioDecoderContext,
    path_utf8: *const c_char,
) -> i32 {
    guard!(ctx, c => {
        if path_utf8.is_null() {
            return c.flag("open", error::reason::NULL_PTR, NULL_PTR);
        }
        let bytes = unsafe { CStr::from_ptr(path_utf8) }.to_bytes();
        let Ok(path) = std::str::from_utf8(bytes) else {
            return c.flag("open", error::reason::INVALID_ARG, INVALID_ARG);
        };
        match FileSource::open(path) {
            Ok(src) => c.open_with(src),
            Err(err) => {
                let (code, reason) = error::map_decode(DecodeError::from_source(err));
                c.flag("open", reason, code)
            }
        }
    })
}

/// 打开内存数据；入参会被复制，函数返回后调用方即可释放 `data`（C-04）。
#[no_mangle]
pub extern "C" fn audio_decoder_open_memory(
    ctx: *mut AudioDecoderContext,
    data: *const u8,
    len: usize,
) -> i32 {
    guard!(ctx, c => {
        if data.is_null() {
            return c.flag("open", error::reason::NULL_PTR, NULL_PTR);
        }
        if len == 0 {
            return c.flag("open", error::reason::INVALID_ARG, INVALID_ARG);
        }
        if len > MAX_MEMORY_BYTES {
            return c.flag("open", error::reason::MEMORY_TOO_LARGE, UNSUPPORTED);
        }
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        let owned: Arc<[u8]> = Arc::from(bytes.to_vec());
        c.open_with(BytesSource::new(owned))
    })
}

/// 打开不可 seek 的流；`read_fn` 每次最多写 `len` 字节，返回 0 表示 EOF。
#[no_mangle]
pub extern "C" fn audio_decoder_open_stream(
    ctx: *mut AudioDecoderContext,
    read_fn: Option<AudioDecoderReadFn>,
    user: *mut c_void,
) -> i32 {
    guard!(ctx, c => {
        let Some(read_fn) = read_fn else {
            return c.flag("open", error::reason::NULL_PTR, NULL_PTR);
        };
        let pull = StreamPull { read_fn, user };
        // 整体捕获 `pull`（而不是它的裸指针字段），这样闭包能拿到 `Send`。
        let source = StreamSource::new(Box::new(move |buf: &mut [u8]| pull.call(buf)));
        c.open_with(source)
    })
}

/// 关闭并释放内部解码资源；未打开时也返回 `OK`（幂等）。
///
/// 不走 `guard!`：poisoned 态下仍必须允许 close 完成清理并复位，才能按契约重开。
#[no_mangle]
pub extern "C" fn audio_decoder_close(ctx: *mut AudioDecoderContext) -> i32 {
    let Some(c) = (unsafe { ctx.as_mut() }) else {
        return NULL_PTR;
    };
    match catch_unwind(AssertUnwindSafe(|| c.decoder.close())) {
        Ok(Ok(())) => {
            c.poisoned = false;
            c.clear_error();
            c.format_label = error::FORMAT_ABI;
            OK
        }
        Ok(Err(err)) => {
            c.poisoned = false;
            c.fail(err, "close")
        }
        Err(_) => {
            c.poison();
            INTERNAL
        }
    }
}

/// 三路读取的公共实现。
fn read_into<T>(
    ctx: *mut AudioDecoderContext,
    read: impl FnOnce(&mut dyn Decoder, &mut [T]) -> Result<usize, DecodeError>,
    buffer: *mut T,
    capacity: usize,
    elems_written: *mut usize,
) -> i32
where
    T: Copy,
{
    guard!(ctx, c => {
        if buffer.is_null() || elems_written.is_null() {
            return c.flag("read", error::reason::NULL_PTR, NULL_PTR);
        }
        if !c.is_open() {
            return c.flag("read", error::reason::NOT_OPEN, NOT_OPEN);
        }
        if capacity == 0 {
            // 0 容量既不是 EOF 也不是越界，按参数非法拒绝（02 4.3）。
            return c.flag("read", error::reason::BUFFER_TOO_SMALL, INVALID_ARG);
        }
        // SAFETY: 调用方保证 buffer 至少 capacity 个元素可写。
        let out = unsafe { std::slice::from_raw_parts_mut(buffer, capacity) };
        match read(&mut *c.decoder, out) {
            Ok(n) => {
                // SAFETY: elems_written 非空且可写。
                unsafe { *elems_written = n };
                OK
            }
            Err(err) => {
                // SAFETY: 同上。
                unsafe { *elems_written = 0 };
                c.fail(err, "read")
            }
        }
    })
}

/// 读取 i16：返回**交织元素数**，不是字节数，不是帧数。EOF 返回 `OK` 且 `*elems_written == 0`。
#[no_mangle]
pub extern "C" fn audio_decoder_read(
    ctx: *mut AudioDecoderContext,
    buffer: *mut i16,
    buffer_capacity_elems: usize,
    elems_written: *mut usize,
) -> i32 {
    read_into(
        ctx,
        |d, out| d.read_i16(out),
        buffer,
        buffer_capacity_elems,
        elems_written,
    )
}

/// 读取 i32：单位同 `audio_decoder_read`。
#[no_mangle]
pub extern "C" fn audio_decoder_read_i32(
    ctx: *mut AudioDecoderContext,
    buffer: *mut i32,
    buffer_capacity_elems: usize,
    elems_written: *mut usize,
) -> i32 {
    read_into(
        ctx,
        |d, out| d.read_i32(out),
        buffer,
        buffer_capacity_elems,
        elems_written,
    )
}

/// 读取 f32：单位同 `audio_decoder_read`。
#[no_mangle]
pub extern "C" fn audio_decoder_read_f32(
    ctx: *mut AudioDecoderContext,
    buffer: *mut f32,
    buffer_capacity_elems: usize,
    elems_written: *mut usize,
) -> i32 {
    read_into(
        ctx,
        |d, out| d.read_f32(out),
        buffer,
        buffer_capacity_elems,
        elems_written,
    )
}

/// 定位到第 `frame` 个**采样帧**；超出末尾钳到末尾，实际位置写入 `actual_frame`。
#[no_mangle]
pub extern "C" fn audio_decoder_seek(
    ctx: *mut AudioDecoderContext,
    frame: u64,
    actual_frame: *mut u64,
) -> i32 {
    guard!(ctx, c => {
        if actual_frame.is_null() {
            return c.flag("seek", error::reason::NULL_PTR, NULL_PTR);
        }
        if !c.is_open() {
            return c.flag("seek", error::reason::NOT_OPEN, NOT_OPEN);
        }
        match c.decoder.seek(frame) {
            Ok(actual) => {
                // SAFETY: actual_frame 非空且可写。
                unsafe { *actual_frame = actual };
                c.clear_error();
                OK
            }
            Err(DecodeError::Unsupported) => {
                c.flag("seek", error::reason::SEEK_UNSUPPORTED, UNSUPPORTED)
            }
            Err(err) => c.fail(err, "seek"),
        }
    })
}

/// 当前播放位置（采样帧）。
#[no_mangle]
pub extern "C" fn audio_decoder_get_position(
    ctx: *mut AudioDecoderContext,
    frame: *mut u64,
) -> i32 {
    guard!(ctx, c => {
        if frame.is_null() {
            return c.flag("read", error::reason::NULL_PTR, NULL_PTR);
        }
        if !c.is_open() {
            return c.flag("read", error::reason::NOT_OPEN, NOT_OPEN);
        }
        // SAFETY: frame 非空且可写。
        unsafe { *frame = c.decoder.get_position() };
        OK
    })
}

/// 总帧数；`*known == 0` 时 `*frames` 值未定义，调用方必须先判 `known`。
#[no_mangle]
pub extern "C" fn audio_decoder_get_total_frames(
    ctx: *mut AudioDecoderContext,
    frames: *mut u64,
    known: *mut i32,
) -> i32 {
    guard!(ctx, c => {
        if frames.is_null() || known.is_null() {
            return c.flag("read", error::reason::NULL_PTR, NULL_PTR);
        }
        if !c.is_open() {
            return c.flag("read", error::reason::NOT_OPEN, NOT_OPEN);
        }
        let total = c.decoder.get_total_frames();
        // SAFETY: 两个出参均非空且可写。
        unsafe {
            *frames = total.unwrap_or(0);
            *known = i32::from(total.is_some());
        }
        OK
    })
}

/// 源原生 PCM 格式；`channel_mask` 未提供时为 0。
#[no_mangle]
pub extern "C" fn audio_decoder_get_pcm_format(
    ctx: *mut AudioDecoderContext,
    sample_rate: *mut u32,
    channels: *mut u8,
    bits_per_sample: *mut u8,
    valid_bits: *mut u8,
    sample_format: *mut u8,
    channel_mask: *mut u32,
) -> i32 {
    guard!(ctx, c => {
        if sample_rate.is_null()
            || channels.is_null()
            || bits_per_sample.is_null()
            || valid_bits.is_null()
            || sample_format.is_null()
            || channel_mask.is_null()
        {
            return c.flag("read", error::reason::NULL_PTR, NULL_PTR);
        }
        if !c.is_open() {
            return c.flag("read", error::reason::NOT_OPEN, NOT_OPEN);
        }
        let fmt = c.decoder.get_pcm_format();
        // SAFETY: 六个出参均非空且可写。
        unsafe {
            *sample_rate = fmt.sample_rate;
            *channels = fmt.channels;
            *bits_per_sample = fmt.bits_per_sample;
            *valid_bits = fmt.valid_bits;
            *sample_format = fmt.sample_format.as_u8();
            *channel_mask = fmt.channel_mask.unwrap_or(0);
        }
        OK
    })
}

/// 状态码：0 = closed、1 = opened、2 = poisoned；ctx 为 NULL 时返回 `NULL_PTR`。
#[no_mangle]
pub extern "C" fn audio_decoder_get_state(ctx: *mut AudioDecoderContext) -> i32 {
    let Some(c) = (unsafe { ctx.as_mut() }) else {
        return NULL_PTR;
    };
    if c.poisoned {
        return DecoderState::Poisoned.as_i32();
    }
    c.decoder.get_state().as_i32()
}

/// 最近一次错误串（内部缓冲，禁止 free，下次调用后失效）；无错误时为空串。
#[no_mangle]
pub extern "C" fn audio_decoder_last_error(ctx: *mut AudioDecoderContext) -> *const c_char {
    let Some(c) = (unsafe { ctx.as_mut() }) else {
        return ptr::null();
    };
    c.last_error.as_ptr()
}

/// ABI 版本号。
#[no_mangle]
pub extern "C" fn audio_decoder_abi_version() -> i32 {
    ABI_VERSION
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav16_mono(samples: &[i16]) -> Vec<u8> {
        let data_len = (samples.len() * 2) as u32;
        let mut w = Vec::with_capacity(44 + data_len as usize);
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&(36 + data_len).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt ");
        w.extend_from_slice(&16u32.to_le_bytes());
        w.extend_from_slice(&1u16.to_le_bytes());
        w.extend_from_slice(&1u16.to_le_bytes());
        w.extend_from_slice(&8000u32.to_le_bytes());
        w.extend_from_slice(&16000u32.to_le_bytes());
        w.extend_from_slice(&2u16.to_le_bytes());
        w.extend_from_slice(&16u16.to_le_bytes());
        w.extend_from_slice(b"data");
        w.extend_from_slice(&data_len.to_le_bytes());
        for s in samples {
            w.extend_from_slice(&s.to_le_bytes());
        }
        w
    }

    #[test]
    fn close_clears_poisoned_state_and_allows_reopen() {
        let bytes = wav16_mono(&[100, -100]);
        let ctx = audio_decoder_new();
        assert_eq!(
            audio_decoder_open_memory(ctx, bytes.as_ptr(), bytes.len()),
            OK
        );
        // 模拟 panic 置位后的 poisoned 态。
        unsafe {
            (*ctx).poisoned = true;
        }
        assert_eq!(
            audio_decoder_get_state(ctx),
            DecoderState::Poisoned.as_i32()
        );
        let mut buf = [0i16; 2];
        let mut written = 0usize;
        assert_eq!(
            audio_decoder_read(ctx, buf.as_mut_ptr(), 2, &mut written),
            INTERNAL
        );

        // close 必须绕过 poisoned 拦截，清理并复位到 CLOSED。
        assert_eq!(audio_decoder_close(ctx), OK);
        assert_eq!(audio_decoder_get_state(ctx), DecoderState::Closed.as_i32());
        // 复位后可重开并正常读出样本。
        assert_eq!(
            audio_decoder_open_memory(ctx, bytes.as_ptr(), bytes.len()),
            OK
        );
        assert_eq!(
            audio_decoder_read(ctx, buf.as_mut_ptr(), 2, &mut written),
            OK
        );
        assert_eq!((written, buf), (2, [100, -100]));
        assert_eq!(audio_decoder_close(ctx), OK);
        audio_decoder_free(ctx);

        // poisoned 态下 free 也必须安全回收。
        let ctx2 = audio_decoder_new();
        unsafe {
            (*ctx2).poisoned = true;
        }
        audio_decoder_free(ctx2);
    }
}
