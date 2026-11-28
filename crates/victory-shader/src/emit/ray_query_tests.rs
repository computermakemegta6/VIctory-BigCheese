//! DXR 1.1 on the card, end to end (`docs/dxr11-port.md`): one of the
//! title's structures (the console's node format, `dxr::tests::world`) is
//! flattened ([`crate::dxr::flatten`]), built into a host bottom level, put
//! under a top level through one of the title's instances
//! ([`crate::dxr::Instance`]), and traced with `RayQuery` by a program this
//! emitter writes. Every ray must find what the title's own walk with the
//! node test finds ([`crate::dxr::tests::walked`]): the same triangle, its
//! distance and barycentrics, and its facing.
//!
//! Skipped where the device has no ray tracing tier 1.1.

use super::bitcode::{Attr, Bin, Cast, Term, pred};
use super::host::Host;
use super::shader::{Shader, ray_query as rq};
use super::validator;
use crate::bvh::{self, Ray};
use crate::dxr::{self, Instance, tests as world};
use std::mem::ManuallyDrop;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

const THREADS: u32 = 32;
/// Bytes per ray: the ray (eight floats), then what the query left
/// (eight dwords).
const RECORD: u32 = 64;

/// The program: thread n reads ray n at `RECORD * n` of the raw buffer at
/// heap slot 0, traces it in the structure at slot 1 (every candidate
/// committed, so the nearest hit stays), and writes status, t,
/// barycentrics, primitive, geometry and instance index and facing after
/// it.
fn program() -> Vec<u8> {
    let mut s = Shader::new(false);
    s.threads = Some([THREADS, 1, 1]);
    let b = s.entry;
    let (i32t, f32t, i1t) = (s.t.i32, s.t.f32, s.t.i1);
    let zero = s.m.i32(0);
    let id = s.op(b, "threadId.i32", Attr::ReadNone, i32t, 93, &[zero]);
    let slot = s.m.i32(0);
    let buffer = s.heap_handle(b, slot, false, false, (11 | 0x1000, 0));
    let record = s.m.i32(RECORD);
    let at = s.m.bin(b, Bin::Mul, id, record);
    let undef = s.m.undef(i32t);
    let (mask4, align) = (s.m.i8(15), s.m.i32(4));
    let res_ret = s.t.res_ret;
    let mut ray = Vec::new();
    for half in 0..2u32 {
        let off = s.m.i32(16 * half);
        let byte = s.m.bin(b, Bin::Add, at, off);
        let got = s.op(
            b,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            res_ret,
            139,
            &[buffer, byte, undef, mask4, align],
        );
        for c in 0..4 {
            ray.push(s.m.extract(b, got, c));
        }
    }
    let query = s.ray_query(b, 0);
    let slot = s.m.i32(1);
    let structure = s.acceleration_structure(b, slot, false);
    let (flags, mask) = (s.m.i32(0), s.m.i32(0xff));
    s.ray_query_trace(b, query, structure, flags, mask, ray.try_into().unwrap());
    let (walk, look, commit, done) = (
        s.m.new_block(),
        s.m.new_block(),
        s.m.new_block(),
        s.m.new_block(),
    );
    s.m.terminate(b, Term::Br(walk));
    let more = s.ray_query_proceed(walk, query);
    s.m.terminate(walk, Term::CondBr(more, look, done));
    let kind = s.ray_query_state(look, query, rq::CANDIDATE_TYPE, i32t);
    let triangle = s.m.i32(rq::CANDIDATE_TRIANGLE);
    let is_triangle = s.m.cmp(look, pred::EQ, kind, triangle);
    s.m.terminate(look, Term::CondBr(is_triangle, commit, walk));
    s.ray_query_commit(commit, query, false);
    s.m.terminate(commit, Term::Br(walk));
    let d = done;
    let status = s.ray_query_state(d, query, rq::COMMITTED_STATUS, i32t);
    let t = s.ray_query_state(d, query, rq::COMMITTED_T, f32t);
    let t = s.m.cast(d, Cast::Bitcast, t, i32t);
    let bary: Vec<V> = (0..2)
        .map(|c| {
            let v = s.ray_query_vector(d, query, rq::COMMITTED_BARYCENTRICS, c);
            s.m.cast(d, Cast::Bitcast, v, i32t)
        })
        .collect();
    let primitive = s.ray_query_state(d, query, rq::COMMITTED_PRIMITIVE_INDEX, i32t);
    let geometry = s.ray_query_state(d, query, rq::COMMITTED_GEOMETRY_INDEX, i32t);
    let instance = s.ray_query_state(d, query, rq::COMMITTED_INSTANCE_INDEX, i32t);
    let front = s.ray_query_state(d, query, rq::COMMITTED_FRONT_FACE, i1t);
    let front = s.m.cast(d, Cast::ZExt, front, i32t);
    let void = s.t.void;
    for (half, values) in [
        [status, t, bary[0], bary[1]],
        [primitive, geometry, instance, front],
    ]
    .into_iter()
    .enumerate()
    {
        let off = s.m.i32(32 + 16 * half as u32);
        let byte = s.m.bin(d, Bin::Add, at, off);
        let mut args = vec![buffer, byte, undef];
        args.extend(values);
        args.extend([mask4, align]);
        s.op(d, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &args);
    }
    s.m.terminate(d, Term::Ret);
    s.finish()
}

