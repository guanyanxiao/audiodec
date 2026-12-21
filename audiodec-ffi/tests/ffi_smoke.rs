//! C ABI 冒烟测试（02 7.4 负例三件套 + 正向链路）。

use std::ffi::{c_void, CStr, CString};
use std::ptr;

use audiodec_ffi::{
    audio_decoder_abi_version, audio_decoder_close, audio_decoder_free,
    audio_decoder_get_pcm_format, audio_decoder_get_position, audio_decoder_get_state,
    audio_decoder_get_total_frames, audio_decoder_last_error, audio_decoder_new,
    audio_decoder_open_file, audio_decoder_open_memory, audio_decoder_open_stream,
    audio_decoder_read, audio_decoder_read_f32, audio_decoder_read_i32, audio_decoder_seek,
    INTERNAL, INVALID_ARG, INVALID_DATA, IO_ERROR, NOT_OPEN, NULL_PTR, OK, UNSUPPORTED,
};

fn fmt_pcm(tag: u16, ch: u16, rate: u32, bits: u16, align: u16) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&tag.to_le_bytes());
    v.extend_from_slice(&ch.to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    let byte_rate = rate * u32::from(ch) * u32::from(bits / 8);
    v.extend_from_slice(&byte_rate.to_le_bytes());
    v.extend_from_slice(&align.to_le_bytes());
    v.extend_from_slice(&bits.to_le_bytes());
    v
}

