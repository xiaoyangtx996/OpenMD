//! Windows exe icon embedding; a no-op on Linux/macOS.
//!
//! No winres/embed-resource dependency (keeps the build offline and
//! the dependency tree unchanged): the .ico is assembled here from
//! the committed `packaging/openmd.png` (256x256; Vista+ .ico files
//! may embed a PNG directly), written to a `.rc`, and compiled with
//! whichever resource compiler the build machine provides —
//! `rc.exe` (MSVC / Windows SDK, searched under Windows Kits when
//! not on PATH), `llvm-rc`, or mingw `windres`. If none is found
//! the build still succeeds with a warning and the exe keeps the
//! default icon, rather than failing the release.

use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=../../packaging/openmd.png");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if let Err(e) = embed_icon() {
        println!("cargo:warning=openmd: icon not embedded: {e}");
    }
}

/// Wrap PNG bytes in a single-image .ico container. The width/
/// height bytes are 0 for 256px (the format's escape value).
fn ico_from_png(png: &[u8]) -> Vec<u8> {
    let mut ico = Vec::with_capacity(22 + png.len());
    ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    ico.extend_from_slice(&1u16.to_le_bytes()); // image count
    ico.push(0); // width 256
    ico.push(0); // height 256
    ico.push(0); // palette colours
    ico.push(0); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // colour planes
    ico.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
    ico.extend_from_slice(&(png.len() as u32).to_le_bytes());
    ico.extend_from_slice(&22u32.to_le_bytes()); // offset of PNG data
    ico.extend_from_slice(png);
    ico
}

fn embed_icon() -> Result<(), String> {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").map_err(|e| e.to_string())?);
    let out = PathBuf::from(std::env::var("OUT_DIR").map_err(|e| e.to_string())?);
    let png = std::fs::read(manifest.join("../../packaging/openmd.png"))
        .map_err(|e| format!("cannot read packaging/openmd.png: {e}"))?;
    let ico_path = out.join("openmd.ico");
    std::fs::write(&ico_path, ico_from_png(&png)).map_err(|e| e.to_string())?;
    // .rc paths use forward slashes so no escaping is needed.
    let rc_path = out.join("openmd.rc");
    std::fs::write(
        &rc_path,
        format!("1 ICON \"{}\"\n", ico_path.display().to_string().replace('\\', "/")),
    )
    .map_err(|e| e.to_string())?;

    let res_path = out.join("openmd.res");
    let (compiler, args, link_path) = find_resource_compiler(&rc_path, &res_path)
        .ok_or("no rc.exe / llvm-rc / windres found")?;
    let status = std::process::Command::new(&compiler)
        .args(&args)
        .status()
        .map_err(|e| format!("cannot run {}: {e}", compiler.display()))?;
    if !status.success() {
        return Err(format!("{} failed with {status}", compiler.display()));
    }
    println!("cargo:rustc-link-arg={}", link_path.display());
    Ok(())
}

/// Locate a resource compiler and its argument list for
/// `rc -> res`. `windres` emits COFF directly (`.o`), which the
/// linker accepts the same way.
fn find_resource_compiler(rc: &Path, res: &Path) -> Option<(PathBuf, Vec<String>, PathBuf)> {
    let rc_s = rc.display().to_string();
    let res_s = res.display().to_string();
    if let Ok(rc_env) = std::env::var("RC") {
        if !rc_env.is_empty() {
            return Some((PathBuf::from(rc_env), vec!["/nologo".into(), format!("/fo{res_s}"), rc_s], res.to_path_buf()));
        }
    }
    for name in ["rc.exe", "rc"] {
        if let Some(path) = on_path(name) {
            return Some((path, vec!["/nologo".into(), format!("/fo{res_s}"), rc_s], res.to_path_buf()));
        }
    }
    if let Some(path) = windows_kits_rc() {
        return Some((path, vec!["/nologo".into(), format!("/fo{res_s}"), rc_s], res.to_path_buf()));
    }
    if let Some(path) = on_path("llvm-rc") {
        return Some((path, vec![format!("/fo{res_s}"), rc_s], res.to_path_buf()));
    }
    for name in ["windres", "x86_64-w64-mingw32-windres"] {
        if let Some(path) = on_path(name) {
            let obj = res.with_extension("o");
            // Reuse the res path slot: windres writes COFF there.
            return Some((
                path,
                vec![rc_s, "-O".into(), "coff".into(), "-o".into(), obj.display().to_string()],
                obj,
            ));
        }
    }
    None
}

fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// `rc.exe` ships with the Windows SDK but is often not on PATH
/// outside a VS developer prompt: search the standard install
/// roots, newest SDK version first.
fn windows_kits_rc() -> Option<PathBuf> {
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86") => "x86",
        _ => "x64",
    };
    for var in ["ProgramFiles(x86)", "ProgramFiles"] {
        let Ok(root) = std::env::var(var) else { continue };
        let bin = PathBuf::from(root).join("Windows Kits").join("10").join("bin");
        let Ok(entries) = std::fs::read_dir(&bin) else { continue };
        let mut versions: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        versions.sort();
        for version in versions.iter().rev() {
            let candidate = version.join(arch).join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        let candidate = bin.join(arch).join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::ico_from_png;

    #[test]
    fn ico_container_wraps_png() {
        let png = b"\x89PNG-fake";
        let ico = ico_from_png(png);
        assert_eq!(&ico[0..4], &[0, 0, 1, 0]); // reserved + icon type
        assert_eq!(u16::from_le_bytes([ico[4], ico[5]]), 1); // one image
        assert_eq!(ico[6], 0); // 256px width escape
        assert_eq!(ico[7], 0); // 256px height escape
        assert_eq!(
            u32::from_le_bytes([ico[14], ico[15], ico[16], ico[17]]) as usize,
            png.len()
        );
        assert_eq!(u32::from_le_bytes([ico[18], ico[19], ico[20], ico[21]]), 22);
        assert_eq!(&ico[22..], png);
    }
}
