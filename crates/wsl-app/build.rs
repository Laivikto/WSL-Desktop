use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=ui");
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
    if let Some(install) = vswhere_install_path() {
        if let Some(found) = rc_in_msvc_root(&install.join("VC/Tools/MSVC")) {
            return Some(found);
        }
    }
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
                if let Some(found) = rc_in_msvc_root(&edition.path().join("VC/Tools/MSVC")) {
                    return Some(found);
                }
            }
        }
    }
    None
}

fn vswhere_install_path() -> Option<PathBuf> {
    let base = env::var_os("ProgramFiles(x86)").or_else(|| env::var_os("ProgramFiles"))?;
    let vswhere = PathBuf::from(base).join("Microsoft Visual Studio/Installer/vswhere.exe");
    if !vswhere.is_file() { return None; }
    let output = Command::new(vswhere)
        .args(["-latest", "-products", "*", "-property", "installationPath"])
        .output()
        .ok()?;
    if !output.status.success() { return None; }
    let path = String::from_utf8_lossy(&output.stdout).lines().next()?.trim().to_owned();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

fn rc_in_msvc_root(msvc: &std::path::Path) -> Option<String> {
    let mut versions: Vec<PathBuf> = std::fs::read_dir(msvc)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    versions.sort_by_cached_key(|path| {
        path.file_name()?
            .to_str()?
            .split('.')
            .map(str::parse::<u32>)
            .collect::<Result<Vec<_>, _>>()
            .ok()
    });
    for version in versions.into_iter().rev() {
        for host in ["Hostx64/x64", "Hostx64/x86", "Hostx86/x64", "Hostx86/x86"] {
            let candidate = version.join("bin").join(host).join("rc.exe");
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    None
}

fn scan_windows_sdk() -> Option<String> {
    let mut sdk_bins = Vec::new();
    let mut push_bin = |path: PathBuf| {
        if !sdk_bins.contains(&path) { sdk_bins.push(path); }
    };
    if let Some(dir) = env::var_os("WindowsSdkDir").filter(|v| !v.is_empty()) {
        push_bin(PathBuf::from(dir).join("bin"));
    }
    for key in [
        r"HKLM\SOFTWARE\Microsoft\Windows Kits\Installed Roots",
        r"HKLM\SOFTWARE\WOW6432Node\Microsoft\Windows Kits\Installed Roots",
    ] {
        if let Some(root) = registry_kits_root(key) {
            push_bin(root.join("bin"));
        }
    }
    for var in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Some(root) = env::var_os(var) {
            push_bin(PathBuf::from(root).join("Windows Kits/10/bin"));
        }
    }
    for sdk in sdk_bins {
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

fn registry_kits_root(key: &str) -> Option<PathBuf> {
    let system_root = env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let reg = PathBuf::from(system_root).join("System32/reg.exe");
    let output = Command::new(reg).args(["query", key, "/v", "KitsRoot10"]).output().ok()?;
    if !output.status.success() { return None; }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout.lines().find_map(|line| {
        let (_, rest) = line.split_once("KitsRoot10")?;
        let (_, value) = rest
            .split_once("REG_EXPAND_SZ")
            .or_else(|| rest.split_once("REG_SZ"))?;
        let path = value.trim();
        (!path.is_empty()).then(|| PathBuf::from(path))
    })
}

fn which(program: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path).map(|folder| folder.join(program)).find(|candidate| candidate.is_file())
}
