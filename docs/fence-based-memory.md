# Fence-based memory

The layer's own GPU memory follows Microsoft's
[fence-based resource management](https://learn.microsoft.com/en-us/windows/win32/direct3d12/fence-based-resource-management):
memory the card may still read is not written again or freed. It is tagged
with the fence value of the work that uses it, and used again only once the
queue's fence has passed that value. Nothing waits on the CPU to free memory,
and nothing is dropped while the card may read it.

The code is `crates/victory-gpu/src/fenced.rs`.

## The fence

The host's fence is its submission count, from `crate::host::submissions()`:
the newest submission begun, and the newest one that has finished along with
everything before it.

- `Tag::mark()` is the work begun or queued so far
  (`crate::host::fence_mark()`: begun plus the title's queued submissions).
  Use it for memory let go while work may still read it.
- `Tag::RAN` is work its owner knows has finished, for example a host list
  reset after its submissions ran.
- A pending tag passes once its submissions have finished and the layer's lag
  after them has gone by. The lag is `crate::host::bury_lag()`: 16
  submissions on PCs of 32 GB or less, 64 otherwise, the same lag
  `crate::host::retire` keeps. If no more submissions come to count out the
  lag, the tag passes `SETTLE_MS` (2.5 s) after it was taken. It never passes
  before its own fence.

## The three parts

| Part | What it is | Who uses it |
|---|---|---|
| `Tag` / `Now` | A point on the fence, and the fence as it stands. | Everything below. |
| `Fenced<T>` | Things let go, in order, each handed back once its tag passed. | `crate::pool`'s resting pieces. |
| `take(heap, len, align)` → `Lease` | Rings of mapped pages that requests are cut from. | Host lists' scratch and upload memory. |

Retiring objects that are only dropped (not reused) was already fence-based:
`crate::host::retire` / `retire_resource` tag with `fence_mark()`, and the bury
worker drops them once `finished - bury_lag` has passed. The ring hands the
pages it lets go to `retire_resource`. `crate::dxr::scene` keeps its own
retirement the same way (`retired`, `Frame { done, now }`). It is left as it
is because it belongs to the DXR port.

## The rings

There are two rings. `Heap::Upload` lives in the upload heap: the CPU writes
it and the card reads it. `Heap::Shared` is PC memory the card can also write
(`Host::shared_buffer`), used only when card-side fills are on
(`VICTORY_CARD_STEPS=2`).

- **Pages** are 8 MiB (`PAGE`), each one committed upload buffer, mapped for
  life. Requests are cut from the head page front to back at the asked
  alignment (at least 256; `HostList::upload` asks for 512, as copies into
  textures need).
- **Tags.** Each page counts its leases out and keeps the latest tag of those
  given back. Once none is out and that tag has passed, the page is used again
  from its start: the head rewinds in place, or the free page that has waited
  longest becomes the head. That is the article's ring buffer. It works per
  page because lists finish out of order.
- **Big requests.** A request over 2 MiB (`OWN`) gets a page of its own, a
  power of two of at least 64 KiB, reused the same way by size.
- **Cap and back-pressure.** Each ring has a cap: 1 GiB on PCs of 32 GB or
  less, otherwise 2 GiB. At the cap, free pages of other sizes are let go to
  make room. If pages are still waiting for their fence, the request waits up
  to 8 ms for the fence to move, up to 4 times. After that it is given a page
  past the cap rather than refused. It never settles flights itself, because
  a request may come from inside a submission.
- **Refusals.** If the system refuses a page (0x8007000E), every spare page of
  both rings goes, and so do the host's other spare buffers
  (`crate::host::trim_spare_buffers`). The page is then asked for once more,
  and then a page of just the requested size. Only after that is `None`
  returned.
- **Trimming.** Once a second (the host's sweep), free pages beyond
  `spare_most()` go, the ones unused longest first. `spare_most()` is 0 while
  the system is short of memory, 64 MiB on PCs of 32 GB or less, otherwise
  256 MiB (1 GiB while the card has room).

## What moved onto it

1. **Host lists' scratch memory** (`HostList::scratch`, `scratch_held`, in
   `host.rs`). Before, each list took 4 MiB upload buffers of its own (a
   256 KiB one first), and up to 128 MiB of them (1 GiB with
   `keep_freed`) were kept while no list held them. Those 4 MiB buffers were
   refused with ray tracing on (0x8007000E). Now a list takes slabs from the
   ring, 64 KiB first and doubling up to 1 MiB. Bigger requests are leases of
   their own. A list gives its slabs back as `RAN` at its reset, or with
   `mark()` when it is dropped. `VICTORY_SCRATCH_POOL` is gone.
2. **Host lists' upload memory** (`HostList::upload`: texture data copied from
   buffers, the zeros of new texture levels). Before, these were power-of-two
   buffers from 64 KiB to 16 MiB in two idle pools (256 MiB / 96 MiB cap),
   with an unpooled committed buffer above 16 MiB. Now they are leases of the
   ring. `upload` returns `(buffer, offset, data)`. Its callers in
   `list.rs` and `texture.rs`, and the card-side fill target
   (`card_steps::FillTo::Buffer`), take the offset into account.
3. **Texture and staging blocks** (`crate::pool`). Before, a piece given back
   rested 2.5 s by the clock before it was used again. Now it is tagged with
   `mark()` and freed once its fence and the lag have passed, or 2.5 s later
   if no more submissions come. Under steady play that is a few frames
   instead of about forty, so free room comes back sooner and fewer blocks
   are made.
4. **Host copies' exact buffers and read-back buffers** (`Spare<T>` in
   `host.rs`). The idle pools now keep a tag with each buffer, and `take`
   only hands out ones whose tag has passed. An evicted exact buffer is
   tagged with `mark()`, because lists in the air may still read it. Before,
   it could be handed out again at once. Read-backs are `RAN`: their copy
   has landed. Buffers dropped past the cap, or trimmed, go through
   `retire_resource` instead of being dropped at once.

