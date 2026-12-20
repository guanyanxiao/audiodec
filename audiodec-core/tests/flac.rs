//! FLAC 最小码流构造 + 解码验证（07 第三编）。
//!
//! 用自带的比特写入器现场拼出合法帧，避免依赖外部 `flac` 可执行文件。

use std::sync::Arc;

use audiodec_core::{
    probe, AudioSource, BytesSource, DecodeError, Decoder, FlacDecoder, Format, OggFlacDecoder,
    PcmFormat, SeekFrom, SourceError,
};

/// 每次 `read` 最多交付 `cap` 字节的包装源：逼出帧内多次 refill（C-06 缓冲路径）。
struct SmallReads {
    inner: BytesSource,
    cap: usize,
}

impl AudioSource for SmallReads {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
        let n = buf.len().min(self.cap);
        self.inner.read(buf.get_mut(..n).unwrap_or(&mut []))
    }

    fn seek(&mut self, pos: SeekFrom) -> Result<u64, SourceError> {
        self.inner.seek(pos)
    }

    fn position(&self) -> u64 {
        self.inner.position()
    }

    fn len_hint(&self) -> Option<u64> {
        self.inner.len_hint()
    }

    fn is_seekable(&self) -> bool {
        self.inner.is_seekable()
    }

    fn peek(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
        self.inner.peek(buf)
    }
}

// ---------- 比特写入 ----------

struct BitWriter {
    bytes: Vec<u8>,
    cur: u8,
    nbits: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            cur: 0,
            nbits: 0,
        }
    }

    fn push(&mut self, value: u64, bits: u32) {
        let mut i = bits;
        while i > 0 {
            i -= 1;
            let bit = ((value >> i) & 1) as u8;
            self.cur = (self.cur << 1) | bit;
            self.nbits += 1;
            if self.nbits == 8 {
                self.bytes.push(self.cur);
                self.cur = 0;
                self.nbits = 0;
            }
        }
    }

    fn push_signed(&mut self, value: i64, bits: u32) {
        let mask = if bits >= 64 {
            u64::MAX
        } else {
            (1u64 << bits) - 1
        };
        self.push((value as u64) & mask, bits);
    }

    fn unary(&mut self, q: u32) {
        let mut i = 0;
        while i < q {
            self.push(0, 1);
            i += 1;
        }
        self.push(1, 1);
    }

    fn align(&mut self) {
        while self.nbits != 0 {
            self.push(0, 1);
        }
    }

    fn into_bytes(mut self) -> Vec<u8> {
        self.align();
        self.bytes
    }
}

// ---------- CRC ----------

