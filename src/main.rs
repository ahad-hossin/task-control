#![windows_subsystem = "windows"] // no console window; see `app::use_console`

fn main() {
    taskcontrol::app::leave(taskcontrol::app::run())
}
