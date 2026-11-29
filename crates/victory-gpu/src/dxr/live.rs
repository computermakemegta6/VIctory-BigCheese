//! The guided walks on the host (`docs/dxr11-port.md`, piece 4): at a
//! dispatch of a trace program translated with guided walks
//! (`victory_shader::emit::SLOT_SCENES` among its root views), the host top
//! levels of the title's top levels it walks, and their table.
//!
//! - **Which top levels**: the views whose title address the program asks
//!   for (`USER_VIEW_ADDRESS`) that are views of a ray-tracing structure;
//!   D3D12 names only top levels by views. Each has a [`Scene`].
//! - **When a scene is recorded**: at the first such dispatch of each list
//!   (once a list for each top level and view heap), on that list, before
//!   the dispatch: lists may be submitted in another order than they were
//!   recorded in, so every list that traces has its own host top level of
//!   what the title built before it.
//! - **The table** (root SRV): the top levels, their views' heap slots, the
//!   bottom levels of all of them (sorted, joined), and each top level's
//!   status dword copied on the card from its scene ([`Scene::status`]): a
//!   top level is guided only in a frame whose host top level is whole.
//! - **Fences**: a scene counts its frames by its own serial numbers; the
//!   fence value of each is taken when its list is submitted (a step the
//!   list runs then, [`HostList::defer_host`]), and a frame is done once
//!   it and every frame before it have finished on the card. Table buffers
//!   are used again once the fence their list signals has passed
//!   (`crate::fenced`).

use super::Memory;
use super::scene::{Frame, Scene, Sizes};
use crate::fenced::{Now, Tag};
use crate::host::HostList;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use victory_shader::emit::{MEMORY_PAGES, SCENE_BOTTOMS, SCENES_MAX};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

/// Bottom levels one table lists at most; past them a node test starts its
/// walk over (unguided), which is safe.
const BOTTOMS_MAX: usize = 1 << 16;
/// Frames a top level is kept after the last dispatch that named it.
const KEEP_FRAMES: u64 = 600;
/// How long a scene frame's list may go unsubmitted before every scene is
/// made again (a list recorded and never submitted would hold its frames'
/// results forever).
const UNSENT_MS: u64 = 10_000;

/// The sizes of one top level's scene: fewer pointer slots than the
/// default (a quarter: 16 MB), as a frame names several top levels and
/// machines of 16 GB run short.
const SIZES: Sizes = Sizes {
    instances: 16 << 10,
    pool: 4 << 20,
    wanted: 1024,
};

static ON: AtomicBool = AtomicBool::new(false);

/// Whether walks are guided in this run: with the title's structure builder
/// (`VICTORY_BVH_BUILDER=1`, without which there is nothing to walk) on a
/// device with ray tracing tier 1.1. Sets the translator's switch (part of
/// the shader caches' key).
pub(crate) fn configure(device: &ID3D12Device) {
    let builder = std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1");
    let mut o5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    // SAFETY: a plain query into a struct of its size.
    let tier = unsafe {
        device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, (&raw mut o5).cast(), size_of_val(&o5) as u32)
            .is_ok()
    } && o5.RaytracingTier.0 >= D3D12_RAYTRACING_TIER_1_1.0;
    let on = builder && tier;
    BUILDER.store(builder, Relaxed);
    ON.store(on, Relaxed);
    victory_shader::emit::set_guided_walks(on);
    tracing::info!(on, builder, tier, "ray-tracing walks guided by host top levels (DXR 1.1 port)");
}

/// See [`configure`].
pub(crate) fn on() -> bool {
    ON.load(Relaxed)
}

static BUILDER: AtomicBool = AtomicBool::new(false);
/// When a dispatch last walked at least one guided top level
/// (`crate::host::now_ms`, 0 never).
static GUIDED_MS: AtomicU64 = AtomicU64::new(0);
/// How long after the last guided dispatch [`status`] still says guiding.
const GUIDING_MS: u64 = 2000;

/// Ray tracing in this run, as the window title and the F3 panel show it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Status {
    /// No structure builder: the title's ray tracing is off.
    RtOff,
    /// The builder is on, but the card has no ray tracing tier 1.1.
    NoDxr11,
    /// Guided walks are on; nothing traced in the last two seconds.
    Idle,
    /// A trace program was guided by a host top level in the last two seconds.
    Guiding,
}

