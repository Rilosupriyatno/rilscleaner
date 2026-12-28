/// Ukuran berbasis 1024 dengan satu desimal: `"512 B"`, `"1.5 GB"`.
pub fn human_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let units = ["KB", "MB", "GB", "TB", "PB", "EB"];
    let mut size = bytes as f64 / 1024.0;
    let mut unit = 0;
    // 1023.95 ke atas akan dibulatkan menjadi "1024.0", jadi naikkan satuan.
    while size >= 1023.95 && unit < units.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    format!("{size:.1} {}", units[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_base_1024_with_one_decimal() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1024), "1.0 KB");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3.0 GB");
    }

    #[test]
    fn rounding_never_shows_1024_of_a_unit() {
        assert_eq!(human_size(1024 * 1024 - 1), "1.0 MB");
        assert_eq!(human_size(u64::MAX), "16.0 EB");
    }
}