fn crc8(bytes: &[u8]) -> u8 {
    let mut crc = 0u8;
    for b in bytes {
        crc ^= *b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    for b in bytes {
        crc ^= u16::from(*b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

// ---------- 容器 ----------

fn streaminfo_block(
    min_block: u16,
    max_block: u16,
    rate: u32,
    ch: u8,
    bps: u8,
    total: u64,
) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&min_block.to_be_bytes());
    body.extend_from_slice(&max_block.to_be_bytes());
    body.extend_from_slice(&[0u8; 6]); // min/max frame size：未知
    let packed = (u64::from(rate) << 44)
        | (u64::from(ch - 1) << 41)
        | (u64::from(bps - 1) << 36)
        | (total & 0x0000_000F_FFFF_FFFF);
    body.extend_from_slice(&packed.to_be_bytes());
    body.extend_from_slice(&[0u8; 16]); // MD5 不校验
    let mut out = vec![0x00]; // 非最后一块，type=0
    let len = body.len() as u32;
    out.extend_from_slice(&len.to_be_bytes()[1..]);
    out.extend_from_slice(&body);
    out
}

fn seektable_block(points: &[(u64, u64)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (sample, offset) in points {
        body.extend_from_slice(&sample.to_be_bytes());
        body.extend_from_slice(&offset.to_be_bytes());
        body.extend_from_slice(&0u16.to_be_bytes());
    }
    let mut out = vec![0x03];
    let len = body.len() as u32;
    out.extend_from_slice(&len.to_be_bytes()[1..]);
    out.extend_from_slice(&body);
    out
}

fn last_flag(mut block: Vec<u8>) -> Vec<u8> {
    if let Some(b) = block.first_mut() {
        *b |= 0x80;
    }
    block
}

fn file(blocks: Vec<Vec<u8>>, frames: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"fLaC".to_vec();
    let n = blocks.len();
    for (i, b) in blocks.into_iter().enumerate() {
        if i + 1 == n {
            out.extend_from_slice(&last_flag(b));
        } else {
            out.extend_from_slice(&b);
        }
    }
    for f in frames {
        out.extend_from_slice(f);
    }
    out
}

/// 帧头：固定块（bs_code=6，8 位额外块长），编号单字节。
fn frame_header(ch_code: u8, bps_code: u8, number: u8, blocksize: usize) -> Vec<u8> {
    let mut h = vec![0xFF, 0xF8, 6 << 4, (ch_code << 4) | (bps_code << 1), number];
    h.push((blocksize - 1) as u8);
    let c = crc8(&h);
    h.push(c);
    h
}

fn subframe_constant(value: i64, bps: u32) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.push(0, 1);
    w.push(0, 6); // CONSTANT
    w.push(0, 1); // 无 wasted
    w.push_signed(value, bps);
    w.into_bytes()
}

fn subframe_verbatim(values: &[i64], bps: u32) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.push(0, 1);
    w.push(1, 6); // VERBATIM
    w.push(0, 1);
    for v in values {
        w.push_signed(*v, bps);
    }
    w.into_bytes()
}

/// FIXED order=1 + Rice(param) 单分区残差。
fn subframe_fixed1(warmup: i64, residuals: &[i64], bps: u32, param: u32) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.push(0, 1);
    w.push(0b001001, 6); // FIXED, order 1
    w.push(0, 1);
    w.push_signed(warmup, bps);
    w.push(0, 2); // 残差编码方法 0
    w.push(0, 4); // 分区数 1
    w.push(u64::from(param), 4);
    for r in residuals {
        let u = ((*r << 1) ^ (*r >> 63)) as u64; // zigzag
        let q = (u >> param) as u32;
        w.unary(q);
        if param > 0 {
            w.push(u & ((1u64 << param) - 1), param);
        }
    }
    w.into_bytes()
}

/// FIXED order=0 + Rice(param) 单分区残差（无 warmup，直接就是残差）。
fn subframe_fixed0(residuals: &[i64], param: u32) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.push(0, 1);
    w.push(0b001000, 6); // FIXED, order 0
    w.push(0, 1);
    w.push(0, 2); // 残差编码方法 0
    w.push(0, 4); // 分区数 1
    w.push(u64::from(param), 4);
    for r in residuals {
        let u = ((*r << 1) ^ (*r >> 63)) as u64;
        let q = (u >> param) as u32;
        w.unary(q);
        if param > 0 {
            w.push(u & ((1u64 << param) - 1), param);
        }
    }
    w.into_bytes()
}

fn frame(header: Vec<u8>, subframes: &[Vec<u8>]) -> Vec<u8> {
    let mut f = header;
    for s in subframes {
        f.extend_from_slice(s);
    }
    let c = crc16(&f);
    f.extend_from_slice(&c.to_be_bytes());
    f
}

fn open(data: Vec<u8>) -> FlacDecoder {
    let mut d = FlacDecoder::new();
    d.open(Box::new(BytesSource::new(Arc::from(data))))
        .expect("open 应成功");
    d
}

// ---------- 用例 ----------

#[test]
fn probe_recognizes_flac() {
    let data = file(
        vec![streaminfo_block(16, 16, 44_100, 2, 16, 32)],
        &[frame(
            frame_header(1, 0, 0, 16),
            &[subframe_constant(1, 16), subframe_constant(2, 16)],
        )],
    );
    let mut src = BytesSource::new(Arc::from(data.as_slice()));
    assert_eq!(probe(&mut src).expect("probe"), Format::Flac);
}

