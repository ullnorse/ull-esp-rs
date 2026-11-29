include!("../build_support.rs");

fn main() {
    rerun_if_changed(&[
        "../../crates",
        "../../boards",
        "../../../ull-drivers-rs/ull-max30101/src",
    ]);
    export_firmware_identity();
    linker_be_nice();
    println!("cargo:rustc-link-arg=-Tlinkall.x");
}
