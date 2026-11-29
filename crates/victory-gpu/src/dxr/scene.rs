//! Piece 3: host acceleration structures for one of the title's top levels,
//! made again each frame.
//!
//! The title never says which structures it has; a top level's instances
//! name its bottom levels. So each frame, on the card:
//!
//! 1. the top level is walked ([`Flatten`], `top`) and its instances listed;
//! 2. one thread per instance ([`INSTANCES`]) reads it and its bottom
//!    level's header, looks the bottom level up in the table of host ones
//!    built so far (by base address and root, with the header's marks and
//!    size as they were when it was built), and writes a D3D12 instance:
//!    the matrix the title's trace programs apply, inverted (dwords 16-27:
//!    world to object), id and mask, contribution and flags as they are,
//!    and the host bottom level. One not in the table (or whose header
//!    changed) is written switched off (no structure) and reported;
//! 3. the host top level is built from those instances.
//!
//! The reports come back to the CPU once the card is done with the frame;
//! the bottom levels they name are built in a following frame: flattened
//! ([`Flatten`]) into a list of vertices, the slots past the last triangle
//! made inactive (NaN vertices), and built with
//! `BuildRaytracingAccelerationStructure` for as many triangles as the
//! title's header says it has elements. The static world's (instance
//! dword 14 bit 30) are built once and kept; the others are built again
//! every frame, as the title's builder rebuilds and refits them. A bottom
//! level whose flattening filled its room is built again with twice the
//! room.
//!
//! A host hit's primitive index is a place in its bottom level's list; the
//! title's node pointer for it is in the pointer pool ([`Scene::pointers`])
//! from the table entry's first slot on, and the instance index is a place
//! in the list of the top level's instances ([`Scene::listed`]).
//!
//! Geometry is built not opaque: the title's triangle nodes mark opacity a
//! triangle at a time, so a trace commits candidates itself (piece 4).

use super::flatten::{self, Flatten, RESULT_BYTES, STRUCTURE_BYTES, VERTICES_BYTES};
use super::{MEMORY, Memory, Pass};
use std::collections::{HashMap, VecDeque};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

/// Bytes of a table entry: base address (two dwords), root pointer,
/// header dwords 0 and 1, the host bottom level's address (two dwords),
/// the first pointer slot.
const TABLE_BYTES: u32 = 32;
/// Bytes of a reported bottom level: base (two dwords), root, header
/// dwords 0, 1 and 3, whether the instance is static, unused.
const WANTED_BYTES: u32 = 32;
/// Where the reports start in their buffer (dword 0 counts them).
const WANTED_AT: u32 = 16;
/// Bytes of a D3D12 instance.
const INSTANCE_BYTES: u32 = 64;
/// Triangles a host bottom level holds at most.
const MAX_TRIANGLES: u32 = 1 << 20;
/// Triangles of bottom levels built for the first time in a frame, at most
/// (the rest wait for the next frames).
const BUDGET: u32 = 1 << 20;
/// Nodes a walk reads at most.
const LIMIT: u32 = 1 << 20;
/// Builds of a bottom level that could not be read whole before it is
/// kept as it is.
const TRIES: u32 = 3;
const ALIGN: u64 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BYTE_ALIGNMENT as u64;

const INSTANCES: &str = r#"
#define RS "RootConstants(num32BitConstants=6, b0), UAV(u2), UAV(u3), SRV(t2), SRV(t3), UAV(u0), UAV(u1), " \
    "DescriptorTable(UAV(u0, space=1, numDescriptors=unbounded, flags=DESCRIPTORS_VOLATILE))"

cbuffer Args : register(b0) { uint capacity; uint pages; uint slots; uint room; uint top_lo; uint top_hi; };
RWByteAddressBuffer listed : register(u2);
RWByteAddressBuffer listed_result : register(u3);
ByteAddressBuffer table : register(t2);
ByteAddressBuffer directory : register(t3);
RWByteAddressBuffer descs : register(u0);
RWByteAddressBuffer wanted : register(u1);
RWByteAddressBuffer copies[] : register(u0, space1);

MEMORY

uint mix(uint lo, uint hi, uint root) {
    uint h = lo * 0x9e3779b1u ^ hi * 0x85ebca6bu ^ root * 0xc2b2ae35u;
    h ^= h >> 15;
    h *= 0x2c1b3c6du;
    h ^= h >> 12;
    return h;
}

// An instance switched off: no structure.
void none(uint at) {
    [unroll] for (uint q = 0; q < 4; q++) { descs.Store4(at + 16 * q, uint4(0, 0, 0, 0)); }
}

[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint n = id.x;
    if (n >= capacity) {
        return;
    }
    uint at = n * 64;
    if (n >= min(listed_result.Load(0), capacity)) {
        none(at);
        return;
    }
    uint p = listed.Load(n * 4);
    uint w[32];
    [unroll] for (uint z = 0; z < 32; z++) { w[z] = 0; }
    uint2 a = past(top_lo, top_hi, (p >> 3) << 6);
    uint2 b = past(a.x, a.y, 64);
    if (!load16(a.x, a.y, w, 0) || !load16(b.x, b.y, w, 16)) {
        none(at);
        return;
    }
    uint root = w[14] & 0x3fffffffu;
    if (root == 0x3fffffffu) {
        none(at);
        return;
    }
    uint base_lo = w[15] << 8, base_hi = w[15] >> 24;
    uint h[32];
    [unroll] for (uint y = 0; y < 32; y++) { h[y] = 0; }
    if (!load16(base_lo, base_hi, h, 0)) {
        none(at);
        return;
    }
    uint2 host = uint2(0, 0);
    bool found = false;
    uint slot = mix(base_lo, base_hi, root) & (slots - 1);
    for (uint k = 0; k < slots; k++) {
        uint4 e = table.Load4(slot * 32);
        if (e.z == 0xffffffffu) {
            break;
        }
        if (e.x == base_lo && e.y == base_hi && e.z == root) {
            uint4 f = table.Load4(slot * 32 + 16);
            if (e.w == h[0] && f.x == h[1]) {
                host = f.yz;
                found = true;
            }
            break;
        }
        slot = (slot + 1) & (slots - 1);
    }
    if (!found) {
        uint i;
        wanted.InterlockedAdd(0, 1, i);
        if (i < room) {
            uint r = WANTED_AT + i * 32;
            wanted.Store4(r, uint4(base_lo, base_hi, root, h[0]));
            wanted.Store4(r + 16, uint4(h[1], h[3], (w[14] >> 30) & 1, 0));
        }
        none(at);
        return;
    }
    // World to object as the trace programs apply it: the 3x3 matrix by
    // rows (dwords 19-27) onto the point, then the translation (16-18).
    float3 t = asfloat(uint3(w[16], w[17], w[18]));
    float3 m0 = asfloat(uint3(w[19], w[20], w[21]));
    float3 m1 = asfloat(uint3(w[22], w[23], w[24]));
    float3 m2 = asfloat(uint3(w[25], w[26], w[27]));
    float3 r0 = cross(m1, m2), r1 = cross(m2, m0), r2 = cross(m0, m1);
    float det = dot(m0, r0);
    if (!(abs(det) > 1e-30)) {
        none(at);
        return;
    }
    // The inverse's columns are r0, r1, r2 over the determinant.
    float3x3 inv = transpose(float3x3(r0, r1, r2)) / det;
    float3 u = -mul(inv, t);
    descs.Store4(at, asuint(float4(inv[0], u.x)));
    descs.Store4(at + 16, asuint(float4(inv[1], u.y)));
    descs.Store4(at + 32, asuint(float4(inv[2], u.z)));
    descs.Store4(at + 48, uint4(w[12], w[13], host.x, host.y));
}
"#;

