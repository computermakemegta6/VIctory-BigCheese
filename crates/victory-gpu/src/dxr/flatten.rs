//! Piece 2: the triangles of the title's bottom levels, and the instances
//! of its top levels, listed on the card.
//!
//! One thread per structure walks it from its root as a ray could, the way
//! [`victory_shader::dxr::flatten`] and [`victory_shader::dxr::instances`]
//! do on the CPU (those are the reference, and the tests compare), and
//! writes each leaf it reaches: for a bottom level a triangle's three
//! vertices (the node test's order, so the host's barycentrics are the
//! title's I and J) and the title's node pointer for it; for a top level
//! (`top`) an instance's node pointer.
//!
//! What differs from the reference: a node met twice is walked again (there
//! is no set of nodes seen on the card), so a structure written over that
//! loops ends at the node budget (`stopped`) instead of being counted as
//! `again`; a leaf named by two boxes is listed twice; and the stack holds
//! [`STACK`] pointers (one past it counts as `stopped`). For a structure
//! the title's builder made whole the lists are the same.

use super::{MEMORY, Memory, Pass};
use windows::Win32::Graphics::Direct3D12::*;

/// Pointers the walk's stack holds.
pub(crate) const STACK: u32 = 64;
/// Bytes of a structure's entry in the list the pass reads: its base
/// address (two dwords), its size in bytes (0: read the structure's header
/// for it and the root), its root pointer, the first vertex slot it writes,
/// how many leaves it may write, and its first pointer slot.
pub(crate) const STRUCTURE_BYTES: u32 = 32;
/// Bytes of a structure's result: leaves written, then what was left out as
/// [`victory_shader::dxr::Left`] counts it (outside, other, unread,
/// stopped).
pub(crate) const RESULT_BYTES: u32 = 32;
/// Bytes of a triangle's vertices.
pub(crate) const VERTICES_BYTES: u32 = 36;

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1), UAV(u2), " \
    "DescriptorTable(UAV(u0, space=1, numDescriptors=unbounded, flags=DESCRIPTORS_VOLATILE))"
#define NONE 0xffffffffu

cbuffer Args : register(b0) { uint count; uint limit; uint pages; uint top; };
ByteAddressBuffer structures : register(t0);
ByteAddressBuffer directory : register(t1);
RWByteAddressBuffer vertices : register(u0);
RWByteAddressBuffer pointers : register(u1);
RWByteAddressBuffer results : register(u2);
RWByteAddressBuffer copies[] : register(u0, space1);

MEMORY

