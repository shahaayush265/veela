use std::path::Path;
use std::process::{Command, Output};

fn main() {
    println!("cargo:rerun-if-changed=src/ass_shim.c");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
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
    apply_cflags(&mut build, &String::from_utf8_lossy(&cflags.stdout));
    build.compile("vl_ass_shim");

    emit_link_flags(&String::from_utf8_lossy(&libs.stdout));
}

fn split_shell_tokens(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut quote_char = '\0';

    for ch in raw.chars() {
        if in_quotes {
            if ch == quote_char {
                in_quotes = false;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            in_quotes = true;
            quote_char = ch;
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn apply_define(build: &mut cc::Build, def: &str) {
    if let Some((k, v)) = def.split_once('=') {
        build.define(k, v);
    } else if !def.is_empty() {
        build.define(def, None);
    }
}

fn apply_cflags(build: &mut cc::Build, stdout: &str) {
    let tokens = split_shell_tokens(stdout);
    let mut i = 0;
    while i < tokens.len() {
        let tok = &tokens[i];
        if tok == "-I" || tok == "/I" {
            if let Some(dir) = tokens.get(i + 1) {
                build.include(dir);
                i += 2;
                continue;
            }
        } else if let Some(dir) = tok.strip_prefix("-I").or_else(|| tok.strip_prefix("/I")) {
            if !dir.is_empty() {
                build.include(dir);
                i += 1;
                continue;
            }
        } else if tok == "-D" || tok == "/D" {
            if let Some(def) = tokens.get(i + 1) {
                apply_define(build, def);
                i += 2;
                continue;
            }
        } else if let Some(def) = tok.strip_prefix("-D").or_else(|| tok.strip_prefix("/D")) {
            if !def.is_empty() {
                apply_define(build, def);
                i += 1;
                continue;
            }
        } else if tok == "-isystem"
            && let Some(dir) = tokens.get(i + 1)
        {
            build.include(dir);
            i += 2;
            continue;
        }
        build.flag(tok);
        i += 1;
    }
}

fn emit_link_flags(stdout: &str) {
    let tokens = split_shell_tokens(stdout);
    let mut i = 0;
    while i < tokens.len() {
        let tok = &tokens[i];
        if tok == "-L" {
            if let Some(dir) = tokens.get(i + 1) {
                println!("cargo:rustc-link-search=native={dir}");
                i += 2;
                continue;
            }
        } else if let Some(dir) = tok
            .strip_prefix("-L")
            .or_else(|| tok.strip_prefix("/LIBPATH:"))
            .or_else(|| tok.strip_prefix("-LIBPATH:"))
        {
            if !dir.is_empty() {
                println!("cargo:rustc-link-search=native={dir}");
            }
        } else if tok == "-l" {
            if let Some(lib) = tokens.get(i + 1) {
                println!("cargo:rustc-link-lib={lib}");
                i += 2;
                continue;
            }
        } else if let Some(lib) = tok.strip_prefix("-l") {
            if !lib.is_empty() {
                println!("cargo:rustc-link-lib={lib}");
            }
        } else if tok.to_ascii_lowercase().ends_with(".lib") {
            let path = Path::new(tok);
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                println!("cargo:rustc-link-search=native={}", parent.display());
            }
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                println!("cargo:rustc-link-lib={stem}");
            }
        }
        i += 1;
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
