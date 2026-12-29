fn main() {
    println!("cargo:rerun-if-changed=src/windows.rc");
    println!("cargo:rerun-if-changed=src/cfbrouter.ico");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_resource::compile("src/windows.rc", embed_resource::NONE)
            .manifest_required()
            .expect("could not embed the Windows application icon");
    }
}
