//! The build stamp `portos --version` shows (`../portos-tray/build/stamp.rs`).

include!("../portos-tray/build/stamp.rs");

fn main() {
    build_stamp();
}
