//! dev-only 堆剖析器(`heap-profiler` feature,默认不编译,正式版零代码零依赖)。
//!
//! 包一层 `System` 当全局分配器:精确记账存活字节 / 次数;另按泊松采样(平均每
//! [`MEAN`] 字节采一次,tcmalloc 同款无偏估计 `size / (1 - e^(-size/MEAN))`)抓
//! 调用栈,记下「还活着的采样」。用来回答「空闲时堆里这几十 MB 是谁分的」——
//! 进程外的 VirtualQueryEx 只看得到堆段,看不到分配方。
//!
//! 用法:`MT_HEAP_PROFILE=<目录>` 启动;往该目录放一个 `dump.trigger` 文件(内容
//! 随意),约 0.5s 内写出 `heap-<n>.txt` 并删掉触发文件。报告里先是精确总量,
//! 再按「第一个非分配器帧」与按整条栈各列一张表(估算字节降序)。符号要靠 exe 旁的
//! PDB(release 的 `debug = "line-tables-only"` 就够)。
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

const MEAN: f64 = 16.0 * 1024.0;
const MAX_FRAMES: usize = 40;

pub struct Profiler;

#[global_allocator]
static GLOBAL: Profiler = Profiler;

static ENABLED: AtomicBool = AtomicBool::new(false);
static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static LIVE_COUNT: AtomicUsize = AtomicUsize::new(0);
static TOTAL_ALLOCS: AtomicU64 = AtomicU64::new(0);
static SEED: AtomicU64 = AtomicU64::new(0x9E37_79B9_7F4A_7C15);

struct Sample {
    size: usize,
    weight: f64,
    stack: u64,
}

#[derive(Default)]
struct State {
    live: HashMap<usize, Sample>,
    stacks: HashMap<u64, Vec<usize>>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

thread_local! {
    static BUSY: Cell<bool> = const { Cell::new(false) };
    static UNTIL: Cell<f64> = const { Cell::new(-1.0) };
    static RNG: Cell<u64> = const { Cell::new(0) };
}

fn next_interval() -> f64 {
    RNG.with(|r| {
        let mut x = r.get();
        if x == 0 {
            x = SEED.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed) | 1;
        }
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        r.set(x);
        let u = ((x >> 11) as f64 + 0.5) / (1u64 << 53) as f64;
        -u.ln() * MEAN
    })
}

/// 本次分配要不要采样(纯线程局部,不分配)。
fn should_sample(size: usize) -> bool {
    UNTIL.with(|u| {
        let mut left = u.get();
        if left < 0.0 {
            left = next_interval();
        }
        left -= size as f64;
        if left <= 0.0 {
            let mut next = next_interval();
            while next + left <= 0.0 {
                next += next_interval();
            }
            u.set(next + left);
            true
        } else {
            u.set(left);
            false
        }
    })
}

fn record(ptr: *mut u8, size: usize) {
    let mut ips = [0usize; MAX_FRAMES];
    let mut n = 0;
    // Windows x64 上走 RtlVirtualUnwind,不分配、不拿 dbghelp 锁。
    unsafe {
        backtrace::trace_unsynchronized(|f| {
            ips[n] = f.ip() as usize;
            n += 1;
            n < MAX_FRAMES
        });
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for ip in &ips[..n] {
        h = (h ^ *ip as u64).wrapping_mul(0x0100_0000_01b3);
    }
    let weight = size as f64 / (1.0 - (-(size as f64) / MEAN).exp());
    if let Ok(mut g) = STATE.lock() {
        let st = g.get_or_insert_with(State::default);
        st.stacks.entry(h).or_insert_with(|| ips[..n].to_vec());
        st.live.insert(
            ptr as usize,
            Sample {
                size,
                weight,
                stack: h,
            },
        );
    }
}

fn forget(ptr: *mut u8) {
    if let Ok(mut g) = STATE.lock()
        && let Some(st) = g.as_mut()
    {
        st.live.remove(&(ptr as usize));
    }
}

/// 进入记账路径:非重入、已启用才走采样逻辑。返回 false 时调用方只做精确计数。
fn enter() -> bool {
    if !ENABLED.load(Ordering::Relaxed) {
        return false;
    }
    BUSY.try_with(|b| {
        if b.get() {
            false
        } else {
            b.set(true);
            true
        }
    })
    .unwrap_or(false)
}

fn leave() {
    let _ = BUSY.try_with(|b| b.set(false));
}

unsafe impl GlobalAlloc for Profiler {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            on_alloc(p, layout.size());
        }
        p
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            on_alloc(p, layout.size());
        }
        p
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        on_dealloc(ptr, layout.size());
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            on_dealloc(ptr, layout.size());
            on_alloc(p, new_size);
        }
        p
    }
}

