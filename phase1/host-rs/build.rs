fn main() {
    // Host version string is intentionally fixed by PROTOCOL.md §8.
    println!("cargo:rerun-if-changed=build.rs");
}
