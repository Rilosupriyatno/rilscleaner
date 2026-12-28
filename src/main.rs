struct App;

impl eframe::App for App {
    fn update(&mut self, ctx: &eframe::egui::Context, _frame: &mut eframe::Frame) {
        eframe::egui::CentralPanel::default().show(ctx, |_| {});
    }
}

fn main() -> eframe::Result {
    eframe::run_native(
        "RilsCleaner",
        eframe::NativeOptions::default(),
        Box::new(|_| Ok(Box::new(App))),
    )
}
