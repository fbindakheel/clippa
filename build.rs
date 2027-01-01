fn main() {
    println!("cargo:rerun-if-changed=clippa.manifest");
    println!("cargo:rerun-if-changed=assets");
    _ = embed_resource::compile("assets/clippa.rc", embed_resource::NONE).manifest_required();
}
