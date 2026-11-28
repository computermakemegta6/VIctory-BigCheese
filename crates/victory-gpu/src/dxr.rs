//! The DXR 1.1 port, piece 2 (`docs/dxr11-port.md`): the triangles of the
//! title's bottom-level structures, listed on the card, ready for a host
//! acceleration structure's build.
//!
//! One thread per structure walks it from its root as a ray could, the way
//! [`victory_shader::dxr::flatten`] does on the CPU (that is the reference,
//! and the tests compare the two), and writes each triangle it reaches: its
//! three vertices (the node test's order, so the host's barycentrics are the
//! title's I and J) and the title's node pointer for it. Nodes are read the
//! way translated programs read title memory by address: the directory of
//! 64 KiB pages (`SLOT_MEMORY`) names the host copy holding a page and where
//! in it the page starts; the copies are raw views in the view heap from the
//! memory copies' base on.
//!
//! What differs from the reference: a node met twice is walked again (there
//! is no set of nodes seen on the card), so a structure written over that
//! loops ends at the node budget (`stopped`) instead of being counted as
//! `again`; a triangle named by two boxes is listed twice; and the stack
//! holds [`STACK`] pointers (one past it counts as `stopped`). For a
//! structure the title's builder made whole the lists are the same.
//!
//! Not run in the game yet: the host structures (piece 3) are next.

#![cfg_attr(not(test), allow(dead_code))]

use windows::Win32::Graphics::Direct3D::Fxc::{
    D3DCOMPILE_ENABLE_UNBOUNDED_DESCRIPTOR_TABLES, D3DCompile,
};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

/// Pointers the walk's stack holds.
pub(crate) const STACK: u32 = 64;
/// Bytes of a structure's entry in the list the pass reads: its base
/// address (two dwords), its size in bytes, its root pointer, the first
/// triangle it writes and how many it may write.
pub(crate) const STRUCTURE_BYTES: u32 = 32;
/// Bytes of a structure's result: triangles written, then what was left
/// out as [`victory_shader::dxr::Left`] counts it (outside, other, unread,
/// stopped).
pub(crate) const RESULT_BYTES: u32 = 32;
/// Bytes of a triangle's vertices.
pub(crate) const VERTICES_BYTES: u32 = 36;

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1), UAV(u2), " \
    "DescriptorTable(UAV(u0, space=1, numDescriptors=unbounded, flags=DESCRIPTORS_VOLATILE))"
#define NONE 0xffffffffu

cbuffer Args : register(b0) { uint count; uint limit; uint pages; uint unused; };
ByteAddressBuffer structures : register(t0);
ByteAddressBuffer directory : register(t1);
RWByteAddressBuffer vertices : register(u0);
RWByteAddressBuffer pointers : register(u1);
RWByteAddressBuffer results : register(u2);
RWByteAddressBuffer copies[] : register(u0, space1);

// 16 dwords at title address (lo, hi), 64-byte aligned (so inside one
// page), into w[at..at + 16]; false when the page has no copy.
bool load16(uint lo, uint hi, inout uint w[32], uint at) {
    uint page = min((lo >> 16) | ((hi & 0xffu) << 16), pages - 1);
    uint2 e = directory.Load2(page * 8);
    uint copy = e.x & 0x7fffffffu;
    if (copy == 0) {
        return false;
    }
    uint byte = e.y + (lo & 0xffffu);
    [unroll] for (uint q = 0; q < 4; q++) {
        uint4 v = copies[NonUniformResourceIndex(copy)].Load4(byte + 16 * q);
        w[at + 4 * q] = v.x;
        w[at + 4 * q + 1] = v.y;
        w[at + 4 * q + 2] = v.z;
        w[at + 4 * q + 3] = v.w;
    }
    return true;
}

