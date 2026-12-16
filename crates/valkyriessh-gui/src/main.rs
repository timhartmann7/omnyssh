// Release builds link as a Windows GUI binary, so launching the app never opens a
// console window alongside it. Debug builds keep the console for cargo output.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! ValkyrieSSH Desktop entry point — thin wrapper around `valkyriessh_gui::run`,
//! which lives in lib.rs so the Android/iOS targets can build the same wiring as a
//! library (issue #96 phase 3: one codebase, desktop + mobile).

fn main() {
    valkyriessh_gui::run();
}
