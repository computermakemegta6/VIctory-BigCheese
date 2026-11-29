# Porting the title's ray tracing to DXR 1.1

Started 2026-11-29. Status: the triangles of a structure and the top
level's instances are read on the CPU, as a reference
(`crates/victory-shader/src/dxr.rs`), the same walks run as a compute
pass on the card (`crates/victory-gpu/src/dxr/flatten.rs`), host bottom
and top levels are made from them each frame
(`crates/victory-gpu/src/dxr/scene.rs`), and the emitter writes `RayQuery`
code that runs on the card and finds what the title's walk finds
(`emit/ray_query_tests.rs`, RX 9060 XT). Nothing runs in the game yet.

## Why

The title walks its own structures in 64 of its programs, one node test at
a time, and we emulate the node test in ordinary shader code
(`docs/fork-ray-tracing.md`). With the builder on, the traces took some 24
ms of the card's time a frame in the dorm (light-13: `RaytraceVBuffer` 7.9,
screen probes 6.4, irradiance cache 3.5, primary probes 2.3, shadows 1.6).
DXR 1.1's `RayQuery` hands the whole walk to the card's ray hardware and
the driver's own structures. DXR 1.1 rather than 1.0: the title's traces
are compute programs that walk inline, and `RayQuery` is inline too (no
shader tables, no separate hit shaders), the form that suits AMD's cards
best.

What it does not change: the title's builder still runs (the title reads
its results back), so `CopyForBVHUpdate` and the other builder stages keep
their cost. Ray tracing stays behind `VICTORY_BVH_BUILDER=1` until this is
done and measured.

## The pieces

