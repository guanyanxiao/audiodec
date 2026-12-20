//! MPEG Layer III 解码器（07 第四编）。
//!
//! 支持范围：MPEG-1/2/2.5 Layer III（LSF 为 576 样点短帧），free-format 拒绝，
//! Xing/Info/VBRI 索引与 LAME `delay/padding`，位储器（05 T30），
//! 可播放帧口径见 `05 T35`。仅用于互操作与研究，不含任何专利授权（见 `01` 第一编）。

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::error::DecodeError;
use crate::format::{DecoderState, PcmFormat, SampleFormat};
use crate::source::{AudioSource, SeekFrom};

use super::Decoder;

mod bits;
mod frame;
mod granule;
mod imdct;
mod synth;
mod tables;

pub use self::frame::{
    id3v2_len, is_index_frame, parse_vbr, playable_to_encoded, ChannelMode, FrameHeader, VbrTag,
    Version, ID3_MAX_TAG, MAX_RESYNC, VBRI_OFFSET,
};

use self::bits::BitReader;
use self::granule::{GrInfo, SideInfo};

/// 帧负载上限（free-format 上限 2304，正常最大 1440）。
const MAX_FRAME_BYTES: usize = 2304;
/// 位储器上限。
const RESERVOIR_BYTES: usize = 511;
/// seek 预热最多回溯的帧数（05 T96）。
const MAX_WARM_FRAMES: u64 = 32;
/// 连续重同步失败上限（05 T23）。
const MAX_RESYNC_FAILS: u32 = 32;

/// MP3 解码器。
pub struct Mp3Decoder {
    src: Option<Box<dyn AudioSource + Send>>,
    state: DecoderState,
    hdr: FrameHeader,
    pcm: Vec<f32>,
    pcm_pos: usize,
    pcm_fmt: PcmFormat,
    reservoir: Vec<u8>,
    reservoir_len: usize,
    maindata: Vec<u8>,
    frame_buf: Vec<u8>,
    grbuf: [f32; 2 * 576],
    overlap: [f32; 2 * 288],
    qmf: [f32; 15 * 64],
    syn: [f32; synth::LINS_LEN],
    scratch: [f32; 576],
    scf: [f32; 40],
    ist_pos: [[u8; 40]; 2],
    total_frames: Option<u64>,
    position_frames: u64,
    /// 首帧字节偏移（ID3v2 之后）。
    audio_start: u64,
    /// 已解出的帧数（下一待解帧的序号）。
    frame_index: u64,
    /// LAME 编码器延迟（样点），只在该标签存在时非 0。
    delay_samples: u32,
    /// LAME 尾部填充（样点）。
    padding_samples: u32,
    /// 首帧是 Xing/Info 索引帧时的跳过样点数（T102），否则 0。
    index_skip: u32,
    /// 待丢弃的输出样点（开头的 delay 裁剪）。
    skip_out: u64,
    /// 不可 seek 时 `open()` 已读走、留给 `decode_one` 的首帧头。
    pending: Option<[u8; 4]>,
    /// free-format 的帧长（由前两帧同步字间距定出，C-47）；0 表示非 free-format。
    free_len: usize,
}

/// 解一帧所需的状态（从 `Mp3Decoder` 里拆出来，便于与解码器本身分离借用）。
struct Core {
    grbuf: [f32; 2 * 576],
    overlap: [f32; 2 * 288],
    qmf: [f32; 15 * 64],
    syn: [f32; synth::LINS_LEN],
    scratch: [f32; 576],
    scf: [f32; 40],
    ist_pos: [[u8; 40]; 2],
}

impl Default for Mp3Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Mp3Decoder {
    /// 新建（未打开）。
    pub fn new() -> Self {
        Self {
            src: None,
            state: DecoderState::Closed,
            hdr: FrameHeader::zero(),
            pcm: Vec::new(),
            pcm_pos: 0,
            pcm_fmt: PcmFormat::EMPTY,
            reservoir: alloc::vec![0u8; RESERVOIR_BYTES],
            reservoir_len: 0,
            maindata: alloc::vec![0u8; RESERVOIR_BYTES + MAX_FRAME_BYTES],
            frame_buf: alloc::vec![0u8; MAX_FRAME_BYTES],
            grbuf: [0.0; 2 * 576],
            overlap: [0.0; 2 * 288],
            qmf: [0.0; 15 * 64],
            syn: [0.0; synth::LINS_LEN],
            scratch: [0.0; 576],
            scf: [0.0; 40],
            ist_pos: [[0u8; 40]; 2],
            total_frames: None,
            position_frames: 0,
            audio_start: 0,
            frame_index: 0,
            delay_samples: 0,
            padding_samples: 0,
            index_skip: 0,
            skip_out: 0,
            pending: None,
            free_len: 0,
        }
    }

