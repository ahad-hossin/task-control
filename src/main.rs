#![windows_subsystem = "windows"] // no console window; see `app::use_console`

fn main() {
    std::process::exit(taskcontrol::app::run());
}