#[test]
fn constant_stereo_two_frames() {
    let frames = [
        frame(
            frame_header(1, 0, 0, 16),
            &[subframe_constant(1000, 16), subframe_constant(-1000, 16)],
        ),
        frame(
            frame_header(1, 0, 1, 16),
            &[subframe_constant(7, 16), subframe_constant(-7, 16)],
        ),
    ];
    let data = file(vec![streaminfo_block(16, 16, 44_100, 2, 16, 32)], &frames);
    let mut d = open(data);

    assert_eq!(
        d.get_pcm_format(),
        PcmFormat {
            sample_rate: 44_100,
            channels: 2,
            bits_per_sample: 16,
            valid_bits: 16,
            ..PcmFormat::EMPTY
        }
    );
    assert_eq!(d.get_total_frames(), Some(32));

    let mut buf = [0i16; 64];
    let n = d.read_i16(&mut buf).expect("读两块");
    assert_eq!(n, 64);
    assert_eq!(&buf[..4], &[1000, -1000, 1000, -1000]);
    // 第二帧在前 16 帧之后。
    assert_eq!(&buf[64 - 2..], &[7, -7]);
    assert_eq!(&buf[32..36], &[7, -7, 7, -7]);
    assert_eq!(d.get_position(), 32);

    let mut tail = [0i16; 4];
    assert_eq!(d.read_i16(&mut tail).expect("读完"), 0);
}

#[test]
fn verbatim_mono_8bit_scaling() {
    let values: Vec<i64> = (0..16).map(|i| i * 4 - 32).collect();
    let data = file(
        vec![streaminfo_block(16, 16, 8_000, 1, 8, 16)],
        &[frame(
            frame_header(0, 0, 0, 16),
            &[subframe_verbatim(&values, 8)],
        )],
    );
    let mut d = open(data);
    assert_eq!(d.get_pcm_format().bits_per_sample, 8);

    let mut b32 = [0i32; 16];
    assert_eq!(d.read_i32(&mut b32).expect("i32"), 16);
    assert_eq!(b32[0], (-32i32) << 24);
    assert_eq!(b32[15], (28i32) << 24);

    // seek 回起点后按 f32 读：按 128 归一。
    assert_eq!(d.seek(0).expect("seek"), 0);
    let mut bf = [0f32; 16];
    assert_eq!(d.read_f32(&mut bf).expect("f32"), 16);
    assert!((bf[0] + 0.25).abs() < 1e-6);
    assert!((bf[15] - 28.0 / 128.0).abs() < 1e-6);
}

#[test]
fn fixed_order1_rice_restores_ramp() {
    let residuals = [2i64; 15];
    let data = file(
        vec![streaminfo_block(16, 16, 44_100, 1, 16, 16)],
        &[frame(
            frame_header(0, 0, 0, 16),
            &[subframe_fixed1(10, &residuals, 16, 2)],
        )],
    );
    let mut d = open(data);
    let mut buf = [0i16; 16];
    assert_eq!(d.read_i16(&mut buf).expect("读"), 16);
    for (i, v) in buf.iter().enumerate() {
        assert_eq!(*v, 10 + 2 * i as i16, "第 {i} 个样本");
    }
}

#[test]
fn mid_side_decorrelation() {
    // M=10, S=4 → mid2 = 21 → L=12, R=8。
    let data = file(
        vec![streaminfo_block(16, 16, 44_100, 2, 16, 16)],
        &[frame(
            frame_header(10, 0, 0, 16),
            &[subframe_constant(10, 16), subframe_constant(4, 17)],
        )],
    );
    let mut d = open(data);
    let mut buf = [0i16; 32];
    assert_eq!(d.read_i16(&mut buf).expect("读"), 32);
    assert_eq!(&buf[..2], &[12, 8]);
}

