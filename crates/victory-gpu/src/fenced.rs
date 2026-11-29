//! Fence-based resource management: the one way the layer hands out, reuses
//! and lets go of the host GPU memory it makes for itself.
//!
//! After Microsoft's "Fence-Based Resource Management"
//! (learn.microsoft.com/windows/win32/direct3d12/fence-based-resource-management):
//! memory the card reads is not freed or written again while work that uses
//! it may still run. The work is known by the fence value its submission
//! signals; memory is tagged with that value when it is let go, and used
//! again only once the queue's fence has passed it. Nothing waits on the CPU
//! to free memory, and nothing is dropped while the card may read it.
//!
//! The host's fence is the count of its submissions
//! ([`crate::host::submissions`]: begun, and finished with all before
//! them). Three parts:
//!
//! - [`Tag`]: a point on that count. [`Tag::mark`] is the work begun or
//!   queued so far (what may still read memory let go now); [`Tag::RAN`] is
//!   work its owner knows has finished (a host list reset after its
//!   submissions ran). A pending tag passes once that many submissions have
//!   finished and the layer's lag after them ([`crate::host::bury_lag`]: the
//!   same lag [`crate::host::retire`] keeps) has gone by, or, if no more
//!   submissions come to count it out, [`SETTLE_MS`] after it was taken.
//! - [`Fenced`]: things let go, by tag, handed back once their tag passed
//!   (the pieces of `crate::pool`'s blocks). `crate::host::retire` is the
//!   same for objects that are only dropped, and `crate::dxr::scene` keeps
//!   its own the same way (`retired`, `Frame { done, now }`).
//! - [`take`]: a ring of mapped pages ([`PAGE`] bytes each) that requests are
//!   cut from front to back, each piece a [`Lease`]. A page holds the latest
//!   tag of the leases given back into it and is used again (from its start)
//!   once none is out and that tag passed. Requests over [`OWN`] get a page
//!   of their own, of a power-of-two size, kept and used again in the same
//!   way. The pages of a ring have a cap ([`cap`]): at it, a request waits a
//!   little for pages whose tag has not passed yet (back-pressure), and is
//!   then given a page past the cap rather than refused; a page the system
//!   refuses has the rings' spare pages let go first and is asked for once
//!   more, then smaller. Pages nothing used for a while past [`spare_most`]
//!   go once a second ([`sweep`], through `crate::host::retire_resource`).
//!
//! Users (see `docs/fence-based-memory.md`): host lists' scratch memory and
//! their upload buffers (`crate::host`), the blocks of textures and of their
//! staging (`crate::pool`).

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// How long after it was taken a pending tag passes without the lag, once
/// its submissions have finished and no more come to count the lag out:
/// what pieces of `crate::pool` once rested in all.
pub(crate) const SETTLE_MS: u64 = 2500;

/// A point on the host queue's fence (its submission count), and when it
/// was taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Tag {
    fence: u64,
    ms: u64,
    /// Whether the lag after the fence is waited for too (not for work its
    /// owner knows has run).
    lag: bool,
}

/// The fence as it stands, for [`Tag::passed`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct Now {
    pub(crate) ms: u64,
    finished: u64,
    lag: u64,
}

impl Now {
    /// The host's.
    pub(crate) fn read() -> Now {
        let (_, finished) = crate::host::submissions();
        Now { ms: crate::host::now_ms(), finished, lag: crate::host::bury_lag() }
    }

    /// A made-up one (`finished` submissions finished, a lag of 16).
    #[cfg(test)]
    pub(crate) fn at(ms: u64, finished: u64) -> Now {
        Now { ms, finished, lag: 16 }
    }
}

impl Tag {
    /// Work its owner knows has finished: passed at once.
    pub(crate) const RAN: Tag = Tag { fence: 0, ms: 0, lag: false };

    /// The work begun or queued on the host queue so far: what may still
    /// use memory let go now.
    pub(crate) fn mark() -> Tag {
        Tag { fence: crate::host::fence_mark(), ms: crate::host::now_ms(), lag: true }
    }