[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= count) {
        return;
    }
    uint4 s = structures.Load4(id.x * STRUCTURE);
    // First vertex slot, room, first pointer slot.
    uint3 out_at = structures.Load3(id.x * STRUCTURE + 16);
    uint made = 0, outside = 0, other = 0, unread = 0, stopped = 0, nodes = 0;
    uint w[32];
    [unroll] for (uint z = 0; z < 32; z++) { w[z] = 0; }
    if (s.z == 0) {
        // The header: dword 1 the size in 64-byte nodes, 12 the root.
        if (!load16(s.x, s.y, w, 0)) {
            results.Store4(id.x * RESULT, uint4(0, 0, 0, 1));
            results.Store(id.x * RESULT + 16, 0);
            return;
        }
        s.z = w[1] << 6;
        s.w = w[12];
    }
    uint stack[STACK];
    uint depth = 1;
    stack[0] = s.w;
    uint fitting = s.z >> 6;
    while (depth > 0) {
        depth--;
        uint p = stack[depth];
        uint kind = p & 7;
        uint index = p >> 3;
        bool leaf = top != 0 ? kind == 6 : kind < 4;
        if (index + ((kind == 5 || (top != 0 && kind == 6)) ? 2 : 1) > fitting) {
            outside++;
            continue;
        }
        if (!leaf && kind != 4 && kind != 5) {
            other++;
            continue;
        }
        if (leaf && top != 0) {
            // An instance is listed, not read.
            if (made == out_at.y) {
                stopped = depth + 1;
                break;
            }
            pointers.Store((out_at.z + made) * 4, p);
            made++;
            continue;
        }
        if (nodes == limit) {
            stopped = depth + 1;
            break;
        }
        nodes++;
        uint2 a = past(s.x, s.y, index << 6);
        bool there = load16(a.x, a.y, w, 0);
        if (there && kind == 5) {
            uint2 b = past(a.x, a.y, 64);
            there = load16(b.x, b.y, w, 16);
        }
        if (!there) {
            unread++;
            continue;
        }
        if (leaf) {
            if (made == out_at.y) {
                stopped = depth + 1;
                break;
            }
            uint tid = w[15] >> (8 * kind);
            uint i = tid & 3, j = (tid >> 2) & 3;
            uint first = (3 - i - j) & 3;
            uint map = kind == 0 ? 0x210u : kind == 1 ? 0x231u : kind == 2 ? 0x432u : 0x042u;
            uint at = (out_at.x + made) * 36;
            uint n3[3] = { first, i, j };
            [unroll] for (uint v = 0; v < 3; v++) {
                uint vertex = (map >> (4 * n3[v])) & 0xf;
                vertices.Store3(at + 12 * v, uint3(w[3 * vertex], w[3 * vertex + 1], w[3 * vertex + 2]));
            }
            pointers.Store((out_at.z + made) * 4, p);
            made++;
        } else {
            // Last child pushed first, so the list keeps child order. A
            // child that is not there, or whose box is switched off (its
            // minimum x NaN), is never returned by the node test.
            for (int c = 3; c >= 0; c--) {
                uint child = w[c];
                bool off = kind == 4 ? ((w[4 + 3 * c] & 0x7fffu) > 0x7c00u)
                                     : ((w[4 + 6 * c] & 0x7fffffffu) > 0x7f800000u);
                if (child != NONE && !off) {
                    if (depth < STACK) {
                        stack[depth] = child;
                        depth++;
                    } else {
                        stopped++;
                    }
                }
            }
        }
    }
    results.Store4(id.x * RESULT, uint4(made, outside, other, unread));
    results.Store(id.x * RESULT + 16, stopped);
}
"#;

/// The pass.
pub(crate) struct Flatten(Pass);

/// Where one run of the pass reads and writes.
pub(crate) struct Args {
    /// Structures in the list.
    pub count: u32,
    /// Nodes a structure's walk reads at most.
    pub limit: u32,
    /// The structures are top levels: list instances.
    pub top: bool,
    /// [`STRUCTURE_BYTES`] per structure.
    pub structures: u64,
    /// [`VERTICES_BYTES`] per triangle (not written for a top level).
    pub vertices: u64,
    /// A dword per leaf: the title's node pointer.
    pub pointers: u64,
    /// [`RESULT_BYTES`] per structure.
    pub results: u64,
    pub memory: Memory,
}

impl Flatten {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Self, String> {
        let source = format!(
            "#define STACK {STACK}\n#define STRUCTURE {STRUCTURE_BYTES}\n#define RESULT {RESULT_BYTES}\n{}",
            SOURCE.replace("MEMORY", MEMORY)
        );
        Pass::new(device, &source, "dxr_flatten").map(Self)
    }