    fn core(&mut self) -> Core {
        Core {
            grbuf: core::mem::replace(&mut self.grbuf, [0.0; 2 * 576]),
            overlap: core::mem::replace(&mut self.overlap, [0.0; 2 * 288]),
            qmf: core::mem::replace(&mut self.qmf, [0.0; 15 * 64]),
            syn: core::mem::replace(&mut self.syn, [0.0; synth::LINS_LEN]),
            scratch: core::mem::replace(&mut self.scratch, [0.0; 576]),
            scf: core::mem::replace(&mut self.scf, [0.0; 40]),
            ist_pos: core::mem::replace(&mut self.ist_pos, [[0u8; 40]; 2]),
        }
    }

    fn restore(&mut self, c: Core) {
        self.grbuf = c.grbuf;
        self.overlap = c.overlap;
        self.qmf = c.qmf;
        self.syn = c.syn;
        self.scratch = c.scratch;
        self.scf = c.scf;
        self.ist_pos = c.ist_pos;
    }

    fn free(&mut self) {
        self.src = None;
        self.pcm = Vec::new();
        self.pcm_pos = 0;
        self.state = DecoderState::Closed;
        self.pcm_fmt = PcmFormat::EMPTY;
        self.reservoir_len = 0;
        self.total_frames = None;
        self.position_frames = 0;
        self.audio_start = 0;
        self.frame_index = 0;
        self.delay_samples = 0;
        self.padding_samples = 0;
        self.index_skip = 0;
        self.skip_out = 0;
        self.pending = None;
        self.free_len = 0;
    }

    /// 读满 `buf`；EOF 返回 `false`。
    fn read_full(src: &mut dyn AudioSource, buf: &mut [u8]) -> Result<bool, DecodeError> {
        let mut filled = 0usize;
        while filled < buf.len() {
            let dst = buf.get_mut(filled..).ok_or(DecodeError::Internal)?;
            let n = src.read(dst).map_err(DecodeError::from_source)?;
            if n == 0 {
                return Ok(false);
            }
            filled += n;
        }
        Ok(true)
    }

    /// 跳过 `n` 字节（不可 seek 时读丢弃）。
    fn skip_bytes(src: &mut dyn AudioSource, n: u64) -> Result<(), DecodeError> {
        if n == 0 {
            return Ok(());
        }
        if src.is_seekable() {
            let target = src.position().saturating_add(n);
            src.seek(SeekFrom::Start(target))
                .map_err(DecodeError::from_source)?;
            return Ok(());
        }
        let mut left = n;
        let mut tmp = [0u8; 512];
        while left > 0 {
            let want = usize::try_from(left.min(512)).map_err(|_| DecodeError::Internal)?;
            let dst = tmp.get_mut(..want).ok_or(DecodeError::Internal)?;
            let got = src.read(dst).map_err(DecodeError::from_source)?;
            if got == 0 {
                return Err(DecodeError::InvalidData);
            }
            left -= got as u64;
        }
        Ok(())
    }

    /// 扫描时读一帧并取 `main_data_begin`（不解码）；EOF 返回 `None`。
    fn scan_one(&mut self) -> Result<Option<(FrameHeader, usize)>, DecodeError> {
        let src = self.src.as_mut().ok_or(DecodeError::NotOpen)?;
        let mut h4 = [0u8; 4];
        if !Self::read_full(src.as_mut(), &mut h4)? {
            return Ok(None);
        }
        let hdr = self.resolve_header(FrameHeader::parse(h4)?)?;
        let len = hdr.frame_len;
        if len <= hdr.header_and_crc() || len > MAX_FRAME_BYTES {
            return Err(DecodeError::InvalidData);
        }
        {
            let src = self.src.as_mut().ok_or(DecodeError::NotOpen)?;
            let frame = self.frame_buf.get_mut(..len).ok_or(DecodeError::Internal)?;
            let (head, body) = frame.split_at_mut(4);
            head.copy_from_slice(&h4);
            if !Self::read_full(src.as_mut(), body)? {
                return Ok(None);
            }
        }
        let payload = self
            .frame_buf
            .get(hdr.header_and_crc()..len)
            .ok_or(DecodeError::Internal)?;
        let mdb = BitReader::new(payload).peek(9) as usize;
        Ok(Some((hdr, mdb)))
    }