    /// A pending tag at `fence`, taken at `ms`.
    #[cfg(test)]
    pub(crate) fn at(fence: u64, ms: u64) -> Tag {
        Tag { fence, ms, lag: true }
    }

    pub(crate) fn passed(self, now: Now) -> bool {
        if now.finished < self.fence {
            return false;
        }
        !self.lag || now.finished >= self.fence.saturating_add(now.lag) || now.ms >= self.ms.saturating_add(SETTLE_MS)
    }

    /// The later of the two: what both wait for.
    pub(crate) fn and(self, other: Tag) -> Tag {
        Tag { fence: self.fence.max(other.fence), ms: self.ms.max(other.ms), lag: self.lag || other.lag }
    }
}

/// Things let go while work may still use them, each with its [`Tag`], in
/// the order they were let go.
pub(crate) struct Fenced<T> {
    waiting: VecDeque<(Tag, T)>,
}

impl<T> Fenced<T> {
    pub(crate) const fn new() -> Fenced<T> {
        Fenced { waiting: VecDeque::new() }
    }

    pub(crate) fn push(&mut self, tag: Tag, thing: T) {
        self.waiting.push_back((tag, thing));
    }

    /// The oldest one, if its tag passed. Tags come about in order: one let
    /// go behind a later one waits for it.
    pub(crate) fn pop_passed(&mut self, now: Now) -> Option<T> {
        if self.waiting.front()?.0.passed(now) { self.waiting.pop_front().map(|(_, t)| t) } else { None }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.waiting.len()
    }
}

/// A page's bytes.
pub(crate) const PAGE: u64 = 8 << 20;
/// Requests of more get a page of their own.
pub(crate) const OWN: u64 = 2 << 20;
/// Pages of their own are powers of two of at least this.
const OWN_MIN: u64 = 64 << 10;

/// Which memory a ring's pages are: the upload heap (written by the CPU,
/// read by the card), or PC memory the card also writes (`Host::shared_buffer`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Heap {
    Upload = 0,
    Shared = 1,
}

struct Page<M> {
    memory: M,
    data: usize,
    size: u64,
    /// The end of what was cut from it since it was last used again.
    used: u64,
    /// Leases out.
    open: u32,
    /// The latest tag of the leases given back since it was last used again.
    tag: Tag,
    /// When its last lease came back (or it was made).
    idle_ms: u64,
    /// A page of [`OWN`] size: one lease at a time, never the head.
    own: bool,
}

/// What a ring answers.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// Page, offset.
    Got(usize, u64),
    /// A page of these bytes is wanted (own or not).
    Make(u64, bool),
    /// At the cap, with pages whose tag has not passed yet.
    Wait,
}

/// For the memory line, per ring: pages made, used again (from their
/// start), waits at the cap, pages past the cap, refused by the system,
/// let go as spare.
static COUNTS: [[AtomicU64; 6]; 2] = [const { [const { AtomicU64::new(0) }; 6] }; 2];
const MADE: usize = 0;
const AGAIN: usize = 1;
const WAITS: usize = 2;
const OVER: usize = 3;
const REFUSED: usize = 4;
const LET_GO: usize = 5;

struct Ring<M> {
    pages: Vec<Option<Page<M>>>,
    /// The page requests are cut from.
    head: Option<usize>,
    /// Bytes of all pages.
    bytes: u64,
    /// Pages let go, to be dropped outside the lock.
    gone: Vec<M>,
}

impl<M: Clone> Ring<M> {
    const fn new() -> Ring<M> {
        Ring { pages: Vec::new(), head: None, bytes: 0, gone: Vec::new() }
    }

    fn page(&mut self, i: usize) -> &mut Page<M> {
        self.pages[i].as_mut().expect("a page with leases out stays")
    }

    /// Whether page `i` can be used again from its start.
    fn free(&self, i: usize, now: Now) -> bool {
        self.pages[i].as_ref().is_some_and(|p| p.open == 0 && p.tag.passed(now))
    }