impl Status {
    /// For the window title (after a ` | `).
    pub(crate) fn title(self) -> &'static str {
        match self {
            Status::RtOff => "RT off",
            Status::NoDxr11 => "RT on, DXR off (no DXR 1.1)",
            Status::Idle => "DXR on (nothing traced now)",
            Status::Guiding => "DXR on",
        }
    }

    /// For the F3 panel's header (capitals, short).
    pub(crate) fn panel(self) -> &'static str {
        match self {
            Status::RtOff => "RT OFF",
            Status::NoDxr11 => "DXR N/A",
            Status::Idle => "DXR IDLE",
            Status::Guiding => "DXR ON",
        }
    }
}

/// See [`Status`].
pub(crate) fn status() -> Status {
    status_at(BUILDER.load(Relaxed), on(), GUIDED_MS.load(Relaxed), crate::host::now_ms())
}

fn status_at(builder: bool, on: bool, guided_ms: u64, now_ms: u64) -> Status {
    match (builder, on) {
        (false, _) => Status::RtOff,
        (true, false) => Status::NoDxr11,
        _ if guided_ms != 0 && now_ms.saturating_sub(guided_ms) <= GUIDING_MS => Status::Guiding,
        _ => Status::Idle,
    }
}

struct Top {
    scene: Scene,
    /// The view heap slot of its host top level's view, by host heap.
    slots: HashMap<usize, u32>,
    /// The frame of the last dispatch that named it.
    seen: u64,
}

/// A table's buffer on the card, used again once `tag` has passed.
struct Table {
    buffer: ID3D12Resource,
    size: u64,
    /// Set when its list is submitted.
    tag: Arc<Mutex<Option<Tag>>>,
    /// In `NON_PIXEL_SHADER_RESOURCE` (else `COPY_DEST`, as made).
    read: bool,
}

struct Live {
    tops: HashMap<u64, Top>,
    /// Top levels whose scene could not be made.
    broken: HashSet<u64>,
    /// The last scene frame recorded.
    serial: u64,
    /// Each scene frame not known done: its fence once its list is
    /// submitted (0 before), and when it was recorded.
    fences: Arc<Mutex<BTreeMap<u64, (u64, u64)>>>,
    /// Every scene frame up to this one has finished on the card.
    done: u64,
    tables: Vec<Table>,
    /// The table of each list and set of top levels, made at the list's
    /// first dispatch of them (`HostList::first_use`).
    by_list: HashMap<(usize, usize), u64>,
    /// Scenes let go, until the card is done with them.
    retired: Vec<(Tag, Scene)>,
    /// A table of nothing (every walk unguided).
    empty: Option<ID3D12Resource>,
}

// SAFETY: D3D12 objects are free-threaded; the state is behind `LIVE`.
unsafe impl Send for Live {}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);

/// The key a list asks [`HostList::first_use`] about for a top level and
/// heap, or a table.
fn key(a: u64, b: usize, what: u64) -> usize {
    let mut h = a ^ (b as u64).rotate_left(29) ^ what.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    h ^= h >> 31;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    (h ^ h >> 29) as usize | 1 << 63
}

impl Live {
    fn new() -> Live {
        Live {
            tops: HashMap::new(),
            broken: HashSet::new(),
            serial: 0,
            fences: Arc::new(Mutex::new(BTreeMap::new())),
            done: 0,
            tables: Vec::new(),
            by_list: HashMap::new(),
            retired: Vec::new(),
            empty: None,
        }
    }

    /// The last scene frame done with every one before it.
    fn done(&mut self) -> u64 {
        let (_, finished) = crate::host::submissions();
        let now = crate::host::now_ms();
        let mut fences = self.fences.lock().unwrap_or_else(|e| e.into_inner());
        while let Some((&serial, &(fence, at))) = fences.first_key_value() {
            if fence != 0 && fence <= finished {
                fences.remove(&serial);
                self.done = serial;
            } else if fence == 0 && now > at + UNSENT_MS {
                // A list that never went: start every scene again.
                drop(fences);
                tracing::warn!(serial, "a ray-tracing scene frame's list was never submitted: the host top levels are made again");
                let tag = Tag::mark();
                for (_, t) in self.tops.drain() {
                    self.retired.push((tag, t.scene));
                }
                let mut fences = self.fences.lock().unwrap_or_else(|e| e.into_inner());
                fences.clear();
                self.done = self.serial;
                return self.done;
            } else {
                break;
            }
        }
        self.done
    }

