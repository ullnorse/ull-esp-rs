include!("../build_support.rs");

fn main() {
    rerun_if_changed(&[
        "../../crates",
        "../../boards",
        "../../../ull-drivers-rs/ull-sht3x/src",
        "../../../ull-drivers-rs/ull-ssd1306/src",
    ]);
    export_firmware_identity();
    export_device_env();
    linker_be_nice();
    println!("cargo:rustc-link-arg=-Tlinkall.x");
}