const FILL: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), UAV(u0)"
cbuffer Args : register(b0) { uint count; uint value; };
RWByteAddressBuffer out_ : register(u0);

[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x < count) {
        out_.Store(id.x * 4, value);
    }
}
"#;

/// After a frame's passes, on one thread: whether the host top level
/// holds every triangle the title's walk could take in this frame (no
/// bottom level reported missing, and nothing left out by any flattening
/// of the frame), stored as `slot`, with `complete` when it does: the
/// slot dword of the top level's `victory_shader::emit::SLOT_SCENES`
/// entry.
const STATUS: &str = r#"
#define RS "RootConstants(num32BitConstants=3, b0), UAV(u0), UAV(u1), UAV(u2)"
cbuffer Args : register(b0) { uint entries; uint slot; uint complete; };
RWByteAddressBuffer results : register(u0);
RWByteAddressBuffer wanted : register(u1);
RWByteAddressBuffer status : register(u2);

[RootSignature(RS)]
[numthreads(1, 1, 1)]
void main() {
    bool whole = wanted.Load(0) == 0;
    for (uint n = 0; n < entries; n++) {
        // Left out: outside, other, unread, stopped.
        whole = whole && all(results.Load4(n * RESULT + 4) == 0);
    }
    status.Store(0, whole ? slot | complete : slot);
}
"#;

/// A bottom level by the title's base address and the root its instances
/// name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Key {
    pub base: u64,
    pub root: u32,
}

struct Bottom {
    /// Header dwords 0 (version and marks) and 1 (size in 64-byte nodes)
    /// when it was reported.
    head: [u32; 2],
    dynamic: bool,
    /// Triangles it has room for.
    capacity: u32,
    /// Its first slot in the pointer pool.
    pointers: u32,
    resource: Option<ID3D12Resource>,
    scratch: u64,
    /// A build of it is recorded.
    built: bool,
    tries: u32,
    /// A build of it came back with nothing left out (or it is rebuilt in
    /// every frame and checked there): the table may name it.
    verified: bool,
}

/// How big the scene's lists are.
#[derive(Clone, Copy)]
pub(crate) struct Sizes {
    /// Instances of the top level, at most.
    pub instances: u32,
    /// Slots of the pointer pool (one a triangle of every bottom level).
    pub pool: u32,
    /// Bottom levels reported a frame, at most.
    pub wanted: u32,
}

impl Default for Sizes {
    fn default() -> Self {
        Self {
            instances: 16 << 10,
            pool: 16 << 20,
            wanted: 1024,
        }
    }
}

/// One frame's part.
pub(crate) struct Frame {
    /// The title's top level (its header is read on the card).
    pub top: u64,
    /// The view heap slot of the host top level's view, for its status
    /// ([`Scene::status`]).
    pub slot: u32,
    pub memory: Memory,
    /// The fence value the card has finished.
    pub done: u64,
    /// The fence value the work recorded now signals when done.
    pub now: u64,
}

/// What the scene did, for tests and the log.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stats {
    /// Bottom levels known.
    pub bottoms: usize,
    /// Builds of bottom levels recorded in the last frame.
    pub built: usize,
    /// All builds of bottom levels so far.
    pub builds: u64,
    /// Reports that came back so far (one a frame for each instance whose
    /// bottom level had no host one).
    pub reports: u64,
    /// Bottom levels left out: no room in the pointer pool.
    pub full: u64,
}

/// A frame sent, whose results come back.
struct Sent {
    fence: u64,
    readback: ID3D12Resource,
    builds: Vec<Key>,
}

/// A buffer on the card that grows (the one it replaces is kept until the
/// card is done with it).
struct Grown {
    resource: Option<ID3D12Resource>,
    size: u64,
}

pub(crate) struct Scene {
    device: ID3D12Device5,
    flatten: Flatten,
    instances: Pass,
    fill: Pass,
    status_pass: Pass,
    /// The slot dword of the top level's `SLOT_SCENES` entry, written on
    /// the card each frame (see [`STATUS`]).
    status: ID3D12Resource,
    /// The last table named bottom levels built in its frame that were
    /// not verified yet: the next frame's table is made again.
    table_unverified: bool,
    sizes: Sizes,
    bottoms: HashMap<Key, Bottom>,
    /// Free ranges of the pointer pool.
    free: Vec<(u32, u32)>,
    pool: ID3D12Resource,
    listed: ID3D12Resource,
    descs: ID3D12Resource,
    wanted: ID3D12Resource,
    results: Grown,
    vertices: Grown,
    scratch: Grown,
    top: ID3D12Resource,
    top_scratch: ID3D12Resource,
    table: Option<ID3D12Resource>,
    slots: u32,
    table_dirty: bool,
    sent: VecDeque<Sent>,
    readbacks: Vec<ID3D12Resource>,
    /// Kept until the card is done with the frame of that fence value.
    retired: Vec<(u64, ID3D12Resource)>,
    retired_ranges: Vec<(u64, u32, u32)>,
    pub stats: Stats,
}

