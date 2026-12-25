//! Builds the installer people download: `na_installer.exe` with the files
//! it installs packed onto its end (`na_installer::payload`).
//!
//! ```text
//! cargo build --release -p na_bridge -p na_installer
//! cargo run --release -p na_installer --bin na_pack_installer
//! ```
//!
//! What goes in, from this repository:
//! - the renderer and its lighting (always installed): the bridge as
//!   `dinput8.dll`, and the pack's tables and `shaders`;
//! - DLSS's and FSR's libraries, beside the game's exe (always installed):
//!   `nvngx_dlss.dll` and `nvngx_dlssd.dll` from the DLSS SDK (`DLSS_SDK`),
//!   AMD's `amd_fidelityfx_loader_dx12.dll` and
//!   `amd_fidelityfx_upscaler_dx12.dll` from the FidelityFX SDK (`FFX_SDK`),
//!   and both SDKs' licences in
//!   `na_pack/licenses`; and Microsoft's shader compiler, `dxcompiler.dll`,
//!   from the Vulkan SDK (`VULKAN_SDK`), which ray tracing needs on D3D12;
//! - the repository's `mods` folder (always installed): `MODDING.md`, the
//!   guide for making mods, and `na_plugin.h` for native plugins.
//!
//! No textures or models: whatever a pack holds in `textures`, `trees` or
//! `flora` stays out.
//!
//! It writes `target/release/NieRAutomata-Remaster-Setup-<version>.exe`.

use anyhow::{bail, Context, Result};
use na_installer::payload::{self, Part};
use std::path::{Path, PathBuf};

/// The pack's files the renderer reads.
const TABLES: [&str; 3] = ["geometry_hashes.txt", "shader_hashes.txt", "texture_index.txt"];

/// The vendors' libraries: (the variable that says where the SDK is, the
/// library's path in it).
const LIBRARIES: [(&str, &str); 5] = [
    ("DLSS_SDK", "lib/Windows_x86_64/rel/nvngx_dlss.dll"),
    ("DLSS_SDK", "lib/Windows_x86_64/rel/nvngx_dlssd.dll"),
    ("FFX_SDK", "signedbin/amd_fidelityfx_loader_dx12.dll"),
    ("FFX_SDK", "signedbin/amd_fidelityfx_upscaler_dx12.dll"),
    // Microsoft's shader compiler: without it wgpu compiles with FXC, which
    // has no ray queries, and ray tracing, DDGI and path tracing are off on
    // every card (an RTX 4070, 2026-11-04). The Vulkan SDK carries it.
    ("VULKAN_SDK", "Bin/dxcompiler.dll"),
];

/// Their licences, likewise, and the name each is installed by.
const LICENCES: [(&str, &str, &str); 2] = [
    ("DLSS_SDK", "LICENSE.txt", "NVIDIA_DLSS_LICENSE.txt"),
    ("FFX_SDK", "docs/license.md", "AMD_FidelityFX_LICENSE.md"),
];

fn sdk(variable: &str) -> Result<PathBuf> {
    std::env::var_os(variable).map(PathBuf::from).with_context(|| format!("set {variable} to where that SDK is"))
}

/// Every file under `dir`, with its path from `dir` (`/` between folders).
fn walk(dir: &Path, under: &str, into: &mut Vec<(String, PathBuf)>) -> Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = if under.is_empty() { name } else { format!("{under}/{name}") };
        if entry.file_type()?.is_dir() {
            walk(&entry.path(), &path, into)?;
        } else {
            into.push((path, entry.path()));
        }
    }
    Ok(())
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

fn main() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().and_then(Path::parent).context("the repository's folder")?;
    let release = root.join("target").join("release");
    let pack = root.join("pack");
    let version = env!("CARGO_PKG_VERSION");
    let read = |path: &Path| std::fs::read(path).with_context(|| format!("reading {}", path.display()));

    let mut files: Vec<(Part, String, Vec<u8>)> = vec![(Part::Core, "dinput8.dll".to_owned(), read(&release.join("na_bridge.dll"))?)];
    for table in TABLES {
        files.push((Part::Core, format!("na_pack/{table}"), read(&pack.join(table))?));
    }
    let mut shaders = Vec::new();
    walk(&pack.join("shaders"), "", &mut shaders)?;
    for (path, file) in shaders {
        files.push((Part::Core, format!("na_pack/shaders/{path}"), read(&file)?));
    }
    for (variable, file) in LIBRARIES {
        let path = sdk(variable)?.join(file);
        let name = path.file_name().context("a library's name")?.to_string_lossy().into_owned();
        files.push((Part::Core, name, read(&path)?));
    }
    for (variable, file, name) in LICENCES {
        files.push((Part::Core, format!("na_pack/licenses/{name}"), read(&sdk(variable)?.join(file))?));
    }
    // The guide for mod makers and the example mod. Only what is in the
    // repository: a load order or a dump folder there would be a player's.
    let mut mods = Vec::new();
    walk(&root.join("mods"), "", &mut mods)?;
    for (path, file) in mods {
        if path.starts_with('_') || path == "load_order.txt" {
            continue;
        }
        files.push((Part::Core, format!("mods/{path}"), read(&file)?));
    }
    let installer = read(&release.join("na_installer.exe"))?;
    if payload::start(&installer).is_some() {
        bail!("target/release/na_installer.exe already carries files: build it again (cargo build --release -p na_installer)");
    }
    let out = release.join(format!("NieRAutomata-Remaster-Setup-{version}.exe"));
    let mut bytes = installer;
    let bare = bytes.len();
    let packed = payload::write(&mut bytes, version, &files)?;
    std::fs::write(&out, &bytes).with_context(|| format!("writing {}", out.display()))?;

    for part in Part::ALL {
        let (count, size) = files.iter().filter(|(p, _, _)| *p == part).fold((0, 0u64), |(n, s), (_, _, b)| (n + 1, s + b.len() as u64));
        println!("{:<7} {count:>3} files, {}", part.name(), megabytes(size));
    }
    println!("installer {} + files {} = {}", megabytes(bare as u64), megabytes(packed), megabytes(bytes.len() as u64));
    println!("wrote {}", out.display());
    Ok(())
}
