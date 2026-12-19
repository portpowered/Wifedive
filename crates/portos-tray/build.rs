//! Gives `portos-tray.exe` the Port OS icon (`assets/brand/portos.ico`) and the build stamp the
//! settings page shows (`build/stamp.rs`).

include!("build/icon_res.rs");
include!("build/stamp.rs");

fn main() {
    let ico = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/brand/portos.ico");
    embed_icon("portos-tray", &ico);
    build_stamp();
}