fn err(e: windows::core::Error) -> String {
    e.message().to_string()
}

pub(super) fn buffer(
    device: &ID3D12Device5,
    heap: D3D12_HEAP_TYPE,
    size: u64,
    uav: bool,
    state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource, String> {
    let mut r: Option<ID3D12Resource> = None;
    // SAFETY: a description that outlives the call; the out pointer ours.
    unsafe {
        device
            .CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES {
                    Type: heap,
                    ..Default::default()
                },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: size.max(256),
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: if uav {
                        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
                    } else {
                        D3D12_RESOURCE_FLAG_NONE
                    },
                    ..Default::default()
                },
                state,
                None,
                &mut r,
            )
            .map_err(err)?;
    }
    r.ok_or_else(|| "no resource".to_owned())
}

fn card(device: &ID3D12Device5, size: u64) -> Result<ID3D12Resource, String> {
    buffer(
        device,
        D3D12_HEAP_TYPE_DEFAULT,
        size,
        true,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    )
}

pub(super) fn transition(
    r: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer; the barrier never releases it.
                pResource: unsafe { std::mem::transmute_copy(r) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// Every unordered access before it done before any after it.
fn all_uav() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: std::mem::ManuallyDrop::new(None),
            }),
        },
    }
}

fn geometry(capacity: u32, vertices: u64) -> D3D12_RAYTRACING_GEOMETRY_DESC {
    D3D12_RAYTRACING_GEOMETRY_DESC {
        Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
        Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
        Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
            Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                Transform3x4: 0,
                IndexFormat: DXGI_FORMAT_UNKNOWN,
                VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                IndexCount: 0,
                VertexCount: capacity * 3,
                IndexBuffer: 0,
                VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                    StartAddress: vertices,
                    StrideInBytes: 12,
                },
            },
        },
    }
}

fn bottom_flags(dynamic: bool) -> D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS {
    if dynamic {
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD
    } else {
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE
    }
}

fn top_inputs(count: u32, descs: u64) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD,
        NumDescs: count,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
            InstanceDescs: descs,
        },
    }
}

fn align(n: u64) -> u64 {
    n.div_ceil(ALIGN) * ALIGN
}

/// A first-fit slot range of `n` from `free`.
fn take(free: &mut Vec<(u32, u32)>, n: u32) -> Option<u32> {
    let i = free.iter().position(|&(_, len)| len >= n)?;
    let (start, len) = free[i];
    if len == n {
        free.remove(i);
    } else {
        free[i] = (start + n, len - n);
    }
    Some(start)
}

/// Gives a range back, joining it to its neighbours.
fn give(free: &mut Vec<(u32, u32)>, start: u32, n: u32) {
    free.push((start, n));
    free.sort_unstable();
    let mut joined: Vec<(u32, u32)> = Vec::with_capacity(free.len());
    for &(s, l) in free.iter() {
        match joined.last_mut() {
            Some((ls, ll)) if *ls + *ll == s => *ll += l,
            _ => joined.push((s, l)),
        }
    }
    *free = joined;
}

