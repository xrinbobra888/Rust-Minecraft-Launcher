// GUI subsystem unconditionally: this is a windowed egui app, so the
// black console window must never appear next to it - including in
// debug builds (`cargo tauri dev`), where the exe previously opened
// a console window of its own. In-app logs live in the Console tab.
#![windows_subsystem = "windows"]

//! Default binary: native egui launcher (see `app_lib::native_ui`).
//! Run with `--tauri` to open the legacy web frontend instead.

fn main() {
    app_lib::run();
}
