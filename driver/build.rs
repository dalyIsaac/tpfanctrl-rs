fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    for arg in [
        "/DRIVER",
        "/SUBSYSTEM:NATIVE",
        "/ENTRY:driver_entry",
        "/NODEFAULTLIB",
        "/DYNAMICBASE",
        "/NXCOMPAT",
        // Kernel images must carry a valid checksum.
        "/RELEASE",
    ] {
        println!("cargo::rustc-link-arg-bins={arg}");
    }
}
