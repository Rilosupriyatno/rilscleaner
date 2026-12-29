// Tanpa jendela konsol pada build release di Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

const ICON: &[u8] = include_bytes!("../assets/icon.png");

fn main() -> eframe::Result<()> {
    rilscleaner::gui::run(ICON)
}

#[cfg(test)]
mod tests {
    #[test]
    fn window_icon_decodes() {
        let icon = eframe::icon_data::from_png_bytes(super::ICON).unwrap();
        assert_eq!((icon.width, icon.height), (1024, 1024));
    }
}