    fn sweep(&mut self, frame: u64) {
        let now = Now::read();
        self.retired.retain(|(tag, _)| !tag.passed(now));
        let old: Vec<u64> = self
            .tops
            .iter()
            .filter(|(_, t)| frame > t.seen + KEEP_FRAMES)
            .map(|(&a, _)| a)
            .collect();
        if !old.is_empty() {
            let tag = Tag::mark();
            for a in old {
                if let Some(t) = self.tops.remove(&a) {
                    self.retired.push((tag, t.scene));
                }
            }
        }
        if self.by_list.len() > 4096 {
            self.by_list.clear();
        }
    }

    /// A table buffer of at least `size` bytes, free on the card.
    fn table_buffer(&mut self, device: &ID3D12Device, size: u64) -> Option<usize> {
        let now = Now::read();
        let free = self.tables.iter().position(|t| {
            t.size >= size && t.tag.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|tag| tag.passed(now))
        });
        if let Some(i) = free {
            *self.tables[i].tag.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return Some(i);
        }
        let size = size.next_power_of_two().max(4096);
        let buffer = super::scene::buffer(&device.cast().ok()?, D3D12_HEAP_TYPE_DEFAULT, size, false, D3D12_RESOURCE_STATE_COPY_DEST).ok()?;
        crate::host::name(&buffer, || "guided walks: scenes table".into());
        self.tables.push(Table {
            buffer,
            size,
            tag: Arc::new(Mutex::new(None)),
            read: false,
        });
        Some(self.tables.len() - 1)
    }
}

/// What a dispatch's trace program binds at `SLOT_SCENES`.
pub(crate) struct Bound {
    /// The table's GPU address.
    pub(crate) table: u64,
    /// Scene passes were recorded on the list: its heaps, root signature
    /// and pipeline must be set again.
    pub(crate) recorded: bool,
}