#[test]
fn bps32_mid_side_side_channel_is_33_bits() {
    // 32-bit 立体声：侧声道位宽 = bps + 1 = 33（RFC 9639 §9.2.2，T19）。
    // M=0、S=4e9（超出 i32）→ L=2e9、R=-2e9。
    let data = file(
        vec![streaminfo_block(16, 16, 44_100, 2, 32, 16)],
        &[frame(
            frame_header(10, 7, 0, 16),
            &[
                subframe_constant(0, 32),
                subframe_constant(4_000_000_000, 33),
            ],
        )],
    );
    let mut d = open(data);
    let mut buf = [0i32; 32];
    assert_eq!(d.read_i32(&mut buf).expect("读"), 32);
    assert_eq!(&buf[..2], &[2_000_000_000, -2_000_000_000]);
}

#[test]
fn left_side_decorrelation() {
    // 左/侧：ch0 = L = 100，ch1 = S = L-R = 30 → R = 70。
    let data = file(
        vec![streaminfo_block(16, 16, 44_100, 2, 16, 16)],
        &[frame(
            frame_header(8, 0, 0, 16),
            &[subframe_constant(100, 16), subframe_constant(30, 17)],
        )],
    );
    let mut d = open(data);
    let mut buf = [0i16; 32];
    assert_eq!(d.read_i16(&mut buf).expect("读"), 32);
    assert_eq!(&buf[..2], &[100, 70]);
}

#[test]
fn bps20_is_left_aligned_to_32bit() {
    let data = file(
        vec![streaminfo_block(16, 16, 48_000, 1, 20, 16)],
        &[frame(
            frame_header(0, 0, 0, 16),
            &[subframe_constant(100_000, 20)],
        )],
    );
    let mut d = open(data);
    let mut buf = [0i32; 16];
    assert_eq!(d.read_i32(&mut buf).expect("读"), 16);
    assert_eq!(buf[0], 100_000i32 << 12);
}

#[test]
fn bad_magic_is_unsupported() {
    let mut d = FlacDecoder::new();
    let err = d
        .open(Box::new(BytesSource::new(Arc::from(&b"RIFFxxxx"[..]))))
        .expect_err("非 FLAC 必须拒绝");
    assert_eq!(err, DecodeError::Unsupported);
    assert_eq!(d.get_state(), audiodec_core::DecoderState::Closed);
}

#[test]
fn missing_streaminfo_is_invalid() {
    let data = file(vec![seektable_block(&[(0, 0)])], &[]);
    let mut d = FlacDecoder::new();
    assert_eq!(
        d.open(Box::new(BytesSource::new(Arc::from(data.as_slice()))))
            .expect_err("缺 STREAMINFO"),
        DecodeError::InvalidData
    );
}

#[test]
fn block_budget_rejects_oversize() {
    // 8 声道允许的 blocksize 上限是 4096（C-06）。
    let data = file(vec![streaminfo_block(16, 8192, 44_100, 8, 16, 0)], &[]);
    let mut d = FlacDecoder::new();
    assert_eq!(
        d.open(Box::new(BytesSource::new(Arc::from(data.as_slice()))))
            .expect_err("超预算"),
        DecodeError::Unsupported
    );
}

#[test]
fn frame_crc16_mismatch_drops_frame() {
    let mut f = frame(frame_header(0, 0, 0, 16), &[subframe_constant(5, 16)]);
    let last = f.len() - 1;
    f[last] ^= 0xFF;
    let data = file(vec![streaminfo_block(16, 16, 8_000, 1, 16, 16)], &[f]);
    let mut d = open(data);
    let mut buf = [0i16; 16];
    // 严谨模式：坏帧不输出，随后 EOF。
    assert_eq!(d.read_i16(&mut buf).expect("读"), 0);
    assert_eq!(d.crc_error_count(), 1);
}

