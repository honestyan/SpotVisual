fn main() {
    println!("cargo:rerun-if-changed=../../packaging/spotvisual.ico");
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon("../../packaging/spotvisual.ico")
        .compile()
        .expect("icon resource");
}
