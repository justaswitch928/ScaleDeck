#[cfg(windows)]
fn main() {
    use image::imageops::FilterType;
    use std::path::PathBuf;

    println!("cargo:rerun-if-changed=assets/icon.jpg");
    let icon = image::open("assets/icon.jpg")
        .expect("failed to load assets/icon.jpg")
        .resize_exact(256, 256, FilterType::Lanczos3);
    let icon_path =
        PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR is not set")).join("icon.ico");
    icon.save_with_format(&icon_path, image::ImageFormat::Ico)
        .expect("failed to save icon.ico");
    winresource::WindowsResource::new()
        .set_icon(icon_path.to_str().expect("icon path is not valid UTF-8"))
        .compile()
        .expect("failed to embed Windows icon");
}

#[cfg(not(windows))]
fn main() {}