fn on_alloc(p: *mut u8, size: usize) {
    LIVE_BYTES.fetch_add(size, Ordering::Relaxed);
    LIVE_COUNT.fetch_add(1, Ordering::Relaxed);
    TOTAL_ALLOCS.fetch_add(1, Ordering::Relaxed);
    if enter() {
        if should_sample(size) {
            record(p, size);
        }
        leave();
    }
}

fn on_dealloc(p: *mut u8, size: usize) {
    LIVE_BYTES.fetch_sub(size, Ordering::Relaxed);
    LIVE_COUNT.fetch_sub(1, Ordering::Relaxed);
    if enter() {
        forget(p);
        leave();
    }
}

/// `MT_HEAP_PROFILE=<目录>` 时开启采样并起一条轮询触发文件的线程。
pub fn start() {
    let Some(dir) = std::env::var_os("MT_HEAP_PROFILE").map(PathBuf::from) else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    ENABLED.store(true, Ordering::Relaxed);
    eprintln!("[heap-profiler] on, dir={}", dir.display());
    std::thread::Builder::new()
        .name("heap-profiler".into())
        .spawn(move || {
            let mut n = 0;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                let trig = dir.join("dump.trigger");
                if trig.exists() {
                    n += 1;
                    let label = std::fs::read_to_string(&trig).unwrap_or_default();
                    let _ = std::fs::remove_file(&trig);
                    let text = report(label.trim());
                    let _ = std::fs::write(dir.join(format!("heap-{n}.txt")), text);
                }
            }
        })
        .ok();
}

/// 分配器 / 本模块 / 标准库容器的帧:找「第一个有意义的分配方」时跳过。
fn is_noise(name: &str) -> bool {
    const P: &[&str] = &[
        "backtrace::",
        "alloc::",
        "core::",
        "std::",
        "hashbrown::",
        "smallvec::",
        "<alloc::",
        "<core::",
        "<std::",
        "<hashbrown::",
        "<smallvec::",
        "__rust",
        "__rdl",
        "__rg_",
        "_rust",
        "0x",
    ];
    name.is_empty() || name.contains("heap_profiler") || P.iter().any(|p| name.starts_with(p))
}

fn symbolize(ip: usize) -> (String, String) {
    let mut name = String::new();
    let mut loc = String::new();
    backtrace::resolve(ip as *mut std::ffi::c_void, |s| {
        if name.is_empty() {
            if let Some(n) = s.name() {
                name = format!("{n:#}");
            }
            if let (Some(f), Some(l)) = (s.filename(), s.lineno()) {
                let f = f.to_string_lossy();
                let short = f.rsplit(['\\', '/']).take(3).collect::<Vec<_>>();
                loc = format!(
                    "{}:{l}",
                    short.into_iter().rev().collect::<Vec<_>>().join("/")
                );
            }
        }
    });
    if name.is_empty() {
        name = format!("{ip:#x}");
    }
    (name, loc)
}

/// 进程里每个 Win32 堆的已分配 / 已提交:与上面的精确 Rust 存活量对照,差值就是
/// C 侧(ucrt malloc:SQLite / tree-sitter / 系统 DLL)在同一个进程堆里的占用。
#[cfg(windows)]
fn heap_summary(out: &mut String) {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Memory::{
        GetProcessHeap, GetProcessHeaps, HEAP_SUMMARY, HeapSummary,
    };
    let mut handles = [HANDLE::default(); 64];
    let n = unsafe { GetProcessHeaps(&mut handles) } as usize;
    let default = unsafe { GetProcessHeap() }.ok();
    for h in handles.iter().take(n.min(64)) {
        let mut s = HEAP_SUMMARY {
            cb: std::mem::size_of::<HEAP_SUMMARY>() as u32,
            ..Default::default()
        };
        let ok = unsafe { HeapSummary(*h, 0, &mut s) }.as_bool();
        let _ = writeln!(
            out,
            "win32 heap {:#x}{}: ok={ok} allocated={:.1}MB committed={:.1}MB reserved={:.1}MB",
            h.0 as usize,
            if Some(*h) == default {
                " (process heap)"
            } else {
                ""
            },
            s.cbAllocated as f64 / 1048576.0,
            s.cbCommitted as f64 / 1048576.0,
            s.cbReserved as f64 / 1048576.0
        );
    }
}