    /// `len` bytes at a multiple of `align`; `over`: a page past the cap may
    /// be asked for.
    fn try_take(&mut self, len: u64, align: u64, now: Now, cap: u64, over: bool, counts: &[AtomicU64; 6]) -> Step {
        let len = len.max(1);
        if len > OWN {
            let size = own_size(len);
            let found = (0..self.pages.len())
                .filter(|&i| self.pages[i].as_ref().is_some_and(|p| p.own && p.size == size) && self.free(i, now))
                .min_by_key(|&i| self.pages[i].as_ref().map_or(0, |p| p.idle_ms));
            if let Some(i) = found {
                counts[AGAIN].fetch_add(1, Relaxed);
                let p = self.page(i);
                (p.used, p.open, p.tag) = (len, 1, Tag::RAN);
                return Step::Got(i, 0);
            }
            return self.room_for(size, true, now, cap, over);
        }
        for _ in 0..3 {
            if let Some(h) = self.head {
                let free = self.free(h, now);
                let p = self.page(h);
                let at = p.used.next_multiple_of(align);
                if at + len <= p.size {
                    p.used = at + len;
                    p.open += 1;
                    return Step::Got(h, at);
                }
                // Everything cut from it has come back and passed: the ring
                // comes round to its start.
                if free && len <= p.size {
                    counts[AGAIN].fetch_add(1, Relaxed);
                    (p.used, p.tag) = (0, Tag::RAN);
                    continue;
                }
            }
            // The free page that waited longest becomes the head.
            let found = (0..self.pages.len())
                .filter(|&i| Some(i) != self.head)
                .filter(|&i| self.pages[i].as_ref().is_some_and(|p| !p.own && p.size >= len) && self.free(i, now))
                .min_by_key(|&i| self.pages[i].as_ref().map_or(0, |p| p.idle_ms));
            let Some(i) = found else { break };
            counts[AGAIN].fetch_add(1, Relaxed);
            let p = self.page(i);
            (p.used, p.tag) = (0, Tag::RAN);
            self.head = Some(i);
        }
        self.room_for(PAGE, false, now, cap, over)
    }

    /// A new page of `size` bytes if the cap allows it (spare pages of other
    /// sizes are let go to make room), else a wait if pages are on their way
    /// back, else one past the cap.
    fn room_for(&mut self, size: u64, own: bool, now: Now, cap: u64, over: bool) -> Step {
        if self.bytes + size > cap && !over {
            // Free pages are there, of other sizes: they go.
            let mut free: Vec<usize> = (0..self.pages.len()).filter(|&i| Some(i) != self.head && self.free(i, now)).collect();
            free.sort_by_key(|&i| self.pages[i].as_ref().map_or(0, |p| p.idle_ms));
            for i in free {
                if self.bytes + size <= cap {
                    break;
                }
                self.drop_page(i);
            }
            if self.bytes + size > cap {
                let coming = self.pages.iter().flatten().any(|p| p.open == 0 && !p.tag.passed(now));
                if coming {
                    return Step::Wait;
                }
            }
        }
        Step::Make(size, own)
    }

    fn drop_page(&mut self, i: usize) {
        if let Some(p) = self.pages[i].take() {
            self.bytes -= p.size;
            self.gone.push(p.memory);
            if self.head == Some(i) {
                self.head = None;
            }
        }
    }

    /// A page made for a request of `len` bytes, cut for it at once.
    fn add(&mut self, memory: M, data: usize, size: u64, own: bool, len: u64, now: Now) -> (usize, u64) {
        let page = Page { memory, data, size, used: len.max(1), open: 1, tag: Tag::RAN, idle_ms: now.ms, own };
        let i = match self.pages.iter().position(Option::is_none) {
            Some(i) => {
                self.pages[i] = Some(page);
                i
            }
            None => {
                self.pages.push(Some(page));
                self.pages.len() - 1
            }
        };
        self.bytes += size;
        if !own {
            self.head = Some(i);
        }
        (i, 0)
    }

    /// A lease of page `i` comes back, used by work up to `tag`.
    fn give(&mut self, i: usize, tag: Tag, now: Now) {
        let p = self.page(i);
        p.open -= 1;
        p.tag = p.tag.and(tag);
        if p.open == 0 {
            p.idle_ms = now.ms;
        }
    }

