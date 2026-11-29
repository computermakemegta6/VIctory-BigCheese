# GPU / CPU / RAM cleanup plan (survey, 29 Nov 2026)

Scope: `crates/victory-gpu`, the per-frame CPU work it does, and RAM use
(`crates/victory-hle` memory modules, `xmem`). The loader, the launcher UI
and the shader translator are left alone. Base: `amd` at b6c93d6.

## 1. How much "random code" there is

| | count |
|---|---|
| `victory-gpu` source | ~120,000 lines; `host.rs` 12,431, `descriptor/host.rs` 7,206, `shadow.rs` 6,757, `watch.rs` 6,089, `resource.rs` 5,376, `draw.rs` 5,303, `indirect.rs` 3,980 |
| distinct `VICTORY_*` switches read by `victory-gpu` + `victory-hle` | **401** (362 + 44) |
| ... set by any BigCheese launcher | 62 |
| ... set by no launcher, **on unless `=0`** (the `=0` path is dead code) | 111 |
| ... set by no launcher, **off unless `=1`** (experiments nobody runs) | 63 |
| ... tuning numbers / diagnostics-only / user options | the rest (~165) |

Every fork merged in (victory-amd, cool_fox/codec-d, memory-stack/skornuta,
Neptune, LibsMQG hle-d3d12-amd, RAZDA4A-XEN, fxceless, megafork) brought its
own switches and kept the old path beside the new one. Nothing was taken out
when a launcher made the new path the only one used.

Diagnostics-only modules (`replay/`, `capture`, `copystat`, `faultbook`,
`book`, `popwatch`, `ab`) are compiled out of `victory.exe` and are left as
they are: they cost the player nothing.

## 2. Dead, duplicated or experimental

### 2a. Switches every launcher sets the same way (make it the only behaviour)
Both `Play.cmd` and `Play-16GB-RAM.cmd` set these; the other branch is never
run by anyone:
`TEXTURE_NO_WAIT=1`, `RELAY=2`, `RELAY_COPY=1`, `INDIRECT_WINDOW=1`,
`INDIRECT_BATCH=2`, `CARD_STEPS=2`, `CARD_AWAKE=1`, `SHOW_AFTER=1`,
`KEEP_SHOWN=2`, `TEXTURE_AWAY_MS=10000`, `THIN=1`, `THIN_BACKS_MAX=512`,
`LATE_WAIT_LISTS=256`, `JOIN_PARTS=8`, `PORT_ALL=1`, `PORT_GUARD=1`,
`PORT_JOURNAL=1`, `PORT_CONSTANTS=0`, `WINDOW_KB=512`,
`CARD_BUFFERS_MIN_MB=1`, `ALLOCATOR_TRIM=1`, `SLOT_EVICT=1` (+ 80/70 %),
`MAP_THREADS=1`, `TITLE_PRIORITIES=0`, `PIPELINE_WAIT_MS=50`,
`EARLY_TEXTURES_MS=40`, `BAKE_TEXTURES_MS=10000`.
Already done by earlier commits (launcher lines are now no-ops):
`WIDE_BACK`, `CARD_REHASH_RUNS`, `JOIN_COPIES`, `BUDGET_PACK`.
Kept as user options: `CONSOLE`, `WINDOW`, `FPS_CAP`, `FRAME_INTERVAL_MS`,
FidelityFX/framegen, `AMBIENT*`, `SKIP_PIPELINES`, `D3D12_DRED`, `LOG`,
`IDLE_LISTS`/`ALLOCATOR_TRIM_S` (the RT launcher changes them).

### 2b. Kill switches nobody sets (111; delete the `=0` branch)
Each was added as "`=0`: as before" for an A/B that is long over. Largest
groups: `host.rs` (`SWEEP`, `KEEP_FREED`, `TEXTURE_KEEP`, `WAIT_RESIDENT`,
`UPLOAD_POOL`, `DIRECT_WRITES`, `WIDE_FILLS`, `WIDE_TEXTURES`, `TRAIL`,
`LAZY_PRELUDE`, `SHARED_PRELUDE`, ...), `draw.rs` (`HEAP_TEXTURES`,
`HEAP_RECHECK`, `HEAP_SPREAD`, `FULL_CARD_PASS`, `REUPLOAD_WHEN_FULL`,
`TEXTURE_CATCHUP`, `BAKE_EXACT`, `RECHECK_SOON`, `WRITE_SKIP`, ...),
`texture.rs` (`TEXTURE_FILL`, `TEXTURE_GUARD`, `TEXTURE_HOT`, `TEXTURE_ONCE`,
`TEXTURE_SAME`, ...), `descriptor/host.rs` (`KEEP_VIEWS`, `QUICK_MIRROR`,
`SLOT_HOLDS`, `SPANS_QUICK`, `TABLED_TEXTURES`, `VIEW_BYTES`, ...),
`shadow.rs` (`CARD_BUFFERS`, `TEXTURES_FIRST`, `EXACT_BACK`, `UNDER_*`,
`QUICK_FIND`, ...), `watch.rs`, `land.rs`, `pipeline/library.rs`, `xmem.rs`
(`MAP_LEAN`, `MAP_SAME`, `SECTION_WINDOW`, `STREAM_*`).
Each is a `OnceLock` read plus an `if` today; removing them is mostly
deleting the old branch and the doc paragraph that explains it.

