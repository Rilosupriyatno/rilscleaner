//! Mengenali file tersembunyi dan jenis file dari letak serta ekstensinya.

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileKind {
    Video,
    Audio,
    Image,
    Archive,
    DiskImage,
    BuildArtifact,
    Dependency,
    Log,
    Database,
    Document,
    Other,
}

impl FileKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Video => "Video",
            Self::Audio => "Audio",
            Self::Image => "Gambar",
            Self::Archive => "Arsip",
            Self::DiskImage => "Citra disk",
            Self::BuildArtifact => "Hasil build",
            Self::Dependency => "Dependensi",
            Self::Log => "Log",
            Self::Database => "Basis data",
            Self::Document => "Dokumen",
            Self::Other => "Lainnya",
        }
    }
}

/// Apakah `path` atau salah satu foldernya di bawah `root` tersembunyi, baik
/// karena namanya diawali titik maupun karena tanda dari sistem.
pub fn is_hidden(path: &Path, root: &Path) -> bool {
    path.ancestors()
        .take_while(|part| *part != root)
        .any(|part| has_dot_name(part) || has_hidden_flag(part))
}

fn has_dot_name(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."))
}

#[cfg(target_os = "macos")]
fn has_hidden_flag(path: &Path) -> bool {
    use std::os::macos::fs::MetadataExt;
    path.symlink_metadata()
        .is_ok_and(|meta| meta.st_flags() & libc::UF_HIDDEN != 0)
}

#[cfg(windows)]
fn has_hidden_flag(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM};
    // Akar drive selalu bertanda tersembunyi dan sistem.
    path.parent().is_some()
        && path.symlink_metadata().is_ok_and(|meta| {
            meta.file_attributes() & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0
        })
}

#[cfg(not(any(target_os = "macos", windows)))]
fn has_hidden_flag(_path: &Path) -> bool {
    false
}

/// Jenis file dari foldernya, lalu dari ekstensinya. Bila ada beberapa folder
/// yang dikenal, yang terluar menentukan.
pub fn kind_of(path: &Path) -> FileKind {
    let folders = path.parent().into_iter().flat_map(Path::components);
    folders
        .filter_map(|folder| kind_of_folder(folder.as_os_str().to_str()?))
        .next()
        .unwrap_or_else(|| kind_of_extension(path))
}

fn kind_of_folder(name: &str) -> Option<FileKind> {
    match name {
        "target" | "build" | "dist" | ".next" => Some(FileKind::BuildArtifact),
        "node_modules" | ".venv" | "venv" | "Pods" => Some(FileKind::Dependency),
        _ => None,
    }
}

fn kind_of_extension(path: &Path) -> FileKind {
    let extension = path.extension().unwrap_or_default().to_string_lossy();
    match extension.to_ascii_lowercase().as_str() {
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "m4v" | "wmv" | "flv" | "mpg" | "mpeg" | "3gp" => {
            FileKind::Video
        }
        "mp3" | "wav" | "flac" | "m4a" | "aac" | "ogg" | "opus" | "wma" | "aiff" | "aif" => {
            FileKind::Audio
        }
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "heic" | "heif" | "tif" | "tiff" | "bmp"
        | "svg" | "psd" | "raw" | "dng" | "cr2" | "nef" | "arw" => FileKind::Image,
        "zip" | "gz" | "tgz" | "tar" | "bz2" | "xz" | "zst" | "7z" | "rar" => FileKind::Archive,
        "dmg" | "iso" | "img" | "vhd" | "vhdx" | "vmdk" | "vdi" | "qcow2" => FileKind::DiskImage,
        "log" => FileKind::Log,
        "sqlite" | "sqlite3" | "db" | "db3" | "mdb" | "accdb" => FileKind::Database,
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp"
        | "txt" | "md" | "rtf" | "csv" | "epub" | "pages" | "numbers" | "key" => FileKind::Document,
        _ => FileKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_dotfile_and_dotdir() {
        let root = Path::new("root");
        assert!(is_hidden(Path::new("root/.cache/a.bin"), root));
        assert!(is_hidden(Path::new("root/.x"), root));
        assert!(!is_hidden(Path::new("root/a.bin"), root));
    }

    /// Yang dinilai hanya bagian di bawah folder yang dipilih user.
    #[test]
    fn hidden_root_does_not_hide_its_content() {
        let root = Path::new("home/.cache");
        assert!(!is_hidden(Path::new("home/.cache/a.bin"), root));
        assert!(is_hidden(Path::new("home/.cache/.a"), root));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn hidden_by_macos_flag() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Library");
        let file = folder.join("a.bin");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(&file, "x").unwrap();
        assert!(!is_hidden(&file, dir.path()));

        let name = std::ffi::CString::new(folder.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::chflags(name.as_ptr(), libc::UF_HIDDEN) }, 0);
        assert!(is_hidden(&folder, dir.path()));
        assert!(is_hidden(&file, dir.path()));
        assert!(!is_hidden(&file, &folder));
    }

    #[test]
    fn kind_by_folder_beats_ext() {
        for (path, kind) in [
            ("p/target/debug/app", FileKind::BuildArtifact),
            ("p/.next/cache/a.zip", FileKind::BuildArtifact),
            ("p/node_modules/x/y.js", FileKind::Dependency),
            ("p/.venv/lib/a.zip", FileKind::Dependency),
            ("a.mp4", FileKind::Video),
            ("A.MP4", FileKind::Video),
            ("a.mp3", FileKind::Audio),
            ("a.png", FileKind::Image),
            ("a.dmg", FileKind::DiskImage),
            ("a.iso", FileKind::DiskImage),
            ("a.zip", FileKind::Archive),
            ("a.tar.gz", FileKind::Archive),
            ("a.sqlite", FileKind::Database),
            ("a.log", FileKind::Log),
            ("a.pdf", FileKind::Document),
            ("a.xyz", FileKind::Other),
            ("tanpa-ekstensi", FileKind::Other),
        ] {
            assert_eq!(kind_of(Path::new(path)), kind, "{path}");
        }
    }

    #[test]
    fn outermost_known_folder_decides() {
        let dependency = Path::new("p/node_modules/x/dist/y.js");
        assert_eq!(kind_of(dependency), FileKind::Dependency);
        let build = Path::new("p/.next/standalone/node_modules/y.js");
        assert_eq!(kind_of(build), FileKind::BuildArtifact);
    }

    #[test]
    fn folder_names_match_whole_and_only_as_parent() {
        assert_eq!(kind_of(Path::new("p/build")), FileKind::Other);
        assert_eq!(kind_of(Path::new("p/my-build/a.mp4")), FileKind::Video);
    }
}
