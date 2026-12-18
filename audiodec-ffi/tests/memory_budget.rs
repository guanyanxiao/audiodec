//! G5 常驻内存与实际分配计数（03 第一编、第二编 2.2、第三编 3.1）。
//!
//! 用进程级计数分配器把两件事量化：
//! 1. `open()` 稳定后、`read_*` 开始前的**常驻**增量（A+B 账本）≤ 4MB；
//! 2. `read_*` 热路径的堆分配次数 == 0。
//!
//! 只看单实例、单线程；整个测试只有一个 `#[test]`，避免并行线程污染计数。
//! 素材取自仓库内既有样本（不入库新素材）。

use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::CString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use audiodec_ffi::{
    audio_decoder_close, audio_decoder_free, audio_decoder_get_pcm_format, audio_decoder_new,
    audio_decoder_open_file, audio_decoder_read_f32, OK,
};

/// 当前存活字节数（alloc − dealloc）。
static LIVE: AtomicUsize = AtomicUsize::new(0);
/// 累计分配次数（只看 alloc/realloc/alloc_zeroed 的"新块"侧）。
static ALLOCS: AtomicUsize = AtomicUsize::new(0);

struct Counting;

// SAFETY: 全部转发给 System，只在成功分配/释放时记账；计数用 Relaxed 足够
// （单线程测试里不依赖跨线程可见性，只需原子性避免数据竞争）。
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            LIVE.fetch_add(layout.size(), Ordering::Relaxed);
            ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            LIVE.fetch_add(layout.size(), Ordering::Relaxed);
            ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        p
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            if new_size >= layout.size() {
                LIVE.fetch_add(new_size - layout.size(), Ordering::Relaxed);
            } else {
                LIVE.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
            }
            ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) };
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn live() -> usize {
    LIVE.load(Ordering::Relaxed)
}

fn allocs() -> usize {
    ALLOCS.load(Ordering::Relaxed)
}

fn repo_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(rel)
}

struct Probe {
    name: &'static str,
    rel: &'static str,
}

const PROBES: &[Probe] = &[
    Probe {
        name: "wav",
        rel: "fuzz/seeds/wav_decode/ch1.wav",
    },
    Probe {
        name: "flac",
        rel: "fuzz/seeds/flac_decode/05_ramp_stereo16.flac",
    },
    Probe {
        name: "mp3",
        rel: "fuzz/seeds/mp3_decode/t_a.mp3",
    },
    Probe {
        name: "aac",
        rel: "audiodec-core/tests/data/aac/aac_44100_2_128k.aac",
    },
];

/// 常驻上限：03 第二编 2.2 的 A+B 合计。
const RESIDENT_LIMIT: usize = 4 * 1024 * 1024;

#[test]
fn resident_under_limit_and_read_allocates_nothing() {
    // 缓冲区开在测量窗口之外：热路径不得自己分配，故这块由调用方持有。
    let mut pcm = vec![0f32; 8192];

    for probe in PROBES {
        let path = repo_path(probe.rel);
        let c_path = CString::new(path.to_str().expect("素材路径必须是 UTF-8")).expect("无 NUL");

        let before_open = live();
        let ctx = audio_decoder_new();
        assert!(
            !ctx.is_null(),
            "{}: audio_decoder_new 返回 NULL",
            probe.name
        );
        let rc = audio_decoder_open_file(ctx, c_path.as_ptr());
        assert_eq!(rc, OK, "{}: open_file 失败 rc={rc}", probe.name);
        let resident = live().saturating_sub(before_open);

        let mut written = 0usize;
        let allocs_before = allocs();
        for _ in 0..8 {
            let rc = audio_decoder_read_f32(ctx, pcm.as_mut_ptr(), pcm.len(), &mut written);
            assert_eq!(rc, OK, "{}: read_f32 失败 rc={rc}", probe.name);
            if written == 0 {
                break;
            }
        }
        let read_allocs = allocs() - allocs_before;

        let (mut rate, mut ch, mut bits, mut valid, mut sf, mut mask) =
            (0u32, 0u8, 0u8, 0u8, 0u8, 0u32);
        assert_eq!(
            audio_decoder_get_pcm_format(
                ctx, &mut rate, &mut ch, &mut bits, &mut valid, &mut sf, &mut mask
            ),
            OK,
            "{}: get_pcm_format 失败",
            probe.name
        );
        println!(
            "{:<4} {} ch × {} bit @ {} Hz：常驻 {} B，read_f32 期间分配 {} 次",
            probe.name, ch, bits, rate, resident, read_allocs
        );

        assert!(
            resident <= RESIDENT_LIMIT,
            "{}: 常驻 {resident} B 超出 4MB 上限",
            probe.name
        );
        assert_eq!(read_allocs, 0, "{}: read_f32 热路径发生堆分配", probe.name);

        assert_eq!(audio_decoder_close(ctx), OK, "{}: close 失败", probe.name);
        audio_decoder_free(ctx);
    }
}