[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= count) {
        return;
    }
    uint4 s = structures.Load4(id.x * STRUCTURE);
    uint2 out_at = structures.Load2(id.x * STRUCTURE + 16);
    uint stack[STACK];
    uint depth = 1;
    stack[0] = s.w;
    uint made = 0, outside = 0, other = 0, unread = 0, stopped = 0, nodes = 0;
    uint fitting = s.z >> 6;
    while (depth > 0) {
        depth--;
        uint p = stack[depth];
        uint kind = p & 7;
        uint index = p >> 3;
        if (kind > 5) {
            // Checked after the bounds on the CPU: the same counts for a
            // pointer inside, and an instance outside counts as outside there.
            if (index + 1 > fitting) { outside++; } else { other++; }
            continue;
        }
        if (index + (kind == 5 ? 2 : 1) > fitting) {
            outside++;
            continue;
        }
        if (nodes == limit) {
            stopped = depth + 1;
            break;
        }
        nodes++;
        uint offset = index << 6;
        uint lo = s.x + offset;
        uint hi = s.y + (lo < s.x ? 1 : 0);
        uint w[32];
        [unroll] for (uint z = 0; z < 32; z++) { w[z] = 0; }
        bool there = load16(lo, hi, w, 0);
        if (there && kind == 5) {
            uint lo2 = lo + 64;
            there = load16(lo2, hi + (lo2 < lo ? 1 : 0), w, 16);
        }
        if (!there) {
            unread++;
            continue;
        }
        if (kind < 4) {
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
            pointers.Store((out_at.x + made) * 4, p);
            made++;
        } else {
            // Last child pushed first, so the list keeps child order. A
            // child that is not there, or whose box is switched off (its
            // minimum x NaN), is never returned by the node test.
            for (int c = 3; c >= 0; c--) {
                uint child = w[c];
                bool off = kind == 4 ? (((w[4 + 3 * c] & 0xffffu) & 0x7fffu) > 0x7c00u)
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

/// The pass: its root signature (in the shader) and pipeline.
pub(crate) struct Flatten {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

/// Where one run of the pass reads and writes.
pub(crate) struct Args {
    /// Structures in the list.
    pub count: u32,
    /// Nodes a structure's walk reads at most.
    pub limit: u32,
    /// Entries of the directory (`MEMORY_PAGES` in the game).
    pub pages: u32,
    /// [`STRUCTURE_BYTES`] per structure.
    pub structures: u64,
    /// The directory of title memory by address.
    pub directory: u64,
    /// [`VERTICES_BYTES`] per triangle.
    pub vertices: u64,
    /// A dword per triangle: the title's node pointer.
    pub pointers: u64,
    /// [`RESULT_BYTES`] per structure.
    pub results: u64,
    /// The view heap's handle of the memory copies' views (copy 0 there is
    /// never read).
    pub copies: D3D12_GPU_DESCRIPTOR_HANDLE,
}

impl Flatten {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Self, String> {
        let source = format!(
            "#define STACK {STACK}\n#define STRUCTURE {STRUCTURE_BYTES}\n#define RESULT {RESULT_BYTES}\n{SOURCE}"
        );
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        // SAFETY: the source and names live through the call; out pointers ours.
        let compiled = unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                s!("dxr_flatten"),
                None,
                None,
                s!("main"),
                s!("cs_5_1"),
                D3DCOMPILE_ENABLE_UNBOUNDED_DESCRIPTOR_TABLES,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        if let Err(e) = compiled {
            let text = errors.map(|b| {
                // SAFETY: the blob's own bytes.
                let bytes = unsafe {
                    std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize())
                };
                String::from_utf8_lossy(bytes).into_owned()
            });
            return Err(format!("{e}: {}", text.unwrap_or_default()));
        }
        let code = code.ok_or("no code")?;
        // SAFETY: the blob's own bytes; the root signature is inside them.
        unsafe {
            let bytes = std::slice::from_raw_parts(
                code.GetBufferPointer().cast::<u8>(),
                code.GetBufferSize(),
            );
            let root: ID3D12RootSignature = device
                .CreateRootSignature(0, bytes)
                .map_err(|e| e.to_string())?;
            let pso = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: bytes.as_ptr().cast(),
                        BytecodeLength: bytes.len(),
                    },
                    ..Default::default()
                })
                .map_err(|e| e.to_string())?;
            Ok(Self { root, pso })
        }
    }

    /// Records the pass. The view heap holding `args.copies` must be set on
    /// `list` already (a root signature takes the heaps set before it).
    ///
    /// # Safety
    /// Every address in `args` is a live buffer in the state the pass needs
    /// (the list and directory readable, the outputs unordered access).
    pub(crate) unsafe fn record(&self, list: &ID3D12GraphicsCommandList, args: &Args) {
        // SAFETY: the caller's.
        unsafe {
            list.SetPipelineState(&self.pso);
            list.SetComputeRootSignature(&self.root);
            let constants = [args.count, args.limit, args.pages, 0];
            list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
            list.SetComputeRootShaderResourceView(1, args.structures);
            list.SetComputeRootShaderResourceView(2, args.directory);
            list.SetComputeRootUnorderedAccessView(3, args.vertices);
            list.SetComputeRootUnorderedAccessView(4, args.pointers);
            list.SetComputeRootUnorderedAccessView(5, args.results);
            list.SetComputeRootDescriptorTable(6, args.copies);
            list.Dispatch(args.count.div_ceil(64), 1, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use victory_shader::dxr::{self, Left, Structure};
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::core::Interface;

    /// A title address below 128 GiB (the directory's reach), 64 KiB aligned.
    const BASE: u64 = 0x1_2340_0000;
    /// Where the copy of BASE's page starts in the copy buffer.
    const START: u32 = 0x100;

    fn at(offset: u64, kind: u32) -> u32 {
        (offset >> 6 << 3) as u32 | kind
    }

    fn half(x: f32) -> u32 {
        // Exact for the values used here: normal, 10 mantissa bits.
        let b = x.to_bits();
        if x.is_nan() {
            return 0x7e00;
        }
        let sign = b >> 31 << 15;
        if x == 0.0 {
            return sign;
        }
        let e = (b >> 23 & 0xff) - 112;
        sign | e << 10 | (b >> 13 & 0x3ff)
    }

    fn box32(children: [u32; 4], boxes: [[f32; 6]; 4]) -> [u32; 28] {
        let mut w = [0u32; 28];
        w[..4].copy_from_slice(&children);
        for (b, bx) in boxes.iter().enumerate() {
            for (k, x) in bx.iter().enumerate() {
                w[4 + 6 * b + k] = x.to_bits();
            }
        }
        w
    }

    fn box16(children: [u32; 4], boxes: [[f32; 6]; 4]) -> [u32; 28] {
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

    fn triangles(vertices: &[[f32; 3]], id: u32) -> [u32; 28] {
        let mut w = [0u32; 28];
        for (n, v) in vertices.iter().enumerate() {
            for (c, x) in v.iter().enumerate() {
                w[3 * n + c] = x.to_bits();
            }
        }
        w[15] = id;
        w
    }

    const OFF: [f32; 6] = [f32::NAN; 6];
    const WIDE: [f32; 6] = [-16.0, -16.0, -16.0, 16.0, 16.0, 16.0];

    /// A structure as the title's builder lays one out: a 32-bit root with
    /// a 16-bit box (one child switched off) and a triangle node under it,
    /// a pair of triangles in one node.
    fn world() -> (HashMap<u64, [u32; 28]>, Structure) {
        let mut m = HashMap::new();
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
                [at(0xc0, 4), at(0x100, 0), bvh_none(), bvh_none()],
                [WIDE, WIDE, OFF, OFF],
            ),
        );
        (
            m,
            Structure {
                base: BASE,
                size: 0x1c0,
                root: u64::from(at(0x40, 5)),
            },
        )
    }

    fn bvh_none() -> u32 {
        victory_shader::bvh::NONE
    }

    /// The software adapter (one test at a time on it).
    fn device() -> Option<(ID3D12Device, std::sync::MutexGuard<'static, ()>)> {
        let turn = crate::indirect::tests::warp_turn();
        // SAFETY: plain DXGI and D3D12 creation with out pointers of ours.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
            let adapter: IDXGIAdapter = factory.EnumWarpAdapter().ok()?;
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).ok()?;
            Some((device?, turn))
        }
    }

    /// What the pass gives for `structures` over title memory `nodes` (by
    /// address), with `capacity` triangles for each.
    fn run(
        device: &ID3D12Device,
        nodes: &HashMap<u64, [u32; 28]>,
        structures: &[Structure],
        capacity: u32,
        limit: u32,
    ) -> Vec<(Vec<(u32, [u32; 9])>, [u32; 5])> {
        let pass = Flatten::new(device).expect("the pass compiles");
        // The copy of BASE's page: START bytes in, the page's 64 KiB.
        let mut copy = vec![0u32; ((START + 0x1_0000) / 4) as usize];
        for (&address, w) in nodes {
            let at = (START as usize + (address - BASE) as usize) / 4;
            copy[at..at + 16].copy_from_slice(&w[..16]);
            // A 32-bit box's second half (a 64-byte node's dwords 16-27
            // belong to the next node).
            if !nodes.contains_key(&(address + 64)) {
                copy[at + 16..at + 28].copy_from_slice(&w[16..28]);
            }
        }
        let page = (BASE >> 16) as u32;
        let pages = page + 2;
        let mut directory = vec![0u32; (pages * 2) as usize];
        // Copy 1, marked read-only (the pass ignores the mark).
        directory[(page * 2) as usize] = 1 | 1 << 31;
        directory[(page * 2 + 1) as usize] = START;
        let mut list_words = Vec::new();
        for (n, s) in structures.iter().enumerate() {
            list_words.extend([
                s.base as u32,
                (s.base >> 32) as u32,
                s.size as u32,
                s.root as u32,
                n as u32 * capacity,
                capacity,
                0,
                0,
            ]);
        }
        let triangles = capacity * structures.len() as u32;
        // SAFETY: D3D12 calls with descriptions that outlive them; every
        // resource lives until the fence says the card is done.
        unsafe {
            let buffer = |heap, size: usize, flags, state| -> ID3D12Resource {
                let mut r: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: heap,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                            Width: size.max(256) as u64,
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            SampleDesc: DXGI_SAMPLE_DESC {
                                Count: 1,
                                Quality: 0,
                            },
                            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                            Flags: flags,
                            ..Default::default()
                        },
                        state,
                        None,
                        &mut r,
                    )
                    .unwrap();
                r.unwrap()
            };
            let upload = |words: &[u32]| {
                let b = buffer(
                    D3D12_HEAP_TYPE_UPLOAD,
                    words.len() * 4,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                );
                let mut p = std::ptr::null_mut();
                b.Map(0, None, Some(&mut p)).unwrap();
                std::ptr::copy_nonoverlapping(words.as_ptr(), p.cast::<u32>(), words.len());
                b.Unmap(0, None);
                b
            };
            let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
            let ua = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
            let staged_copy = upload(&copy);
            let copy_buffer = buffer(
                D3D12_HEAP_TYPE_DEFAULT,
                copy.len() * 4,
                uav,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let dir = upload(&directory);
            let list_buffer = upload(&list_words);
            let out_size = |n: u32| n as usize;
            let vertices = buffer(
                D3D12_HEAP_TYPE_DEFAULT,
                out_size(triangles * VERTICES_BYTES),
                uav,
                ua,
            );
            let pointers = buffer(D3D12_HEAP_TYPE_DEFAULT, out_size(triangles * 4), uav, ua);
            let results = buffer(
                D3D12_HEAP_TYPE_DEFAULT,
                out_size(structures.len() as u32 * RESULT_BYTES),
                uav,
                ua,
            );
            let readback = |r: &ID3D12Resource| {
                buffer(
                    D3D12_HEAP_TYPE_READBACK,
                    r.GetDesc().Width as usize,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )
            };
            let backs = [readback(&vertices), readback(&pointers), readback(&results)];

            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    ..Default::default()
                })
                .unwrap();
            let step = device
                .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                as usize;
            let raw = |n: u32| D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: n,
                        StructureByteStride: 0,
                        CounterOffsetInBytes: 0,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                    },
                },
            };
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            device.CreateUnorderedAccessView(None, None, Some(&raw(1)), cpu);
            device.CreateUnorderedAccessView(
                &copy_buffer,
                None,
                Some(&raw(copy.len() as u32)),
                D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: cpu.ptr + step,
                },
            );

            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let alloc: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .unwrap();
            let transition = |r: &ID3D12Resource, before, after| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        // SAFETY: a borrowed pointer; the barrier never releases it.
                        pResource: std::mem::transmute_copy(r),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: before,
                        StateAfter: after,
                    }),
                },
            };
            list.CopyBufferRegion(&copy_buffer, 0, &staged_copy, 0, (copy.len() * 4) as u64);
            list.ResourceBarrier(&[transition(&copy_buffer, D3D12_RESOURCE_STATE_COPY_DEST, ua)]);
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            pass.record(
                &list,
                &Args {
                    count: structures.len() as u32,
                    limit,
                    pages,
                    structures: list_buffer.GetGPUVirtualAddress(),
                    directory: dir.GetGPUVirtualAddress(),
                    vertices: vertices.GetGPUVirtualAddress(),
                    pointers: pointers.GetGPUVirtualAddress(),
                    results: results.GetGPUVirtualAddress(),
                    copies: heap.GetGPUDescriptorHandleForHeapStart(),
                },
            );
            for (r, back) in [&vertices, &pointers, &results].into_iter().zip(&backs) {
                list.ResourceBarrier(&[transition(r, ua, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                list.CopyResource(back, r);
            }
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                assert!(device.GetDeviceRemovedReason().is_ok(), "device removed");
                std::thread::yield_now();
            }
            let read = |b: &ID3D12Resource| -> Vec<u32> {
                let mut p = std::ptr::null_mut();
                b.Map(0, None, Some(&mut p)).unwrap();
                let n = b.GetDesc().Width as usize / 4;
                let v = std::slice::from_raw_parts(p.cast::<u32>(), n).to_vec();
                b.Unmap(0, None);
                v
            };
            let (v, p, r) = (read(&backs[0]), read(&backs[1]), read(&backs[2]));
            (0..structures.len())
                .map(|n| {
                    let res: [u32; 5] = std::array::from_fn(|k| r[n * 8 + k]);
                    let tris = (0..res[0] as usize)
                        .map(|t| {
                            let at = n * capacity as usize + t;
                            (p[at], std::array::from_fn(|k| v[at * 9 + k]))
                        })
                        .collect();
                    (tris, res)
                })
                .collect()
        }
    }

    /// The reference's list for the same memory.
    fn reference(nodes: &HashMap<u64, [u32; 28]>, s: Structure, limit: usize) -> dxr::Flattened {
        let mut read = |a: u64| nodes.get(&a).copied();
        dxr::flatten(s, &mut read, limit)
    }

    fn as_words(t: &dxr::Triangle) -> (u32, [u32; 9]) {
        (
            t.pointer as u32,
            std::array::from_fn(|k| t.vertices[k / 3][k % 3].to_bits()),
        )
    }

    #[test]
    fn warp_the_card_lists_what_the_reference_lists() {
        let Some((device, _turn)) = device() else {
            eprintln!("no software adapter: skipped");
            return;
        };
        let (local, s) = world();
        let nodes: HashMap<u64, [u32; 28]> =
            local.into_iter().map(|(o, w)| (BASE + o, w)).collect();
        let want = reference(&nodes, s, 100);
        assert!(want.left.none() && want.triangles.len() == 4, "{want:?}");
        // The same structure again, and one in a page with no copy.
        let away = Structure {
            base: BASE + 0x2_0000,
            ..s
        };
        let got = run(&device, &nodes, &[s, s, away], 16, 100);
        let listed: Vec<(u32, [u32; 9])> = want.triangles.iter().map(as_words).collect();
        for g in &got[..2] {
            assert_eq!(g.0, listed);
            assert_eq!(g.1, [4, 0, 0, 0, 0]);
        }
        assert_eq!(got[2].1, [0, 0, 0, 1, 0], "the root's page has no copy");
        let unread = reference(&nodes, away, 100).left;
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
        let Some((device, _turn)) = device() else {
            eprintln!("no software adapter: skipped");
            return;
        };
        let (local, s) = world();
        let nodes: HashMap<u64, [u32; 28]> =
            local.into_iter().map(|(o, w)| (BASE + o, w)).collect();
        // Two nodes: the root and the 16-bit box, then the budget is gone.
        let got = run(&device, &nodes, &[s], 16, 2);
        let want = reference(&nodes, s, 2);
        assert_eq!(
            got[0].0,
            want.triangles.iter().map(as_words).collect::<Vec<_>>()
        );
        assert_eq!(got[0].1[4] as usize, want.left.stopped);
        // Room for two triangles only.
        let got = run(&device, &nodes, &[s], 2, 100);
        assert_eq!(got[0].1[0], 2);
        assert!(got[0].1[4] > 0);
    }

    #[test]
    fn warp_pointers_outside_and_other_kinds_are_counted() {
        let Some((device, _turn)) = device() else {
            eprintln!("no software adapter: skipped");
            return;
        };
        let (mut local, s) = world();
        // The 16-bit box's last child (off) is switched on, naming a node
        // past the end; the root's third child an instance.
        let mut b = local[&0xc0];
        b[3] = at(0x4000, 0);
        let b = box16([b[0], b[1], b[2], b[3]], [WIDE; 4]);
        local.insert(0xc0, b);
        let mut r = local[&0x40];
        r[2] = at(0x180, 6);
        for k in 0..6 {
            r[4 + 12 + k] = WIDE[k].to_bits();
        }
        local.insert(0x40, r);
        let nodes: HashMap<u64, [u32; 28]> =
            local.into_iter().map(|(o, w)| (BASE + o, w)).collect();
        let got = run(&device, &nodes, &[s], 16, 100);
        let want = reference(&nodes, s, 100);
        assert_eq!(
            got[0].0,
            want.triangles.iter().map(as_words).collect::<Vec<_>>()
        );
        assert_eq!(
            got[0].1,
            [
                want.triangles.len() as u32,
                want.left.outside as u32,
                want.left.other as u32,
                0,
                0
            ]
        );
        assert_eq!((want.left.outside, want.left.other), (1, 1));
    }
}