fn build(riff: &[u8; 4], wave: &[u8; 4], chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(wave);
    for (id, payload) in chunks {
        body.extend_from_slice(*id);
        body.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        body.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut out = Vec::new();
    out.extend_from_slice(riff);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn wav16_mono(pcm: &[i16]) -> Vec<u8> {
    let data: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    build(
        b"RIFF",
        b"WAVE",
        &[(b"fmt ", fmt_pcm(1, 1, 8000, 16, 2)), (b"data", data)],
    )
}

fn last_error(ctx: *mut audiodec_ffi::AudioDecoderContext) -> String {
    let p = audio_decoder_last_error(ctx);
    if p.is_null() {
        return String::from("<null>");
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

#[test]
fn null_pointer_paths() {
    // NULL ctx。
    assert_eq!(audio_decoder_get_state(ptr::null_mut()), NULL_PTR);
    assert!(audio_decoder_last_error(ptr::null_mut()).is_null());
    assert_eq!(audio_decoder_close(ptr::null_mut()), NULL_PTR);
    assert_eq!(
        audio_decoder_open_file(ptr::null_mut(), ptr::null()),
        NULL_PTR
    );
    audio_decoder_free(ptr::null_mut()); // NULL 安全

    let ctx = audio_decoder_new();
    assert!(!ctx.is_null());

    // 必需指针为 NULL。
    assert_eq!(audio_decoder_open_file(ctx, ptr::null()), NULL_PTR);
    assert_eq!(audio_decoder_open_memory(ctx, ptr::null(), 16), NULL_PTR);
    assert_eq!(
        audio_decoder_open_stream(ctx, None, ptr::null_mut()),
        NULL_PTR
    );

    let mut written = 0usize;
    let mut buf = [0i16; 4];
    assert_eq!(
        audio_decoder_read(ctx, ptr::null_mut(), 4, &mut written),
        NULL_PTR
    );
    assert_eq!(
        audio_decoder_read(ctx, buf.as_mut_ptr(), 4, ptr::null_mut()),
        NULL_PTR
    );

    let mut actual = 0u64;
    assert_eq!(audio_decoder_seek(ctx, 0, ptr::null_mut()), NULL_PTR);
    assert_eq!(audio_decoder_seek(ctx, 0, &mut actual), NOT_OPEN);

    audio_decoder_free(ctx);
}

#[test]
fn zero_capacity_and_not_open() {
    let bytes = wav16_mono(&[1, 2, 3]);
    let ctx = audio_decoder_new();
    let mut written = 0usize;
    let mut buf = [0i16; 4];

    // 未打开。
    assert_eq!(
        audio_decoder_read(ctx, buf.as_mut_ptr(), 4, &mut written),
        NOT_OPEN
    );
    assert_eq!(last_error(ctx), "ABI:read:not_open");

    assert_eq!(
        audio_decoder_open_memory(ctx, bytes.as_ptr(), bytes.len()),
        OK,
        "{}",
        last_error(ctx)
    );

    // 0 容量不是 EOF。
    assert_eq!(
        audio_decoder_read(ctx, buf.as_mut_ptr(), 0, &mut written),
        INVALID_ARG
    );
    assert_eq!(last_error(ctx), "WAV:read:buffer_too_small");

    audio_decoder_free(ctx);
}

#[test]
fn open_memory_and_read_whole_file() {
    let bytes = wav16_mono(&[100, -100, 200, -200]);
    let ctx = audio_decoder_new();
    assert_eq!(
        audio_decoder_open_memory(ctx, bytes.as_ptr(), bytes.len()),
        OK,
        "{}",
        last_error(ctx)
    );
    assert_eq!(audio_decoder_get_state(ctx), 1);

    let mut total = 0u64;
    let mut known = 0i32;
    assert_eq!(
        audio_decoder_get_total_frames(ctx, &mut total, &mut known),
        OK
    );
    assert_eq!((total, known), (4, 1));

    let mut rate = 0u32;
    let (mut ch, mut bits, mut valid, mut sf, mut mask) = (0u8, 0u8, 0u8, 9u8, 1u32);
    assert_eq!(
        audio_decoder_get_pcm_format(
            ctx, &mut rate, &mut ch, &mut bits, &mut valid, &mut sf, &mut mask
        ),
        OK
    );
    assert_eq!((rate, ch, bits, valid, sf, mask), (8000, 1, 16, 16, 0, 0));

    let mut buf = [0i16; 4];
    let mut written = 0usize;
    assert_eq!(
        audio_decoder_read(ctx, buf.as_mut_ptr(), 4, &mut written),
        OK
    );
    assert_eq!(written, 4);
    assert_eq!(buf, [100, -100, 200, -200]);

    // EOF：OK + 0。
    assert_eq!(
        audio_decoder_read(ctx, buf.as_mut_ptr(), 4, &mut written),
        OK
    );
    assert_eq!(written, 0);

    let mut pos = 99u64;
    assert_eq!(audio_decoder_get_position(ctx, &mut pos), OK);
    assert_eq!(pos, 4);

    // seek 钳到末尾。
    let mut actual = 0u64;
    assert_eq!(audio_decoder_seek(ctx, 1000, &mut actual), OK);
    assert_eq!(actual, 4);
    assert_eq!(audio_decoder_seek(ctx, 0, &mut actual), OK);
    assert_eq!(actual, 0);

    let mut buf = [0i16; 2];
    assert_eq!(
        audio_decoder_read(ctx, buf.as_mut_ptr(), 2, &mut written),
        OK
    );
    assert_eq!((written, buf), (2, [100, -100]));

    assert_eq!(audio_decoder_close(ctx), OK);
    assert_eq!(audio_decoder_get_state(ctx), 0);
    assert_eq!(audio_decoder_close(ctx), OK); // 幂等
    audio_decoder_free(ctx);
}

#[test]
fn rejects_unknown_and_unimplemented_formats() {
    let ctx = audio_decoder_new();

    // 垃圾数据。
    let junk = [0xABu8; 64];
    assert_eq!(
        audio_decoder_open_memory(ctx, junk.as_ptr(), junk.len()),
        UNSUPPORTED
    );
    assert_eq!(last_error(ctx), "PROBE:probe:no_supported_magic");

    // FLAC 合法魔数但元数据截断：M2 起交给 FLAC 解码器，必须明确拒绝而不是崩。
    let flac = b"fLaC\x80\x00\x00\x22\x00\x10\x00\x10".to_vec();
    assert_eq!(
        audio_decoder_open_memory(ctx, flac.as_ptr(), flac.len()),
        INVALID_DATA
    );
    assert!(last_error(ctx).starts_with("FLAC:open:"));

    // 损坏的 WAV。
    let mut bad = wav16_mono(&[1]);
    let n = bad.len();
    bad[n - 2..].copy_from_slice(&[0xFF, 0xFF]);
    bad.truncate(n - 4);
    assert_eq!(
        audio_decoder_open_memory(ctx, bad.as_ptr(), bad.len()),
        INVALID_DATA
    );
    assert!(last_error(ctx).starts_with("WAV:open:"));

    // 空的 len。
    assert_eq!(audio_decoder_open_memory(ctx, bad.as_ptr(), 0), INVALID_ARG);

    audio_decoder_free(ctx);
}

#[test]
fn open_file_io_error() {
    let ctx = audio_decoder_new();
    let path = CString::new("Z:\\definitely\\missing\\audiodec.wav").expect("cstring");
    assert_eq!(audio_decoder_open_file(ctx, path.as_ptr()), IO_ERROR);
    assert_eq!(last_error(ctx), "ABI:open:io_error");
    audio_decoder_free(ctx);
}

struct Pipe {
    data: Vec<u8>,
    pos: usize,
}

extern "C" fn pipe_read(user: *mut c_void, buf: *mut u8, len: usize) -> usize {
    if user.is_null() || buf.is_null() {
        return 0;
    }
    let pipe = unsafe { &mut *(user as *mut Pipe) };
    let n = (pipe.data.len() - pipe.pos).min(len).min(7); // 故意短读，逼出循环读取
    unsafe {
        ptr::copy_nonoverlapping(pipe.data[pipe.pos..].as_ptr(), buf, n);
    }
    pipe.pos += n;
    n
}

#[test]
fn open_stream_short_reads_and_no_seek() {
    let bytes = wav16_mono(&[5, 6, 7]);
    let mut pipe = Box::new(Pipe {
        data: bytes,
        pos: 0,
    });
    let ctx = audio_decoder_new();
    let user = (&mut *pipe) as *mut Pipe as *mut c_void;
    assert_eq!(
        audio_decoder_open_stream(ctx, Some(pipe_read), user),
        OK,
        "{}",
        last_error(ctx)
    );

    // 流源长度未知。
    let mut total = 7u64;
    let mut known = 1i32;
    assert_eq!(
        audio_decoder_get_total_frames(ctx, &mut total, &mut known),
        OK
    );
    assert_eq!(known, 0);

    let mut buf = [0i16; 4];
    let mut written = 0usize;
    assert_eq!(
        audio_decoder_read(ctx, buf.as_mut_ptr(), 4, &mut written),
        OK
    );
    assert_eq!((written, &buf[..3]), (3, &[5, 6, 7][..]));

    let mut actual = 0u64;
    assert_eq!(audio_decoder_seek(ctx, 0, &mut actual), UNSUPPORTED);
    assert_eq!(last_error(ctx), "WAV:seek:seek_unsupported");

    audio_decoder_free(ctx);
    drop(pipe);
}

#[test]
fn double_open_rejected_and_pcm24_float_paths() {
    let ctx = audio_decoder_new();
    let bytes = wav16_mono(&[1, 2]);
    assert_eq!(
        audio_decoder_open_memory(ctx, bytes.as_ptr(), bytes.len()),
        OK
    );
    assert_eq!(
        audio_decoder_open_memory(ctx, bytes.as_ptr(), bytes.len()),
        INVALID_ARG
    );

    // i32 / f32 通道在同一文件上可用（同一个 ctx 顺序读）。
    let mut buf32 = [0i32; 4];
    let mut written = 0usize;
    assert_eq!(
        audio_decoder_read_i32(ctx, buf32.as_mut_ptr(), 4, &mut written),
        OK
    );
    assert_eq!(written, 2);
    assert_eq!(buf32[0], 1 << 16);

    assert_eq!(audio_decoder_close(ctx), OK);
    assert_eq!(
        audio_decoder_open_memory(ctx, bytes.as_ptr(), bytes.len()),
        OK
    );
    let mut buff = [0f32; 4];
    assert_eq!(
        audio_decoder_read_f32(ctx, buff.as_mut_ptr(), 4, &mut written),
        OK
    );
    assert_eq!(written, 2);
    assert!((buff[0] - 1.0 / 32768.0).abs() < 1e-9);

    audio_decoder_free(ctx);
}

#[test]
fn abi_version_matches_header() {
    assert_eq!(audio_decoder_abi_version(), 1);
    assert_eq!(audiodec_ffi::ABI_VERSION, 1);
}

#[test]
fn poisoned_flag_never_set_by_normal_stream() {
    // 正常码流绝不能触发 INTERNAL（04 第六编）。
    let bytes = wav16_mono(&[1, 2, 3, 4]);
    let ctx = audio_decoder_new();
    assert_eq!(
        audio_decoder_open_memory(ctx, bytes.as_ptr(), bytes.len()),
        OK
    );
    let mut buf = [0i16; 8];
    let mut written = 0usize;
    loop {
        let code = audio_decoder_read(ctx, buf.as_mut_ptr(), 8, &mut written);
        assert_ne!(code, INTERNAL);
        assert_eq!(code, OK);
        if written == 0 {
            break;
        }
    }
    assert_eq!(audio_decoder_get_state(ctx), 1); // 仍是 OPENED
    audio_decoder_free(ctx);
}

#[test]
fn open_aac_adts_memory_and_read() {
    let bytes: &[u8] = include_bytes!("../../audiodec-core/tests/data/aac/aac_44100_2_192k.aac");
    let ctx = audio_decoder_new();
    assert_eq!(
        audio_decoder_open_memory(ctx, bytes.as_ptr(), bytes.len()),
        OK,
        "{}",
        last_error(ctx)
    );

    let mut rate = 0u32;
    let (mut ch, mut bits, mut valid, mut sf, mut mask) = (0u8, 0u8, 0u8, 9u8, 1u32);
    assert_eq!(
        audio_decoder_get_pcm_format(
            ctx, &mut rate, &mut ch, &mut bits, &mut valid, &mut sf, &mut mask
        ),
        OK
    );
    assert_eq!((rate, ch, bits, valid, sf), (44_100, 2, 32, 32, 1));

    // ADTS 无索引：total_frames 未知。
    let mut total = 1u64;
    let mut known = 1i32;
    assert_eq!(
        audio_decoder_get_total_frames(ctx, &mut total, &mut known),
        OK
    );
    assert_eq!(known, 0);

    let mut buf = vec![0.0f32; 4096];
    let mut written = 0usize;
    assert_eq!(
        audio_decoder_read_f32(ctx, buf.as_mut_ptr(), buf.len(), &mut written),
        OK,
        "{}",
        last_error(ctx)
    );
    assert_eq!(written, buf.len());
    assert!(buf.iter().any(|s| s.abs() > 1e-3), "不能整段静音");

    let mut pos = 0u64;
    assert_eq!(audio_decoder_get_position(ctx, &mut pos), OK);
    assert_eq!(pos, 2048);

    // 帧对齐 seek：落点精确，仍能继续读。
    let mut actual = 0u64;
    assert_eq!(audio_decoder_seek(ctx, 5000, &mut actual), OK);
    assert_eq!(actual, 5000);
    let mut two = [0.0f32; 2];
    assert_eq!(
        audio_decoder_read_f32(ctx, two.as_mut_ptr(), 2, &mut written),
        OK
    );
    assert_eq!(written, 2);

    assert_eq!(audio_decoder_close(ctx), OK);
    audio_decoder_free(ctx);
}

/// MP3 走统一入口：MPEG1 Layer III 44.1 kHz 立体声，Xing 给出总帧数。
#[test]
fn open_mp3_memory_and_read() {
    let bytes: &[u8] = include_bytes!("../../fuzz/seeds/mp3_decode/t.mp3");
    let ctx = audio_decoder_new();
    assert_eq!(
        audio_decoder_open_memory(ctx, bytes.as_ptr(), bytes.len()),
        OK,
        "{}",
        last_error(ctx)
    );

    let mut rate = 0u32;
    let (mut ch, mut bits, mut valid, mut sf, mut mask) = (0u8, 0u8, 0u8, 9u8, 1u32);
    assert_eq!(
        audio_decoder_get_pcm_format(
            ctx, &mut rate, &mut ch, &mut bits, &mut valid, &mut sf, &mut mask
        ),
        OK
    );
    assert_eq!((rate, ch, bits, valid, sf), (44_100, 2, 32, 32, 1));

    // Xing/Info 声明 40 帧，扣除 LAME/Lavc 的 delay 1105 与 padding 875：44100 采样（09 C-41）。
    let mut total = 0u64;
    let mut known = 1i32;
    assert_eq!(
        audio_decoder_get_total_frames(ctx, &mut total, &mut known),
        OK
    );
    assert_eq!((known, total), (1, 44_100));

    let mut buf = vec![0.0f32; 8192];
    let mut written = 0usize;
    assert_eq!(
        audio_decoder_read_f32(ctx, buf.as_mut_ptr(), buf.len(), &mut written),
        OK,
        "{}",
        last_error(ctx)
    );
    assert_eq!(written, buf.len());
    assert!(buf.iter().any(|s| s.abs() > 1e-3), "不能整段静音");

    let mut pos = 0u64;
    assert_eq!(audio_decoder_get_position(ctx, &mut pos), OK);
    assert_eq!(pos, 4096);

    // 帧内落点的 seek：位储器与合成滤波历史由预热帧补齐（05 T30/T96）。
    let mut actual = 0u64;
    assert_eq!(
        audio_decoder_seek(ctx, 5000, &mut actual),
        OK,
        "{}",
        last_error(ctx)
    );
    assert_eq!(actual, 5000);
    let mut two = [0.0f32; 2];
    assert_eq!(
        audio_decoder_read_f32(ctx, two.as_mut_ptr(), 2, &mut written),
        OK
    );
    assert_eq!(written, 2);
    assert!(two.iter().any(|s| s.abs() > 1e-6), "落点后不应静音");

    assert_eq!(audio_decoder_close(ctx), OK);
    audio_decoder_free(ctx);
}

#[test]
fn mp4_he_aac_sbr_opens_and_decodes() {
    // 09 C-51 v4：SBR 实现后 he.mp4 正常打开，标称 44,100 Hz / 2ch / f32。
    let bytes: &[u8] = include_bytes!("../../audiodec-core/tests/data/mp4/he.mp4");
    let ctx = audio_decoder_new();
    assert_eq!(
        audio_decoder_open_memory(ctx, bytes.as_ptr(), bytes.len()),
        OK,
        "{}",
        last_error(ctx)
    );
    let (mut rate, mut ch, mut bits, mut valid, mut sf, mut mask) =
        (0u32, 0u8, 0u8, 0u8, 0u8, 0u32);
    assert_eq!(
        audio_decoder_get_pcm_format(
            ctx, &mut rate, &mut ch, &mut bits, &mut valid, &mut sf, &mut mask
        ),
        OK
    );
    assert_eq!((rate, ch, bits, valid, sf), (44_100, 2, 32, 32, 1));
    let mut total = 0u64;
    let mut known = 0i32;
    assert_eq!(
        audio_decoder_get_total_frames(ctx, &mut total, &mut known),
        OK
    );
    assert_eq!((known, total), (1, 879_866));
    let mut buf = vec![0.0f32; 8192];
    let mut written = 0usize;
    assert_eq!(
        audio_decoder_read_f32(ctx, buf.as_mut_ptr(), buf.len(), &mut written),
        OK,
        "{}",
        last_error(ctx)
    );
    assert_eq!(written, 8192);
    assert!(buf.iter().all(|v| v.is_finite()), "输出不得含 NaN/Inf");
    assert!(buf[4096..].iter().any(|s| s.abs() > 1e-3), "第二帧不得静音");
    assert_eq!(audio_decoder_close(ctx), OK);
    audio_decoder_free(ctx);
}

#[test]
fn probe_preserves_aac_profile_unsupported_reason() {
    let ctx = audio_decoder_new();
    // ADIF：probe 直接报 profile 不支持，FFI 不得改写成 no_supported_magic。
    let adif = b"ADIF";
    assert_eq!(
        audio_decoder_open_memory(ctx, adif.as_ptr(), adif.len()),
        UNSUPPORTED
    );
    assert_eq!(last_error(ctx), "PROBE:probe:aac_profile_unsupported");

    // AOT=29 nested AOT=1 的 4 帧 LOAS：同一语义必须透传。
    let bad_latm: [u8; 26] = [
        0x56, 0xe0, 0x08, 0x20, 0x00, 0xeb, 0x8a, 0x04, 0x0f, 0xf0, 0x00, 0x56, 0xe0, 0x02, 0x80,
        0x00, 0x56, 0xe0, 0x02, 0x80, 0x00, 0x56, 0xe0, 0x02, 0x80, 0x00,
    ];
    assert_eq!(
        audio_decoder_open_memory(ctx, bad_latm.as_ptr(), bad_latm.len()),
        UNSUPPORTED
    );
    assert_eq!(last_error(ctx), "PROBE:probe:aac_profile_unsupported");
    assert_eq!(audio_decoder_get_state(ctx), 0);
    audio_decoder_free(ctx);
}
