//! Stages the application icon next to the executable so the window, taskbar
//! and the top-bar logo can use them at runtime (paths, not embedded resources).

use std::path::Path;

fn main() {
    for asset in ["assets/icon.ico", "assets/icon-32.png"] {
        println!("cargo:rerun-if-changed={asset}");
        let src = Path::new(asset);
        if !src.is_file() {
            continue;
        }
        // OUT_DIR is <profile>/build/<pkg>-<hash>/out; the executable sits in <profile>.
        let Ok(out_dir) = std::env::var("OUT_DIR") else { continue };
        let Some(profile_dir) = Path::new(&out_dir).ancestors().nth(3) else { continue };
        let Some(name) = src.file_name() else { continue };
        let dst = profile_dir.join(name);
        if let Err(e) = std::fs::copy(src, &dst) {
            println!("cargo:warning=copying {asset} to {}: {e}", dst.display());
        }
    }
}
