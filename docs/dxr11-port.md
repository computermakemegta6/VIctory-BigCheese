# Porting the title's ray tracing to DXR 1.1

Started 2026-11-29. Status: piece 1 (the triangles of a structure, on the
CPU, as a reference) is in `crates/victory-shader/src/dxr.rs`. Nothing
runs in the game yet.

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
2. **The same walk on the card**: a compute pass, after the builder's
   stages and the static structures' unpacking in a frame, that writes the
   vertex list and the pointer table of each structure that changed; its
   tests compare against `dxr::flatten`.
3. **Host structures**: `BuildRaytracingAccelerationStructure` for each
   bottom level from piece 2's list (rebuilt when the title's builder
   writes it, kept when only the static ones were unpacked once); a top
   level each frame from the title's instances.
4. **The traversal in the trace programs**: the translator finds each
   program's walk (the loop around `image_bvh*_intersect_ray`, with its
   stack in shared memory) and puts one `RayQuery` in its place, then gives
   the loop's results as the title's walk would have left them.
5. **Measure**, builder on, with and without the port, then decide whether
   it becomes the default.

## Open questions (each needs a game run or a dump)

- **The instance's matrix** (top level, 128 bytes, a 3x4 matrix in dwords
  0-11): world to object, as AMD's format usually has it, or object to
  world? DXR's instance takes object to world. Check with
  `VICTORY_MEMORY_DUMP` against a known object's position.
- **Instance ids, masks and flags**: which of the title's bits map onto
  DXR's `InstanceID`, `InstanceMask` and flags, and whether the title culls
  by mask in its own code.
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