    /// Lets go of free pages that waited longest, past `most` bytes of them
    /// (the head stays). Returns how many went.
    fn trim(&mut self, most: u64, now: Now) -> u64 {
        let mut free: Vec<usize> = (0..self.pages.len()).filter(|&i| Some(i) != self.head && self.free(i, now)).collect();
        // Newest first: those kept.
        free.sort_by_key(|&i| std::cmp::Reverse(self.pages[i].as_ref().map_or(0, |p| p.idle_ms)));
        let mut kept = 0;
        let mut went = 0;
        for i in free {
            let size = self.pages[i].as_ref().map_or(0, |p| p.size);
            if kept + size <= most {
                kept += size;
            } else {
                self.drop_page(i);
                went += 1;
            }
        }
        went
    }

    /// Pages, their bytes, leases out, bytes of pages with leases out, bytes
    /// of free pages, of pages waiting for their tag.
    fn figures(&self, now: Now) -> [u64; 6] {
        let mut f = [0u64; 6];
        for p in self.pages.iter().flatten() {
            f[0] += 1;
            f[1] += p.size;
            f[2] += u64::from(p.open);
            if p.open > 0 {
                f[3] += p.size;
            } else if p.tag.passed(now) {
                f[4] += p.size;
            } else {
                f[5] += p.size;
            }
        }
        f
    }
}

/// A page of its own for `len` bytes.
fn own_size(len: u64) -> u64 {
    len.max(OWN_MIN).next_power_of_two()
}

/// A page's memory: the buffer (mapped for as long as it lives).
#[derive(Clone)]
struct Memory(windows::Win32::Graphics::Direct3D12::ID3D12Resource);
// SAFETY: a D3D12 resource, free-threaded; its mapping is written only by
// the holders of its leases, each its own bytes.
unsafe impl Send for Memory {}

static RINGS: [Mutex<Ring<Memory>>; 2] = [const { Mutex::new(Ring::new()) }; 2];

fn ring(heap: Heap) -> std::sync::MutexGuard<'static, Ring<Memory>> {
    RINGS[heap as usize].lock().unwrap_or_else(|e| e.into_inner())
}

/// Bytes of a ring's pages before requests wait and then go past it: 1 GiB
/// on PCs of 32 GB or less, else 2 GiB.
pub(crate) fn cap() -> u64 {
    if crate::residency::limited_host_ram() || crate::residency::is_32gb_host() { 1 << 30 } else { 2 << 30 }
}

/// Bytes of free pages a ring keeps past a second without use: none while
/// the system is short of memory; 64 MiB on PCs of 32 GB or less; else
/// 256 MiB (1 GiB while the card has room, `crate::host::keep_freed`).
pub(crate) fn spare_most() -> u64 {
    if crate::residency::tight_ram() || crate::residency::pressured() || crate::residency::trim_needed() {
        0
    } else if crate::residency::limited_host_ram() || crate::residency::is_32gb_host() {
        64 << 20
    } else if crate::host::keep_freed() {
        1 << 30
    } else {
        256 << 20
    }
}

/// Bytes cut from a ring's pages: the buffer they lie in, where, and their
/// mapping, until given back ([`Lease::give`]; dropped, it is given back
/// with [`Tag::mark`]).
pub(crate) struct Lease {
    heap: Heap,
    page: usize,
    buffer: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    offset: u64,
    len: u64,
    data: usize,
    given: bool,
}

// SAFETY: as `Memory`; the bytes are the lease's alone.
unsafe impl Send for Lease {}

impl Lease {
    pub(crate) fn buffer(&self) -> &windows::Win32::Graphics::Direct3D12::ID3D12Resource {
        &self.buffer
    }
    pub(crate) fn offset(&self) -> u64 {
        self.offset
    }
    pub(crate) fn len(&self) -> u64 {
        self.len
    }
    pub(crate) fn data(&self) -> *mut u8 {
        self.data as *mut u8
    }

    /// Back to its page, used by work up to `tag`.
    pub(crate) fn give(mut self, tag: Tag) {
        self.back(tag);
    }

