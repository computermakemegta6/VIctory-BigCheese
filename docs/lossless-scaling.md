# Lossless Scaling and AFMF with VIctory-BigCheese

Lossless Scaling (a separate paid app on Steam, not part of this download)
captures a game's window and draws its own generated frames (LSFG) or
upscaled picture over it. It works with this fork once the window is a plain
borderless one and our own frame generation is out of the run. The launcher's
**Lossless Scaling / AFMF** option does both; it does the same for the
drivers' frame generation (below).

## Setting up Lossless Scaling

1. In the BigCheese launcher, page 2, tick **Lossless Scaling / AFMF**, then
   PLAY.
   The game starts borderless and the size of its monitor, and AMD's FSR frame
   generation is not loaded at all (F7 does nothing in this mode). FSR
   upscaling stays on.
2. In Lossless Scaling:
   - **Scaling type: Off.** The game already upscales with FSR and the window
     is already the size of the monitor.
   - **Frame generation: LSFG 3**, **Mode: Adaptive**, target your monitor's
     refresh rate. The game's own frame rate moves a lot (on a 16 GB PC about
     10-25 fps in the open world, up to 60 in menus), and Adaptive follows it.
     Fixed X2 works too but stutters when the base rate swings.
   - **Capture API:** WGC (the default). DXGI also works, as the window is
     never in exclusive full screen.
3. Click into the game window, then press Lossless Scaling's Scale hotkey
   (Ctrl+Alt+S unless you changed it), or its Scale button with a countdown.

The settings are in Lossless Scaling's own window, not in the game; Alt+Enter
(game windowed) or Alt+Tab gets to it.

## Without Lossless Scaling: the drivers' frame generation

Tick the same launcher option, then:

- **AMD Fluid Motion Frames** (free, Radeon RX 6000 or newer): AMD Software:
  Adrenalin Edition (Alt+R), Gaming, Graphics, turn on AMD Fluid Motion
  Frames, for all games or in a profile for `victory.exe` (the program that
  runs the game, not the game's own exe). Adrenalin's overlay
  (Ctrl+Shift+O) shows the generated frame rate.
- **NVIDIA Smooth Motion** (free, RTX 40 or 50): the NVIDIA app, Graphics,
  Program Settings, `victory.exe`, Smooth Motion On.

Neither has been measured with this fork yet: both work on D3D12 games in
borderless full screen, which is what the option gives.

Alt+Enter switches the game between a window and borderless full screen at any
time, with or without the launcher option.

Without the launcher (a `.cmd` by hand): set `VICTORY_WINDOW=borderless` and
`VICTORY_FIDELITYFX_FRAMEGEN=0` before `Play.cmd` / `Play-16GB-RAM.cmd`, or run
`victory.exe run <game exe> --window borderless --execute` with
`VICTORY_FIDELITYFX_FRAMEGEN=0`.

## What was in the way

- **Two frame generators.** FSR frame generation is on by default (paused at
  the start; F7 turns it on). Pressing F7 with Lossless Scaling running put
  LSFG's frames on top of FSR's, generating from generated frames, with double
  the latency and artefacts. AMD's frame generation proxy also replaces the
  swap chain and paces presents itself even while paused. The launcher option
  leaves it out of the run (`VICTORY_FIDELITYFX_FRAMEGEN=0`), so the window is
  presented by a plain flip-model swap chain.
- **Alt+Enter went to exclusive full screen.** DXGI handles Alt+Enter itself on
  any window a swap chain presents to, unless the program turns that off; we
  never did, and never resized the buffers for it either. Exclusive full screen
  cannot be captured by Lossless Scaling. DXGI's Alt+Enter is now off
  (`MakeWindowAssociation(DXGI_MWA_NO_ALT_ENTER)`), and Alt+Enter makes the
  window borderless instead (`crates/victory-gpu/src/window_mode.rs`).
- **No borderless mode.** The window was always a framed window fitted into the
  desktop's work area, so Lossless Scaling either had to scale a small window
  (the game's FSR picture downscaled by DXGI, then upscaled again) or left the
  taskbar and title bar showing. `run --window borderless` and Alt+Enter make
  it a borderless window covering its monitor.

## Limits

- The swap chain keeps the game's own resolution; DXGI stretches it to the
  monitor. On a monitor that is not 16:9 the picture is stretched.
- The game's 60 fps cap (`VICTORY_FPS_CAP`) stays. Lossless Scaling's frame
  generation multiplies what the game makes; it cannot make the game itself
  faster, and costs some card time of its own.
- Our F3 panel is part of the captured picture, so Lossless Scaling
  interpolates it with the scene.