    /// 从首帧扫到目标编码帧，返回最近 `mdb == 0` 的预热帧（帧号、字节偏移）。
    ///
    /// 上限 `MAX_WARM_FRAMES` 帧：`main_data_begin` 最多 511 字节，128 kbps 立体声
    /// 每帧约 380 字节，3 帧够用；低码率单声道每帧只有几十字节时要更多帧，所以按
    /// "回溯到 `mdb == 0`"实现，而不是写死 3 帧（见 05 T96）。
    fn locate_warm(&mut self, enc: u64) -> Result<(u64, u64), DecodeError> {
        let start = self.audio_start;
        let src = self.src.as_mut().ok_or(DecodeError::NotOpen)?;
        src.seek(SeekFrom::Start(start))
            .map_err(DecodeError::from_source)?;
        let mut off = start;
        let mut idx = 0u64;
        let mut last_zero: Option<(u64, u64)> = None;
        let mut ring = [(0u64, 0u64); MAX_WARM_FRAMES as usize + 1];
        loop {
            if idx > enc {
                break;
            }
            if let Some(slot) = ring.get_mut((idx % (MAX_WARM_FRAMES + 1)) as usize) {
                *slot = (idx, off);
            }
            let Some((hdr, mdb)) = self.scan_one()? else {
                break;
            };
            if idx == enc {
                break;
            }
            if mdb == 0 {
                last_zero = Some((idx, off));
            }
            off = off.saturating_add(hdr.frame_len as u64);
            idx += 1;
        }
        let warm = match last_zero {
            Some((f, o)) if enc.saturating_sub(f) <= MAX_WARM_FRAMES => (f, o),
            _ => {
                let f = enc.saturating_sub(MAX_WARM_FRAMES);
                ring.get((f % (MAX_WARM_FRAMES + 1)) as usize)
                    .copied()
                    .unwrap_or((0, start))
            }
        };
        Ok(warm)
    }

    /// 冷启动到指定帧（位储器、重叠、合成滤波历史全部归零）。
    fn restart_at(&mut self, off: u64, frame: u64) -> Result<(), DecodeError> {
        let src = self.src.as_mut().ok_or(DecodeError::NotOpen)?;
        src.seek(SeekFrom::Start(off))
            .map_err(DecodeError::from_source)?;
        self.reservoir_len = 0;
        // 保留 pcm 缓冲（帧长/声道不变），只标记已消费。
        self.pcm_pos = self.pcm.len();
        self.grbuf = [0.0; 2 * 576];
        self.overlap = [0.0; 2 * 288];
        self.qmf = [0.0; 15 * 64];
        self.ist_pos = [[0u8; 40]; 2];
        self.frame_index = frame;
        Ok(())
    }