#[test]
fn header_crc8_mismatch_resyncs_to_next_frame() {
    let good = frame(frame_header(0, 0, 1, 16), &[subframe_constant(9, 16)]);
    let mut bad = frame(frame_header(0, 0, 0, 16), &[subframe_constant(1, 16)]);
    // 破坏帧头 CRC-8（第 7 字节）。
    if let Some(b) = bad.get_mut(6) {
        *b ^= 0xFF;
    }
    let data = file(
        vec![streaminfo_block(16, 16, 8_000, 1, 16, 32)],
        &[bad, good],
    );
    let mut d = open(data);
    let mut buf = [0i16; 16];
    let n = d.read_i16(&mut buf).expect("读");
    assert_eq!(n, 16, "应跳过坏帧并解出后一帧");
    assert_eq!(buf[0], 9);
    assert_eq!(d.crc_error_count(), 1);
}

#[test]
fn seek_uses_seektable_and_is_exact() {
    let frames: Vec<Vec<u8>> = (0..4)
        .map(|i| {
            frame(
                frame_header(0, 0, i as u8, 16),
                &[subframe_constant(i as i64, 16)],
            )
        })
        .collect();
    let mut offset = 0u64;
    let mut points = Vec::new();
    for (i, f) in frames.iter().enumerate() {
        points.push(((i as u64) * 16, offset));
        offset += f.len() as u64;
    }
    let data = file(
        vec![
            streaminfo_block(16, 16, 8_000, 1, 16, 64),
            seektable_block(&points),
        ],
        &frames,
    );
    let mut d = open(data);

    // 精确到帧内：目标落在第二帧中间。
    assert_eq!(d.seek(20).expect("seek"), 20);
    let mut buf = [0i16; 16];
    let n = d.read_i16(&mut buf).expect("读");
    assert_eq!(n, 16);
    assert_eq!(buf[0], 1, "第 20 帧属于样本值 1 的那一帧");

    // 越过末尾钳到末尾。
    assert_eq!(d.seek(u64::MAX / 2).expect("seek 末尾"), 64);
}

#[test]
fn right_side_puts_extra_bit_on_ch0() {
    // 右/侧：ch0 = L-R = 30（多 1 bit，17 位），ch1 = R = 70 → L = 100。
    // 两个子帧必须写在同一个比特流里（ch0 占 25 bit，不是字节整数）。
    let mut w = BitWriter::new();
    w.push(0, 1);
    w.push(0, 6); // CONSTANT
    w.push(0, 1);
    w.push_signed(30, 17);
    w.push(0, 1);
    w.push(0, 6);
    w.push(0, 1);
    w.push_signed(70, 16);
    let mut f = frame_header(9, 0, 0, 16);
    f.extend_from_slice(&w.into_bytes());
    let c = crc16(&f);
    f.extend_from_slice(&c.to_be_bytes());

    let data = file(vec![streaminfo_block(16, 16, 44_100, 2, 16, 16)], &[f]);
    let mut d = open(data);
    let mut buf = [0i16; 32];
    assert_eq!(d.read_i16(&mut buf).expect("读"), 32);
    assert_eq!(&buf[..2], &[100, 70]);
    assert_eq!(d.crc_error_count(), 0);
}

#[test]
fn fixed_order0_needs_no_warmup() {
    // 值刻意包含 0 与负值：order 0 没有前值可参考，取 `out[i-1]` 会在 i == 0 处下溢。
    let values: Vec<i64> = (0..16).map(|i| (i % 5) - 2).collect();
    let data = file(
        vec![streaminfo_block(16, 16, 8_000, 1, 16, 16)],
        &[frame(
            frame_header(0, 0, 0, 16),
            &[subframe_fixed0(&values, 0)],
        )],
    );
    let mut d = open(data);
    let mut buf = [0i16; 16];
    assert_eq!(d.read_i16(&mut buf).expect("读"), 16);
    assert_eq!(&buf[..5], &[-2, -1, 0, 1, 2]);
    assert_eq!(buf[15], -2i16);
}