fn report(label: &str) -> String {
    // 报告本身会分配:整段标 BUSY,不采自己。
    let _ = BUSY.try_with(|b| b.set(true));
    // (估算字节, 实际大小, 栈哈希)
    let samples: Vec<(f64, usize, u64)>;
    let stacks: HashMap<u64, Vec<usize>>;
    (samples, stacks) = {
        let g = STATE.lock().unwrap();
        match g.as_ref() {
            Some(st) => (
                st.live
                    .values()
                    .map(|s| (s.weight, s.size, s.stack))
                    .collect(),
                st.stacks.clone(),
            ),
            None => (Vec::new(), HashMap::new()),
        }
    };
    let mut out = String::new();
    let est: f64 = samples.iter().map(|s| s.0).sum();
    let _ = writeln!(
        out,
        "label={label}\nlive_bytes={:.1}MB live_allocs={} total_allocs={} samples={} est_from_samples={:.1}MB mean={}KB",
        LIVE_BYTES.load(Ordering::Relaxed) as f64 / 1048576.0,
        LIVE_COUNT.load(Ordering::Relaxed),
        TOTAL_ALLOCS.load(Ordering::Relaxed),
        samples.len(),
        est / 1048576.0,
        MEAN as usize / 1024
    );
    #[cfg(windows)]
    heap_summary(&mut out);
    let mut sym_cache: HashMap<usize, (String, String)> = HashMap::new();
    let mut sym = |ip: usize| sym_cache.entry(ip).or_insert_with(|| symbolize(ip)).clone();

    // 按整条栈聚合
    let mut by_stack: HashMap<u64, (f64, usize, usize)> = HashMap::new();
    for (w, sz, st) in &samples {
        let e = by_stack.entry(*st).or_default();
        e.0 += w;
        e.1 += 1;
        e.2 = e.2.max(*sz);
    }
    // 按「第一个有意义的帧」聚合(再带第二、三个有意义帧,方便看上下文)
    let mut by_site: HashMap<String, (f64, usize)> = HashMap::new();
    let mut stack_site: HashMap<u64, String> = HashMap::new();
    for st in by_stack.keys() {
        let ips = &stacks[st];
        let mut names = Vec::new();
        for ip in ips.iter().skip(1) {
            let (n, l) = sym(*ip);
            if !is_noise(&n) {
                names.push(if l.is_empty() {
                    n
                } else {
                    format!("{n} @ {l}")
                });
                if names.len() == 3 {
                    break;
                }
            }
        }
        stack_site.insert(*st, names.join("  <=  "));
    }
    for (st, (w, c, _)) in &by_stack {
        let e = by_site.entry(stack_site[st].clone()).or_default();
        e.0 += w;
        e.1 += c;
    }
    let mut sites: Vec<_> = by_site.into_iter().collect();
    sites.sort_by(|a, b| b.1.0.total_cmp(&a.1.0));
    let _ = writeln!(out, "\n== by first meaningful frames (est MB, samples)");
    for (name, (w, c)) in sites.iter().take(120) {
        let _ = writeln!(out, "{:8.2} MB {:6}  {name}", w / 1048576.0, c);
    }
    let mut stacks_sorted: Vec<_> = by_stack.into_iter().collect();
    stacks_sorted.sort_by(|a, b| b.1.0.total_cmp(&a.1.0));
    let _ = writeln!(out, "\n== top stacks");
    for (st, (w, c, maxsz)) in stacks_sorted.iter().take(60) {
        let _ = writeln!(
            out,
            "\n-- {:.2} MB  samples={c} max_alloc={}KB",
            w / 1048576.0,
            maxsz / 1024
        );
        for ip in stacks[st].iter().skip(1).take(28) {
            let (n, l) = sym(*ip);
            let _ = writeln!(out, "    {n}  {l}");
        }
    }
    let _ = BUSY.try_with(|b| b.set(false));
    out
}
