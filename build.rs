fn main() {
    println!("cargo:rerun-if-changed=native/jpeg.c");
    cc::Build::new().file("native/jpeg.c").warnings(true).compile("astra_jpeg");
    println!("cargo:rustc-link-lib=jpeg");
}