/// Before a dispatch of a guided trace program on `list`: the host top
/// levels of `tops` (title addresses of top levels it walks) recorded on
/// the list where this list has not yet, and their table. `memory` is the
/// program's title memory by address (`crate::memory::ready`) in `heap`,
/// the list's view heap.
pub(crate) fn before_trace(
    list: &HostList,
    heap: &crate::descriptor::host::HostHeap,
    memory: &crate::memory::Ready,
    tops: &[u64],
) -> Bound {
    let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let live = live.get_or_insert_with(Live::new);
    let Some(host) = crate::host::host() else {
        return Bound { table: 0, recorded: false };
    };
    let device = &host.device;
    let frame = crate::frame::current();
    live.sweep(frame);
    let heap_key = heap as *const _ as usize;
    let mut tops: Vec<u64> = tops.iter().copied().filter(|&a| a != 0 && !live.broken.contains(&a)).collect();
    tops.sort_unstable();
    tops.dedup();
    tops.truncate(SCENES_MAX as usize);

    // The scenes, recorded once a list.
    let l: &ID3D12GraphicsCommandList = &list.list;
    let mut recorded = false;
    for &top in &tops {
        let t = match live.tops.entry(top) {
            std::collections::hash_map::Entry::Occupied(t) => t.into_mut(),
            std::collections::hash_map::Entry::Vacant(v) => match Scene::new(device, SIZES) {
                Ok(scene) => v.insert(Top { scene, slots: HashMap::new(), seen: frame }),
                Err(e) => {
                    tracing::warn!(top = format_args!("{top:#x}"), error = %e, "no host top level for a title's: its walks stay unguided");
                    live.broken.insert(top);
                    continue;
                }
            },
        };
        t.seen = frame;
        let slot = match t.slots.get(&heap_key) {
            Some(&s) => s,
            None => {
                let Some(s) = heap.dynamic(1) else { continue };
                heap.structure_at(s, t.scene.top());
                t.slots.insert(heap_key, s);
                s
            }
        };
        if !list.first_use(key(top, heap_key, 1)) {
            continue;
        }
        let done = live.done();
        live.serial += 1;
        let serial = live.serial;
        live.fences
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(serial, (0, crate::host::now_ms()));
        let fences = live.fences.clone();
        list.defer_host(move || {
            let begun = crate::host::submissions().0;
            if let Some(f) = fences.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&serial) {
                f.0 = begun.max(1);
            }
        });
        let t = live.tops.get_mut(&top).unwrap();
        // SAFETY: an open list on the host queue; the view heap the copies'
        // views are in is set first; serial numbers grow.
        let made = unsafe {
            l.SetDescriptorHeaps(&[Some(heap.heap.clone())]);
            t.scene.record(
                l,
                &Frame {
                    top,
                    slot,
                    memory: Memory {
                        directory: memory.directory,
                        pages: MEMORY_PAGES,
                        copies: heap.gpu_handle(memory.base),
                    },
                    done,
                    now: serial,
                },
            )
        };
        recorded = true;
        if let Err(e) = made {
            tracing::warn!(top = format_args!("{top:#x}"), error = %e, "a host top level could not be recorded: its walks stay unguided");
            let tag = Tag::mark();
            if let Some(t) = live.tops.remove(&top) {
                live.retired.push((tag, t.scene));
            }
            live.broken.insert(top);
        }
    }
    tops.retain(|a| live.tops.get(a).is_some_and(|t| t.slots.contains_key(&heap_key)));
    if !tops.is_empty() {
        GUIDED_MS.store(crate::host::now_ms().max(1), Relaxed);
    }

    // The table, made once a list for this set of top levels.
    let set = tops.iter().fold(heap_key as u64, |h, &a| h.rotate_left(7) ^ a);
    let table_key = key(set, heap_key, 2);
    let list_key = std::ptr::from_ref(list) as usize;
    if !list.first_use(table_key)
        && let Some(&va) = live.by_list.get(&(list_key, table_key))
    {
        return Bound { table: va, recorded };
    }
    let mut entries = Vec::with_capacity(tops.len());
    for &top in &tops {
        // Its size from its header (dword 1, 64-byte nodes), as title memory
        // has it: a frame late at worst; nodes past it start their walks
        // over, which is safe.
        let mut head = [0u32; 2];
        crate::host::copy_mapped(head.as_mut_ptr().cast(), (top as usize) as *const u8, 8, false);
        let size = head[1].saturating_mul(64);
        entries.push((top, size, live.tops[&top].slots[&heap_key]));
    }
    let ranges: Vec<(u64, u64)> = tops.iter().flat_map(|a| live.tops[a].scene.ranges()).collect();
    let words = table_words(&entries, ranges);
    let bytes = words.len() as u64 * 4;
    let Some((scratch, gpu, data)) = list.scratch_held(bytes) else {
        return Bound { table: empty(live, device, list), recorded };
    };
    // SAFETY: a fresh piece of the list's scratch of `bytes` bytes.
    unsafe { std::ptr::copy_nonoverlapping(words.as_ptr().cast::<u8>(), data, bytes as usize) };
    let Some(i) = live.table_buffer(device, bytes) else {
        return Bound { table: empty(live, device, list), recorded };
    };
    let copy = D3D12_RESOURCE_STATE_COPY_DEST;
    let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    let ua = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
    let statuses: Vec<ID3D12Resource> = tops.iter().map(|a| live.tops[a].scene.status().clone()).collect();
    let t = &mut live.tables[i];
    // SAFETY: an open list; live resources (the table kept by the list, the
    // statuses by their scenes, which outlive the list's work: retired by
    // fence).
    unsafe {
        let mut before: Vec<D3D12_RESOURCE_BARRIER> =
            statuses.iter().map(|s| super::scene::transition(s, ua, source)).collect();
        if t.read {
            before.push(super::scene::transition(&t.buffer, read, copy));
        }
        l.ResourceBarrier(&before);
        let offset = gpu - scratch.GetGPUVirtualAddress();
        l.CopyBufferRegion(&t.buffer, 0, &scratch, offset, bytes);
        for (k, s) in statuses.iter().enumerate() {
            l.CopyBufferRegion(&t.buffer, 16 + 16 * k as u64 + 12, s, 0, 4);
        }
        let mut after: Vec<D3D12_RESOURCE_BARRIER> =
            statuses.iter().map(|s| super::scene::transition(s, source, ua)).collect();
        after.push(super::scene::transition(&t.buffer, copy, read));
        l.ResourceBarrier(&after);
    }
    t.read = true;
    list.keep(&t.buffer);
    let tag = t.tag.clone();
    list.defer_host(move || {
        *tag.lock().unwrap_or_else(|e| e.into_inner()) = Some(Tag::mark());
    });
    // SAFETY: a getter.
    let va = unsafe { t.buffer.GetGPUVirtualAddress() };
    live.by_list.insert((list_key, table_key), va);
    Bound { table: va, recorded }
}

