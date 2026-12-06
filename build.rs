fn main() {
    #[cfg(target_os = "windows")]
    {
        println!("cargo:rerun-if-changed=assets/gojo.rc");
        println!("cargo:rerun-if-changed=assets/gojo.ico");
        let _ = embed_resource::compile("assets/gojo.rc", embed_resource::NONE);
    }
}
