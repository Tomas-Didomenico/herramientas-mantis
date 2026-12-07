fn main() {
    println!("cargo:rerun-if-changed=assets/mantis-toolbox.ico");
    winresource::WindowsResource::new().set_icon("assets/mantis-toolbox.ico").compile().expect("no se pudo incrustar el icono");
}
