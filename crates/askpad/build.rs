//! Puts the icon and the version into the program for Windows.

fn main() {
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    println!("cargo:rerun-if-env-changed=ASKPAD_VERSION");
    #[cfg(windows)]
    embed();
}

#[cfg(windows)]
fn embed() {
    use winresource::{VersionInfo, WindowsResource};

    let mut resource = WindowsResource::new();
    resource.set_icon("../../assets/icon.ico");
    // Like `askpad_core::VERSION`: releases do not use the version in `Cargo.toml`.
    if let Ok(version) = std::env::var("ASKPAD_VERSION") {
        let parts = version.split('.').map(|part| part.parse().unwrap_or(0));
        let number = parts
            .chain(std::iter::repeat(0))
            .take(4)
            .fold(0, |number: u64, part: u64| (number << 16) | part);
        resource
            .set("FileVersion", &version)
            .set("ProductVersion", &version)
            .set_version_info(VersionInfo::FILEVERSION, number)
            .set_version_info(VersionInfo::PRODUCTVERSION, number);
    }
    resource
        .compile_for("askpad")
        .expect("the icon can be added to the program");
}
