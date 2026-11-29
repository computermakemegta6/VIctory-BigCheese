//! The DXR 1.1 port (`docs/dxr11-port.md`): host acceleration structures
//! made from the title's own.
//!
//! - [`flatten`]: the triangles of the title's bottom levels, and the
//!   instances of its top levels, listed on the card (piece 2).
//! - [`scene`]: host bottom levels built from those triangles, and a host
//!   top level each frame from the title's instances (piece 3).
//!
//! Every pass reads title memory the way translated programs read it by
//! address: the directory of 64 KiB pages (`SLOT_MEMORY`) names the host
//! copy holding a page and where in it the page starts; the copies are raw
//! views in the view heap from the memory copies' base on ([`MEMORY`]).
//!
//! Not run in the game yet: the trace programs' walks (piece 4) are next.

#![cfg_attr(not(test), allow(dead_code))]

pub(crate) mod flatten;
pub(crate) mod live;
pub(crate) mod scene;

use windows::Win32::Graphics::Direct3D::Fxc::{
    D3DCOMPILE_ENABLE_UNBOUNDED_DESCRIPTOR_TABLES, D3DCompile,
};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;

/// HLSL that reads title memory by address. The pass declares
/// `ByteAddressBuffer directory`, `RWByteAddressBuffer copies[]` and a
/// `uint pages` (entries of the directory) before it.
pub(crate) const MEMORY: &str = r#"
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

// The address `bytes` past (lo, hi).
uint2 past(uint lo, uint hi, uint bytes) {
    uint next = lo + bytes;
    return uint2(next, hi + (next < lo ? 1 : 0));
}
"#;

/// A compute pass compiled from HLSL with its root signature in it
/// (`[RootSignature(RS)]`, entry `main`, `cs_5_1`).
pub(crate) struct Pass {
    pub root: ID3D12RootSignature,
    pub pso: ID3D12PipelineState,
}

impl Pass {
    pub(crate) fn new(device: &ID3D12Device, source: &str, name: &str) -> Result<Self, String> {
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        let name = std::ffi::CString::new(name).map_err(|e| e.to_string())?;
        // SAFETY: the source and names live through the call; out pointers ours.
        let compiled = unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                windows::core::PCSTR(name.as_ptr().cast()),
                None,
                None,
                windows::core::s!("main"),
                windows::core::s!("cs_5_1"),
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

    /// Sets the pass's pipeline and root signature on `list`.
    ///
    /// # Safety
    /// `list` is open; the heaps the pass's tables use are set on it.
    pub(crate) unsafe fn set(&self, list: &ID3D12GraphicsCommandList) {
        // SAFETY: the caller's.
        unsafe {
            list.SetPipelineState(&self.pso);
            list.SetComputeRootSignature(&self.root);
        }
    }
}

/// Where title memory by address is, for a pass that reads it.
#[derive(Clone, Copy)]
pub(crate) struct Memory {
    /// The directory of title memory by address.
    pub directory: u64,
    /// Entries of the directory (`MEMORY_PAGES` in the game).
    pub pages: u32,
    /// The view heap's handle of the memory copies' views (copy 0 there is
    /// never read). The heap must be set on the list before the passes.
    pub copies: D3D12_GPU_DESCRIPTOR_HANDLE,
}

#[cfg(test)]
pub(crate) mod tests {
    //! A device, buffers, and title memory to run the passes over.

    use super::Memory;
    use std::collections::HashMap;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::core::Interface;

    /// A title address below 128 GiB (the directory's reach), 64 KiB aligned.
    pub(crate) const BASE: u64 = 0x1_2340_0000;
    /// Where the copy of BASE's page starts in the copy buffer.
    pub(crate) const START: u32 = 0x100;

    pub(crate) fn at(offset: u64, kind: u32) -> u32 {
        (offset >> 6 << 3) as u32 | kind
    }