## Measured

`fenced::tests::lists_on_the_ring` is a card test, run alone with
`cargo test -p victory-gpu --lib fenced::tests::lists_on_the_ring -- --ignored --nocapture`.
In it, 192 host lists (the idle lists a 16 GB PC keeps) each put three
small constants in scratch memory and one 40 KiB texture level in upload
memory. They are then reset and do it again. Results on this PC's card,
2026-11-29:

| | Committed buffers | Bytes |
|---|---|---|
| Old scheme: a 256 KiB scratch buffer per list, plus a 64 KiB pooled upload buffer per copy | 384 | 60 MB |
| Fence-based rings | 3 pages | 24 MB |

The second round made no new page: every page was used again after its
fence passed. Neither figure has been measured in the game yet. The log line
below is the way to see it there.

## Not moved yet

- `crate::upload` arenas (lists' upload memory at title-visible addresses
  below 2^40). They are freed when the title resets a list, which happens
  after its submissions have run, and must keep their addresses for the
  directory of memory by address.
- Title-memory host copies and windows (`shadow.rs`, `memory.rs`). They have
  their own lifetimes, and descriptor slots hold their buffers.
- Descriptor heaps and the RTV/DSV rings. Their slots are reused on a count
  that is sized to be safe.
- `texture.rs` / `tiles.rs` / `capture.rs` / `inplace.rs` one-off upload and
  read-back buffers, and the indirect clamps' buffers.
- `dxr/scene.rs`, which already retires by fence (DXR port's file).

These are the next candidates, in roughly that order of memory cost.

## Reading the figures

Every 10 s, in every build, the log has a line:

```
memory, fence-based rings (cap 1024 MB each, 64 MB spare kept): upload: N pages M MB
(L leases out in A MB, F MB free, W MB waiting for the fence); made …, used again …,
waits at the cap …, past the cap …, refused …, let go …; shared: …
```

- *used again* against *made* shows how well the ring recycles.
- *waits at the cap* and *past the cap* show back-pressure.
- *refused* counts pages the system would not give.
- The diagnostics memory line's "their scratch memory: N slabs" and "their
  upload memory: N leases" are what lists hold of the rings now.
- The residency line's `spare_ring_mib` is the rings' free pages.
