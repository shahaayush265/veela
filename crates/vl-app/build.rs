fn main() {
    println!("cargo:rerun-if-changed=../../packaging/windows/veela.rc");
    #[cfg(target_os = "windows")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("../../packaging/windows/veela.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("failed to compile Windows VERSIONINFO resource");
    }
}