use super::bitcode::V;

/// What the card gave for one ray.
#[derive(Debug, Clone, Copy)]
struct Found {
    status: u32,
    t: f32,
    bary: [f32; 2],
    primitive: u32,
    geometry: u32,
    instance: u32,
    front: bool,
}

fn err(e: windows::core::Error) -> String {
    e.message().to_string()
}

/// Builds the structures of `triangles` under `instance` and runs
/// [`program`] over `rays` (origin, t_min, direction, t_max).
fn trace(
    host: &Host,
    dxil: &[u8],
    triangles: &[dxr::Triangle],
    instance: &Instance,
    rays: &[[f32; 8]],
) -> Result<Vec<Found>, String> {
    let dev: ID3D12Device5 = host.device.cast().map_err(err)?;
    // SAFETY: D3D12 calls with descriptions that outlive them; every
    // resource lives until the fence says the card is done.
    unsafe {
        let buffer = |heap: D3D12_HEAP_TYPE,
                      size: u64,
                      flags: D3D12_RESOURCE_FLAGS,
                      state: D3D12_RESOURCE_STATES|
         -> Result<ID3D12Resource, String> {
            let mut r: Option<ID3D12Resource> = None;
            dev.CreateCommittedResource(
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
            .map_err(err)?;
            r.ok_or_else(|| "no resource".to_owned())
        };
        let upload = |bytes: &[u8]| -> Result<ID3D12Resource, String> {
            let b = buffer(
                D3D12_HEAP_TYPE_UPLOAD,
                bytes.len() as u64,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            )?;
            let mut p = std::ptr::null_mut();
            b.Map(0, None, Some(&mut p)).map_err(err)?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
            b.Unmap(0, None);
            Ok(b)
        };
        let bytes = |words: &[f32]| {
            words
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect::<Vec<u8>>()
        };
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let built = D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE;

        // The bottom level: the flattened triangles, three vertices each, as
        // one geometry that is not opaque (every hit is a candidate the
        // program commits).
        let vertices: Vec<f32> = triangles
            .iter()
            .flat_map(|t| t.vertices.iter().flatten().copied())
            .collect();
        let vb = upload(&bytes(&vertices))?;
        let geometry = D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    Transform3x4: 0,
                    IndexFormat: DXGI_FORMAT_UNKNOWN,
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    IndexCount: 0,
                    VertexCount: (triangles.len() * 3) as u32,
                    IndexBuffer: 0,
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: vb.GetGPUVirtualAddress(),
                        StrideInBytes: 12,
                    },
                },
            },
        };
        let bottom_inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
            NumDescs: 1,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                pGeometryDescs: &geometry,
            },
        };
        let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        dev.GetRaytracingAccelerationStructurePrebuildInfo(&bottom_inputs, &mut info);
        let bottom = buffer(
            D3D12_HEAP_TYPE_DEFAULT,
            info.ResultDataMaxSizeInBytes,
            uav,
            built,
        )?;
        let bottom_scratch = buffer(
            D3D12_HEAP_TYPE_DEFAULT,
            info.ScratchDataSizeInBytes,
            uav,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;

        // The top level: the title's instance, its object-to-world matrix,
        // id and mask, contribution and flags as they are.
        let desc = D3D12_RAYTRACING_INSTANCE_DESC {
            Transform: std::array::from_fn(|i| instance.object_to_world[i / 4][i % 4]),
            _bitfield1: instance.id_and_mask,
            _bitfield2: instance.contribution_and_flags,
            AccelerationStructure: bottom.GetGPUVirtualAddress(),
        };
        let desc_bytes =
            std::slice::from_raw_parts((&raw const desc).cast::<u8>(), size_of_val(&desc));
        let instances = upload(desc_bytes)?;
        let top_inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
            NumDescs: 1,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                InstanceDescs: instances.GetGPUVirtualAddress(),
            },
        };
        let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        dev.GetRaytracingAccelerationStructurePrebuildInfo(&top_inputs, &mut info);
        let top = buffer(
            D3D12_HEAP_TYPE_DEFAULT,
            info.ResultDataMaxSizeInBytes,
            uav,
            built,
        )?;
        let top_scratch = buffer(
            D3D12_HEAP_TYPE_DEFAULT,
            info.ScratchDataSizeInBytes,
            uav,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;

        // The rays, and room for what the program writes.
        let groups = (rays.len() as u32).div_ceil(THREADS);
        let size = u64::from(groups * THREADS * RECORD);
        // Threads past the last ray trace it again (a ray of no direction
        // is not one DXR defines).
        let mut records = vec![0f32; (size / 4) as usize];
        for n in 0..(groups * THREADS) as usize {
            records[n * 16..n * 16 + 8].copy_from_slice(&rays[n.min(rays.len() - 1)]);
        }
        let staged = upload(&bytes(&records))?;
        let data = buffer(
            D3D12_HEAP_TYPE_DEFAULT,
            size,
            uav,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;
        let readback = buffer(
            D3D12_HEAP_TYPE_READBACK,
            size,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;

        // Heap: slot 0 the records (raw), slot 1 the top level.
        let heap: ID3D12DescriptorHeap = dev
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 2,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            })
            .map_err(err)?;
        let step =
            dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let first = heap.GetCPUDescriptorHandleForHeapStart();
        dev.CreateUnorderedAccessView(
            &data,
            None,
            Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: (size / 4) as u32,
                        StructureByteStride: 0,
                        CounterOffsetInBytes: 0,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                    },
                },
            }),
            first,
        );
        dev.CreateShaderResourceView(
            None,
            Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_UNKNOWN,
                ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV {
                        Location: top.GetGPUVirtualAddress(),
                    },
                },
            }),
            D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: first.ptr + step,
            },
        );

        // A root signature with nothing in it but the heap, indexed directly.
        let root_desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
                    ..Default::default()
                },
            },
        };
        let mut blob = None;
        D3D12SerializeVersionedRootSignature(&root_desc, &mut blob, None).map_err(err)?;
        let blob = blob.ok_or("no root signature")?;
        let root: ID3D12RootSignature = dev
            .CreateRootSignature(
                0,
                std::slice::from_raw_parts(
                    blob.GetBufferPointer().cast::<u8>(),
                    blob.GetBufferSize(),
                ),
            )
            .map_err(err)?;
        let pso = host.compute_pipeline_with(&root, dxil)?;

        let queue: ID3D12CommandQueue = dev
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })
            .map_err(err)?;
        let alloc: ID3D12CommandAllocator = dev
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .map_err(err)?;
        let list: ID3D12GraphicsCommandList4 = dev
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &pso)
            .map_err(err)?;
        let uav_barrier = |r: &ID3D12Resource| D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                // SAFETY: a borrowed pointer; the barrier never releases it.
                UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: std::mem::transmute_copy(r),
                }),
            },
        };
        let transition = |r: &ID3D12Resource, before, after| D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: as above.
                    pResource: std::mem::transmute_copy(r),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        };
        list.BuildRaytracingAccelerationStructure(
            &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: bottom.GetGPUVirtualAddress(),
                Inputs: bottom_inputs,
                SourceAccelerationStructureData: 0,
                ScratchAccelerationStructureData: bottom_scratch.GetGPUVirtualAddress(),
            },
            None,
        );
        list.ResourceBarrier(&[uav_barrier(&bottom)]);
        list.BuildRaytracingAccelerationStructure(
            &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: top.GetGPUVirtualAddress(),
                Inputs: top_inputs,
                SourceAccelerationStructureData: 0,
                ScratchAccelerationStructureData: top_scratch.GetGPUVirtualAddress(),
            },
            None,
        );
        list.ResourceBarrier(&[uav_barrier(&top)]);
        list.CopyBufferRegion(&data, 0, &staged, 0, size);
        list.ResourceBarrier(&[transition(
            &data,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
        // The heaps first: a root signature that indexes them directly
        // takes the ones set when it is set.
        list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.SetComputeRootSignature(&root);
        list.Dispatch(groups, 1, 1);
        list.ResourceBarrier(&[transition(
            &data,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        list.CopyBufferRegion(&readback, 0, &data, 0, size);
        list.Close().map_err(err)?;
        queue.ExecuteCommandLists(&[Some(list.cast().map_err(err)?)]);
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err)?;
        queue.Signal(&fence, 1).map_err(err)?;
        while fence.GetCompletedValue() < 1 {
            if let Err(e) = dev.GetDeviceRemovedReason() {
                return Err(format!(
                    "device removed: {}{}",
                    err(e),
                    debug_messages(&dev)
                ));
            }
            std::thread::yield_now();
        }
        let mut p = std::ptr::null_mut();
        readback.Map(0, None, Some(&mut p)).map_err(err)?;
        let words = std::slice::from_raw_parts(p.cast::<u32>(), (size / 4) as usize);
        let found = (0..rays.len())
            .map(|n| {
                let w = &words[n * 16 + 8..n * 16 + 16];
                Found {
                    status: w[0],
                    t: f32::from_bits(w[1]),
                    bary: [f32::from_bits(w[2]), f32::from_bits(w[3])],
                    primitive: w[4],
                    geometry: w[5],
                    instance: w[6],
                    front: w[7] != 0,
                }
            })
            .collect();
        readback.Unmap(0, None);
        Ok(found)
    }
}

/// The debug layer's messages (`VICTORY_D3D12_DEBUG=1`), if it is on.
fn debug_messages(dev: &ID3D12Device5) -> String {
    let Ok(q) = dev.cast::<ID3D12InfoQueue>() else {
        return String::new();
    };
    let mut out = String::new();
    // SAFETY: each message is read into a buffer of the size the queue gives.
    unsafe {
        for i in 0..q.GetNumStoredMessages() {
            let mut len = 0usize;
            if q.GetMessage(i, None, &mut len).is_err() || len == 0 {
                continue;
            }
            let mut buf = vec![0u64; len.div_ceil(8)];
            let m = buf.as_mut_ptr().cast::<D3D12_MESSAGE>();
            if q.GetMessage(i, Some(m), &mut len).is_ok() {
                let text = std::ffi::CStr::from_ptr((*m).pDescription.cast());
                out.push_str("\n  ");
                out.push_str(&text.to_string_lossy());
            }
        }
    }
    out
}

/// Whether the device has ray tracing tier 1.1 (`RayQuery`).
fn tier_1_1(host: &Host) -> bool {
    let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    // SAFETY: a feature structure of the requested type and size.
    unsafe {
        host.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS5,
            (&raw mut o).cast(),
            size_of_val(&o) as u32,
        )
    }
    .is_ok()
        && o.RaytracingTier.0 >= D3D12_RAYTRACING_TIER_1_1.0
}

#[test]
fn the_program_with_ray_queries_validates() {
    let mut dxil = program();
    let c = crate::dxbc::Container::parse(&dxil).unwrap();
    let sfi0 = u64::from_le_bytes(
        c.part(crate::FourCC::SFI0)
            .unwrap()
            .data
            .try_into()
            .unwrap(),
    );
    assert_ne!(
        sfi0 & 0x10_0000,
        0,
        "SFI0 {sfi0:#x}: no ray tracing tier 1.1"
    );
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        v.validate(&mut dxil).expect("DXIL validation failed");
    }
}

#[test]
fn ray_queries_find_what_the_titles_walk_finds() {
    let Ok(host) = Host::new(false) else {
        eprintln!("no hardware device: skipped");
        return;
    };
    if !tier_1_1(&host) {
        eprintln!("no ray tracing tier 1.1: skipped");
        return;
    }
    let (memory, structure) = world::world();
    let flat = dxr::flatten(structure, &mut memory.reader(), 100);
    assert!(flat.left.none());
    let instance = Instance::read(&world::instance_words(world::at(0x40, 5)));
    // Rays made in the structure's own space, given to the card in the
    // world's: the instance's object-to-world matrix moves them.
    let to_world = |p: [f32; 3], w: f32| -> [f32; 3] {
        std::array::from_fn(|r| {
            let m = &instance.object_to_world[r];
            m[0] * p[0] + m[1] * p[1] + m[2] * p[2] + m[3] * w
        })
    };
    let mut rays = Vec::new();
    let mut local = Vec::new();
    for xi in -14..=14 {
        for yi in -6..=6 {
            for d in [[0.0, 0.0, 1.0], [0.05, -0.02, 1.0], [-0.1, 0.07, 1.0]] {
                // Off the grid of the triangles' edges and corners.
                let o = [xi as f32 * 0.5 + 0.1234, yi as f32 * 0.5 + 0.0567, 0.0];
                let (wo, wd) = (to_world(o, 1.0), to_world(d, 0.0));
                rays.push([wo[0], wo[1], wo[2], 0.0, wd[0], wd[1], wd[2], 1000.0]);
                local.push(Ray::new(instance.to_object(wo), d, 1000.0));
            }
        }
    }
    let found =
        trace(&host, &program(), &flat.triangles, &instance, &rays).expect("the card traced");
    let mut hits = 0;
    for (n, (ray, got)) in local.iter().zip(&found).enumerate() {
        let want = world::walked(&memory, structure, ray);
        match want {
            None => assert_eq!(
                got.status,
                rq::COMMITTED_NOTHING,
                "ray {n} {ray:?}: the walk misses, the card {got:?}"
            ),
            Some((t, pointer)) => {
                hits += 1;
                assert_eq!(
                    got.status,
                    rq::COMMITTED_TRIANGLE,
                    "ray {n} {ray:?}: the walk hits {pointer:#x} at {t}, the card {got:?}"
                );
                let triangle = &flat.triangles[got.primitive as usize];
                assert_eq!(triangle.pointer, pointer, "ray {n}: another triangle");
                assert!(
                    (got.t - t).abs() <= 1e-4 * t.max(1.0),
                    "ray {n}: t {} against {t}",
                    got.t
                );
                let [_, det, i, j] = bvh::triangle(&triangle.vertices, ray);
                assert!(
                    (got.bary[0] - i / det).abs() < 1e-4 && (got.bary[1] - j / det).abs() < 1e-4,
                    "ray {n}: barycentrics {:?} against {} {}",
                    got.bary,
                    i / det,
                    j / det
                );
                assert_eq!(got.front, det > 0.0, "ray {n}: facing (denominator {det})");
                assert_eq!((got.geometry, got.instance), (0, 0));
            }
        }
    }
    assert!(hits > 40, "the rays should hit something: {hits}");
}