    /// Records the pass. The view heap holding `args.memory.copies` must be
    /// set on `list` already (a root signature takes the heaps set before
    /// it).
    ///
    /// # Safety
    /// Every address in `args` is a live buffer in the state the pass needs
    /// (the list and directory readable, the outputs unordered access).
    pub(crate) unsafe fn record(&self, list: &ID3D12GraphicsCommandList, args: &Args) {
        // SAFETY: the caller's.
        unsafe {
            self.0.set(list);
            let constants = [
                args.count,
                args.limit,
                args.memory.pages,
                u32::from(args.top),
            ];
            list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
            list.SetComputeRootShaderResourceView(1, args.structures);
            list.SetComputeRootShaderResourceView(2, args.memory.directory);
            list.SetComputeRootUnorderedAccessView(3, args.vertices);
            list.SetComputeRootUnorderedAccessView(4, args.pointers);
            list.SetComputeRootUnorderedAccessView(5, args.results);
            list.SetComputeRootDescriptorTable(6, args.memory.copies);
            list.Dispatch(args.count.div_ceil(64), 1, 1);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::tests::{BASE, Runner, Title, at, buffer, read, transition, upload, warp};
    use super::*;
    use std::collections::HashMap;
    use victory_shader::dxr::{self, Left, Structure};

    pub(crate) fn half(x: f32) -> u32 {
        // Exact for the values used here: normal, 10 mantissa bits.
        if x.is_nan() {
            return 0x7e00;
        }
        let b = x.to_bits();
        let sign = b >> 31 << 15;
        if x == 0.0 {
            return sign;
        }
        let e = (b >> 23 & 0xff) - 112;
        sign | e << 10 | (b >> 13 & 0x3ff)
    }

    pub(crate) fn box32(children: [u32; 4], boxes: [[f32; 6]; 4]) -> [u32; 28] {
        let mut w = [0u32; 28];
        w[..4].copy_from_slice(&children);
        for (b, bx) in boxes.iter().enumerate() {
            for (k, x) in bx.iter().enumerate() {
                w[4 + 6 * b + k] = x.to_bits();
            }
        }
        w
    }

    pub(crate) fn box16(children: [u32; 4], boxes: [[f32; 6]; 4]) -> [u32; 28] {
        let mut w = [0u32; 28];
        w[..4].copy_from_slice(&children);
        for (b, bx) in boxes.iter().enumerate() {
            for (k, x) in bx.iter().enumerate() {
                let n = 6 * b + k;
                w[4 + n / 2] |= half(*x) << (16 * (n % 2));
            }
        }
        w
    }

    pub(crate) fn triangles(vertices: &[[f32; 3]], id: u32) -> [u32; 28] {
        let mut w = [0u32; 28];
        for (n, v) in vertices.iter().enumerate() {
            for (c, x) in v.iter().enumerate() {
                w[3 * n + c] = x.to_bits();
            }
        }
        w[15] = id;
        w
    }

    pub(crate) const OFF: [f32; 6] = [f32::NAN; 6];
    pub(crate) const WIDE: [f32; 6] = [-16.0, -16.0, -16.0, 16.0, 16.0, 16.0];

    /// A bottom level as the title's builder lays one out, by offset from
    /// its base: a header, a 32-bit root with a 16-bit box (one child
    /// switched off) and a triangle node under it, a pair of triangles in
    /// one node. Size 0x1c0.
    pub(crate) fn world() -> HashMap<u64, [u32; 28]> {
        let mut m = HashMap::new();
        let mut header = [0u32; 28];
        header[0] = 6 | 0x8000 << 16;
        header[1] = 0x1c0 / 64;
        header[3] = 4;
        header[12] = at(0x40, 5);
        m.insert(0, header);
        m.insert(
            0x100,
            triangles(
                &[[0.0, 2.0, 5.0], [2.0, -2.0, 5.0], [-2.0, -2.0, 5.0]],
                1 | 2 << 2,
            ),
        );
        let pair = [
            [4.0, 0.0, 8.0],
            [6.0, 0.0, 8.0],
            [4.0, 2.0, 8.0],
            [6.0, 2.0, 8.0],
        ];
        m.insert(0x140, triangles(&pair, (1 | 2 << 2) | (2 | 1 << 2) << 8));
        m.insert(
            0x180,
            triangles(
                &[[-6.0, 0.0, 12.0], [-4.0, 0.0, 12.0], [-5.0, 2.0, 12.0]],
                1 | 2 << 2,
            ),
        );
        m.insert(
            0xc0,
            box16(
                [at(0x140, 0), at(0x140, 1), at(0x180, 0), at(0x100, 0)],
                [WIDE, WIDE, WIDE, OFF],
            ),
        );
        m.insert(
            0x40,
            box32(
                [
                    at(0xc0, 4),
                    at(0x100, 0),
                    victory_shader::bvh::NONE,
                    victory_shader::bvh::NONE,
                ],
                [WIDE, WIDE, OFF, OFF],
            ),
        );
        m
    }

    pub(crate) fn structure(base: u64) -> Structure {
        Structure {
            base,
            size: 0x1c0,
            root: u64::from(at(0x40, 5)),
        }
    }

    /// `nodes` by offset from `base`, by address.
    pub(crate) fn placed(base: u64, nodes: &HashMap<u64, [u32; 28]>) -> HashMap<u64, [u32; 28]> {
        nodes.iter().map(|(o, w)| (base + o, *w)).collect()
    }

    type Listed = Vec<(Vec<(u32, [u32; 9])>, [u32; 5])>;

    /// What the pass gives for `structures` over title memory `nodes` (by
    /// address), with room for `capacity` leaves each.
    fn run(
        device: &ID3D12Device,
        nodes: &HashMap<u64, [u32; 28]>,
        structures: &[Structure],
        capacity: u32,
        limit: u32,
        top: bool,
    ) -> Listed {
        let pass = Flatten::new(device).expect("the pass compiles");
        let mut runner = Runner::new(device);
        let title = Title::new(&runner, nodes);
        let mut list_words = Vec::new();
        for (n, s) in structures.iter().enumerate() {
            let first = n as u32 * capacity;
            list_words.extend([
                s.base as u32,
                (s.base >> 32) as u32,
                s.size as u32,
                s.root as u32,
                first,
                capacity,
                first,
                0,
            ]);
        }
        let leaves = u64::from(capacity) * structures.len() as u64;
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let ua = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let list_buffer = upload(device, &list_words);
        let made = |size| buffer(device, D3D12_HEAP_TYPE_DEFAULT, size, uav, ua);
        let vertices = made(leaves * u64::from(VERTICES_BYTES));
        let pointers = made(leaves * 4);
        let results = made(structures.len() as u64 * u64::from(RESULT_BYTES));
        // SAFETY: D3D12 calls on resources that live until the run is done.
        unsafe {
            let back = |r: &ID3D12Resource| {
                buffer(
                    device,
                    D3D12_HEAP_TYPE_READBACK,
                    r.GetDesc().Width,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )
            };
            let backs = [back(&vertices), back(&pointers), back(&results)];
            let list = &runner.list;
            list.SetDescriptorHeaps(&[Some(title.heap.clone())]);
            pass.record(
                list,
                &Args {
                    count: structures.len() as u32,
                    limit,
                    top,
                    structures: list_buffer.GetGPUVirtualAddress(),
                    vertices: vertices.GetGPUVirtualAddress(),
                    pointers: pointers.GetGPUVirtualAddress(),
                    results: results.GetGPUVirtualAddress(),
                    memory: title.memory(),
                },
            );
            for (r, b) in [&vertices, &pointers, &results].into_iter().zip(&backs) {
                list.ResourceBarrier(&[transition(r, ua, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                list.CopyResource(b, r);
            }
            runner.run();
            let (v, p, r) = (read(&backs[0]), read(&backs[1]), read(&backs[2]));
            (0..structures.len())
                .map(|n| {
                    let res: [u32; 5] = std::array::from_fn(|k| r[n * 8 + k]);
                    let got = (0..res[0] as usize)
                        .map(|t| {
                            let at = n * capacity as usize + t;
                            let vertices = if top {
                                [0; 9]
                            } else {
                                std::array::from_fn(|k| v[at * 9 + k])
                            };
                            (p[at], vertices)
                        })
                        .collect();
                    (got, res)
                })
                .collect()
        }
    }

    fn as_words(t: &dxr::Triangle) -> (u32, [u32; 9]) {
        (
            t.pointer as u32,
            std::array::from_fn(|k| t.vertices[k / 3][k % 3].to_bits()),
        )
    }

    fn counts(made: usize, left: Left) -> [u32; 5] {
        [made, left.outside, left.other, left.unread, left.stopped].map(|n| n as u32)
    }

    #[test]
    fn warp_the_card_lists_what_the_reference_lists() {
        let Some((device, _turn)) = warp() else {
            eprintln!("no software adapter: skipped");
            return;
        };
        let nodes = placed(BASE, &world());
        let s = structure(BASE);
        let want = dxr::flatten(s, &mut |a| nodes.get(&a).copied(), 100);
        assert!(want.left.none() && want.triangles.len() == 4, "{want:?}");
        // The same structure again, once from its header, and one in a page
        // with no copy.
        let from_header = Structure {
            size: 0,
            root: 0,
            ..s
        };
        let away = Structure {
            base: BASE + 0x2_0000,
            ..s
        };
        let got = run(&device, &nodes, &[s, from_header, away], 16, 100, false);
        let listed: Vec<(u32, [u32; 9])> = want.triangles.iter().map(as_words).collect();
        for g in &got[..2] {
            assert_eq!(g.0, listed);
            assert_eq!(g.1, [4, 0, 0, 0, 0]);
        }
        assert_eq!(got[2].1, [0, 0, 0, 1, 0], "the root's page has no copy");
        let unread = dxr::flatten(away, &mut |a| nodes.get(&a).copied(), 100).left;
        assert_eq!(
            unread,
            Left {
                unread: 1,
                ..Left::default()
            }
        );
    }

    #[test]
    fn warp_a_short_budget_or_list_stops_the_walk_and_says_so() {
        let Some((device, _turn)) = warp() else {
            eprintln!("no software adapter: skipped");
            return;
        };
        let nodes = placed(BASE, &world());
        let s = structure(BASE);
        // Two nodes: the root and the 16-bit box, then the budget is gone.
        let got = run(&device, &nodes, &[s], 16, 2, false);
        let want = dxr::flatten(s, &mut |a| nodes.get(&a).copied(), 2);
        assert_eq!(
            got[0].0,
            want.triangles.iter().map(as_words).collect::<Vec<_>>()
        );
        assert_eq!(got[0].1[4] as usize, want.left.stopped);
        // Room for two triangles only.
        let got = run(&device, &nodes, &[s], 2, 100, false);
        assert_eq!(got[0].1[0], 2);
        assert!(got[0].1[4] > 0);
    }

    #[test]
    fn warp_pointers_outside_and_other_kinds_are_counted() {
        let Some((device, _turn)) = warp() else {
            eprintln!("no software adapter: skipped");
            return;
        };
        let mut local = world();
        // The 16-bit box's last child (off) is switched on, naming a node
        // past the end; the root's third child an instance.
        let b = local[&0xc0];
        local.insert(0xc0, box16([b[0], b[1], b[2], at(0x4000, 0)], [WIDE; 4]));
        let mut r = local[&0x40];
        r[2] = at(0x180, 6);
        for (k, x) in WIDE.iter().enumerate() {
            r[4 + 12 + k] = x.to_bits();
        }
        local.insert(0x40, r);
        let nodes = placed(BASE, &local);
        let s = structure(BASE);
        let got = run(&device, &nodes, &[s], 16, 100, false);
        let want = dxr::flatten(s, &mut |a| nodes.get(&a).copied(), 100);
        assert_eq!(
            got[0].0,
            want.triangles.iter().map(as_words).collect::<Vec<_>>()
        );
        assert_eq!(got[0].1, counts(want.triangles.len(), want.left));
        assert_eq!((want.left.outside, want.left.other), (1, 1));
    }

    #[test]
    fn warp_a_top_levels_instances_are_listed_as_the_reference_lists_them() {
        let Some((device, _turn)) = warp() else {
            eprintln!("no software adapter: skipped");
            return;
        };
        // Root (32-bit) over a 16-bit box and an instance; the 16-bit box
        // over two instances, a triangle, and an instance past the end.
        let mut m = HashMap::new();
        let mut header = [0u32; 28];
        header[1] = 0x380 / 64;
        header[12] = at(0x40, 5);
        m.insert(0, header);
        m.insert(
            0xc0,
            box16(
                [at(0x200, 6), at(0x280, 6), at(0x100, 0), at(0x380, 6)],
                [WIDE; 4],
            ),
        );
        m.insert(
            0x40,
            box32(
                [
                    at(0xc0, 4),
                    at(0x100, 6),
                    victory_shader::bvh::NONE,
                    at(0x300, 6),
                ],
                [WIDE, WIDE, OFF, OFF],
            ),
        );
        let nodes = placed(BASE, &m);
        let s = Structure {
            base: BASE,
            size: 0x380,
            root: u64::from(at(0x40, 5)),
        };
        let want = dxr::instances(s, &mut |a| nodes.get(&a).copied(), 100);
        assert_eq!(want.pointers.len(), 3);
        let got = run(
            &device,
            &nodes,
            &[s, Structure { size: 0, ..s }],
            8,
            100,
            true,
        );
        for g in &got {
            let pointers: Vec<u64> = g.0.iter().map(|(p, _)| u64::from(*p)).collect();
            assert_eq!(pointers, want.pointers);
            assert_eq!(g.1, counts(want.pointers.len(), want.left));
        }
        assert_eq!((want.left.outside, want.left.other), (1, 1));
    }
}
