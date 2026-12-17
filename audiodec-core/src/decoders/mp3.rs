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
    id3v2_len, parse_vbr, parse_vbri, parse_xing, playable_to_encoded, ChannelMode, FrameHeader,
    VbrTag, Version, ID3_MAX_TAG, MAX_RESYNC,
};

use self::bits::BitReader;
use self::granule::{GrInfo, SideInfo};

/// 帧负载上限（free-format 上限 2304，正常最大 1440）。
const MAX_FRAME_BYTES: usize = 2304;
/// 位储器上限。
const RESERVOIR_BYTES: usize = 511;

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

    /// 解一帧；成功返回 `true`，码流结束返回 `false`。
    #[allow(
        clippy::indexing_slicing,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    fn decode_one(&mut self) -> Result<bool, DecodeError> {
        let mut hdr_bytes = [0u8; 4];
        let hdr = {
            let src = self.src.as_mut().ok_or(DecodeError::NotOpen)?;
            if !Self::read_full(src.as_mut(), &mut hdr_bytes)? {
                return Ok(false);
            }
            FrameHeader::parse(hdr_bytes)?
        };
        let len = hdr.frame_len;
        if len <= 4 || len > MAX_FRAME_BYTES {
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
        let hdr = FrameHeader::parse(hdr_bytes).inspect_err(|_e| {
            self.free();
        })?;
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
        let mut out = 0usize;
        while out < buffer.len() {
            if self.pcm_pos >= self.pcm.len() && !self.decode_one()? {
                break;
            }
            let avail = self.pcm.len() - self.pcm_pos;
            let want = (buffer.len() - out).min(avail);
            for k in 0..want {
                buffer[out + k] = self.pcm.get(self.pcm_pos + k).copied().unwrap_or(0.0);
            }
            self.pcm_pos += want;
            out += want;
        }
        let nch = usize::from(self.pcm_fmt.channels).max(1);
        if out > 0 {
            self.position_frames += (out / nch) as u64;
        }
        Ok(out)
    }

    fn seek(&mut self, _frame: u64) -> Result<u64, DecodeError> {
        Err(DecodeError::Unsupported)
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

    /// 首帧已读进 `frame_buf` 时解析索引标签（T35）。
    fn parse_first_frame_vbr(&mut self, hdr: FrameHeader) {
        let len = hdr.frame_len;
        let start = hdr.header_and_crc() + hdr.side_info_len;
        if start >= len {
            return;
        }
        if let Some(p) = self.frame_buf.get(start..len) {
            if let Some(tag) = parse_vbr(p) {
                self.total_frames = tag.playable_frames(hdr.samples_per_frame);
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