### 2c. Experiments nobody turns on (63; delete the code behind them)
Whole files or large blocks, never run by a player:
- `host/upq.rs` (`UP_QUEUE`, copy-queue upload, 230 lines): deleted on 30 Nov
- `host/fetchguard.rs` + `host/torn.rs` (`FETCH_GUARD`, `FETCH_CHECK`, 520 lines):
  one piece with the fetch on the copy queue (`copying` in the relay's fetch
  is false without `FETCH_GUARD`, so that path, the guard and torn's check
  never run); torn's hash stays (the card's compare shader makes the same)
- `host/rec.rs` (`JOIN_BARRIERS`, 135 lines): deleted on 30 Nov
- `host/spans.rs` (`CARD_SPANS` timing, 232 lines) and `host/upcheck.rs`
  (`UPCOPY_CHECK`, 1,291 lines, a check): both deleted on 30 Nov (the user asked for a
  smaller code base)
- `shadow.rs`: `WINDOWS_BAR_PCT` (LibsMQG's share; the 16 GB launcher says
  it is left off on purpose), `CARD_WINDOWS_MB`, `WINDOWS_OWN`,
  `WINDOW_TAILS`, `EXACT_IN_PLACE`, `REFRESH_CHECK`, `KEEP_SNAPSHOTS`
- `host.rs`: `BUFFER_WAIT`, `FALLBACK_HEAPS`, `WIDE_MERGE`, `SEND_CHANGED`,
  `COPY_ASK`, `WALLS_TRACE`, `D3D12_BACKGROUND`
- `texture.rs`/`tiles.rs`/`resource.rs`: `TEXTURE_COPY`, `MAPPED_BY_PAGE`,
  `COMMITTED_QUERY`, `LEVELS_ON_DEMAND`, `TILES_TEST_CARD`, `DEPTH_TWINS`,
  `PLACED_FILLER`, `LIVE_TEXTURES`, `SWEEP_PER_HEAP`, `POOL_SMALL`
- `host/send.rs` `SEND_BAR`, `pipeline/*` `EARLY_ALL`, `LIBRARY_LOCK`,
  `PIPELINE_SLOW`, `PIPELINE_BOOK`, `watch.rs` `ASK_*`, `GUARD_ASK`
Some of these are checks (`*_CHECK`, `*_TRACE`) used once to find a bug;
those can move behind `feature = "diagnostics"` instead of going.

### 2d. Duplicate implementations of the same idea
- **Five RAM-size detectors** that each pick budgets:
  `residency::on` (`RESIDENCY=1`, cool_fox), `residency::limited_host_ram`
  (RESIDENCY and <= 32 GiB), `residency::is_32gb_host` ("32 GiB tune",
  another fork), `residency::small_host_ram` (<= 24 GiB, Neptune),
  `residency::commit_watch` (> 32 GiB PCs). Callers mix them
  (`fenced.rs`, `host.rs` `bury_lag`, `pool.rs`, `draw.rs`, `host/send.rs`).
  On a 16 GB PC all five are true at once. One "RAM class" would do.
- **Three ways to free idle memory once a second** in `host::sweep`:
  `fenced::let_go_spare`, `shadow::evict_unused` + `shadow::let_go_idle`,
  `pool::room`, `texture::let_go_idle`, `resource::let_go_idle` (with its own
  `TEXTURE_KEEP` / `TEXTURE_SWEEP` / slot-evict rules), `kept.rs`
  (`SHRINK_KEPT`), `host::ram_idle_ms` / `KEEP_FREED`.
- **Two texture "keep or drop" rules** that fight: slot eviction
  (`resource::slot_evict`, memory-stack: drop shown textures over 80 %) and
  "textures first" (`shadow::textures_first`, BigCheese: move windows out
  before any texture goes), plus `KEEP_SHOWN` / `TEXTURE_AWAY_MS` (XEN) that
  keep stale textures to hide the result.
- **Two upload paths for card copies**: the relay (`RELAY=2`, the only one
  used) and the older non-relay path still in `host.rs`/`shadow.rs`.

## 3. What costs the most on a 16 GB PC, and the texture problem

Measured by earlier sessions (notes: `ram-research.md`, `neptune-megafork-merge.md`)
on this PC: RAM 14.8 of 15.1 GiB used, 86,000 hard page faults/s,
commit near the limit (the game crashed with 97 MB of commit left),
VRAM 11.5-12.7 of 14.5 GB.

Most likely causes of blurry / black textures, in order:

1. **Texture uploads are capped at a quarter of the card's default.** The
   card's own default for a 16 GB card is 256 MB a frame (`draw.rs`
   `staging_budget_per_frame`). On 16 GB RAM it is 64 MB either way:
   `Play-16GB-RAM.cmd` sets `VICTORY_TEXTURE_STAGE_MB=64` (192 MB while a
   backlog drains), and without it `residency::prefetch_limit` cuts it to
   64 MB because RAM is always "pressured" there. Each pass also stops after
   20 ms. At 15 real fps that is under 1 GB/s while a new area has 20,000+
   texture slots due: textures stay at the small mips they were first
   uploaded with (blurry) or are not up yet (black). Raising the cap costs
   RAM (staging lives in the PC's memory until the card has copied it), so
   it only helps once item 3 frees RAM.
2. **The card's memory is given to copies of buffers before textures.**
   The 16 GB launcher reserves up to 6 GB for windows in the card
   (`WINDOWS_BAR_MB=6144`), 4 GB for card copies (`CARD_BUFFERS_MB=4096`),
   1.5 GB kept for render targets, and windows may fill to 90 %. Textures get
   what is left (3.6 GB measured), and slot eviction drops textures that are
   on screen as soon as the card passes 80 %. Black textures follow.
3. **RAM pressure stops the texture pass.** With RAM always under 3 GB free
   on 16 GB, `residency` is "pressured" all the time; below 512 MiB of commit
   the pass stops and textures picked by index get no staging below 1 GiB.
   RAM goes to: our CPU-side copies of title memory (windows, ~2.6 GB),
   card copies' CPU twins (~0.8 GB), idle command lists (~1 GB), the title's
   own 7.6 GB.
4. **Per-frame CPU work that does not scale down.** Each frame: texture slot
   re-looks (48 KiB read and hash per look, live textures hashed whole every
   frame), descriptor heap sync, write-watch over title memory, the relay's
   compare of card copies, 40 submissions with their own lists. Several of
   these have both an old and a new version running checks for each other
   (e.g. `PORT_GUARD`, `PORT_JOURNAL`, `TEXTURE_GUARD`).

Two more launcher settings that may slow texture streaming (found while
removing the switches; left as they are until tested in game):
- `VICTORY_TITLE_PRIORITIES=0` (every launcher) keeps the title's six
  "idle" threads at idle, the streaming pager among them. The code's own
  default raises them to "below normal": with all cores busy an idle
  thread ran about once in 4 s, and loads were seen 1.1 s late on average,
  4.8 s at worst (`victory-hle` `kernel.rs` `title_priority`).
- `VICTORY_MAP_THREADS=1` (every launcher): the title's page mappings
  (how it streams textures into its heap) run on the calling thread alone.
- A texture whose pages are only partly mapped (it is streaming in) is read
  again at most every 30 frames (`texture.rs`, "shortcut"): 2 s at 15 fps
  before a sharper mip shows.

## 4. Plan (small commits; each builds and passes the tests)

Done (29 Nov): step 1 for `TEXTURE_NO_WAIT`, `TEXTURE_FILL`, `SHOW_AFTER`,
`KEEP_SHOWN`, `TEXTURE_AWAY_MS`, `RELAY` (stage 1), `RELAY_COPY`,
`CARD_STEPS`, `CARD_AWAKE`, `INDIRECT_WINDOW`, `INDIRECT_BATCH`, `THIN`,
`THIN_BACKS_MAX`, `LATE_WAIT_LISTS`, `JOIN_PARTS`, `PORT_GUARD`,
`PORT_JOURNAL`, `PORT_CONSTANTS`, `PORT_ALL`, `SLOT_EVICT*`, `WINDOW_KB`,
`ALLOCATOR_TRIM`, `PIPELINE_WAIT_MS`, `EARLY_TEXTURES_MS`,
`BAKE_TEXTURES_MS`. The game behaves as with the launchers before; the
launchers' lines for these are now no-ops. Left: `TITLE_PRIORITIES`,
`MAP_THREADS` (see above), `CARD_BUFFERS_MIN_MB` (tied to the card-size
tiers).

Large pieces waiting for the user's OK (dead for every player):
- renderer port 1 (`port.rs`, 416 lines, plus its uses in `shadow.rs`,
  `host.rs`, `inplace.rs`, `xmem.rs`): every launcher had it off;
- the non-relay submission path and the relay's late-wait stages 1-2
  (`host.rs`, `shadow.rs`);
- `host/upq.rs`, `host/fetchguard.rs` + `host/torn.rs`, `host/rec.rs`,
  `host/spans.rs`, `host/upcheck.rs` (about 2,400 lines, experiments and
  checks nobody turns on);
- the mapping thread pool in `xmem.rs` (with `MAP_THREADS=1` never used).


1. 2a: switches every launcher sets -> the only behaviour (no visible change).
2. 2b: kill switches nobody sets -> delete the dead `=0` branch, file by file.
3. 2c: experiments nobody runs -> delete (checks go behind `diagnostics`).
   **Large pieces (upq, fetchguard/torn, rec, upcheck, the non-relay path):
   shown to the user before they go.**
4. 2d: one RAM class instead of five detectors (behaviour change: to be
   A/B-tested by the user).
5. Texture fixes (behaviour change, to be checked in game): give textures
   room on the card before windows and buffer copies (one keep-or-drop rule
   instead of slot eviction + textures first + keep-shown), and once RAM is
   freed, a larger upload budget than 64 MB a frame.
