#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod dither;
mod mpv;
mod proxy;
mod theme;
mod url;
mod win;
mod ytdlp;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([980.0, 620.0])
            .with_min_inner_size([780.0, 540.0])
            .with_decorations(false)
            .with_title("yt-guest - anonymous youtube viewer (by markusator)"),
        vsync: true,
        ..Default::default()
    };

    eframe::run_native(
        "yt-guest",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}
