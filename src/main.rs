#![cfg_attr(not(test), windows_subsystem = "windows")]

mod monitor;
mod ui;

fn main() {
    ui::run();
}
