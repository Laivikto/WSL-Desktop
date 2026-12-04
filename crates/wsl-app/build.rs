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
            ("windres", vec!["-O", "coff", "icon.rc", "-o"], resource)
        }
        Ok("msvc") => {
            let resource = output.join("wsl-icon.res");
            ("rc.exe", vec!["/nologo", "/fo"], resource)
        }
        _ => return,
    };
    let mut command = Command::new(compiler);
    command.args(arguments).arg(&resource);
    if compiler == "rc.exe" {
        command.arg("icon.rc");
    }
    let status = command.status().unwrap_or_else(|error| panic!("run {compiler}: {error}"));
    assert!(status.success(), "{compiler} failed to compile the Windows icon");
    println!("cargo:rustc-link-arg-bins={}", resource.display());
}