    fn back(&mut self, tag: Tag) {
        if !std::mem::replace(&mut self.given, true) {
            ring(self.heap).give(self.page, tag, Now::read());
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.back(Tag::mark());
    }
}

/// Waits a little for the fence to move (back-pressure at the cap): up to
/// 8 ms. No settling of flights here: a request may come from inside a
/// submission.
fn wait_a_little() {
    let (_, before) = crate::host::submissions();
    for _ in 0..8 {
        std::thread::sleep(std::time::Duration::from_millis(1));
        if crate::host::submissions().1 != before {
            return;
        }
    }
}

/// Makes a page of `size` bytes.
fn make(heap: Heap, size: u64) -> Option<(Memory, usize)> {
    let host = crate::host::host()?;
    let (buffer, data) = match heap {
        Heap::Upload => host.upload_buffer(size)?,
        Heap::Shared => host.shared_buffer(size)?,
    };
    crate::host::name(&buffer, || format!("fence-based ring page ({heap:?}, {size:#x})"));
    Some((Memory(buffer), data as usize))
}

/// Drops what a ring let go, outside its lock, after the work that may
/// still name it (`crate::host::retire_resource`).
fn bury(gone: Vec<Memory>) {
    for m in gone {
        crate::host::retire_resource(m.0);
    }
}

/// `len` bytes of `heap` memory at a multiple of `align` (at least 256),
/// cut from the ring. Not zeroed. `None` only if the system refuses even a
/// page of just the bytes asked for.
pub(crate) fn take(heap: Heap, len: u64, align: u64) -> Option<Lease> {
    let align = align.max(256);
    let counts = &COUNTS[heap as usize];
    let mut over = false;
    let mut refused = 0;
    let mut waits = 0;
    loop {
        let now = Now::read();
        let mut r = ring(heap);
        let step = r.try_take(len, align, now, cap(), over, counts);
        let gone = std::mem::take(&mut r.gone);
        let lease = |r: &mut Ring<Memory>, i: usize, at: u64| {
            let p = r.page(i);
            Lease {
                heap,
                page: i,
                buffer: p.memory.0.clone(),
                offset: at,
                len,
                data: p.data + at as usize,
                given: false,
            }
        };
        match step {
            Step::Got(i, at) => {
                let got = lease(&mut r, i, at);
                drop(r);
                bury(gone);
                return Some(got);
            }
            Step::Wait => {
                drop(r);
                bury(gone);
                counts[WAITS].fetch_add(1, Relaxed);
                if waits < 4 {
                    waits += 1;
                    wait_a_little();
                } else {
                    counts[OVER].fetch_add(1, Relaxed);
                    over = true;
                }
            }
            Step::Make(size, own) => {
                drop(r);
                bury(gone);
                // Smaller after refusals: a page of just the bytes asked for.
                let size = if refused >= 2 { own_size(len) } else { size };
                let Some((memory, data)) = make(heap, size) else {
                    counts[REFUSED].fetch_add(1, Relaxed);
                    refused += 1;
                    if refused == 1 {
                        // The rings' spare pages and the host's other spare
                        // buffers go first; then once more.
                        let_go_spare();
                        wait_a_little();
                    }
                    if refused > 2 {
                        return None;
                    }
                    continue;
                };
                counts[MADE].fetch_add(1, Relaxed);
                if !over && ring(heap).bytes + size > cap() {
                    counts[OVER].fetch_add(1, Relaxed);
                }
                let mut r = ring(heap);
                let (i, at) = r.add(memory, data, size, own, len, now);
                return Some(lease(&mut r, i, at));
            }
        }
    }
}

/// Lets go of every free page of both rings, and the host's other spare
/// buffers (a page was refused, or the system is short of memory).
pub(crate) fn let_go_spare() {
    let now = Now::read();
    for heap in [Heap::Upload, Heap::Shared] {
        let (went, gone) = {
            let mut r = ring(heap);
            let went = r.trim(0, now);
            (went, std::mem::take(&mut r.gone))
        };
        COUNTS[heap as usize][LET_GO].fetch_add(went, Relaxed);
        bury(gone);
    }
    crate::host::trim_spare_buffers();
}

/// Once a second (`crate::host`'s sweep): free pages past [`spare_most`]
/// go, those unused longest first.
pub(crate) fn sweep() {
    let now = Now::read();
    let most = spare_most();
    for heap in [Heap::Upload, Heap::Shared] {
        let Ok(mut r) = RINGS[heap as usize].try_lock() else { continue };
        let went = r.trim(most, now);
        let gone = std::mem::take(&mut r.gone);
        drop(r);
        COUNTS[heap as usize][LET_GO].fetch_add(went, Relaxed);
        bury(gone);
    }
    // Every 10 s in every build (the memory line, with it in diagnostics
    // builds, is theirs only).
    static SAID: AtomicU64 = AtomicU64::new(0);
    let said = SAID.load(Relaxed);
    if now.ms >= said + 10_000 && SAID.compare_exchange(said, now.ms, Relaxed, Relaxed).is_ok() {
        tracing::info!("{}", text());
    }
}

/// Bytes of the rings' free pages (kept for the next requests).
pub(crate) fn spare_bytes() -> u64 {
    let now = Now::read();
    [Heap::Upload, Heap::Shared].into_iter().map(|heap| ring(heap).figures(now)[4]).sum()
}

/// Bytes of the rings' pages, and of those free (for the memory line).
pub(crate) fn page_bytes() -> [u64; 2] {
    let now = Now::read();
    [Heap::Upload, Heap::Shared].into_iter().fold([0, 0], |[all, free], heap| {
        let f = ring(heap).figures(now);
        [all + f[1], free + f[4]]
    })
}

/// For the memory line.
pub(crate) fn text() -> String {
    let now = Now::read();
    let mb = |b: u64| b as f64 / f64::from(1u32 << 20);
    let mut parts = Vec::new();
    for (heap, name) in [(Heap::Upload, "upload"), (Heap::Shared, "shared")] {
        let f = ring(heap).figures(now);
        let c: [u64; 6] = std::array::from_fn(|i| COUNTS[heap as usize][i].load(Relaxed));
        parts.push(format!(
            "{name}: {} pages {:.0} MB ({} leases out in {:.0} MB, {:.0} MB free, {:.0} MB waiting for the fence); \
             made {}, used again {}, waits at the cap {}, past the cap {}, refused {}, let go {}",
            f[0],
            mb(f[1]),
            f[2],
            mb(f[3]),
            mb(f[4]),
            mb(f[5]),
            c[MADE],
            c[AGAIN],
            c[WAITS],
            c[OVER],
            c[REFUSED],
            c[LET_GO],
        ));
    }
    format!(
        "memory, fence-based rings (cap {:.0} MB each, {:.0} MB spare kept): {}",
        mb(cap()),
        mb(spare_most()),
        parts.join("; ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAP: u64 = 4 * PAGE;

    fn counts() -> &'static [AtomicU64; 6] {
        static C: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
        &C
    }

    /// A ring of made-up pages (memory: a number), and a request through it
    /// as `take` does, without waits: `Err` at the cap.
    fn take_in(r: &mut Ring<u32>, len: u64, now: Now, over: bool) -> Result<(usize, u64), Step> {
        match r.try_take(len, 256, now, CAP, over, counts()) {
            Step::Got(i, at) => Ok((i, at)),
            Step::Make(size, own) => Ok(r.add(7, 0x1000_0000, size, own, len, now)),
            Step::Wait => Err(Step::Wait),
        }
    }

    #[test]
    fn a_tag_passes_with_its_fence_and_the_lag_or_in_time() {
        let tag = Tag::at(10, 100);
        assert!(!tag.passed(Now::at(100, 9)));
        assert!(!tag.passed(Now::at(100, 10)));
        assert!(tag.passed(Now::at(100, 26)));
        // Its submissions done, none after them: in time.
        assert!(!tag.passed(Now::at(100 + SETTLE_MS - 1, 10)));
        assert!(tag.passed(Now::at(100 + SETTLE_MS, 10)));
        // Never before its own fence, however long.
        assert!(!tag.passed(Now::at(u64::MAX, 9)));
        assert!(Tag::RAN.passed(Now::at(0, 0)));
        assert_eq!(Tag::RAN.and(tag), tag);
        assert_eq!(Tag::at(3, 900).and(tag), Tag { fence: 10, ms: 900, lag: true });
    }

    #[test]
    fn things_come_back_in_order_once_passed() {
        let mut f = Fenced::new();
        f.push(Tag::at(5, 0), 'a');
        f.push(Tag::at(6, 0), 'b');
        f.push(Tag::RAN, 'c');
        assert_eq!(f.pop_passed(Now::at(0, 20)), None);
        assert_eq!(f.pop_passed(Now::at(0, 21)), Some('a'));
        assert_eq!(f.pop_passed(Now::at(0, 21)), None);
        assert_eq!(f.pop_passed(Now::at(0, 22)), Some('b'));
        assert_eq!(f.pop_passed(Now::at(0, 22)), Some('c'));
        assert_eq!(f.len(), 0);
    }

    #[test]
    fn leases_are_cut_front_to_back_and_the_ring_comes_round() {
        let mut r = Ring::new();
        let now = Now::at(0, 0);
        let (a, at_a) = take_in(&mut r, 100, now, false).unwrap();
        let (b, at_b) = take_in(&mut r, 1000, now, false).unwrap();
        assert_eq!((a, at_a), (0, 0));
        assert_eq!((b, at_b), (0, 256));
        r.give(a, Tag::at(5, 0), now);
        r.give(b, Tag::at(5, 0), now);
        // Three of OWN fit in the rest of the page, the fourth goes to a new
        // one: the first still has leases out.
        let held: Vec<(usize, u64)> = (0..4).map(|_| take_in(&mut r, OWN, now, false).unwrap()).collect();
        assert_eq!(held[..3].iter().map(|h| h.0).collect::<Vec<_>>(), [0, 0, 0]);
        assert_eq!(held[1].1, 1280 + OWN);
        assert_eq!(held[3], (1, 0));
        for &(i, _) in &held[..3] {
            r.give(i, Tag::at(6, 0), now);
        }
        let f = r.figures(Now::at(0, 5));
        assert_eq!((f[0], f[3], f[5]), (2, PAGE, PAGE), "the first page waits for the fence");
        r.give(held[3].0, Tag::RAN, now);
        // Before the first page's tag passed, the head fills and a third
        // page is made; after, the first is used again from its start.
        for _ in 0..3 {
            assert_eq!(take_in(&mut r, OWN, Now::at(0, 21), false).unwrap().0, 1);
        }
        assert_eq!(take_in(&mut r, OWN, Now::at(0, 21), false).unwrap(), (2, 0));
        // The second page's leases and the third's come back; the second is
        // made the full head again, with one lease out.
        for i in [1, 1, 1, 2] {
            r.give(i, Tag::RAN, now);
        }
        r.head = Some(1);
        r.page(1).used = PAGE;
        r.page(1).open = 1;
        assert_eq!(take_in(&mut r, OWN, Now::at(0, 22), false).unwrap(), (0, 0), "the oldest free page");
    }

    #[test]
    fn own_pages_are_used_again_by_their_size() {
        let mut r = Ring::new();
        let now = Now::at(0, 0);
        let (p, _) = take_in(&mut r, 3 << 20, now, false).unwrap();
        assert_eq!(r.pages[p].as_ref().unwrap().size, 4 << 20);
        r.give(p, Tag::at(1, 0), now);
        // Not before its tag passed: another.
        let (q, _) = take_in(&mut r, 3 << 20, Now::at(0, 1), false).unwrap();
        assert_ne!(p, q);
        r.give(q, Tag::RAN, now);
        let (again, _) = take_in(&mut r, (3 << 20) + 5, Now::at(0, 17), false).unwrap();
        assert!(again == p || again == q);
        assert_eq!(r.figures(Now::at(0, 17))[0], 2, "no third page");
    }

    #[test]
    fn at_the_cap_requests_wait_for_the_fence_then_go_past_it() {
        let mut r = Ring::new();
        let now = Now::at(0, 0);
        // Four own pages of 8 MiB: the cap.
        let pages: Vec<usize> = (0..4).map(|_| take_in(&mut r, PAGE, now, false).unwrap().0).collect();
        assert_eq!(r.bytes, CAP);
        // All out: no wait helps, a page past the cap.
        assert!(take_in(&mut r, 1000, now, false).is_ok());
        let mut r = Ring::new();
        let pages2: Vec<usize> = (0..4).map(|_| take_in(&mut r, PAGE, now, false).unwrap().0).collect();
        assert_eq!(pages, pages2);
        r.give(pages2[0], Tag::at(3, 0), now);
        // One on its way back: wait.
        assert_eq!(take_in(&mut r, 1000, Now::at(0, 2), false), Err(Step::Wait));
        // Past it, the free one of another size goes to make room.
        let got = take_in(&mut r, 1000, Now::at(0, 19), false).unwrap();
        assert!(r.bytes <= CAP, "{}", r.bytes);
        assert_eq!(r.gone, vec![7]);
        assert_eq!(got.1, 0);
        // Forced: past the cap.
        r.give(pages2[1], Tag::at(30, 0), now);
        assert!(take_in(&mut r, PAGE, Now::at(0, 19), true).is_ok());
    }

    /// On the card, alone: `cargo test -p victory-gpu --lib
    /// fenced::tests::lists_on_the_ring -- --ignored --nocapture`. 192 host
    /// lists (the idle lists a 16 GB PC keeps) each put three small
    /// constants in scratch memory and copy a 40 KiB texture level from
    /// upload memory, are reset, and do it again. Says the ring's pages
    /// against what the old scheme made for the same (a 256 KiB scratch
    /// buffer per list, a 64 KiB pooled upload buffer per copy).
    #[test]
    #[ignore = "wants the card and a process of its own"]
    fn lists_on_the_ring() {
        let Some(host) = crate::host::host() else { return };
        const LISTS: usize = 192;
        let lists: Vec<_> = (0..LISTS).filter_map(|_| host.new_list().ok()).collect();
        assert_eq!(lists.len(), LISTS);
        let mut addresses = Vec::new();
        let mut made_first = 0;
        for round in 0..2 {
            for list in &lists {
                for _ in 0..3 {
                    let (gpu, data) = list.scratch(256).unwrap();
                    // SAFETY: 256 bytes of the list's own.
                    unsafe { data.write_bytes(round as u8 + 1, 256) };
                    addresses.push(gpu);
                }
                let (_, at, data) = list.upload(host, 40 << 10).unwrap();
                assert!(at.is_multiple_of(512));
                // SAFETY: 40 KiB of the list's own.
                unsafe { data.write_bytes(0xcd, 40 << 10) };
            }
            let f = ring(Heap::Upload).figures(Now::read());
            let made = COUNTS[Heap::Upload as usize][MADE].load(Relaxed);
            let old = LISTS as u64 * ((256 << 10) + (64 << 10));
            println!(
                "round {round}: ring pages {} ({:.1} MB, {} leases out), pages made so far {made}; \
                 the old scheme: {:.1} MB in {} buffers",
                f[0],
                f[1] as f64 / 1048576.0,
                f[2],
                old as f64 / 1048576.0,
                LISTS * 2
            );
            assert!(f[1] < old, "{} against {old}", f[1]);
            for list in &lists {
                list.close();
                list.reset();
            }
            if round == 0 {
                made_first = made;
            } else {
                assert_eq!(made, made_first, "the second round makes no page");
            }
        }
        // No two scratch pieces of one round overlap.
        let first: std::collections::HashSet<u64> = addresses[..LISTS * 3].iter().copied().collect();
        assert_eq!(first.len(), LISTS * 3);
    }

    #[test]
    fn spare_pages_past_the_most_go_oldest_first() {
        let mut r = Ring::new();
        let pages: Vec<usize> = (0..3).map(|_| take_in(&mut r, PAGE, Now::at(0, 0), false).unwrap().0).collect();
        for (n, &i) in pages.iter().enumerate() {
            r.give(i, Tag::RAN, Now::at(n as u64 * 10, 0));
        }
        assert_eq!(r.trim(PAGE, Now::at(100, 0)), 2);
        assert!(r.pages[pages[2]].is_some(), "the newest is kept");
        assert_eq!(r.gone.len(), 2);
    }
}
