use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=assets/wsl.png");
    println!("cargo:rerun-if-changed=translations");
    slint_build::compile_with_config(
        "ui/main.slint",
        slint_build::CompilerConfiguration::new()
            .with_style("fluent".into())
            .with_bundled_translations("translations")
            .with_default_translation_context(slint_build::DefaultTranslationContext::None)
            .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles),
    )
    .expect("compile WSL Desktop UI");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    println!("cargo:rerun-if-changed=icon.rc");
    println!("cargo:rerun-if-changed=assets/wsl.ico");
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo output directory"));
    let (compiler, arguments, resource) = match env::var("CARGO_CFG_TARGET_ENV").as_deref() {
        Ok("gnu") => {
            let resource = output.join("wsl-icon.o");
            ("windres".to_owned(), vec!["-O".to_owned(), "coff".to_owned(), "icon.rc".to_owned(), "-o".to_owned()], resource)
        }
        Ok("msvc") => {
            let resource = output.join("wsl-icon.res");
            let compiler = find_rc().unwrap_or_else(|| {
                panic!(
                    "cannot locate rc.exe. Install the Visual C++ build tools and the Windows SDK, \
                     or run `cargo build` from a Developer Command Prompt. \
                     The GNU target (default here) needs windres instead."
                )
            });
            (compiler, vec!["/nologo".to_owned(), "/fo".to_owned()], resource)
        }
        _ => return,
    };
    let mut command = Command::new(&compiler);
    command.args(arguments).arg(&resource);
    if compiler.to_ascii_lowercase().ends_with("rc.exe") {
        command.arg("icon.rc");
    }
    let status = command.status().unwrap_or_else(|error| panic!("run {compiler}: {error}"));
    assert!(status.success(), "{compiler} failed to compile the Windows icon");
    println!("cargo:rustc-link-arg-bins={}", resource.display());
}

/// Locate `rc.exe` without requiring the caller to run `vcvars64.bat` first.
///
/// A plain PowerShell prompt has no MSVC environment, so the previous
/// hard-coded `rc.exe` lookup panicked on every `cargo build` there. Cargo
/// itself records the linker path, and the Windows SDK can also be found
/// through its registry key; both are tried before giving up.
fn find_rc() -> Option<String> {
    // 1. `rc.exe` may already be on PATH (developer prompt or `vcvars64.bat`).
    if which("rc.exe").is_some() { return Some("rc.exe".to_owned()); }

    // 2. Cargo passes the full path of `link.exe`; `rc.exe` sits beside it in
    //    the MSVC toolchain, under `<version>/bin/Host<arch>/<target-arch>/`.
    for key in ["CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER", "RUSTC_LINKER", "CARGO_LINKER"] {
        if let Some(linker) = env::var_os(key) {
            let linker = PathBuf::from(linker);
            if let Some(found) = rc_beside(&linker) { return Some(found); }
        }
    }
    if let Ok(linker) = env::var("RUSTFLAGS") {
        if let Some(path) = linker.split_whitespace().find_map(|part| part.strip_prefix("-Clinker=")) {
            if let Some(found) = rc_beside(std::path::Path::new(path)) { return Some(found); }
        }
    }

    // 3. Walk the installed MSVC toolchains directly.
    if let Some(found) = scan_msvc_toolchains() { return Some(found); }

    // 4. Windows SDK bin directory, where `rc.exe` normally lives.
    scan_windows_sdk()
}

fn rc_beside(linker: &std::path::Path) -> Option<String> {
    let folder = linker.parent()?;
    let candidate = folder.join("rc.exe");
    candidate.is_file().then(|| candidate.to_string_lossy().into_owned())
}

fn scan_msvc_toolchains() -> Option<String> {
    let roots = [
        env::var_os("ProgramFiles(x86)").map(PathBuf::from).map(|path| path.join("Microsoft Visual Studio")),
        env::var_os("ProgramFiles").map(PathBuf::from).map(|path| path.join("Microsoft Visual Studio")),
    ];
    for root in roots.into_iter().flatten() {
        // Visual Studio/<year>/<edition>/VC/Tools/MSVC/<version>/bin/Hostx64/x64/rc.exe
        let Ok(years) = std::fs::read_dir(&root) else { continue };
        for year in years.flatten() {
            let Ok(editions) = std::fs::read_dir(year.path()) else { continue };
            for edition in editions.flatten() {
                let msvc = edition.path().join("VC/Tools/MSVC");
                let Ok(versions) = std::fs::read_dir(&msvc) else { continue };
                for version in versions.flatten() {
                    for host in ["Hostx64/x64", "Hostx64/x86", "Hostx86/x64", "Hostx86/x86"] {
                        let candidate = version.path().join("bin").join(host).join("rc.exe");
                        if candidate.is_file() { return Some(candidate.to_string_lossy().into_owned()); }
                    }
                }
            }
        }
    }
    None
}

fn scan_windows_sdk() -> Option<String> {
    let roots = [
        env::var_os("ProgramFiles(x86)").map(PathBuf::from),
        env::var_os("ProgramFiles").map(PathBuf::from),
    ];
    for root in roots.into_iter().flatten() {
        let sdk = root.join("Windows Kits/10/bin");
        let Ok(versions) = std::fs::read_dir(&sdk) else { continue };
        let mut candidates: Vec<PathBuf> = versions.flatten().map(|entry| entry.path()).collect();
        candidates.sort_by_cached_key(|path| {
            path.file_name()?.to_str()?.split('.').map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>().ok()
        });
        for version in candidates.into_iter().rev() {
            let arches = if env::var("HOST").is_ok_and(|host| host.starts_with("aarch64")) {
                ["arm64", "x64", "x86"]
            } else {
                ["x64", "x86", "arm64"]
            };
            for arch in arches {
                let candidate = version.join(arch).join("rc.exe");
                if candidate.is_file() { return Some(candidate.to_string_lossy().into_owned()); }
            }
        }
    }
    None
}

fn which(program: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path).map(|folder| folder.join(program)).find(|candidate| candidate.is_file())
}
