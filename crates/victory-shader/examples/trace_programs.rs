//! The title's ray-tracing programs among shaders saved with
//! `VICTORY_SHADER_SAVE=<dir>`: each `.cdxil` whose native program uses
//! `image_bvh*_intersect_ray`, with a listing of it written next to it
//! (`<name>.sp3.txt`). For the DXR 1.1 port (`docs/dxr11-port.md`).
//!
//! `cargo run --release -p victory-shader --example trace_programs -- <dir>`

use std::path::Path;
use victory_shader::{Container, FourCC};

fn names(container: &[u8]) -> Vec<String> {
    // The title's program names are kept in the container as text
    // (`CS_RaytraceVBuffer...`).
    let mut out = Vec::new();
    let mut at = 0;
    while at + 3 < container.len() {
        if &container[at..at + 3] == b"CS_" {
            let end = container[at..]
                .iter()
                .position(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
                .map_or(container.len(), |n| at + n);
            if end - at > 4 {
                let name = String::from_utf8_lossy(&container[at..end]).into_owned();
                if !out.contains(&name) {
                    out.push(name);
                }
            }
            at = end;
        } else {
            at += 1;
        }
    }
    out
}

fn main() {
    let dir = std::env::args()
        .nth(1)
        .expect("the folder VICTORY_SHADER_SAVE named");
    let mut found = 0;
    let mut entries: Vec<_> = std::fs::read_dir(&dir)
        .expect("a folder")
        .flatten()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for path in entries {
        if path.extension().is_none_or(|e| e != "cdxil") {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(c) = Container::parse(&bytes) else {
            continue;
        };
        let Some(part) = c.part(FourCC::DXIL) else {
            continue;
        };
        let Ok(programs) = victory_shader::native_programs(part.data) else {
            continue;
        };
        for (n, p) in programs.iter().enumerate() {
            let Ok(code) = victory_shader::gfx10::decode(&p.code) else {
                continue;
            };
            let count = |prefix: &str| {
                code.iter()
                    .filter(|i| i.name().is_some_and(|x| x.starts_with(prefix)))
                    .count()
            };
            let bvh = count("image_bvh");
            if bvh == 0 {
                continue;
            }
            found += 1;
            assert!(victory_shader::has_node_tests(&bytes), "has_node_tests misses {}", path.display());
            // With the walks guided: whether it translates, and the views
            // whose title address it asks the host for (where its top
            // levels come from).
            victory_shader::emit::set_guided_walks(true);
            let guided = match victory_shader::emit::translate(&bytes) {
                Ok(s) => {
                    use victory_shader::RootType;
                    use victory_shader::emit::{SLOT_SCENES, USER_VIEW_ADDRESS};
                    let views: Vec<String> = s
                        .user_data
                        .iter()
                        .filter(|u| u.root == RootType::Other(USER_VIEW_ADDRESS))
                        .map(|u| format!("table {} dword {:#x}", u.slot, u.dword))
                        .collect();
                    format!(
                        "guided: scenes {}, view addresses [{}]",
                        s.root_srvs.contains(&SLOT_SCENES),
                        views.join(", ")
                    )
                }
                Err(e) => format!("guided: not translated ({e})"),
            };
            victory_shader::emit::set_guided_walks(false);
            println!("  {guided}");
            let stem = path.file_stem().unwrap().to_string_lossy();
            let listing: String = code
                .iter()
                .map(|i| format!("{:6x}: {}\n", i.offset, i.text(p.wave64)))
                .collect();
            let out = Path::new(&dir).join(format!("{stem}.{n}.sp3.txt"));
            let _ = std::fs::write(&out, listing);
            println!(
                "{stem} #{n}: {} instructions, {bvh} node tests, {} shared-memory ops, {} branches, wave{} | {}",
                code.len(),
                count("ds_"),
                count("s_cbranch"),
                if p.wave64 { 64 } else { 32 },
                names(&bytes).join(" ")
            );
        }
    }
    println!("{found} programs with node tests");
}
