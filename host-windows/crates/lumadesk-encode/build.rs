fn main() {
    println!("cargo:rerun-if-changed=src/nvenc_shim.c");
    println!("cargo:rerun-if-changed=vendor/nvEncodeAPI.h");

    cc::Build::new()
        .file("src/nvenc_shim.c")
        .include("vendor")
        .warnings(false)
        .compile("lumadesk_nvenc_shim");
}
