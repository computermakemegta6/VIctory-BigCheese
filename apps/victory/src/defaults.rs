//! The settings every BigCheese launcher made, as the program's own: a run
//! started without a launcher (by hand, by a test, by another front end) runs
//! the same paths as a player's. Each was measured in play before a launcher
//! set it; the launchers' comments and the README tell what each one did.
//!
//! A variable already set wins, as `if not defined` did in the launchers.
//! `VICTORY_DEFAULTS=0` leaves them all unset (the code's older paths).
//!
//! Next: the old path behind each of these goes from the code, and its line
//! here with it.

/// (variable, value), as in Play.cmd and Play-16GB-RAM.cmd alike (29 Nov
/// 2026). The memory settings that differ between them, the folders and the
/// console model are not here: they are the launcher's choices.
const DEFAULTS: &[(&str, &str)] = &[
    // Copies and the card's work.
    ("VICTORY_TEXTURE_NO_WAIT", "1"),
    ("VICTORY_RELAY", "2"),
    ("VICTORY_RELAY_COPY", "1"),
    ("VICTORY_JOIN_PARTS", "8"),
    ("VICTORY_INDIRECT_WINDOW", "1"),
    ("VICTORY_INDIRECT_BATCH", "2"),
    ("VICTORY_CARD_STEPS", "2"),
    ("VICTORY_CARD_AWAKE", "1"),
    ("VICTORY_CARD_BUFFERS_MIN_MB", "1"),
    ("VICTORY_LATE_WAIT_LISTS", "256"),
    ("VICTORY_IDLE_LISTS", "256"),
    ("VICTORY_THIN", "1"),
    ("VICTORY_THIN_BACKS_MAX", "512"),
    ("VICTORY_MAP_THREADS", "1"),
    ("VICTORY_WINDOW_KB", "512"),
    // The renderer ports.
    ("VICTORY_PORT_ALL", "1"),
    ("VICTORY_PORT_CONSTANTS", "0"),
    ("VICTORY_PORT_GUARD", "1"),
    ("VICTORY_PORT_JOURNAL", "1"),
    // Textures and pipelines.
    ("VICTORY_SHOW_AFTER", "1"),
    ("VICTORY_KEEP_SHOWN", "2"),
    ("VICTORY_TEXTURE_AWAY_MS", "10000"),
    ("VICTORY_EARLY_TEXTURES_MS", "40"),
    ("VICTORY_BAKE_TEXTURES_MS", "10000"),
    ("VICTORY_SLOT_EVICT", "1"),
    ("VICTORY_SLOT_EVICT_PERCENT", "80"),
    ("VICTORY_SLOT_EVICT_LOW_PERCENT", "70"),
    ("VICTORY_PIPELINE_WAIT_MS", "50"),
    ("VICTORY_SKIP_PIPELINES", "f16876929fa64f9f"),
    // Memory of the PC.
    ("VICTORY_ALLOCATOR_TRIM", "1"),
    // The picture.
    ("VICTORY_AMBIENT", "0.8"),
    ("VICTORY_AMBIENT_REFLECT", "1.5,0.35"),
    // Pacing, threads, controls, crash reports.
    ("VICTORY_FRAME_INTERVAL_MS", "16.667"),
    ("VICTORY_FPS_CAP", "60"),
    ("VICTORY_TITLE_PRIORITIES", "0"),
    ("VICTORY_PC_CONTROLS", "1"),
    ("VICTORY_D3D12_DRED", "light"),
    // Frame generation: FSR 4's, paused at the start (F7), presents sent ahead.
    ("VICTORY_FIDELITYFX_FRAMEGEN", "4"),
    ("VICTORY_FRAMEGEN_PAUSED", "1"),
    ("VICTORY_FRAMEGEN_AHEAD", "1"),
];

/// Sets those not set. Called first thing in `main`, before any other thread
/// starts and before anything reads them. Returns how many were set, or
/// `None` with `VICTORY_DEFAULTS=0`.
pub(crate) fn apply() -> Option<usize> {
    if std::env::var_os("VICTORY_DEFAULTS").is_some_and(|v| v == "0") {
        return None;
    }
    let mut set = 0;
    for &(name, value) in DEFAULTS {
        if std::env::var_os(name).is_none() {
            // SAFETY: called at the start of `main`, while this is the only
            // thread: nothing reads or writes the environment meanwhile.
            unsafe { std::env::set_var(name, value) };
            set += 1;
        }
    }
    // The FidelityFX DLLs in the `fsr` folder beside the program, as the
    // launchers found them.
    if std::env::var_os("VICTORY_FIDELITYFX_DIR").is_none()
        && let Some(fsr) = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join("fsr")))
        && fsr.join("amd_fidelityfx_upscaler_dx12.dll").is_file()
    {
        // SAFETY: as above.
        unsafe { std::env::set_var("VICTORY_FIDELITYFX_DIR", &fsr) };
        set += 1;
    }
    Some(set)
}

#[cfg(test)]
mod tests {
    use super::DEFAULTS;

    #[test]
    fn each_variable_once() {
        let mut names: Vec<&str> = DEFAULTS.iter().map(|d| d.0).collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(before, names.len());
        assert!(names.iter().all(|n| n.starts_with("VICTORY_")));
    }
}