    /// 解一帧；坏帧丢弃并在 `MAX_RESYNC` 字节内重同步（05 T23）。
    fn decode_one(&mut self) -> Result<bool, DecodeError> {
        let mut failures = 0u32;
        loop {
            match self.decode_attempt() {
                Ok(v) => return Ok(v),
                Err(DecodeError::InvalidData) => {
                    failures += 1;
                    if failures >= MAX_RESYNC_FAILS {
                        return Err(DecodeError::InvalidData);
                    }
                    if !self.resync()? {
                        return Ok(false);
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// 丢弃当前帧残骸，扫描下一个自洽帧头；找到则放进 `pending`，不推进 position。
    #[allow(clippy::indexing_slicing)]
    fn resync(&mut self) -> Result<bool, DecodeError> {
        self.reservoir_len = 0;
        self.pcm_pos = self.pcm.len();
        self.grbuf = [0.0; 2 * 576];
        self.overlap = [0.0; 2 * 288];
        self.qmf = [0.0; 15 * 64];
        self.ist_pos = [[0u8; 40]; 2];
        // 逐字节读：找到同步字时游标必须正好停在 4 字节帧头之后，
        // 块读会把找到位置之后的内容一起吞掉（不可 seek 源无法回退）。
        let mut win = [0u8; 4];
        let mut seen = 0usize;
        let mut byte = [0u8; 1];
        while seen < MAX_RESYNC {
            let n = {
                let src = self.src.as_mut().ok_or(DecodeError::NotOpen)?;
                src.read(&mut byte).map_err(DecodeError::from_source)?
            };
            if n == 0 {
                return Ok(false);
            }
            seen += 1;
            win.rotate_left(1);
            win[3] = byte[0];
            if seen < 4 || win[0] != 0xFF || win[1] & 0xE0 != 0xE0 {
                continue;
            }
            if let Ok(Ok(hdr)) = FrameHeader::parse(win).map(|h| self.resolve_header(h)) {
                if hdr.frame_len > hdr.header_and_crc() && hdr.frame_len <= MAX_FRAME_BYTES {
                    self.pending = Some(win);
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// 解一帧；成功返回 `true`，码流结束返回 `false`。
    #[allow(
        clippy::indexing_slicing,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    fn decode_attempt(&mut self) -> Result<bool, DecodeError> {
        let mut hdr_bytes = [0u8; 4];
        let hdr = match self.pending.take() {
            Some(h4) => self.resolve_header(FrameHeader::parse(h4)?)?,
            None => {
                let src = self.src.as_mut().ok_or(DecodeError::NotOpen)?;
                if !Self::read_full(src.as_mut(), &mut hdr_bytes)? {
                    return Ok(false);
                }
                self.resolve_header(FrameHeader::parse(hdr_bytes)?)?
            }
        };
        let len = hdr.frame_len;
        // free-format 的帧长来自同步字间距（C-47），可能短到装不下帧头本身；
        // 此处必须按 `header_and_crc()` 判，否则 `payload_start > len` 会落到 Internal。
        if len <= hdr.header_and_crc() || len > MAX_FRAME_BYTES {
            return Err(DecodeError::InvalidData);
        }
        {
            let src = self.src.as_mut().ok_or(DecodeError::NotOpen)?;
            let body = self.frame_buf.get_mut(..len).ok_or(DecodeError::Internal)?;
            body.get_mut(..4)
                .ok_or(DecodeError::Internal)?
                .copy_from_slice(&hdr_bytes);
            if !Self::read_full(
                src.as_mut(),
                body.get_mut(4..).ok_or(DecodeError::Internal)?,
            )? {
                return Ok(false);
            }
        }

        let nch = hdr.channels();
        // 07：同一码流内版本/采样率/声道数必须恒定。变了就是坏流：`pcm` 按首帧
        // 尺寸分配，带着旧缓冲继续解会让 `pcm` 与 `pcm_fmt` 脱节——`seek` 会据此
        // 算出越界偏移（最外层表现为 `Internal`，而这不是内部错误，是输入坏了）。
        if self.pcm_fmt.channels != 0
            && (hdr.sample_rate != self.pcm_fmt.sample_rate
                || nch != usize::from(self.pcm_fmt.channels)
                || self.pcm.len() != hdr.samples_per_frame * nch)
        {
            return Err(DecodeError::InvalidData);
        }
        let payload_start = hdr.header_and_crc();
        let payload = self
            .frame_buf
            .get(payload_start..len)
            .ok_or(DecodeError::Internal)?;
        let mut br = BitReader::new(payload);
        let si: SideInfo = match granule::read_side_info(&mut br, &hdr) {
            Ok(v) => v,
            Err(()) => return Err(DecodeError::InvalidData),
        };
        let mdb = si.main_data_begin.min(RESERVOIR_BYTES);

        // 组 maindata：储器尾部 + 本帧 ancillary
        let have = self.reservoir_len.min(mdb);
        let side_end = br.pos().div_ceil(8).min(payload.len());
        let frame_bytes = payload.len() - side_end;
        {
            let from = self.reservoir_len.saturating_sub(mdb);
            if let (Some(dst), Some(src)) = (
                self.maindata.get_mut(..have),
                self.reservoir.get(from..self.reservoir_len),
            ) {
                dst.copy_from_slice(src);
            }
            if let (Some(dst), Some(src)) = (
                self.maindata.get_mut(have..have + frame_bytes),
                payload.get(side_end..),
            ) {
                dst.copy_from_slice(src);
            }
        }
        let total_main = have + frame_bytes;
        let maindata = core::mem::take(&mut self.maindata);
        let mut mbr = BitReader::new(maindata.get(..total_main).ok_or(DecodeError::Internal)?);

        let ok = self.reservoir_len >= mdb;
        if ok {
            let mut c = self.core();
            let n_gr = if hdr.version == Version::Mpeg1 { 2 } else { 1 };
            for igr in 0..n_gr {
                for v in c.grbuf.iter_mut() {
                    *v = 0.0;
                }
                decode_granule(&hdr, &mut mbr, &si.gr, igr * nch, nch, &mut c);
                let off = igr * 576 * nch;
                let need = 576 * nch;
                if let Some(target) = self.pcm.get_mut(off..off + need) {
                    synth::synth_granule(&mut c.qmf, &mut c.grbuf, 18, nch, target, &mut c.syn);
                }
            }
            self.restore(c);
        }

        // 保存储器
        let used = mbr.pos().div_ceil(8).min(total_main);
        let remains = total_main - used;
        let keep = remains.min(RESERVOIR_BYTES);
        if keep > 0 {
            let from = used + remains - keep;
            if let (Some(dst), Some(src)) = (
                self.reservoir.get_mut(..keep),
                maindata.get(from..from + keep),
            ) {
                dst.copy_from_slice(src);
            }
        }
        self.reservoir_len = keep;
        self.maindata = maindata;

        self.hdr = hdr;
        self.pcm_pos = 0;
        self.pcm_fmt = PcmFormat {
            sample_rate: hdr.sample_rate,
            channels: u8::try_from(nch).unwrap_or(2),
            bits_per_sample: 32,
            valid_bits: 32,
            sample_format: SampleFormat::Float,
            channel_mask: None,
        };
        self.frame_index += 1;
        Ok(true)
    }
}

/// 解一个 granule（minimp3 `L3_decode` 的结构：先两声道频域，再立体声、再 IMDCT）。
#[allow(
    clippy::indexing_slicing,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn decode_granule(
    hdr: &FrameHeader,
    br: &mut BitReader<'_>,
    gr: &[GrInfo; 4],
    ch0: usize,
    nch: usize,
    c: &mut Core,
) {
    for ch in 0..nch {
        let g = gr.get(ch0 + ch).copied().unwrap_or_else(|| gr[0]);
        let limit = br.pos() + g.part_23_length as usize;
        let mut ist = c.ist_pos.get(ch).copied().unwrap_or([0u8; 40]);
        granule::decode_scalefactors(hdr, ch, &mut ist, br, &g, &mut c.scf);
        if let Some(p) = c.ist_pos.get_mut(ch) {
            *p = ist;
        }
        if let Some(dst) = c.grbuf.get_mut(ch * 576..ch * 576 + 576) {
            granule::huffman(dst, br, &g, &c.scf, limit);
        }
    }

    if hdr.i_stereo && nch == 2 {
        let (l, r) = c.grbuf.split_at_mut(576);
        let g = gr.get(ch0).copied().unwrap_or_else(|| gr[0]);
        let mpeg2_sh = u32::from(gr.get(ch0 + 1).map_or(0u16, |g| g.scalefac_compress) & 1);
        let mut ist = c.ist_pos[1];
        granule::intensity_stereo(hdr, l, r, &mut ist, &g, mpeg2_sh);
        c.ist_pos[1] = ist;
    } else if hdr.ms_stereo && nch == 2 {
        let (l, r) = c.grbuf.split_at_mut(576);
        granule::midside_stereo(l, r, 576);
    }

    for ch in 0..nch {
        let g = gr.get(ch0 + ch).copied().unwrap_or_else(|| gr[0]);
        let n_long = (usize::from(g.mixed_block_flag) * 2) << u32::from(hdr.sfb_row == 2);
        let mut aa_bands: i32 = 31;
        if g.n_short_sfb != 0 {
            aa_bands = n_long as i32 - 1;
            let sfb = g.sfbtab;
            let tail = sfb.get(g.n_long_sfb..).unwrap_or(&[]);
            if let Some(dst) = c.grbuf.get_mut(ch * 576 + n_long * 18..ch * 576 + 576) {
                granule::reorder(dst, &mut c.scratch, tail);
            }
        }
        if aa_bands > 0 {
            if let Some(dst) = c.grbuf.get_mut(ch * 576..ch * 576 + 576) {
                granule::antialias(dst, aa_bands as usize);
            }
        }
        if let Some(dst) = c.grbuf.get_mut(ch * 576..ch * 576 + 576) {
            let ov = c
                .overlap
                .get_mut(ch * 288..ch * 288 + 288)
                .unwrap_or(&mut []);
            imdct::imdct_granule(dst, ov, g.block_type, n_long);
        }
        imdct::change_sign(&mut c.grbuf[ch * 576..ch * 576 + 576]);
    }
}

impl Decoder for Mp3Decoder {
    fn open(&mut self, source: Box<dyn AudioSource + Send>) -> Result<(), DecodeError> {
        self.free();
        self.src = Some(source);
        self.state = DecoderState::Opened;

        // 跳过 ID3v2（T34：超过 1MB 视为不支持）
        let mut head = [0u8; 10];
        let mut have = 0usize;
        {
            let src = self.src.as_mut().ok_or(DecodeError::NotOpen)?;
            while have < head.len() {
                let dst = head.get_mut(have..).ok_or(DecodeError::Internal)?;
                let n = src.read(dst).map_err(DecodeError::from_source)?;
                if n == 0 {
                    break;
                }
                have += n;
            }
        }
        if have < 4 {
            self.free();
            return Err(DecodeError::InvalidData);
        }
        let tag = id3v2_len(head.get(..have).unwrap_or(&head)).ok_or(DecodeError::InvalidData)?;
        if tag > ID3_MAX_TAG {
            self.free();
            return Err(DecodeError::Unsupported);
        }
        let unread = have.saturating_sub(tag);
        let frame_start_pos: u64;
        let hdr_bytes = {
            let src = self.src.as_mut().ok_or(DecodeError::NotOpen)?;
            if tag > have {
                Mp3Decoder::skip_bytes(src.as_mut(), (tag - have) as u64)?;
                frame_start_pos = tag as u64;
                let mut h4 = [0u8; 4];
                if !Mp3Decoder::read_full(src.as_mut(), &mut h4)? {
                    self.free();
                    return Err(DecodeError::InvalidData);
                }
                h4
            } else {
                // 已读出的 `unread` 字节里有帧头
                let st = have - unread;
                frame_start_pos = st as u64;
                let h4 = [
                    head.get(st).copied().unwrap_or(0),
                    head.get(st + 1).copied().unwrap_or(0),
                    head.get(st + 2).copied().unwrap_or(0),
                    head.get(st + 3).copied().unwrap_or(0),
                ];
                Mp3Decoder::skip_bytes(src.as_mut(), unread.saturating_sub(4) as u64)?;
                h4
            }
        };
        let mut hdr = FrameHeader::parse(hdr_bytes).inspect_err(|_e| {
            self.free();
        })?;
        if hdr.free_format {
            match self.probe_free_len(frame_start_pos, hdr) {
                Ok(len) => {
                    self.free_len = len;
                    hdr = hdr.with_frame_len(len);
                }
                Err(e) => {
                    self.free();
                    return Err(e);
                }
            }
        }
        if hdr.frame_len <= 4 || hdr.frame_len > MAX_FRAME_BYTES {
            self.free();
            return Err(DecodeError::InvalidData);
        }
        let seekable = self.src.as_mut().ok_or(DecodeError::NotOpen)?.is_seekable();
        let frame_start = if seekable {
            Some(frame_start_pos)
        } else {
            None
        };

        self.hdr = hdr;
        self.pcm = alloc::vec![0.0f32; hdr.samples_per_frame * hdr.channels()];
        self.pcm_pos = self.pcm.len();
        self.total_frames = None;
        self.pcm_fmt = PcmFormat {
            sample_rate: hdr.sample_rate,
            channels: u8::try_from(hdr.channels()).unwrap_or(2),
            bits_per_sample: 32,
            valid_bits: 32,
            sample_format: SampleFormat::Float,
            channel_mask: None,
        };

        // 可 seek：读首帧解析 Xing/VBRI 后回到帧首
        if let Some(start) = frame_start {
            let len = hdr.frame_len;
            let mut ok = false;
            {
                let src = self.src.as_mut().ok_or(DecodeError::NotOpen)?;
                // 缓冲从帧头算起（T95）；无 ID3 时游标可能停在前导 10 字节之后，显式对齐到帧体。
                src.seek(SeekFrom::Start(start + 4))
                    .map_err(DecodeError::from_source)?;
                if let Some(frame) = self.frame_buf.get_mut(..len) {
                    let (head, body) = frame.split_at_mut(4);
                    head.copy_from_slice(&hdr_bytes);
                    ok = Mp3Decoder::read_full(src.as_mut(), body)?;
                }
            }
            if ok {
                self.parse_first_frame_vbr(hdr);
            }
            let src = self.src.as_mut().ok_or(DecodeError::NotOpen)?;
            src.seek(SeekFrom::Start(start))
                .map_err(DecodeError::from_source)?;
        }
        self.audio_start = frame_start_pos;
        self.frame_index = 0;
        // 不可 seek：`open()` 读走的首帧头不能丢，交给 `decode_one`（05 T96）。
        self.pending = frame_start.is_none().then_some(hdr_bytes);
        // T102：索引帧无音频，整帧丢弃；与 LAME delay 正交，两者叠加（顺序：索引帧 → delay 样点）。
        self.skip_out = u64::from(self.delay_samples) + u64::from(self.index_skip);
        self.state = DecoderState::Opened;
        Ok(())
    }

    fn read_i16(&mut self, buffer: &mut [i16]) -> Result<usize, DecodeError> {
        let mut tmp = self.tmp_f32(buffer.len())?;
        let n = self.read_f32(&mut tmp)?;
        for (k, dst) in buffer.iter_mut().enumerate().take(n) {
            let v = tmp.get(k).copied().unwrap_or(0.0) * 32768.0;
            let v = v.clamp(-32768.0, 32767.0);
            *dst = if v >= 0.0 {
                (v + 0.5) as i16
            } else {
                (v - 0.5) as i16
            };
        }
        Ok(n)
    }

    fn read_i32(&mut self, buffer: &mut [i32]) -> Result<usize, DecodeError> {
        let mut tmp = self.tmp_f32(buffer.len())?;
        let n = self.read_f32(&mut tmp)?;
        for (k, dst) in buffer.iter_mut().enumerate().take(n) {
            let v = tmp.get(k).copied().unwrap_or(0.0) * 2_147_483_648.0;
            *dst = v.clamp(-2_147_483_648.0, 2_147_483_647.0) as i32;
        }
        Ok(n)
    }

    #[allow(clippy::indexing_slicing)]
    fn read_f32(&mut self, buffer: &mut [f32]) -> Result<usize, DecodeError> {
        let nch = usize::from(self.pcm_fmt.channels).max(1);
        // 02 4.3（T101）：容量不足一帧 → InvalidArg 且不写任何字节；
        // 容量不是帧整数倍时只写到最后一整帧，尾部残余丢弃。
        let cap_elems = buffer.len() / nch * nch;
        if cap_elems == 0 {
            return Err(DecodeError::InvalidArg);
        }
        let mut out = 0usize;
        while out < cap_elems {
            if self.pcm_pos >= self.pcm.len() && !self.decode_one()? {
                break;
            }
            // 索引帧 + LAME 编码器延迟都不属可播放区间（T35/T102）：开头按**帧**丢弃，
            // 不计入 position。`skip_out` 的单位是每声道样点，落盘要乘声道数（T103）。
            if self.skip_out > 0 {
                let avail = ((self.pcm.len() - self.pcm_pos) / nch) as u64;
                let drop = self.skip_out.min(avail);
                self.pcm_pos += drop as usize * nch;
                self.skip_out -= drop;
                if self.pcm_pos >= self.pcm.len() {
                    continue;
                }
            }
            let mut want = (cap_elems - out).min(self.pcm.len() - self.pcm_pos);
            // 尾部填充同理：有 LAME 填充时才按可播放帧数截断。
            // 边界按"本次调用已交付 + 历史 position"算，只用 position 会把同一次调用内的多次迭代算成同一位置（T103）。
            if self.padding_samples > 0 {
                if let Some(total) = self.total_frames {
                    let done = self.position_frames.saturating_add((out / nch) as u64);
                    let left = total.saturating_sub(done);
                    let cap =
                        usize::try_from(left.saturating_mul(nch as u64)).unwrap_or(usize::MAX);
                    want = want.min(cap);
                    if want == 0 {
                        break;
                    }
                }
            }
            for k in 0..want {
                buffer[out + k] = self.pcm.get(self.pcm_pos + k).copied().unwrap_or(0.0);
            }
            self.pcm_pos += want;
            out += want;
        }
        if out > 0 {
            self.position_frames += (out / nch) as u64;
        }
        Ok(out)
    }

    fn seek(&mut self, frame: u64) -> Result<u64, DecodeError> {
        if self.state != DecoderState::Opened {
            return Err(DecodeError::NotOpen);
        }
        let spf = self.hdr.samples_per_frame as u64;
        let target = self.total_frames.map_or(frame, |t| frame.min(t));
        // T35/C-13：对外是"可播放帧"，落到编码帧要加回 delay（T102：再加回索引帧整帧）。
        let abs = target
            .saturating_add(u64::from(self.delay_samples))
            .saturating_add(u64::from(self.index_skip));
        let enc = abs / spf;
        let in_frame = usize::try_from(abs % spf).map_err(|_| DecodeError::Internal)?;
        let nch = usize::from(self.pcm_fmt.channels).max(1);
        let seekable = self.src.as_ref().ok_or(DecodeError::NotOpen)?.is_seekable();

        if !seekable && enc < self.frame_index.saturating_sub(1) {
            return Err(DecodeError::Unsupported);
        }
        // 落在已解出的当前帧内：只移游标。
        if enc + 1 == self.frame_index && !self.pcm.is_empty() {
            let off = in_frame * nch;
            if off > self.pcm.len() {
                return Err(DecodeError::Internal);
            }
            self.pcm_pos = off;
            self.skip_out = 0;
            self.position_frames = target;
            return Ok(target);
        }
        if seekable && (enc + 1 < self.frame_index || enc > self.frame_index + 64) {
            // 远距离或回退：扫描帧头找到 mdb==0 的预热帧再冷启动（05 T30）。
            let (warm_frame, warm_off) = self.locate_warm(enc)?;
            self.restart_at(warm_off, warm_frame)?;
        }
        // 顺序解到目标帧前：PCM 全部丢弃，只为补齐位储器与合成滤波历史。
        while self.frame_index < enc {
            if !self.decode_one()? {
                self.position_frames = self.total_frames.unwrap_or(self.position_frames);
                self.pcm_pos = self.pcm.len();
                return Ok(self.position_frames);
            }
            self.pcm_pos = self.pcm.len();
        }
        if self.frame_index == enc && !self.decode_one()? {
            self.position_frames = self.total_frames.unwrap_or(self.position_frames);
            return Ok(self.position_frames);
        }
        let off = in_frame * nch;
        if off > self.pcm.len() {
            return Err(DecodeError::Internal);
        }
        self.pcm_pos = off;
        self.skip_out = 0;
        self.position_frames = target;
        Ok(target)
    }

    fn get_position(&self) -> u64 {
        self.position_frames
    }

    fn get_total_frames(&self) -> Option<u64> {
        self.total_frames
    }

    fn get_pcm_format(&self) -> PcmFormat {
        self.pcm_fmt
    }

    fn get_state(&self) -> DecoderState {
        self.state
    }

    fn close(&mut self) -> Result<(), DecodeError> {
        self.free();
        Ok(())
    }
}

impl Mp3Decoder {
    fn tmp_f32(&self, n: usize) -> Result<Vec<f32>, DecodeError> {
        let mut v: Vec<f32> = Vec::new();
        v.try_reserve_exact(n)
            .map_err(|_| DecodeError::OutOfMemory)?;
        v.resize(n, 0.0);
        Ok(v)
    }

    /// free-format 帧长：从帧首往后找下一个同步字，间距即帧长（C-47）。
    ///
    /// 三条自洽要求，缺一即拒（与 ADTS 起点规则同一思路，09 C-33/C-34）：
    /// 1. 下一个同步字的版本/采样率/声道数与首帧一致，且它自己也是 free-format；
    /// 2. 间距落在 `(侧信息, MAX_FRAME_BYTES]`；
    /// 3. 若文件里还有第三帧，第三个同步字必须落在 `帧首 + 2×间距`。
    fn probe_free_len(&mut self, start: u64, first: FrameHeader) -> Result<usize, DecodeError> {
        let seekable = self.src.as_mut().ok_or(DecodeError::NotOpen)?.is_seekable();
        if !seekable {
            // 不可 seek 时无法回退重解，free-format 只能明确拒绝。
            return Err(DecodeError::Unsupported);
        }
        let mut win = [0u8; MAX_FRAME_BYTES];
        let mut got = 0usize;
        {
            let src = self.src.as_mut().ok_or(DecodeError::NotOpen)?;
            src.seek(SeekFrom::Start(start))
                .map_err(DecodeError::from_source)?;
            while got < win.len() {
                let dst = win.get_mut(got..).ok_or(DecodeError::Internal)?;
                let n = src.read(dst).map_err(DecodeError::from_source)?;
                if n == 0 {
                    break;
                }
                got += n;
            }
        }
        let buf = win.get(..got).ok_or(DecodeError::Internal)?;
        let same_stream = |h: FrameHeader| {
            h.version == first.version
                && h.sample_rate == first.sample_rate
                && h.channels() == first.channels()
        };
        let mut cand: Option<usize> = None;
        let mut i = 4usize;
        while let Some(win) = buf.get(i..i + 4) {
            let Ok(q) = <[u8; 4]>::try_from(win) else {
                break;
            };
            if let Ok(h) = FrameHeader::parse(q) {
                if same_stream(h) && h.free_format {
                    cand = Some(i);
                    break;
                }
            }
            i += 1;
        }
        let len = cand.ok_or(DecodeError::Unsupported)?;
        if len <= first.header_and_crc() || len > MAX_FRAME_BYTES {
            return Err(DecodeError::InvalidData);
        }
        // 第三帧校验（文件里还有第三帧时）
        let third = len.checked_mul(2).ok_or(DecodeError::InvalidData)?;
        if let Some(win) = buf.get(third..third + 4) {
            let Ok(q) = <[u8; 4]>::try_from(win) else {
                return Err(DecodeError::Internal);
            };
            match FrameHeader::parse(q) {
                Ok(h) if same_stream(h) && h.free_format => {}
                _ => return Err(DecodeError::InvalidData),
            }
        }
        Ok(len)
    }

    /// 把 free-format 帧头补上已定出的帧长；其它帧头原样返回（C-47）。
    fn resolve_header(&self, hdr: FrameHeader) -> Result<FrameHeader, DecodeError> {
        if !hdr.free_format {
            return Ok(hdr);
        }
        if self.free_len == 0 {
            return Err(DecodeError::Unsupported);
        }
        Ok(hdr.with_frame_len(self.free_len))
    }

    /// 首帧已读进 `frame_buf` 时解析索引标签（T35）。
    fn parse_first_frame_vbr(&mut self, hdr: FrameHeader) {
        let frame = match self.frame_buf.get(..hdr.frame_len) {
            Some(f) => f,
            None => return,
        };
        if let Some(tag) = parse_vbr(frame, hdr) {
            self.total_frames = tag.playable_frames(hdr.samples_per_frame);
            self.delay_samples = tag.delay;
            self.padding_samples = tag.padding;
            // T102：索引帧（Xing/Info/VBRI）只带元数据，不含音频，整帧跳过（C-46）。
            if is_index_frame(frame, hdr) {
                self.index_skip = hdr.samples_per_frame as u32;
            }
        }
    }
}

/// 解析 4 字节帧头（示例工具 `mp3scan` 复用）。
#[allow(clippy::indexing_slicing)]
pub fn parse_header(bytes: &[u8]) -> Result<FrameHeader, DecodeError> {
    let h = bytes.get(..4).ok_or(DecodeError::InvalidData)?;
    FrameHeader::parse([h[0], h[1], h[2], h[3]])
}