/// The table of nothing: every node test starts its walk over.
fn empty(live: &mut Live, device: &ID3D12Device, list: &HostList) -> u64 {
    if live.empty.is_none() {
        // Made zeroed, and only read.
        live.empty = device.cast().ok().and_then(|d| super::scene::buffer(&d, D3D12_HEAP_TYPE_DEFAULT, 4096, false, D3D12_RESOURCE_STATE_COMMON).ok());
    }
    match &live.empty {
        Some(b) => {
            list.keep(b);
            // SAFETY: a getter.
            unsafe { b.GetGPUVirtualAddress() }
        }
        None => 0,
    }
}


/// A table of nothing for `list` (every walk unguided), for a dispatch that
/// cannot have its scenes (0 without a host).
pub(crate) fn empty_table(list: &HostList) -> u64 {
    let Some(host) = crate::host::host() else { return 0 };
    let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let live = live.get_or_insert_with(Live::new);
    empty(live, &host.device, list)
}

/// The `SLOT_SCENES` table: the top levels (address, size in bytes, view
/// slot; the status dwords are copied over the slots on the card), then the
/// bottom levels of `ranges` (address, size) sorted, joined where they
/// touch, at most [`BOTTOMS_MAX`].
fn table_words(tops: &[(u64, u32, u32)], mut ranges: Vec<(u64, u64)>) -> Vec<u32> {
    let mut words = vec![0u32; (SCENE_BOTTOMS / 4) as usize];
    words[0] = tops.len() as u32;
    for (k, &(top, size, slot)) in tops.iter().enumerate() {
        words[4 + 4 * k..8 + 4 * k].copy_from_slice(&[top as u32, (top >> 32) as u32, size, slot]);
    }
    ranges.sort_unstable();
    let mut joined: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
    for (base, size) in ranges {
        match joined.last_mut() {
            Some((b, s)) if base <= *b + *s => *s = (*s).max(base + size - *b),
            _ => joined.push((base, size)),
        }
    }
    joined.truncate(BOTTOMS_MAX);
    for &(base, size) in &joined {
        // (A size past 32 bits is cut: nodes past it start over, safely.)
        words.extend([base as u32, (base >> 32) as u32, size.min(u64::from(u32::MAX)) as u32, 0]);
    }
    words[1] = joined.len() as u32;
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_lists_top_levels_then_bottom_levels_sorted_and_joined() {
        let base = 0x12_0000_0000u64;
        let words = table_words(
            &[(base, 0x400, 9), (base + 0x10_0000, 0x200, 10)],
            vec![(base + 0x5000, 0x100), (base + 0x1000, 0x800), (base + 0x1400, 0x800), (base + 0x1c00, 0x40)],
        );
        assert_eq!(&words[..4], &[2, 2, 0, 0]);
        assert_eq!(&words[4..12], &[base as u32, 0x12, 0x400, 9, 0x10_0000, 0x12, 0x200, 10]);
        // Bottom levels from SCENE_BOTTOMS: two overlapping and one
        // touching joined into one, the other apart.
        let at = (SCENE_BOTTOMS / 4) as usize;
        assert_eq!(&words[at..at + 4], &[0x1000, 0x12, 0xc40, 0]);
        assert_eq!(&words[at + 4..at + 8], &[0x5000, 0x12, 0x100, 0]);
        assert_eq!(words.len(), at + 8);
    }

    #[test]
    fn the_status_says_guiding_only_for_two_seconds_after_a_guided_dispatch() {
        assert_eq!(status_at(false, false, 0, 10_000), Status::RtOff);
        assert_eq!(status_at(true, false, 0, 10_000), Status::NoDxr11);
        assert_eq!(status_at(true, true, 0, 10_000), Status::Idle);
        assert_eq!(status_at(true, true, 9_000, 10_000), Status::Guiding);
        assert_eq!(status_at(true, true, 8_000, 10_000), Status::Guiding);
        assert_eq!(status_at(true, true, 7_999, 10_000), Status::Idle);
    }
}