1. **The triangles of a bottom level** (done, reference): `dxr::flatten`
   walks a structure as a ray could and lists each reachable triangle once,
   with the title's node pointer for it. Its vertices keep the node test's
   order, so the host's barycentrics are the title's I and J and the
   front faces agree (clockwise, as DXR's default).
   `dxr::instances` does the same for a top level's instances.
2. **The same walk on the card** (done, not hooked in): `victory-gpu`'s
   `dxr::flatten::Flatten`, one thread per structure (bottom levels, or a
   top level's instances with `top`), reads nodes the way
   translated programs read title memory by address (the page directory
   and the memory copies' raw views) and writes each structure's vertices
   (36 bytes a triangle, ready for a host build) and node pointers into
   the room it is given, with what it left out counted as `dxr::flatten`
   counts it. Its WARP tests compare it with `dxr::flatten` (same
   triangles in the same order, same counts, a page with no copy, a short
   node budget, a full list, pointers past the end, instance kinds). Where
   it differs: no set of nodes seen, so a looping structure ends at the
   node budget, and a triangle named by two boxes is listed twice; the
   stack holds 64 pointers. To run after the builder's stages and the
   static structures' unpacking in a frame.
3. **Host structures** (done, not hooked in): `dxr::scene::Scene`. The
   title never says which structures it has, so they are found through
   its top level, each frame on the card: the top level's instances are
   listed (piece 2, `top`); one thread per instance reads it and its
   bottom level's header, looks the bottom level up in a table of host
   ones (base, root, header marks and size) and writes a D3D12 instance;
   the host top level is built from them. A bottom level not in the table
   (or whose header changed: written over) gives an instance switched off
   and is reported; the CPU reads the reports once the card is done with
   the frame and builds those bottom levels in a following frame (NaN
   vertices in the slots past the last triangle, room for as many
   triangles as the header's element count, twice that if it filled).
   Static ones (instance dword 14 bit 30) are built once and kept; the
   others again every frame. The instance's matrix is the inverse of the
   one the trace programs apply (dwords 16-27, world to object), so it
   does not depend on what dwords 0-11 hold. For piece 4: a hit's
   primitive index leads to the title's node pointer through the pointer
   pool (`Scene::pointers`, from the table entry's first slot), its
   instance index to the title's instance (`Scene::listed`). Geometry is
   built not opaque (opacity is a triangle at a time in the title's
   nodes). The test (`the_host_structures_find_the_titles_triangles_
   through_its_instances`, RX 9060 XT; the trace program compiled with the
   SDK's DXC at test time) puts a top level over a static, a moving (scaled
   and moved) and an unreadable bottom level in title memory, runs three
   frames and traces rays through the host top level: hit distance,
   instance index and id, primitive index and the title's node pointer
   agree, the moving one alone is built again. Not yet: compaction of the
   static ones, refits instead of rebuilds, a cap on the memory they take.
4. **The traversal in the trace programs** (done, not yet run in the
   game; on with the structure builder): a *guided walk*. Replacing each
   program's loop would mean mapping what every loop leaves in its
   registers. Instead, the title's walk stays as it is, and one `RayQuery`
   tells it where it can stop. At the first node test of a ray in a host
   top level, the program traces the ray through that top level
   (`RAY_FLAG_FORCE_OPAQUE`, mask 0xff, t from 0 to the ray's extent). A
   hit at t gives a floor of t * 0.999; a miss gives +inf. From then on,
   every box test of that ray (top and bottom levels) enters a box at
   `max(enter, floor)` instead of `max(enter, 0)`, so boxes the ray leaves
   before the floor are not walked. The walk still finds and accepts its
   own triangles, with its own mask, culling and alpha, so what it leaves
   is what it would have left. This is safe because the host top level
   holds every triangle the walk could accept (no mask, no culling, every
   triangle opaque), so nothing the walk accepts lies before the host's
   nearest hit. A ray's t is the same in a bottom level's space (the
   instance's map is affine), so one floor serves the whole walk.
   - **The table** (`SLOT_SCENES`, a root SRV):
     - dword 0: the number of top levels (at most `SCENES_MAX`);
     - dword 1: the number of bottom levels;
     - from byte 16, a top-level entry of four dwords each: base (two
       dwords), size in bytes, and the heap slot of the host top level's
       view, with `SCENE_COMPLETE` set once every bottom level it reaches
       has a host structure;
     - from byte `SCENE_BOTTOMS` (272), the bottom levels of every listed
       top level, sorted by base, none over another: base (two dwords),
       size in bytes, one unused dword.

     How a node test is classed:
     - inside a top-level entry: a top-level test, as above;
     - inside a listed bottom level: a bottom-level test, which keeps the
       last floor;
     - in neither: the ray is in a top level the host has not listed, so
       the state starts over (floor 0, no entry), and the next test in a
       listed top level traces again.

     A bottom level is found by halving the sorted list. The last one
     found is kept in the state, so the rest of that bottom walk costs one
     compare.
   - **The per-thread state**: an internal global of twelve dwords. It
     holds the ray (origin, direction, extent), the entry, the floor and
     the last bottom level found (base and size). The state is new when
     the ray, the entry, or a longer extent tells a new ray. An incomplete
     entry gives floor 0, as an unguided walk.
   - **Tests**: `emit/intersect_tests.rs`, all on the RX 9060 XT and WARP.
     - The guided program validates with its table and tier 1.1.
     - With an empty table or an incomplete entry, every node test of the
       reference set gives what it gave.
     - With a host top level of one triangle in front of a box node of
       four boxes, it drops exactly the boxes before the hit, both ways
       along the ray. It drops all of them on a miss or a short extent
       (`a_guided_node_test_skips_the_boxes_before_the_hosts_nearest_
       hit_on_the_card`).
     - Two node tests a thread (`a_guided_walk_keeps_its_floor_in_a_
       listed_bottom_level_and_starts_over_in_an_unlisted_top_level`), in
       a listed top level, a listed bottom level between two decoys and
       an unlisted top level:
       - a bottom level after the top level keeps the floor;
       - an unlisted top level after the listed one starts over;
       - a bottom level before any trace keeps floor 0;
       - the same ray in the listed top level after an unlisted one traces
         again.

       With the start-over taken out, the second case fails.
   - **The host side** (done, not yet run in the game): `dxr::live`.
     - **When it is on**: only with the title's structure builder
       (`VICTORY_BVH_BUILDER=1`; without it there is nothing to walk) on a
       device with ray tracing tier 1.1 (`live::configure`, at device
       setup). The shader cache keeps the programs with node tests apart
       while it is on (`shader_cache::key`); the rest of the cache is
       shared.
     - **Which top levels**: at a dispatch of a guided program, the views
       whose title address the program asks for (`USER_VIEW_ADDRESS`)
       that are views of a ray-tracing structure (D3D12 names only top
       levels by views; `descriptor::host::structure_address`). All 14
       saved trace programs translate guided and ask for one to three
       such views (`examples/trace_programs.rs` prints them).
     - **When a scene is recorded**: at the first guided dispatch of each
       list, for each top level and view heap, on that list, before the
       dispatch binds anything (`State::scenes` in `draw.rs`; the list's
       heaps, root signature and pipeline are set again after it). Lists
       may be submitted in another order than they were recorded in, so
       each list that traces has a host top level of what was built before
       it. For the same reason a static bottom level is put in the table
       only once its build has come back clean (`verified`), or when it is
       built in that same list.
     - **Complete, per frame, on the card**: after the instance pass, a
       one-thread pass (`STATUS` in `dxr/scene.rs`) writes the entry's slot
       dword. It adds `SCENE_COMPLETE` only if no bottom level was missing
       and no flattening of that frame left anything out. The table gets
       that dword by a copy on the card, so a frame that brings in an
       instance whose bottom level is not built yet is walked unguided.
     - **The table**: the top levels (size from header dword 1 in title
       memory, read on the CPU: a frame late at worst, and nodes past it
       start over, which is safe), their views' heap slots, and every
       bottom level the scenes know, sorted and joined. It is built once a
       list for each set of top levels, in a buffer used again by fence.
     - **Fences**: a scene's frames are numbered by the live side. Each
       frame's fence value is taken when its list is submitted, and a frame
       counts as done once it and all before it have finished. If a frame's
       list is still unsubmitted after 10 s, every scene is made again.
     - **Tests**:
       - the scene card test checks the status dword: not complete with
         two bottom levels missing, complete once they are built, and still
         complete a frame later, with the static one verified;
       - the table layout has a unit test;
       - the guided shader tests cover the table's contract.

       Not tested: a game run.
   - **Left for later**:
     - top levels that share bottom levels (a near and a far one) each
       build their own host copies;
     - a top level's view slot is not given back when its scene goes;
     - a bottom level the scenes still list after the title has freed its
       memory could cover a new top level there (that top level's walks
       would keep a floor that is not theirs);
     - the memory the host structures take (piece 5 measures it).
   - **Where the top level's address comes from** (read from the 14
     saved programs of rt-1129, `rt-shaders-1129/*.sp3.txt`): each top
     walk starts from a four-dword *view* the program loads. The address
     is in the view's dwords 0-1 (40 bits, on 256 bytes). The root's node
     pointer is the dword at that address + 48 (header dword 12, as
     `dxr::Structure` has it). The two node-test forms use it this way:
     - **32-bit form** (`image_bvh_intersect_ray`, e.g. the laser
       program): the node test's descriptor dword 0 is the address >> 8,
       and the pointer counts from it. The top and bottom walks are two
       loops with a node test each.
     - **64-bit form** (`image_bvh64_intersect_ray`, 8 of the 14): the
       descriptor is the whole address space (base 0), and the pointer is
       address / 8 plus the root. One loop and one node test serve both
       levels: the instance's matrix (node bytes 64-111) is read inside
       the same loop. So a node test cannot be marked top or bottom when
       it is translated, which is why the class is found at run time,
       from the table.

     In 10 of the 14 programs, that view comes from the program's
     resource table (`s_load_dwordx4` at table offsets 0x20, 0x40, 0x60,
     0x80, 0xa0 or 0x180), so it is a title view the host translates. In 2
     programs it is read from a constant buffer (`s_buffer_load_dwordx4`,
     offsets 0x28 and 0x110). In 2 programs a quick look did not settle
     it. A bottom walk's base comes from the instance node it passed
     (dwords 12-15).

     **How the host can learn the top levels**: from the views the trace
     programs read addresses from (`VIEW_ADDRESSES`). To cover the
     constant-buffer cases, a test that starts over could also report the
     address to a small buffer, which the host reads back by fence and
     starts a `Scene` for. A candidate that is not a top level shows
     itself: a top-mode flatten finds no instances, or finds triangles
     (`Left::other`). The table no longer has to be complete to be safe.
     A top level it leaves out is walked unguided.
   - **Known gap:** a structure the title has written over (see Open
     questions) is as broken in the host's copy. The superset holds only
     for what the host could flatten; a triangle it left out could make
     the floor too far. `Scene` counts what it left out, and an entry with
     anything left out should stay incomplete.
5. **Measure**, builder on, with and without the port, then decide whether
   it becomes the default.

Under all of these: **`RayQuery` in the emitter** (done). `Shader` has
`ray_query`, `ray_query_trace`, `ray_query_proceed`, `ray_query_commit`,
`ray_query_state`, `ray_query_vector` and `acceleration_structure` (an
SRV of a top level from the view heap), the `dx.op` codes 178-214 as DXC
writes them, and declares ray tracing tier 1.1 (flag bit 25, `SFI0`
0x10_0000) while any of them is left after the clean-up. The clean-up
keeps them in order: `Proceed`, `Commit` and `TraceRayInline` count as
writes, the state reads as reads of memory. `emit/ray_query_tests.rs`
builds a host bottom level from `dxr::flatten`'s triangles of a structure
in the title's format, a top level from one of its instances
(`dxr::Instance`, object to world from dwords 0-11), and traces 1,131 rays
with a program the emitter writes: every one finds the triangle the
title's walk with the node test finds, its distance (to 1e-4), its
barycentrics (I and J) and its facing (DXR's front face is the node test's
positive denominator).

## What the trace programs are (run rt-1129, 2026-11-29)

Series S, `VICTORY_BVH_BUILDER=1`, shaders saved with
`VICTORY_SHADER_SAVE`, sorted with
`cargo run --release -p victory-shader --example trace_programs -- <dir>`.
Six minutes (the run ended out of memory: 4 MB upload buffers refused,
0x8007000E) gave 14 programs with node tests, all compute, all but one
32-lane:

| program | instructions | node tests |
|---|---|---|
| `CS_LaserLightShadowRaytracing` | 639 | 2 |
| `CS_IrradianceCache_ShadowTrace_WithFar` | 956 | 2 |
| `CS_RaytraceShadows_Mixed` | 1,467 | 3 |
| `CS_TraceShadowRays_Checkerboard` | 2,233 | 2 |
| `CS_GatherAlphaVBuffer_WithFar` | 3,437 | 4 |
| `CS_RTDistantShadowTraceTemporalUpsample4X32_Tiled` | 3,620 | 4 |
| `CS_CollisionRaytraced` (64 lanes) | 3,750 | 1 |
| `CS_ScreenProbes_TraceRays_RayBinning_BVH_Mixed_ShaderBinning_WithFar` | 3,934 | 5 |
| `CS_RTDistantShadowTrace32_Tiled` | 4,146 | 8 |
| `CS_RTDistantShadowTraceLeakPlugTemporalUpsample4X32_Tiled` | 4,342 | 6 |
| `CS_RTDistantShadowTraceLeakPlug32_Tiled` | 4,821 | 10 |
| `CS_IrradianceCache_GatherVBuffer_WithFar` | 7,320 | 8 |
| `CS_Primary_GatherVBuffer_WithFar` | 7,710 | 8 |
| `CS_RaytraceVBuffer_RayBinning_ShaderBinning_Mixed_WithFar` | 9,416 | 7 |

Read by hand: `CS_LaserLightShadowRaytracing` (`32ed072b9f845048`). Its
walk is not hand-written by the title: it has the shape of a **`RayQuery`
the console's compiler expanded inline** into the driver's own traversal
(the shape of AMD's open-source ray-tracing library, GPURT):

- a top level walked by one wave together (node pointer and child list in
  scalar registers and lane slots of one vector register, the stack in
  shared memory from byte 0, 256 entries);
- at an instance node (kind 6) the instance's dwords 12-15 are read (mask
  and flags tested against `0xd5000000`, the bottom level's base in
  dwords 14-15) and the ray is moved into the instance's space with the
  3x4 matrix at the node's bytes 64-111;
- a bottom level walked per lane with a short stack in shared memory
  (from byte 1024, wrapping, `ds_wrxchg`) and the structure's parent table
  when the stack runs out;
- at a triangle: `t = numerator / denominator`, taken if `0 <= t <
  t_max`, with the facing culled by the ray's flags and the triangle
  node's dword 12 (geometry flags) read; the hit keeps the node pointer
  and makes `t` the new `t_max` (closest hit);
- a limit of 65,534 node tests;
- the program's output: `t + 0.04` when something was hit (or the limit
  reached), else `FLT_MAX`.

So each trace program is one or more `RayQuery`s the title wrote in HLSL,
and the port puts the `RayQuery` back: the ray (origin, direction, `t_min`,
`t_max`, flags, mask) is what goes into the expanded code, and the results
(committed status, `t`, the hit's node pointer, barycentrics, instance)
are what comes out of it. If the node formats are GPURT's, its public
source also answers the questions below (instance layout and matrix,
geometry flags, primitive indices in the triangle node's spare dwords);
check that next.

## The node formats, against GPURT

GPURT (github.com/GPUOpen-Drivers/gpurt, MIT, `src/shadersClean/common/
gfx10/*1_0.hlsli`) and the title's code agree on:

- **Triangle nodes**: vertices 0-3 at bytes 0-47, the geometry index (bits
  23:0) and geometry flags at 48, the primitive indices of triangles 0 and
  1 at 52 and 56, the id dword at 60 with a byte per triangle: I and J
  sources (bits 1:0, 3:2), double-sided (4), flip winding (5), procedural
  (6), opaque (7). GPURT keeps at most two triangles a node. A host hit
  gives `PrimitiveIndex` and `GeometryIndex` from these, through
  `dxr::flatten`'s node pointer.
- **Instance dwords 12-15**: as D3D12's instance (id 23:0 and mask 31:24;
  contribution 23:0 and flags 31:24), then the bottom level. The title's
  `CS_LaserLightShadowRaytracing` tests the mask against its ray mask
  (`0xd5`) and reads the flags' culling bits, as DXR does.

They differ in the rest of the instance: the title's trace programs move
the ray with a translation (dwords 16-18) and then a 3x3 matrix (19-27),
where GPURT today keeps its inverse matrix at dword 0. So dwords 0-11 are
taken to be the application's object-to-world matrix, the one a host
instance takes (`dxr::Instance`; `Instance::inverse_error` checks it on a
dump: near 0 when the two are each other's inverse). The host top level
does not rely on it: it inverts dwords 16-27, the matrix the trace
programs use.

## Open questions (each needs a game run or a dump)

- **Dwords 0-11 really object to world** (no longer needed by the host
  top level): run `Instance::inverse_error` over a dump's instances
  (`VICTORY_MEMORY_DUMP`).
- **Header dword 3 as a bottom level's triangle count**: the host
  structure's room is taken from it (and doubled when the flattening
  fills it); a dump would say whether it counts triangles or primitives.
- **The walk's results**: which registers the title's loop leaves (hit
  distance, the node pointer of the hit, barycentrics, the instance), and
  in what form. Plan: save the trace programs (`VICTORY_SHADER_SAVE=<dir>`
  with the builder on), read their loops, and in a diagnostics build run
  both the title's walk and the `RayQuery` and compare what they leave.
- **Alpha-tested geometry** (leaves, fences): if the title's walk tests a
  texture's alpha before it accepts a triangle, that test has to run on
  `RayQuery`'s candidates (non-opaque geometry, `Proceed` loop), not be
  dropped.
- **The five shadow-mask programs** that do not translate today stay out.
- **Structures written over**: the title's dynamic structures do not all
  hold (8 of 65 good in light-10). `dxr::flatten` bounds the walk and
  counts what it left out; a broken structure stays broken in the host's
  structure too.

## Not used

OptiX: NVIDIA's own, through CUDA; it does not run on the AMD cards this
fork is tested on. A per-node test on the card's ray hardware through an
AMD driver extension would keep the title's walk as it is; no such call
is confirmed in AMD's public headers, so it is not planned.
