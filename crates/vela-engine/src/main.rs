#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let exit_code = vela_engine::run_engine_entry(&args, false, false);
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
}
