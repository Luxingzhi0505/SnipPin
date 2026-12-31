fn main() {
    println!("cargo:rerun-if-changed=snippin.ico");
    winresource::WindowsResource::new()
        .set_icon("snippin.ico")
        .compile()
        .expect("failed to compile application icon");
}