impl Scene {
    pub(crate) fn new(device: &ID3D12Device, sizes: Sizes) -> Result<Self, String> {
        let device5: ID3D12Device5 = device.cast().map_err(err)?;
        let instances = format!(
            "#define WANTED_AT {WANTED_AT}\n{}",
            INSTANCES.replace("MEMORY", MEMORY)
        );
        let flatten = Flatten::new(device)?;
        let instances = Pass::new(device, &instances, "dxr_instances")?;
        let fill = Pass::new(device, FILL, "dxr_fill")?;
        let status_pass = Pass::new(
            device,
            &format!("#define RESULT {RESULT_BYTES}
{STATUS}"),
            "dxr_status",
        )?;
        let d = &device5;
        let descs = card(d, u64::from(sizes.instances * INSTANCE_BYTES))?;
        let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        // SAFETY: inputs that outlive the call.
        unsafe {
            d.GetRaytracingAccelerationStructurePrebuildInfo(
                &top_inputs(sizes.instances, 0),
                &mut info,
            );
        }
        let top = buffer(
            d,
            D3D12_HEAP_TYPE_DEFAULT,
            info.ResultDataMaxSizeInBytes,
            true,
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        )?;
        Ok(Self {
            flatten,
            instances,
            fill,
            status_pass,
            status: card(d, 16)?,
            table_unverified: false,
            pool: card(d, u64::from(sizes.pool) * 4)?,
            listed: card(d, u64::from(sizes.instances) * 4)?,
            descs,
            wanted: card(d, u64::from(WANTED_AT + sizes.wanted * WANTED_BYTES))?,
            results: Grown {
                resource: None,
                size: 0,
            },
            vertices: Grown {
                resource: None,
                size: 0,
            },
            scratch: Grown {
                resource: None,
                size: 0,
            },
            top_scratch: card(d, info.ScratchDataSizeInBytes)?,
            top,
            table: None,
            slots: 0,
            table_dirty: true,
            sent: VecDeque::new(),
            readbacks: Vec::new(),
            retired: Vec::new(),
            retired_ranges: Vec::new(),
            stats: Stats::default(),
            bottoms: HashMap::new(),
            free: vec![(0, sizes.pool)],
            sizes,
            device: device5,
        })
    }

    /// The host top level (valid once a frame has been recorded).
    pub(crate) fn top(&self) -> u64 {
        // SAFETY: a getter.
        unsafe { self.top.GetGPUVirtualAddress() }
    }

    /// The pointer pool: a dword a slot, the title's node pointer of a host
    /// triangle.
    pub(crate) fn pointers(&self) -> u64 {
        // SAFETY: a getter.
        unsafe { self.pool.GetGPUVirtualAddress() }
    }

    /// The title's node pointer of each host instance, by instance index.
    pub(crate) fn listed(&self) -> u64 {
        // SAFETY: a getter.
        unsafe { self.listed.GetGPUVirtualAddress() }
    }

    /// The slot dword of the top level's `SLOT_SCENES` entry for the last
    /// frame recorded (`Frame::slot`, with `SCENE_COMPLETE` when that
    /// frame's host top level is whole): a buffer of 16 bytes on the card,
    /// in unordered-access state between frames.
    pub(crate) fn status(&self) -> &ID3D12Resource {
        &self.status
    }

    /// Every bottom level known (title address and size in bytes), in no
    /// order: what a guided walk may take for one.
    pub(crate) fn ranges(&self) -> Vec<(u64, u64)> {
        self.bottoms
            .iter()
            .map(|(k, b)| (k.base, u64::from(b.head[1]) << 6))
            .filter(|r| r.1 > 0)
            .collect()
    }

    /// The first pointer slot of a bottom level, once it is built.
    pub(crate) fn first_pointer(&self, key: Key) -> Option<u32> {
        self.bottoms
            .get(&key)
            .filter(|b| b.built)
            .map(|b| b.pointers)
    }

    fn retire(&mut self, fence: u64, r: Option<ID3D12Resource>) {
        if let Some(r) = r {
            self.retired.push((fence, r));
        }
    }

    /// A card buffer of `size` bytes or more in `g` (unordered access).
    fn grown(
        &mut self,
        which: fn(&mut Self) -> &mut Grown,
        size: u64,
        now: u64,
    ) -> Result<u64, String> {
        let g = which(self);
        if g.resource.is_none() || g.size < size {
            let size = size.max(g.size * 2).max(256);
            let new = card(&self.device, size)?;
            let g = which(self);
            let old = g.resource.replace(new);
            g.size = size;
            self.retire(now, old);
        }
        // SAFETY: a getter.
        Ok(unsafe {
            which(self)
                .resource
                .as_ref()
                .unwrap()
                .GetGPUVirtualAddress()
        })
    }

    fn upload(&mut self, words: &[u32], now: u64) -> Result<ID3D12Resource, String> {
        let b = buffer(
            &self.device,
            D3D12_HEAP_TYPE_UPLOAD,
            (words.len() * 4) as u64,
            false,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        // SAFETY: the mapping holds at least the words.
        unsafe {
            let mut p = std::ptr::null_mut();
            b.Map(0, None, Some(&mut p)).map_err(err)?;
            std::ptr::copy_nonoverlapping(words.as_ptr(), p.cast::<u32>(), words.len());
            b.Unmap(0, None);
        }
        self.retired.push((now, b.clone()));
        Ok(b)
    }

    /// What came back from frames the card has finished.
    fn take_back(&mut self, done: u64) {
        while self.sent.front().is_some_and(|s| s.fence <= done) {
            let s = self.sent.pop_front().unwrap();
            let words = {
                // SAFETY: a readback buffer the card is done with.
                unsafe {
                    let mut p = std::ptr::null_mut();
                    if s.readback.Map(0, None, Some(&mut p)).is_err() {
                        continue;
                    }
                    let n = s.readback.GetDesc().Width as usize / 4;
                    let v = std::slice::from_raw_parts(p.cast::<u32>(), n).to_vec();
                    s.readback.Unmap(0, None);
                    v
                }
            };
            self.readbacks.push(s.readback);
            let wanted_words = ((WANTED_AT + self.sizes.wanted * WANTED_BYTES) / 4) as usize;
            // The builds' results, after the top level's.
            for (n, key) in s.builds.iter().enumerate() {
                let at = wanted_words + (RESULT_BYTES / 4) as usize * (n + 1);
                let [made, outside, other, unread, stopped] =
                    std::array::from_fn::<u32, 5, _>(|k| words[at + k]);
                let Some(b) = self.bottoms.get_mut(key) else {
                    continue;
                };
                let clean = outside == 0 && other == 0 && unread == 0 && stopped == 0;
                if clean && !b.verified {
                    self.table_dirty = true;
                }
                b.verified = clean;
                if made == b.capacity && stopped > 0 && b.capacity < MAX_TRIANGLES {
                    // Its room was full: twice the room, built again.
                    let capacity = (b.capacity * 2).min(MAX_TRIANGLES);
                    let (old_first, old_capacity) = (b.pointers, b.capacity);
                    if let Some(first) = take(&mut self.free, capacity) {
                        let b = self.bottoms.get_mut(key).unwrap();
                        b.pointers = first;
                        b.capacity = capacity;
                        b.built = false;
                        let old = b.resource.take();
                        self.retired_ranges.push((s.fence, old_first, old_capacity));
                        self.retire(s.fence, old);
                        self.table_dirty = true;
                    }
                } else if unread > 0 && !b.dynamic && b.tries < TRIES {
                    b.tries += 1;
                    b.built = false;
                    self.table_dirty = true;
                }
            }
            let count = words[0].min(self.sizes.wanted) as usize;
            self.stats.reports += count as u64;
            for r in 0..count {
                let w = &words[(WANTED_AT / 4) as usize + r * (WANTED_BYTES / 4) as usize..];
                let key = Key {
                    base: u64::from(w[0]) | u64::from(w[1]) << 32,
                    root: w[2],
                };
                let head = [w[3], w[4]];
                let dynamic = w[6] == 0;
                let elements = w[5];
                if let Some(b) = self.bottoms.get_mut(&key) {
                    b.dynamic |= dynamic;
                    if b.head != head {
                        // Written over since: built again.
                        b.head = head;
                        b.built = false;
                        b.tries = 0;
                        self.table_dirty = true;
                    }
                    continue;
                }
                let capacity = elements.clamp(1, MAX_TRIANGLES);
                let Some(first) = take(&mut self.free, capacity) else {
                    self.stats.full += 1;
                    continue;
                };
                self.bottoms.insert(
                    key,
                    Bottom {
                        head,
                        dynamic,
                        capacity,
                        pointers: first,
                        resource: None,
                        scratch: 0,
                        built: false,
                        tries: 0,
                        verified: false,
                    },
                );
            }
        }
        let mut kept = Vec::new();
        for (fence, r) in self.retired.drain(..) {
            if fence > done {
                kept.push((fence, r));
            }
        }
        self.retired = kept;
        let ranges = std::mem::take(&mut self.retired_ranges);
        for (fence, start, n) in ranges {
            if fence > done {
                self.retired_ranges.push((fence, start, n));
            } else {
                give(&mut self.free, start, n);
            }
        }
        self.stats.bottoms = self.bottoms.len();
    }

    /// The table of built bottom levels, as the instance pass reads it:
    /// those whose build came back whole, and those built in this frame
    /// (`due`, checked by the status pass). One built in a frame whose
    /// results have not come back stays out until they have: the list that
    /// built it may run after the next one.
    fn table_words(&self, due: &[Key]) -> (Vec<u32>, u32) {
        let built: Vec<(&Key, &Bottom)> = self
            .bottoms
            .iter()
            .filter(|(k, b)| b.built && b.resource.is_some() && (b.verified || due.contains(k)))
            .collect();
        let slots = (built.len() as u32 * 2).next_power_of_two().max(1);
        let mut words = vec![0u32; (slots * TABLE_BYTES / 4) as usize];
        for s in 0..slots as usize {
            words[s * 8 + 2] = u32::MAX;
        }
        for (key, b) in built {
            let (lo, hi) = (key.base as u32, (key.base >> 32) as u32);
            let mut h = lo.wrapping_mul(0x9e37_79b1)
                ^ hi.wrapping_mul(0x85eb_ca6b)
                ^ key.root.wrapping_mul(0xc2b2_ae35);
            h ^= h >> 15;
            h = h.wrapping_mul(0x2c1b_3c6d);
            h ^= h >> 12;
            let mut slot = (h & (slots - 1)) as usize;
            while words[slot * 8 + 2] != u32::MAX {
                slot = (slot + 1) & (slots as usize - 1);
            }
            // SAFETY: a getter.
            let va = unsafe { b.resource.as_ref().unwrap().GetGPUVirtualAddress() };
            words[slot * 8..slot * 8 + 8].copy_from_slice(&[
                lo,
                hi,
                key.root,
                b.head[0],
                b.head[1],
                va as u32,
                (va >> 32) as u32,
                b.pointers,
            ]);
        }
        (words, slots)
    }

    /// Records a frame's part: what bottom levels are due built, the
    /// title's top level `frame.top` walked and its host top level built.
    /// The view heap holding `frame.memory.copies` must be set on `list`.
    ///
    /// # Safety
    /// The list is open, on the queue whose fence `frame.done` and
    /// `frame.now` are values of; `frame.now` grows from frame to frame.
    pub(crate) unsafe fn record(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        frame: &Frame,
    ) -> Result<(), String> {
        let list4: ID3D12GraphicsCommandList4 = list.cast().map_err(err)?;
        let now = frame.now;
        self.take_back(frame.done);

        // What is built this frame: bottom levels not built yet (as many as
        // the budget takes) and the ones that move.
        let mut due: Vec<Key> = self
            .bottoms
            .iter()
            .filter(|(_, b)| !b.built || b.dynamic)
            .map(|(k, _)| *k)
            .collect();
        due.sort_unstable();
        let mut budget = BUDGET;
        due.retain(|k| {
            let b = &self.bottoms[k];
            if b.built {
                return true;
            }
            if b.capacity > budget && budget < BUDGET {
                return false;
            }
            budget = budget.saturating_sub(b.capacity);
            true
        });
        // Their host structures, made the first time.
        let mut scratch_bytes = 0u64;
        let mut triangles = 0u64;
        for key in &due {
            let b = self.bottoms.get_mut(key).unwrap();
            if b.resource.is_none() {
                let g = geometry(b.capacity, 0);
                let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                    Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
                    Flags: bottom_flags(b.dynamic),
                    NumDescs: 1,
                    DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
                    Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                        pGeometryDescs: &g,
                    },
                };
                let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
                // SAFETY: inputs that outlive the call.
                unsafe {
                    self.device
                        .GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info);
                }
                let r = buffer(
                    &self.device,
                    D3D12_HEAP_TYPE_DEFAULT,
                    info.ResultDataMaxSizeInBytes,
                    true,
                    D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                )?;
                let b = self.bottoms.get_mut(key).unwrap();
                b.resource = Some(r);
                b.scratch = info.ScratchDataSizeInBytes;
            }
            let b = &self.bottoms[key];
            scratch_bytes += align(b.scratch);
            triangles += u64::from(b.capacity);
        }
        let results = self.grown(
            |s| &mut s.results,
            u64::from(RESULT_BYTES) * (due.len() as u64 + 1),
            now,
        )?;
        let wanted_bytes = u64::from(WANTED_AT + self.sizes.wanted * WANTED_BYTES);
        let readback_bytes = wanted_bytes + u64::from(RESULT_BYTES) * (due.len() as u64 + 1);

