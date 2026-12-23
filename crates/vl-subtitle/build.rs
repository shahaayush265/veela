use std::process::{Command, Output};

fn main() {
    println!("cargo:rerun-if-changed=src/ass_shim.c");
    if std::env::var_os("CARGO_FEATURE_LIBASS_NATIVE").is_none() {
        return;
    }

    let cflags = pkg_config(&["--cflags", "libass"]);
    assert!(
        cflags.status.success(),
        "pkg-config --cflags libass failed: {}",
        String::from_utf8_lossy(&cflags.stderr)
    );

    let libs = pkg_config(&["--libs", "libass"]);
    assert!(
        libs.status.success(),
        "pkg-config --libs libass failed: {}",
        String::from_utf8_lossy(&libs.stderr)
    );

    let mut build = cc::Build::new();
    build.file("src/ass_shim.c").std("c11");
    for flag in String::from_utf8_lossy(&cflags.stdout).split_whitespace() {
        build.flag(flag);
    }
    build.compile("vl_ass_shim");

    for token in String::from_utf8_lossy(&libs.stdout).split_whitespace() {
        if let Some(dir) = token.strip_prefix("-L") {
            println!("cargo:rustc-link-search=native={dir}");
        } else if let Some(lib) = token.strip_prefix("-l") {
            println!("cargo:rustc-link-lib={lib}");
        }
    }
}

fn pkg_config(args: &[&str]) -> Output {
    let mut candidates = Vec::new();
    if let Ok(bin) = std::env::var("PKG_CONFIG")
        && !bin.is_empty()
    {
        candidates.push(bin);
    }
    for bin in ["pkg-config", "pkgconf"] {
        if !candidates.iter().any(|candidate| candidate.as_str() == bin) {
            candidates.push(bin.to_string());
        }
    }

    let mut last_err = None;
    for bin in &candidates {
        match Command::new(bin).args(args).output() {
            Ok(out) => return out,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => last_err = Some(err),
            Err(err) => panic!("failed to run `{bin}`: {err}"),
        }
    }
    panic!(
        "pkg-config or pkgconf is required to build vl-subtitle{}",
        last_err.map(|err| format!(": {err}")).unwrap_or_default()
    );
}