#[test]
fn frame_survives_tiny_reads() {
    // 每次只给 1 字节：单帧要跨多次 refill，帧尾 CRC-16 的窗口不能被缓冲搬家带偏。
    let data = file(
        vec![streaminfo_block(16, 16, 44_100, 2, 16, 32)],
        &[
            frame(
                frame_header(1, 0, 0, 16),
                &[subframe_constant(1000, 16), subframe_constant(600, 16)],
            ),
            frame(
                frame_header(1, 0, 1, 16),
                &[subframe_constant(-5, 16), subframe_constant(-14, 16)],
            ),
        ],
    );
    let mut d = FlacDecoder::new();
    d.open(Box::new(SmallReads {
        inner: BytesSource::new(Arc::from(data)),
        cap: 1,
    }))
    .expect("open 应成功");

    let mut buf = [0i16; 64];
    assert_eq!(d.read_i16(&mut buf).expect("读"), 64);
    assert_eq!(&buf[..2], &[1000, 600]);
    assert_eq!(&buf[32..34], &[-5, -14]);
    assert_eq!(d.crc_error_count(), 0);
}

// ---------- Ogg-FLAC（09 C-49） ----------

/// 页 CRC-32（poly `0x04C11DB7`、初值 0、不反射、不终异或）。
fn ogg_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0u32;
    for b in bytes {
        crc ^= u32::from(*b) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04C1_1DB7
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// 包长 → 段表（255 续，末尾 <255 收尾；长度为 255 的整数倍时补 0 段）。
fn lacing(len: usize) -> Vec<u8> {
    let mut seg = Vec::new();
    let mut rest = len;
    while rest >= 255 {
        seg.push(255);
        rest -= 255;
    }
    seg.push(rest as u8);
    seg
}

/// 一页装若干个完整的包。
fn ogg_page(serial: u32, seq: u32, header_type: u8, granule: u64, pkts: &[&[u8]]) -> Vec<u8> {
    let mut seg = Vec::new();
    let mut body = Vec::new();
    for p in pkts {
        seg.extend(lacing(p.len()));
        body.extend_from_slice(p);
    }
    let mut page = Vec::new();
    page.extend_from_slice(b"OggS");
    page.push(0); // version
    page.push(header_type);
    page.extend_from_slice(&granule.to_le_bytes());
    page.extend_from_slice(&serial.to_le_bytes());
    page.extend_from_slice(&seq.to_le_bytes());
    page.extend_from_slice(&0u32.to_le_bytes()); // CRC 占位
    page.push(seg.len() as u8);
    page.extend_from_slice(&seg);
    page.extend_from_slice(&body);
    let crc = ogg_crc32(&page);
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    page
}

fn ogg_first_packet(total: u64) -> Vec<u8> {
    let mut pkt = Vec::new();
    pkt.extend_from_slice(&[0x7F, b'F', b'L', b'A', b'C', 1, 0]);
    pkt.extend_from_slice(&1u16.to_be_bytes()); // 头部包数（含本条之后的 1 条）
    pkt.extend_from_slice(b"fLaC");
    pkt.extend_from_slice(&last_flag(streaminfo_block(16, 16, 44_100, 2, 16, total)));
    pkt
}

/// 每帧一包、每包一页的 Ogg-FLAC。
fn ogg_flac_file(frames: &[Vec<u8>], total: u64) -> Vec<u8> {
    let first = ogg_first_packet(total);
    let comment = b"\x84\x00\x00\x00ogg-flac-test".to_vec();
    let mut out = ogg_page(7, 0, 0x02, 0, &[&first]);
    out.extend(ogg_page(7, 1, 0, 0, &[&comment]));
    let mut gran = 0u64;
    for (seq, f) in (2u32..).zip(frames.iter()) {
        gran += 16;
        out.extend(ogg_page(7, seq, 0, gran, &[f]));
    }
    out
}

fn two_constant_frames() -> Vec<Vec<u8>> {
    vec![
        frame(
            frame_header(1, 0, 0, 16),
            &[subframe_constant(1000, 16), subframe_constant(-1000, 16)],
        ),
        frame(
            frame_header(1, 0, 1, 16),
            &[subframe_constant(7, 16), subframe_constant(-7, 16)],
        ),
    ]
}

fn drain(d: &mut dyn Decoder) -> (Vec<i16>, Option<DecodeError>) {
    let mut out = Vec::new();
    let mut buf = [0i16; 16];
    loop {
        match d.read_i16(&mut buf) {
            Ok(0) => return (out, None),
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(err) => return (out, Some(err)),
        }
    }
}

fn open_ogg(data: Vec<u8>) -> OggFlacDecoder {
    let mut d = OggFlacDecoder::new();
    d.open(Box::new(BytesSource::new(Arc::from(data.as_slice()))))
        .expect("open 应成功");
    d
}

#[test]
fn ogg_flac_probe_recognises_stream() {
    let data = ogg_flac_file(&two_constant_frames(), 32);
    let mut src = BytesSource::new(Arc::from(data.as_slice()));
    assert_eq!(probe(&mut src).expect("probe"), Format::OggFlac);
    assert_eq!(Format::OggFlac.as_str(), "OGGFLAC");
}

#[test]
fn ogg_flac_matches_native_pcm() {
    let frames = two_constant_frames();
    let native = file(vec![streaminfo_block(16, 16, 44_100, 2, 16, 32)], &frames);
    let ogg = ogg_flac_file(&frames, 32);

    let (native_pcm, err) = drain(&mut open(native));
    assert!(err.is_none());
    let mut d = open_ogg(ogg);
    let (ogg_pcm, err) = drain(&mut d);
    assert!(err.is_none());
    assert_eq!(ogg_pcm, native_pcm);
    assert_eq!(ogg_pcm.len(), 64);
    assert_eq!(&ogg_pcm[..2], &[1000, -1000]);
    assert_eq!(d.get_position(), 32);
}

#[test]
fn ogg_flac_seek_matches_sequential() {
    let frames = two_constant_frames();
    let mut d = open_ogg(ogg_flac_file(&frames, 32));
    let (all, err) = drain(&mut d);
    assert!(err.is_none());

    assert_eq!(d.seek(16).expect("seek"), 16);
    let (tail, err) = drain(&mut d);
    assert!(err.is_none());
    assert_eq!(tail, all[32..]);
    // 回到 0 再读一遍，必须仍是全量。
    assert_eq!(d.seek(0).expect("seek"), 0);
    let (again, err) = drain(&mut d);
    assert!(err.is_none());
    assert_eq!(again, all);
}

#[test]
fn ogg_flac_packet_carries_two_frames() {
    let frames = two_constant_frames();
    let mut packed = frames[0].clone();
    packed.extend_from_slice(&frames[1]);
    let first = ogg_first_packet(32);
    let mut data = ogg_page(7, 0, 0x02, 0, &[&first]);
    data.extend(ogg_page(7, 1, 0, 0, &[b"comment"]));
    data.extend(ogg_page(7, 2, 0, 32, &[&packed]));

    let mut d = open_ogg(data);
    let (pcm, err) = drain(&mut d);
    assert!(err.is_none());
    assert_eq!(pcm.len(), 64);
    assert_eq!(&pcm[32..34], &[7, -7]);
}

#[test]
fn ogg_flac_frame_across_packets_rejected() {
    let frames = two_constant_frames();
    let frame = &frames[0];
    let (head, tail) = frame.split_at(7);
    assert!(
        !(head.len() >= 2 && tail[0] == 0xFF && (head[1] & 0xFE) == 0xF8),
        "切分点必须落在帧中间（判据靠包首不是同步字）"
    );
    let first = ogg_first_packet(16);
    let mut data = ogg_page(7, 0, 0x02, 0, &[&first]);
    data.extend(ogg_page(7, 1, 0, 0, &[b"comment"]));
    // 一个包一页，帧被拆成两个包 → 第二个包起于帧中间。
    data.extend(ogg_page(7, 2, 0, 0, &[head]));
    data.extend(ogg_page(7, 3, 0, 16, &[tail]));

    let mut d = open_ogg(data);
    let (_, err) = drain(&mut d);
    assert_eq!(err, Some(DecodeError::InvalidData));
}

#[test]
fn ogg_flac_bad_page_crc_rejected() {
    let mut data = ogg_flac_file(&two_constant_frames(), 32);
    // 定位最后一页，翻转它页体内（段表之后）的一个字节：CRC 必然不符。
    let page = data
        .windows(4)
        .rposition(|w| w == b"OggS")
        .expect("至少有一个页");
    let nseg = usize::from(data[page + 26]);
    let at = page + 27 + nseg + 2;
    assert!(at < data.len(), "必须落在页体内");
    data[at] ^= 0x40;
    let mut d = open_ogg(data);
    let (_, err) = drain(&mut d);
    assert_eq!(err, Some(DecodeError::InvalidData));
}

#[test]
fn ogg_flac_first_page_crc_rejected_at_open() {
    let mut data = ogg_flac_file(&two_constant_frames(), 32);
    data[40] ^= 0xFF; // 落在首包 STREAMINFO 区
    let mut d = OggFlacDecoder::new();
    let err = d
        .open(Box::new(BytesSource::new(Arc::from(data.as_slice()))))
        .expect_err("CRC 坏必须在 open 阶段就拒");
    assert_eq!(err, DecodeError::InvalidData);
}

#[test]
fn ogg_flac_rejects_vorbis() {
    // 首包是 Vorbis 标识头：容器认得、编解码不认 → Unsupported。
    let vorbis = b"\x01vorbis\x00\x00\x00\x00".to_vec();
    let data = ogg_page(3, 0, 0x02, 0, &[&vorbis]);
    let mut src = BytesSource::new(Arc::from(data.as_slice()));
    assert_eq!(
        probe(&mut src).expect_err("Vorbis 不支持"),
        DecodeError::Unsupported
    );
    let mut d = OggFlacDecoder::new();
    let err = d
        .open(Box::new(BytesSource::new(Arc::from(data.as_slice()))))
        .expect_err("Vorbis 不支持");
    assert_eq!(err, DecodeError::Unsupported);
}

#[test]
fn ogg_flac_truncated_tail_ends_cleanly() {
    let frames = two_constant_frames();
    let mut data = ogg_flac_file(&frames, 32);
    let cut = data.len() - 20; // 砍掉最后一页的尾巴
    data.truncate(cut);
    let mut d = open_ogg(data);
    let (pcm, err) = drain(&mut d);
    assert!(err.is_none(), "残页按流结束处理，不报错");
    // 首帧（16 帧 × 2 声道）仍应解出。
    assert_eq!(pcm.len(), 32);
    assert_eq!(&pcm[..2], &[1000, -1000]);
}

/// 不可 seek 的源：只能顺序读。
struct ForwardOnly {
    inner: BytesSource,
}

impl AudioSource for ForwardOnly {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
        self.inner.read(buf)
    }

    fn seek(&mut self, _pos: SeekFrom) -> Result<u64, SourceError> {
        Err(SourceError::Unsupported)
    }

    fn position(&self) -> u64 {
        self.inner.position()
    }

    fn len_hint(&self) -> Option<u64> {
        None
    }

    fn is_seekable(&self) -> bool {
        false
    }

    fn peek(&mut self, _buf: &mut [u8]) -> Result<usize, SourceError> {
        Err(SourceError::Unsupported)
    }
}

#[test]
fn ogg_flac_on_forward_only_source() {
    let frames = two_constant_frames();
    let data = ogg_flac_file(&frames, 32);
    let mut d = OggFlacDecoder::new();
    d.open(Box::new(ForwardOnly {
        inner: BytesSource::new(Arc::from(data.as_slice())),
    }))
    .expect("顺序源也应能打开");

    let (pcm, err) = drain(&mut d);
    assert!(err.is_none());
    assert_eq!(pcm.len(), 64);
    // 不可 seek 的源：按契约拒绝定位。
    assert_eq!(d.seek(16), Err(DecodeError::Unsupported));
}