        // The list the flatten pass reads: the bottom levels due, then the
        // top level (its size and root from its header).
        let mut words = Vec::with_capacity((due.len() + 1) * 8);
        let mut first = 0u32;
        for key in &due {
            let b = &self.bottoms[key];
            words.extend([
                key.base as u32,
                (key.base >> 32) as u32,
                b.head[1] << 6,
                key.root,
                first,
                b.capacity,
                b.pointers,
                0,
            ]);
            first += b.capacity;
        }
        words.extend([
            frame.top as u32,
            (frame.top >> 32) as u32,
            0,
            0,
            0,
            self.sizes.instances,
            0,
            0,
        ]);
        let structures = self.upload(&words, now)?;
        // SAFETY: a getter.
        let structures = unsafe { structures.GetGPUVirtualAddress() };

        let ua = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let input = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        // SAFETY: the caller's list; every resource lives until the card is
        // done with the frame (kept in `retired` when replaced).
        unsafe {
            list.ResourceBarrier(&[all_uav()]);
            if !due.is_empty() {
                let vertices = self.grown(
                    |s| &mut s.vertices,
                    triangles * u64::from(VERTICES_BYTES),
                    now,
                )?;
                let scratch = self.grown(|s| &mut s.scratch, scratch_bytes, now)?;
                let vb = self.vertices.resource.clone().unwrap();
                // Slots past a structure's last triangle: NaN, inactive.
                self.fill.set(list);
                let dwords = (triangles * 9) as u32;
                list.SetComputeRoot32BitConstants(
                    0,
                    2,
                    [dwords, f32::NAN.to_bits()].as_ptr().cast(),
                    0,
                );
                list.SetComputeRootUnorderedAccessView(1, vertices);
                list.Dispatch(dwords.div_ceil(64), 1, 1);
                list.ResourceBarrier(&[all_uav()]);
                self.flatten.record(
                    list,
                    &flatten::Args {
                        count: due.len() as u32,
                        limit: LIMIT,
                        top: false,
                        structures,
                        vertices,
                        pointers: self.pointers(),
                        results: results + u64::from(RESULT_BYTES),
                        memory: frame.memory,
                    },
                );
                list.ResourceBarrier(&[all_uav(), transition(&vb, ua, input)]);
                let mut at_vertex = 0u64;
                let mut at_scratch = 0u64;
                for key in &due {
                    let b = self.bottoms.get_mut(key).unwrap();
                    let g = geometry(b.capacity, vertices + at_vertex * u64::from(VERTICES_BYTES));
                    list4.BuildRaytracingAccelerationStructure(
                        &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                            DestAccelerationStructureData: b
                                .resource
                                .as_ref()
                                .unwrap()
                                .GetGPUVirtualAddress(),
                            Inputs: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                                Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
                                Flags: bottom_flags(b.dynamic),
                                NumDescs: 1,
                                DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
                                Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                                    pGeometryDescs: &g,
                                },
                            },
                            SourceAccelerationStructureData: 0,
                            ScratchAccelerationStructureData: scratch + at_scratch,
                        },
                        None,
                    );
                    at_vertex += u64::from(b.capacity);
                    at_scratch += align(b.scratch);
                    if !b.built {
                        b.built = true;
                        self.table_dirty = true;
                    }
                }
                list.ResourceBarrier(&[all_uav(), transition(&vb, input, ua)]);
            }
            self.stats.built = due.len();
            self.stats.builds += due.len() as u64;

            let unverified = due.iter().any(|k| !self.bottoms[k].verified);
            if self.table_dirty || self.table.is_none() || unverified || self.table_unverified {
                let (words, slots) = self.table_words(&due);
                let t = self.upload(&words, now)?;
                self.table = Some(t);
                self.slots = slots;
                self.table_dirty = false;
                self.table_unverified = unverified;
            }
            let table = self.table.as_ref().unwrap().GetGPUVirtualAddress();

            // The reports' count, then the top level's instances.
            self.fill.set(list);
            list.SetComputeRoot32BitConstants(0, 2, [1u32, 0].as_ptr().cast(), 0);
            list.SetComputeRootUnorderedAccessView(1, self.wanted.GetGPUVirtualAddress());
            list.Dispatch(1, 1, 1);
            self.flatten.record(
                list,
                &flatten::Args {
                    count: 1,
                    limit: LIMIT,
                    top: true,
                    structures: structures + u64::from(STRUCTURE_BYTES) * due.len() as u64,
                    vertices: self.descs.GetGPUVirtualAddress(),
                    pointers: self.listed(),
                    results,
                    memory: frame.memory,
                },
            );
            list.ResourceBarrier(&[all_uav()]);
            self.instances.set(list);
            let constants = [
                self.sizes.instances,
                frame.memory.pages,
                self.slots,
                self.sizes.wanted,
                frame.top as u32,
                (frame.top >> 32) as u32,
            ];
            list.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
            list.SetComputeRootUnorderedAccessView(1, self.listed());
            list.SetComputeRootUnorderedAccessView(2, results);
            list.SetComputeRootShaderResourceView(3, table);
            list.SetComputeRootShaderResourceView(4, frame.memory.directory);
            list.SetComputeRootUnorderedAccessView(5, self.descs.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(6, self.wanted.GetGPUVirtualAddress());
            list.SetComputeRootDescriptorTable(7, frame.memory.copies);
            list.Dispatch(self.sizes.instances.div_ceil(64), 1, 1);
            // Whether this frame's host top level is whole.
            list.ResourceBarrier(&[all_uav()]);
            self.status_pass.set(list);
            let args = [due.len() as u32 + 1, frame.slot, victory_shader::emit::SCENE_COMPLETE];
            list.SetComputeRoot32BitConstants(0, 3, args.as_ptr().cast(), 0);
            list.SetComputeRootUnorderedAccessView(1, results);
            list.SetComputeRootUnorderedAccessView(2, self.wanted.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(3, self.status.GetGPUVirtualAddress());
            list.Dispatch(1, 1, 1);

            // What comes back: the reports and the walks' results.
            let readback = match self
                .readbacks
                .iter()
                .position(|r| r.GetDesc().Width >= readback_bytes)
            {
                Some(i) => self.readbacks.swap_remove(i),
                None => buffer(
                    &self.device,
                    D3D12_HEAP_TYPE_READBACK,
                    readback_bytes,
                    false,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )?,
            };
            let rs = self.results.resource.clone().unwrap();
            let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
            list.ResourceBarrier(&[
                all_uav(),
                transition(&self.descs, ua, input),
                transition(&self.wanted, ua, source),
                transition(&rs, ua, source),
            ]);
            list.CopyBufferRegion(&readback, 0, &self.wanted, 0, wanted_bytes);
            list.CopyBufferRegion(
                &readback,
                wanted_bytes,
                &rs,
                0,
                readback_bytes - wanted_bytes,
            );
            list4.BuildRaytracingAccelerationStructure(
                &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: self.top(),
                    Inputs: top_inputs(self.sizes.instances, self.descs.GetGPUVirtualAddress()),
                    SourceAccelerationStructureData: 0,
                    ScratchAccelerationStructureData: self.top_scratch.GetGPUVirtualAddress(),
                },
                None,
            );
            list.ResourceBarrier(&[
                all_uav(),
                transition(&self.descs, input, ua),
                transition(&self.wanted, source, ua),
                transition(&rs, source, ua),
            ]);
            self.sent.push_back(Sent {
                fence: now,
                readback,
                builds: due,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::flatten::tests::{OFF, WIDE, box32, placed, world};
    use super::super::tests::{BASE, Runner, Title, at, read, transition, upload};
    use super::*;
    use std::collections::HashMap;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Dxgi::*;

    /// A device with ray tracing tier 1.1: the first such card, else the
    /// software adapter (then one test at a time on it).
    fn device() -> Option<(ID3D12Device, Option<std::sync::MutexGuard<'static, ()>>)> {
        let tier = |d: &ID3D12Device| {
            let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
            // SAFETY: a feature structure of the requested type and size.
            unsafe {
                d.CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS5,
                    (&raw mut o).cast(),
                    size_of_val(&o) as u32,
                )
            }
            .is_ok()
                && o.RaytracingTier.0 >= D3D12_RAYTRACING_TIER_1_1.0
        };
        // SAFETY: plain DXGI and D3D12 creation with out pointers of ours.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
            let mut n = 0;
            while let Ok(adapter) = factory.EnumAdapters1(n) {
                n += 1;
                let desc = adapter.GetDesc1().ok()?;
                if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                    continue;
                }
                let mut device: Option<ID3D12Device> = None;
                if D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).is_ok()
                    && let Some(d) = device
                    && tier(&d)
                {
                    return Some((d, None));
                }
            }
            let (d, turn) = super::super::tests::warp()?;
            tier(&d).then_some((d, Some(turn)))
        }
    }

    /// The RayQuery program the test traces with, from the SDK's DXC (none:
    /// the test is skipped).
    fn trace_program() -> Option<Vec<u8>> {
        let kits = std::path::Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
        let mut found: Vec<_> = std::fs::read_dir(kits)
            .ok()?
            .flatten()
            .map(|e| e.path().join(r"x64\dxc.exe"))
            .filter(|p| p.exists())
            .collect();
        found.sort();
        let dxc = found.pop()?;
        let dir = std::env::temp_dir().join(format!("victory-dxr-scene-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok()?;
        let source = dir.join("trace.hlsl");
        let out = dir.join("trace.dxil");
        std::fs::write(
            &source,
            r#"
RaytracingAccelerationStructure scene : register(t0);
RWByteAddressBuffer data : register(u0);
[RootSignature("SRV(t0), UAV(u0)")]
[numthreads(1, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint at = id.x * 64;
    float4 a = asfloat(data.Load4(at));
    float4 b = asfloat(data.Load4(at + 16));
    RayDesc r;
    r.Origin = a.xyz; r.TMin = a.w; r.Direction = b.xyz; r.TMax = b.w;
    RayQuery<RAY_FLAG_NONE> q;
    q.TraceRayInline(scene, RAY_FLAG_NONE, 0xff, r);
    while (q.Proceed()) {
        if (q.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE) {
            q.CommitNonOpaqueTriangleHit();
        }
    }
    uint s = q.CommittedStatus();
    if (s == COMMITTED_TRIANGLE_HIT) {
        data.Store4(at + 32, uint4(s, asuint(q.CommittedRayT()), q.CommittedInstanceIndex(), q.CommittedInstanceID()));
        data.Store(at + 48, q.CommittedPrimitiveIndex());
    } else {
        data.Store4(at + 32, uint4(s, 0, 0, 0));
        data.Store(at + 48, 0);
    }
}
"#,
        )
        .ok()?;
        let ran = std::process::Command::new(&dxc)
            .args(["-nologo", "-T", "cs_6_5", "-E", "main", "-Fo"])
            .arg(&out)
            .arg(&source)
            .output()
            .ok()?;
        if !ran.status.success() {
            eprintln!("dxc: {}", String::from_utf8_lossy(&ran.stderr));
            return None;
        }
        let code = std::fs::read(&out).ok();
        let _ = std::fs::remove_dir_all(&dir);
        code
    }

    /// A hit: status, t, instance index, instance id, primitive index.
    type Hit = (u32, f32, u32, u32, u32);

    fn trace(runner: &mut Runner, code: &[u8], top: u64, rays: &[[f32; 8]]) -> Vec<Hit> {
        let device = &runner.device;
        // SAFETY: D3D12 calls on resources that live until the run is done.
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, code).unwrap();
            let pso: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
                .unwrap();
            let mut words = vec![0u32; rays.len() * 16];
            for (n, r) in rays.iter().enumerate() {
                for k in 0..8 {
                    words[n * 16 + k] = r[k].to_bits();
                }
            }
            let d5: ID3D12Device5 = device.cast().unwrap();
            let staged = upload(device, &words);
            let data = card(&d5, (words.len() * 4) as u64).unwrap();
            let back = buffer(
                &d5,
                D3D12_HEAP_TYPE_READBACK,
                (words.len() * 4) as u64,
                false,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )
            .unwrap();
            let ua = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
            let list = &runner.list;
            list.ResourceBarrier(&[transition(&data, ua, D3D12_RESOURCE_STATE_COPY_DEST)]);
            list.CopyBufferRegion(&data, 0, &staged, 0, (words.len() * 4) as u64);
            list.ResourceBarrier(&[transition(&data, D3D12_RESOURCE_STATE_COPY_DEST, ua)]);
            list.SetPipelineState(&pso);
            list.SetComputeRootSignature(&root);
            list.SetComputeRootShaderResourceView(0, top);
            list.SetComputeRootUnorderedAccessView(1, data.GetGPUVirtualAddress());
            list.Dispatch(rays.len() as u32, 1, 1);
            list.ResourceBarrier(&[transition(&data, ua, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyResource(&back, &data);
            runner.run();
            let got = read(&back);
            (0..rays.len())
                .map(|n| {
                    let w = &got[n * 16 + 8..n * 16 + 13];
                    (w[0], f32::from_bits(w[1]), w[2], w[3], w[4])
                })
                .collect()
        }
    }

    /// An instance node: world to object as the trace programs apply it
    /// (`scale` then `translation`), id, mask 0xff, its bottom level.
    fn instance(
        scale: f32,
        translation: [f32; 3],
        id: u32,
        base: u64,
        root: u32,
        fixed: bool,
    ) -> [[u32; 28]; 2] {
        let mut w = [0u32; 32];
        for r in 0..3 {
            w[16 + r] = translation[r].to_bits();
            w[19 + 4 * r] = scale.to_bits();
        }
        w[12] = id | 0xff << 24;
        w[14] = root | u32::from(fixed) << 30;
        w[15] = (base >> 8) as u32;
        let mut a = [0u32; 28];
        let mut b = [0u32; 28];
        a[..16].copy_from_slice(&w[..16]);
        b[..16].copy_from_slice(&w[16..]);
        [a, b]
    }

    #[test]
    fn the_host_structures_find_the_titles_triangles_through_its_instances() {
        let Some((device, _turn)) = device() else {
            eprintln!("no device with ray tracing tier 1.1: skipped");
            return;
        };
        let Some(code) = trace_program() else {
            eprintln!("no DXC in the Windows SDK: skipped");
            return;
        };
        // Title memory: a top level at BASE over three instances; a static
        // bottom level at +0x1000, a moving one at +0x2000, and one in a
        // page with no copy.
        let fixed = BASE + 0x1000;
        let moving = BASE + 0x2000;
        let away = BASE + 0x3_0000;
        let root = at(0x40, 5);
        let mut m: HashMap<u64, [u32; 28]> = HashMap::new();
        let mut header = [0u32; 28];
        header[1] = 0x280 / 64;
        header[12] = at(0x40, 5);
        m.insert(0, header);
        m.insert(
            0x40,
            box32(
                [
                    at(0x100, 6),
                    at(0x180, 6),
                    at(0x200, 6),
                    victory_shader::bvh::NONE,
                ],
                [WIDE, WIDE, WIDE, OFF],
            ),
        );
        // A: as it is. B: world to object halves and moves 50 back (so in
        // the world it is twice as big, 100 along x). C: nothing there.
        for (offset, [a, b]) in [
            (0x100, instance(1.0, [0.0; 3], 7, fixed, root, true)),
            (
                0x180,
                instance(0.5, [-50.0, 0.0, 0.0], 9, moving, root, false),
            ),
            (0x200, instance(1.0, [0.0; 3], 11, away, root, true)),
        ] {
            m.insert(offset, a);
            m.insert(offset + 64, b);
        }
        let mut nodes = placed(BASE, &m);
        nodes.extend(placed(fixed, &world()));
        nodes.extend(placed(moving, &world()));

        let mut runner = Runner::new(&device);
        let title = Title::new(&runner, &nodes);
        let mut scene = Scene::new(
            &device,
            Sizes {
                instances: 8,
                pool: 64,
                wanted: 16,
            },
        )
        .unwrap();
        let frame = |runner: &mut Runner, scene: &mut Scene| {
            let done = runner.value;
            // SAFETY: the runner's open list; its fence's values.
            unsafe {
                runner.list.SetDescriptorHeaps(&[Some(title.heap.clone())]);
                scene
                    .record(
                        &runner.list,
                        &Frame {
                            top: BASE,
                            slot: 7,
                            memory: title.memory(),
                            done,
                            now: done + 1,
                        },
                    )
                    .unwrap();
            }
            runner.run();
        };
        // The status dword the frame left: slot 7, whole or not.
        let d5: ID3D12Device5 = device.cast().unwrap();
        let status_back = buffer(&d5, D3D12_HEAP_TYPE_READBACK, 16, false, D3D12_RESOURCE_STATE_COPY_DEST).unwrap();
        let status = |runner: &mut Runner, scene: &Scene| {
            // SAFETY: resources that live until the run is done.
            unsafe {
                let ua = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
                let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
                runner.list.ResourceBarrier(&[transition(scene.status(), ua, source)]);
                runner.list.CopyResource(&status_back, scene.status());
                runner.list.ResourceBarrier(&[transition(scene.status(), source, ua)]);
            }
            runner.run();
            read(&status_back)[0]
        };
        let whole = 7 | victory_shader::emit::SCENE_COMPLETE;
        // Frame 1: nothing built yet; both bottom levels reported (A's and
        // B's), C's not (its header cannot be read).
        frame(&mut runner, &mut scene);
        assert_eq!(scene.stats.built, 0);
        // Two instances' bottom levels are missing from the host top level.
        assert_eq!(status(&mut runner, &scene), 7);
        // Frame 2: both built.
        frame(&mut runner, &mut scene);
        assert_eq!(scene.stats.reports, 2);
        assert_eq!((scene.stats.bottoms, scene.stats.built), (2, 2));
        // Built in this frame: whole (C's page has no copy, so the title's
        // walk finds nothing there either).
        assert_eq!(status(&mut runner, &scene), whole);

        let rays = [
            // A's near triangle at z 5.
            [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 100.0],
            // A's first of the pair, z 8.
            [4.5, 0.5, 0.0, 0.0, 0.0, 0.0, 1.0, 100.0],
            // B's near triangle: object z 5 is world z 10.
            [100.0, 0.0, -1.0, 0.0, 0.0, 0.0, 1.0, 100.0],
            // Nothing.
            [50.0, 50.0, 0.0, 0.0, 0.0, 0.0, 1.0, 100.0],
        ];
        let check = |hits: &[Hit]| {
            // Status, instance index, id, primitive; then t.
            let want = [(1, 0, 7, 3, 5.0), (1, 0, 7, 0, 8.0), (1, 1, 9, 3, 11.0)];
            for (h, w) in hits.iter().zip(want) {
                assert_eq!((h.0, h.2, h.3, h.4), (w.0, w.1, w.2, w.3), "{hits:?}");
                assert!((h.1 - w.4).abs() < 1e-4, "{hits:?}");
            }
            assert_eq!(hits[3].0, 0, "{hits:?}");
        };
        check(&trace(&mut runner, &code, scene.top(), &rays));

        // Frame 3: only the moving one is built again; the rays find the
        // same.
        frame(&mut runner, &mut scene);
        assert_eq!(scene.stats.built, 1);
        // A not built again, but verified by frame 2's results.
        assert_eq!(status(&mut runner, &scene), whole);
        check(&trace(&mut runner, &code, scene.top(), &rays));

        // The pointer pool gives the title's node pointer of a host hit.
        let first = scene.first_pointer(Key { base: fixed, root }).unwrap();
        let back = buffer(
            &d5,
            D3D12_HEAP_TYPE_READBACK,
            64 * 4,
            false,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )
        .unwrap();
        // SAFETY: resources that live until the run is done.
        unsafe {
            let ua = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
            runner.list.ResourceBarrier(&[transition(
                &scene.pool,
                ua,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            runner.list.CopyResource(&back, &scene.pool);
            runner.list.ResourceBarrier(&[transition(
                &scene.pool,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                ua,
            )]);
        }
        runner.run();
        let pool = read(&back);
        assert_eq!(pool[first as usize + 3], at(0x100, 0));
        assert_eq!(pool[first as usize], at(0x140, 0));
    }

    #[test]
    fn pointer_ranges_are_taken_first_fit_and_joined_when_given_back() {
        let mut free = vec![(0, 100)];
        assert_eq!(take(&mut free, 30), Some(0));
        assert_eq!(take(&mut free, 30), Some(30));
        assert_eq!(take(&mut free, 50), None);
        give(&mut free, 0, 30);
        give(&mut free, 30, 30);
        assert_eq!(free, vec![(0, 100)]);
    }
}
