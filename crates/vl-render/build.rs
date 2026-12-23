use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn main() {
    println!("cargo:rerun-if-changed=src/placebo_shim.c");
    println!("cargo:rerun-if-env-changed=WAYLAND_PROTOCOLS_DIR");
    if std::env::var_os("CARGO_FEATURE_PLACEBO_NATIVE").is_none() {
        return;
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }

    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR missing"));
    let viewporter_xml = find_viewporter_xml();
    let vp_header = out_dir.join("viewporter-client-protocol.h");
    let vp_code = out_dir.join("viewporter-protocol.c");

    let status = Command::new("wayland-scanner")
        .args(["client-header"])
        .arg(&viewporter_xml)
        .arg(&vp_header)
        .status()
        .unwrap_or_else(|err| {
            panic!("wayland-scanner is required to build vl-render (install libwayland-bin): {err}")
        });
    assert!(
        status.success(),
        "wayland-scanner client-header failed for {}",
        viewporter_xml.display()
    );

    let status = Command::new("wayland-scanner")
        .args(["private-code"])
        .arg(&viewporter_xml)
        .arg(&vp_code)
        .status()
        .unwrap_or_else(|err| {
            panic!("wayland-scanner is required to build vl-render (install libwayland-bin): {err}")
        });
    assert!(
        status.success(),
        "wayland-scanner private-code failed for {}",
        viewporter_xml.display()
    );

    let pkgs = ["libplacebo", "libavutil", "vulkan", "wayland-client"];
    let cflags_args: Vec<&str> = ["--cflags"].into_iter().chain(pkgs).collect();
    let cflags_out = pkg_config(&cflags_args);
    assert!(
        cflags_out.status.success(),
        "pkg-config --cflags failed: {}",
        String::from_utf8_lossy(&cflags_out.stderr)
    );

    let libs_args: Vec<&str> = ["--libs"].into_iter().chain(pkgs).collect();
    let libs_out = pkg_config(&libs_args);
    assert!(
        libs_out.status.success(),
        "pkg-config --libs failed: {}",
        String::from_utf8_lossy(&libs_out.stderr)
    );

    let mut build = cc::Build::new();
    build
        .file("src/placebo_shim.c")
        .file(&vp_code)
        .include(&out_dir)
        .std("c11");
    for flag in String::from_utf8_lossy(&cflags_out.stdout).split_whitespace() {
        build.flag(flag);
    }
    build.compile("vl_placebo_shim");

    for token in String::from_utf8_lossy(&libs_out.stdout).split_whitespace() {
        if let Some(dir) = token.strip_prefix("-L") {
            println!("cargo:rustc-link-search=native={dir}");
        } else if let Some(lib) = token.strip_prefix("-l") {
            println!("cargo:rustc-link-lib={lib}");
        }
    }
}

fn find_viewporter_xml() -> PathBuf {
    let relative = Path::new("stable/viewporter/viewporter.xml");
    let mut candidates = Vec::new();

    if let Some(dir) = std::env::var_os("WAYLAND_PROTOCOLS_DIR") {
        let dir = PathBuf::from(dir);
        if !dir.as_os_str().is_empty() {
            candidates.push(dir.join(relative));
        }
    }

    let pkgdatadir = pkg_config(&["--variable=pkgdatadir", "wayland-protocols"]);
    if pkgdatadir.status.success() {
        let dir = String::from_utf8_lossy(&pkgdatadir.stdout)
            .trim()
            .to_string();
        if !dir.is_empty() {
            candidates.push(PathBuf::from(dir).join(relative));
        }
    }

    candidates.push(Path::new("/usr/share/wayland-protocols").join(relative));
    candidates.push(Path::new("/usr/local/share/wayland-protocols").join(relative));

    if let Some(found) = candidates.iter().find(|path| path.is_file()) {
        return found.clone();
    }

    let searched = candidates
        .iter()
        .map(|path| format!("  - {}", path.display()))
        .collect::<Vec<_>>()
        .join("\n");
    panic!(
        "wayland-protocols viewporter.xml not found. Install the `wayland-protocols` package or set WAYLAND_PROTOCOLS_DIR to its data directory. Searched:\n{searched}"
    );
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
        "pkg-config or pkgconf is required to build vl-render{}",
        last_err.map(|err| format!(": {err}")).unwrap_or_default()
    );
}