    /// The software adapter (one test at a time on it).
    pub(crate) fn warp() -> Option<(ID3D12Device, std::sync::MutexGuard<'static, ()>)> {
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

    pub(crate) fn buffer(
        device: &ID3D12Device,
        heap: D3D12_HEAP_TYPE,
        size: u64,
        flags: D3D12_RESOURCE_FLAGS,
        state: D3D12_RESOURCE_STATES,
    ) -> ID3D12Resource {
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
                        Flags: flags,
                        ..Default::default()
                    },
                    state,
                    None,
                    &mut r,
                )
                .unwrap();
        }
        r.unwrap()
    }

    pub(crate) fn upload(device: &ID3D12Device, words: &[u32]) -> ID3D12Resource {
        let b = buffer(
            device,
            D3D12_HEAP_TYPE_UPLOAD,
            (words.len() * 4) as u64,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        );
        // SAFETY: the mapping holds at least the words.
        unsafe {
            let mut p = std::ptr::null_mut();
            b.Map(0, None, Some(&mut p)).unwrap();
            std::ptr::copy_nonoverlapping(words.as_ptr(), p.cast::<u32>(), words.len());
            b.Unmap(0, None);
        }
        b
    }

    pub(crate) fn read(b: &ID3D12Resource) -> Vec<u32> {
        // SAFETY: a readback buffer the card is done with.
        unsafe {
            let mut p = std::ptr::null_mut();
            b.Map(0, None, Some(&mut p)).unwrap();
            let n = b.GetDesc().Width as usize / 4;
            let v = std::slice::from_raw_parts(p.cast::<u32>(), n).to_vec();
            b.Unmap(0, None);
            v
        }
    }

    pub(crate) fn transition(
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

    /// A queue, a list on it, and a way to run what was recorded.
    pub(crate) struct Runner {
        pub device: ID3D12Device,
        pub queue: ID3D12CommandQueue,
        pub alloc: ID3D12CommandAllocator,
        pub list: ID3D12GraphicsCommandList,
        pub fence: ID3D12Fence,
        pub value: u64,
    }

    impl Runner {
        pub(crate) fn new(device: &ID3D12Device) -> Self {
            // SAFETY: plain creation calls.
            unsafe {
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
                let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                Self {
                    device: device.clone(),
                    queue,
                    alloc,
                    list,
                    fence,
                    value: 0,
                }
            }
        }

        /// Runs what was recorded, waits for it, and opens the list again.
        pub(crate) fn run(&mut self) {
            // SAFETY: the list was recorded by the caller; the fence is ours.
            unsafe {
                self.list.Close().unwrap();
                self.queue
                    .ExecuteCommandLists(&[Some(self.list.cast().unwrap())]);
                self.value += 1;
                self.queue.Signal(&self.fence, self.value).unwrap();
                while self.fence.GetCompletedValue() < self.value {
                    assert!(
                        self.device.GetDeviceRemovedReason().is_ok(),
                        "device removed"
                    );
                    std::thread::yield_now();
                }
                self.alloc.Reset().unwrap();
                self.list.Reset(&self.alloc, None).unwrap();
            }
        }
    }

    /// Title memory: one 64 KiB page at [`BASE`] (`nodes`, by address, 28
    /// dwords each; a 64-byte node's dwords 16-27 are not written), as a
    /// copy, a directory and a view heap.
    pub(crate) struct Title {
        _copy: ID3D12Resource,
        pub directory: ID3D12Resource,
        pub heap: ID3D12DescriptorHeap,
        pub pages: u32,
        _staged: ID3D12Resource,
    }

    impl Title {
        /// Records the copy's upload on `list` (run it before the passes).
        pub(crate) fn new(runner: &Runner, nodes: &HashMap<u64, [u32; 28]>) -> Self {
            let device = &runner.device;
            let mut copy = vec![0u32; ((START + 0x1_0000) / 4) as usize];
            for (&address, w) in nodes {
                let at = (START as usize + (address - BASE) as usize) / 4;
                copy[at..at + 16].copy_from_slice(&w[..16]);
                // A 128-byte node's second half (a 64-byte node's dwords
                // 16-27 belong to the next node).
                if !nodes.contains_key(&(address + 64)) {
                    copy[at + 16..at + 28].copy_from_slice(&w[16..28]);
                }
            }
            let page = (BASE >> 16) as u32;
            let pages = page + 2;
            let mut directory = vec![0u32; (pages * 2) as usize];
            // Copy 1, marked read-only (the passes ignore the mark).
            directory[(page * 2) as usize] = 1 | 1 << 31;
            directory[(page * 2 + 1) as usize] = START;
            let staged = upload(device, &copy);
            let copy_buffer = buffer(
                device,
                D3D12_HEAP_TYPE_DEFAULT,
                (copy.len() * 4) as u64,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            // SAFETY: plain D3D12 calls on resources of ours.
            unsafe {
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
                runner
                    .list
                    .CopyBufferRegion(&copy_buffer, 0, &staged, 0, (copy.len() * 4) as u64);
                runner.list.ResourceBarrier(&[transition(
                    &copy_buffer,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
                Self {
                    _copy: copy_buffer,
                    directory: upload(device, &directory),
                    heap,
                    pages,
                    _staged: staged,
                }
            }
        }

        pub(crate) fn memory(&self) -> Memory {
            // SAFETY: plain getters.
            unsafe {
                Memory {
                    directory: self.directory.GetGPUVirtualAddress(),
                    pages: self.pages,
                    copies: self.heap.GetGPUDescriptorHandleForHeapStart(),
                }
            }
        }
    }
}
