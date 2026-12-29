//! Daftar aplikasi terpasang, sisa filenya, dan sisa aplikasi yang sudah
//! dihapus.
//!
//! Dua arah kehati-hatian: `is_leftover_of` hanya cocok bila persis, karena
//! salah cocok berarti menghapus data aplikasi lain. Sebaliknya, sisa yatim
//! menyisihkan semua yang mungkin masih berhubungan dengan aplikasi terpasang.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use anyhow::{Context, bail};

use crate::procs::ProcInfo;
use crate::safety::{is_protected_path, normalize};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstalledApp {
    pub name: String,
    /// Bundle id (macOS), nama file `.desktop` (Linux); kosong di Windows.
    pub id: Option<String>,
    /// Bundle, folder, atau file program; kosong bila tidak diketahui.
    pub location: PathBuf,
    /// `location` hanya ditebak dari perintah uninstall, ikon, atau `Exec`.
    /// Tebakan bisa menunjuk aplikasi induk (Chrome, Steam), jadi tidak pernah
    /// dihapus, dan hanya proses yang programnya persis sama yang dicocokkan.
    pub location_derived: bool,
    pub uninstaller: Option<String>,
    /// Selalu 0 dari `list_apps`; diisi pemanggil di thread latar.
    pub size: u64,
}

/// Sisa yang tampaknya milik aplikasi yang sudah tidak terpasang. Ini
/// perkiraan, jadi jangan dicentang secara bawaan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrphanLeftover {
    pub path: PathBuf,
    /// Selalu 0 dari `find_orphan_leftovers`; diisi pemanggil.
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// Nama yang terlalu umum untuk menunjuk satu aplikasi.
const GENERIC_NAMES: &[&str] = &[
    "agent",
    "app",
    "application",
    "applications",
    "apps",
    "backup",
    "cache",
    "caches",
    "client",
    "common",
    "config",
    "crashpad",
    "data",
    "databases",
    "default",
    "desktop",
    "electron",
    "extension",
    "github",
    "gitlab",
    "helper",
    "installer",
    "launcher",
    "local",
    "logs",
    "macos",
    "plugins",
    "service",
    "settings",
    "setup",
    "shared",
    "storage",
    "support",
    "uninstall",
    "uninstaller",
    "update",
    "updater",
    "user",
];

/// Folder vendor dipakai bersama banyak produknya, jadi tidak pernah dianggap
/// milik satu aplikasi; hanya isinya yang dicocokkan.
const SHARED_VENDORS: &[&str] = &[
    "adobe",
    "amazon",
    "apple",
    "autodesk",
    "facebook",
    "google",
    "intel",
    "jetbrains",
    "microsoft",
    "mozilla",
    "nvidia",
    "nvidia corporation",
    "oracle",
    "samsung",
    "tencent",
];

/// Penanda komponen vendor yang dipakai bersama semua produknya.
const SHARED_COMPONENTS: &[&str] = &[
    "update",
    "keystone",
    "shared",
    "syncreporter",
    "oneauth",
    "entrabroker",
];

/// Kata yang lazim di nama aplikasi, jadi tidak menunjuk satu produk.
const COMMON_WORDS: &[&str] = &[
    "and",
    "audio",
    "background",
    "browser",
    "chat",
    "cloud",
    "code",
    "community",
    "control",
    "disk",
    "docs",
    "documents",
    "download",
    "downloads",
    "edition",
    "editor",
    "file",
    "files",
    "for",
    "free",
    "game",
    "games",
    "image",
    "linux",
    "mail",
    "manager",
    "media",
    "messenger",
    "mini",
    "monitor",
    "music",
    "new",
    "office",
    "open",
    "photo",
    "photos",
    "pictures",
    "player",
    "pro",
    "professional",
    "reader",
    "remote",
    "runtime",
    "sdk",
    "server",
    "software",
    "studio",
    "system",
    "team",
    "terminal",
    "text",
    "the",
    "tool",
    "tools",
    "version",
    "video",
    "videos",
    "viewer",
    "visual",
    "web",
    "windows",
    "with",
];

/// Milik sistem operasi atau pustaka yang dipakai banyak aplikasi.
const SYSTEM_ENTRIES: &[&str] = &[
    ".cfusertextencoding",
    ".ds_store",
    ".localized",
    "desktop.ini",
    // macOS
    "addressbook",
    "animoji",
    "app store",
    "appanalytics",
    "appsubscriptions",
    "appsubscriptionsconfiguration",
    "askpermissiond",
    "assistant",
    "audio",
    "audiounitcache",
    "baseband",
    "btserver",
    "byhost",
    "callhistorydb",
    "callhistorytransactions",
    "categories",
    "clouddocs",
    "cloudkit",
    "colorsync",
    "contactsd",
    "controlcenter",
    "coresimulator",
    "crashreporter",
    "desktop pictures",
    "diagnosticreports",
    "differentialprivacy",
    "directoryservice",
    "diskimages",
    "executorchcoreml",
    "familycircle",
    "familycircled",
    "fileprovider",
    "gamekit",
    "geoservices",
    "homeenergyd",
    "icdd",
    "icloud",
    "icloudmailagent",
    "identityservicesd",
    "ilifemediabrowser",
    "intelligenceflow",
    "jetpackcache",
    "knowledge",
    "livefsd",
    "locationaccessstored",
    "logging",
    "mbuseragent",
    "networkserviceproxy",
    "no_backup",
    "opendirectory",
    "passkit",
    "privacypreservingmeasurement",
    "proapps",
    "remote-configuration",
    "script editor",
    "sesstorage",
    "sirittsservice",
    "ssu",
    "syncservices",
    "systemconfiguration",
    "temporaryitems",
    "tipsd",
    "webpush",
    "xsan",
    // Windows
    "amd",
    "application data",
    "comms",
    "connecteddevicesplatform",
    "crashdumps",
    "d3dscache",
    "diagnostics",
    "documents",
    "elevateddiagnostics",
    "history",
    "inetcache",
    "package cache",
    "packages",
    "peerdistrepub",
    "placeholdertilelogofolder",
    "programs",
    "publishers",
    "realtek",
    "regid.1991-06.com.microsoft",
    "softwaredistribution",
    "squirreltemp",
    "ssh",
    "start menu",
    "temp",
    "templates",
    "temporary internet files",
    "usoprivate",
    "usoshared",
    "virtualstore",
    "windows",
    "windowsapps",
    "windowsholographicdevices",
    // Linux
    "autostart",
    "backgrounds",
    "bash-completion",
    "cinnamon",
    "dbus-1",
    "dconf",
    "environment.d",
    "evolution",
    "fcitx",
    "fcitx5",
    "flatpak",
    "folks",
    "fontconfig",
    "fonts",
    "glib-2.0",
    "gnome",
    "goa-1.0",
    "gstreamer-1.0",
    "gtk-2.0",
    "gtk-3.0",
    "gtk-4.0",
    "gvfs-metadata",
    "ibus",
    "icons",
    "kde",
    "kde.org",
    "kdedefaults",
    "keyrings",
    "kscreen",
    "kwalletd",
    "lightdm",
    "man",
    "menus",
    "mesa_shader_cache",
    "mesa_shader_cache_db",
    "mime",
    "nautilus",
    "pipewire",
    "pulse",
    "sddm",
    "snap",
    "sounds",
    "systemd",
    "themes",
    "thumbnails",
    "tracker3",
    "trash",
    "vulkan",
    "wireplumber",
    "x11",
    "xdg-desktop-portal",
    "xfce4",
    "xorg",
    // Pustaka dan cache alat dev yang dipakai bersama
    ".wrangler",
    "chromium-browser-snapshots",
    "com.facebook.family",
    "com.firebase.firinstallations",
    "com.plausiblelabs.crashreporter.data",
    "firebase-heartbeat",
    "go-build",
    "google-heartbeat-storage",
    "google-sdks-events",
    "homebrew",
    "io.sentry",
    "jna",
    "ms-playwright",
    "node-gyp",
    "pip",
    "python",
    "sentrycrash",
    "typescript",
];

const SYSTEM_PREFIXES: &[&str] = &[
    ".globalpreferences",
    ".siri",
    "gnome-",
    "homebrew.mxcl.",
    "is.workflow.", // Shortcuts, dari sebelum dibeli Apple
    "org.cups.",
    "org.freedesktop.",
    "org.gnome.",
    "org.kde.",
    "org.sparkle-project.",
    "plasma-",
    "systemgroup.",
];

/// Aplikasi terpasang, urut nama. `size` belum dihitung.
pub fn list_apps() -> Vec<InstalledApp> {
    let mut apps = platform_apps();
    let mut seen = HashSet::new();
    apps.retain(|a| seen.insert((a.name.clone(), a.id.clone(), a.location.clone())));
    drop_shared_guesses(&mut apps);
    apps.sort_by_cached_key(|a| (a.name.to_lowercase(), a.location.clone()));
    apps
}

#[cfg(target_os = "macos")]
fn platform_apps() -> Vec<InstalledApp> {
    let user = dirs::home_dir().map(|h| h.join("Applications"));
    [Some("/Applications".into()), user]
        .into_iter()
        .flatten()
        .flat_map(|dir: PathBuf| apps_in(&dir))
        .collect()
}

/// Bundle langsung di `dir` dan di dalam folder biasa satu tingkat di bawahnya
/// (mis. `Utilities` atau folder suite).
#[cfg(target_os = "macos")]
fn apps_in(dir: &Path) -> Vec<InstalledApp> {
    let is_bundle = |p: &Path| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"));
    children(dir)
        .into_iter()
        .flat_map(|p| {
            if is_bundle(&p) {
                vec![p]
            } else if is_real_dir(&p) {
                children(&p).into_iter().filter(|c| is_bundle(c)).collect()
            } else {
                Vec::new()
            }
        })
        // Safari di /Applications hanya link ke volume sistem.
        .filter(|p| {
            p.canonicalize()
                .is_ok_and(|real| !real.starts_with("/System"))
        })
        .filter_map(|location| {
            Some(InstalledApp {
                name: location.file_stem()?.to_string_lossy().into_owned(),
                id: bundle_string(&location, "CFBundleIdentifier"),
                location,
                ..Default::default()
            })
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn bundle_string(bundle: &Path, key: &str) -> Option<String> {
    let info = [
        bundle.join("Contents/Info.plist"),
        bundle.join("Info.plist"),
    ]
    .into_iter()
    .chain(
        // Aplikasi iPhone/iPad menyimpan bundle aslinya di `Wrapper`.
        children(&bundle.join("Wrapper"))
            .into_iter()
            .map(|p| p.join("Info.plist")),
    )
    .find(|p| p.is_file())?;
    let info = plist::Value::from_file(info).ok()?;
    let value = info.as_dictionary()?.get(key)?.as_string()?.trim();
    (!value.is_empty()).then(|| value.to_string())
}

#[cfg(windows)]
fn platform_apps() -> Vec<InstalledApp> {
    use winreg::enums::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
    };
    const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
    // Aplikasi 32-bit terdaftar di tampilan registry yang terpisah.
    let views = [
        (HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY),
        (HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY),
        (HKEY_CURRENT_USER, 0),
    ];
    let mut apps = Vec::new();
    for (root, view) in views {
        let root = winreg::RegKey::predef(root);
        let Ok(list) = root.open_subkey_with_flags(UNINSTALL, KEY_READ | view) else {
            continue;
        };
        for key in list.enum_keys().flatten() {
            let Ok(key) = list.open_subkey_with_flags(&key, KEY_READ | view) else {
                continue;
            };
            let component = key
                .get_value::<u32, _>("SystemComponent")
                .is_ok_and(|v| v == 1);
            apps.extend(registry_app(
                |name| key.get_value::<String, _>(name).ok(),
                component,
            ));
        }
    }
    apps
}

/// Aplikasi dari nilai teks satu kunci `Uninstall`. Komponen dan pembaruan
/// dilewati karena juga tidak tampil di daftar aplikasi Windows.
#[cfg(any(windows, test))]
fn registry_app(
    value: impl Fn(&str) -> Option<String>,
    system_component: bool,
) -> Option<InstalledApp> {
    let text = |key: &str| {
        let value = value(key)?.trim().to_string();
        (!value.is_empty()).then_some(value)
    };
    if system_component || text("ParentKeyName").is_some() {
        return None;
    }
    let name = text("DisplayName")?;
    let uninstaller = text("UninstallString");
    let usable = |l: &PathBuf| !cfg!(windows) || is_protected_path(l).is_none();
    let recorded = text("InstallLocation")
        .map(|l| l.trim_matches('"').trim().to_string())
        .filter(|l| is_own_folder(&windows_parts(l)))
        .map(PathBuf::from)
        .filter(usable);
    let guess = || {
        let command = uninstaller.as_deref().unwrap_or_default();
        if is_host_command(command) {
            return None;
        }
        program_folder(&name, command)
            .or_else(|| program_folder(&name, &text("DisplayIcon")?))
            .map(PathBuf::from)
            .filter(usable)
    };
    let (location, location_derived) = match recorded {
        Some(location) => (location, false),
        None => guess().map(|l| (l, true)).unwrap_or_default(),
    };
    Some(InstalledApp {
        name,
        id: None,
        location,
        location_derived,
        uninstaller,
        size: 0,
    })
}

/// Perintah yang menjalankan aplikasi induk (browser, Steam) untuk membuka
/// atau mencopot aplikasi di dalamnya; programnya milik induk itu.
#[cfg(any(not(target_os = "macos"), test))]
fn is_host_command(command: &str) -> bool {
    let lower = command.to_lowercase();
    ["--app-id=", "--uninstall-app-id", "steam://"]
        .iter()
        .any(|arg| lower.contains(arg))
}

/// Folder aplikasi dari baris perintah atau ikon, bila pasti bukan folder
/// bersama. Di luar tempat pemasangan biasa, nama foldernya harus menyebut
/// aplikasinya.
#[cfg(any(windows, test))]
fn program_folder(name: &str, command: &str) -> Option<String> {
    let program = windows_program(command)?;
    let mut parts = windows_parts(program);
    parts.pop()?;
    // Pemasang bersama, misalnya milik semua edisi Visual Studio.
    if parts.iter().any(|p| p.eq_ignore_ascii_case("installer")) {
        return None;
    }
    let base = install_base(&parts);
    // "Chrome\Application\120.0.1" berada di dalam folder aplikasi.
    while parts.last().is_some_and(|p| is_inner_folder(p)) {
        parts.pop();
    }
    let last = *parts.last()?;
    if !is_own_folder(&parts) || !is_distinctive(last) {
        return None;
    }
    let first = parts.get(base).filter(|_| base > 0);
    let trusted = match first {
        Some(first) => is_vendor(first) || !is_system_entry(first),
        None => {
            let folder = squash(last);
            distinctive_words(name).any(|w| folder.starts_with(&w))
        }
    };
    trusted.then(|| parts.join("\\"))
}

/// Path program dari perintah berkutip maupun tidak, atau dari ikon `path,0`.
#[cfg(any(windows, test))]
fn windows_program(command: &str) -> Option<&str> {
    if let Some(rest) = command.strip_prefix('"') {
        return rest.split('"').next();
    }
    // Path tanpa kutip boleh berspasi, jadi akhirnya ditentukan ekstensinya.
    let lower = command.to_ascii_lowercase();
    [".exe", ".ico", ".dll"]
        .iter()
        .flat_map(|ext| lower.match_indices(ext).map(|(at, ext)| at + ext.len()))
        .filter(|end| matches!(lower.as_bytes().get(*end), None | Some(b' ' | b',' | b'"')))
        .min()
        .map(|end| &command[..end])
}

#[cfg(any(windows, test))]
fn windows_parts(path: &str) -> Vec<&str> {
    path.split(['\\', '/']).filter(|p| !p.is_empty()).collect()
}

/// Jumlah komponen folder tempat aplikasi biasa dipasang di awal `parts`, atau
/// 0 bila di tempat lain.
#[cfg(any(windows, test))]
fn install_base(parts: &[&str]) -> usize {
    let lower: Vec<String> = parts.iter().map(|p| p.to_lowercase()).collect();
    let lower: Vec<&str> = lower.iter().map(String::as_str).collect();
    match lower.as_slice() {
        [
            _,
            "program files" | "program files (x86)" | "programdata",
            ..,
        ] => 2,
        [_, "users", _, "appdata", "local", "programs", ..] => 6,
        [_, "users", _, "appdata", "local" | "roaming", ..] => 5,
        _ => 0,
    }
}

/// Folder absolut yang tidak memuat aplikasi lain.
#[cfg(any(windows, test))]
fn is_own_folder(parts: &[&str]) -> bool {
    let (Some(drive), Some(last)) = (parts.first(), parts.last()) else {
        return false;
    };
    let absolute = drive.len() == 2 && drive.ends_with(':');
    let top = parts.get(1).map(|p| p.to_lowercase()).unwrap_or_default();
    let shared = parts.iter().any(|p| {
        let p = p.to_lowercase();
        matches!(
            p.as_str(),
            ".." | "common files" | "package cache" | "installshield installation information"
        )
    });
    absolute
        && !shared
        && parts.len() > install_base(parts).max(1)
        && top != "windows"
        && !(top == "users" && parts.len() <= 3)
        && !is_vendor(last)
}

#[cfg(any(windows, test))]
fn is_inner_folder(name: &str) -> bool {
    let lower = name.to_lowercase();
    matches!(
        lower.as_str(),
        "app" | "application" | "bin" | "resources" | "uninstall" | "uninstaller"
    ) || is_version(lower.strip_prefix("app-").unwrap_or(&lower))
}

#[cfg(not(any(target_os = "macos", windows)))]
fn platform_apps() -> Vec<InstalledApp> {
    use crate::util::output_of;
    // Daftar flatpak/snap bisa lambat saat layanannya baru bangun.
    const LIST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

    let user = dirs::home_dir().map(|h| h.join(".local/share/applications"));
    let mut apps: Vec<InstalledApp> = [Some("/usr/share/applications".into()), user]
        .into_iter()
        .flatten()
        .flat_map(|dir: PathBuf| children(&dir))
        .filter(|p| p.extension().is_some_and(|e| e == "desktop"))
        .filter_map(|p| {
            let id = p.file_stem()?.to_string_lossy().into_owned();
            parse_desktop(&id, &fs::read_to_string(&p).ok()?)
        })
        .collect();
    let flatpak = output_of(
        "flatpak",
        &["list", "--app", "--columns=application"],
        LIST_TIMEOUT,
    );
    apps.extend(parse_flatpak(&flatpak.unwrap_or_default()));
    let snap = output_of("snap", &["list"], LIST_TIMEOUT);
    apps.extend(parse_snap(&snap.unwrap_or_default()));
    apps
}

#[cfg(any(not(any(target_os = "macos", windows)), test))]
fn parse_desktop(id: &str, text: &str) -> Option<InstalledApp> {
    let main = text
        .lines()
        .map(str::trim)
        .skip_while(|l| *l != "[Desktop Entry]")
        .skip(1)
        .take_while(|l| !l.starts_with('['));
    let (mut name, mut exec) = (None, "");
    for (key, value) in main.filter_map(|l| l.split_once('=')) {
        match (key.trim(), value.trim()) {
            ("Hidden", "true") => return None,
            ("Type", kind) if kind != "Application" => return None,
            ("Name", value) => name = Some(value.to_string()),
            ("Exec", value) => exec = value,
            _ => {}
        }
    }
    let location = if is_host_command(exec) {
        PathBuf::new()
    } else {
        exec_program(exec).unwrap_or_default()
    };
    Some(InstalledApp {
        name: name.filter(|n| !n.is_empty())?,
        id: Some(id.to_string()),
        // Programnya milik pengelola paket.
        location_derived: !location.as_os_str().is_empty(),
        location,
        ..Default::default()
    })
}

/// Program dari baris `Exec`, atau `None` bila itu hanya perantara: memakai
/// `python3` sebagai lokasi akan mencakup semua proses Python.
#[cfg(any(not(any(target_os = "macos", windows)), test))]
fn exec_program(exec: &str) -> Option<PathBuf> {
    const WRAPPERS: &[&str] = &[
        "bash",
        "dbus-launch",
        "electron",
        "env",
        "flatpak",
        "gjs",
        "gtk-launch",
        "java",
        "node",
        "perl",
        "pkexec",
        "python",
        "ruby",
        "sh",
        "snap",
        "steam",
        "sudo",
        "wine",
        "xdg-open",
    ];
    let program = match exec.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?,
        None => exec.split_whitespace().next()?,
    };
    let base = Path::new(program).file_name()?.to_string_lossy();
    let base = base.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    if WRAPPERS.contains(&base) {
        return None;
    }
    let program = Path::new(program);
    if program.is_absolute() || program.has_root() {
        return Some(program.to_path_buf());
    }
    command_dirs()
        .iter()
        .map(|dir| dir.join(program))
        .find(|p| p.is_file())
}

#[cfg(any(not(any(target_os = "macos", windows)), test))]
fn parse_flatpak(list: &str) -> Vec<InstalledApp> {
    let user = dirs::home_dir().map(|h| h.join(".local/share/flatpak/app"));
    let bases = [Some(PathBuf::from("/var/lib/flatpak/app")), user];
    list.lines()
        .map(str::trim)
        .filter(|id| id.contains('.'))
        .map(|id| InstalledApp {
            name: id.rsplit('.').next().unwrap_or(id).to_string(),
            id: Some(id.to_string()),
            location: bases
                .iter()
                .flatten()
                .map(|base| base.join(id))
                .find(|p| p.is_dir())
                .unwrap_or_default(),
            uninstaller: Some(format!("flatpak uninstall {id}")),
            ..Default::default()
        })
        .collect()
}

#[cfg(any(not(any(target_os = "macos", windows)), test))]
fn parse_snap(list: &str) -> Vec<InstalledApp> {
    list.lines()
        .skip(1)
        .filter_map(|line| {
            let name = line.split_whitespace().next()?;
            let notes = line.split_whitespace().last()?;
            // Snap dasar dibutuhkan snap lain.
            if notes
                .split(',')
                .any(|n| matches!(n, "base" | "core" | "snapd" | "gadget" | "kernel"))
            {
                return None;
            }
            let location = Path::new("/snap").join(name);
            Some(InstalledApp {
                name: name.to_string(),
                id: Some(name.to_string()),
                location: if location.is_dir() {
                    location
                } else {
                    PathBuf::new()
                },
                uninstaller: Some(format!("snap remove {name}")),
                ..Default::default()
            })
        })
        .collect()
}

/// Folder tempat aplikasi biasa menyimpan datanya.
pub fn leftover_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    #[cfg(target_os = "macos")]
    {
        if let Some(library) = dirs::home_dir().map(|h| h.join("Library")) {
            roots.extend(
                [
                    "Application Support",
                    "Caches",
                    "Preferences",
                    "Logs",
                    "Saved Application State",
                    "Containers",
                    "Group Containers",
                    "Application Scripts",
                    "HTTPStorages",
                    "WebKit",
                    "LaunchAgents",
                ]
                .map(|d| library.join(d)),
            );
        }
        roots.extend(
            [
                "Application Support",
                "Caches",
                "LaunchAgents",
                "LaunchDaemons",
                "Preferences",
            ]
            .map(|d| Path::new("/Library").join(d)),
        );
    }
    #[cfg(windows)]
    {
        let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
        let local = var("LOCALAPPDATA");
        let programs = local.as_ref().map(|l| l.join("Programs"));
        roots.extend(
            [var("APPDATA"), local, var("PROGRAMDATA"), programs]
                .into_iter()
                .flatten()
                .filter(|p| p.is_absolute()),
        );
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    if let Some(home) = dirs::home_dir() {
        roots.extend([".config", ".local/share", ".cache", ".var/app"].map(|d| home.join(d)));
    }
    roots
}

/// Apakah entri bernama `candidate_name` pasti milik `app`: sama dengan bundle
/// id atau turunannya (`id.xxx`), atau sama persis dengan nama aplikasi tanpa
/// memandang huruf besar-kecil dan pemisah. Tidak pernah substring.
pub fn is_leftover_of(app: &InstalledApp, candidate_name: &str) -> bool {
    matches_id(app, candidate_name) || matches_name(app, candidate_name)
}

fn matches_id(app: &InstalledApp, candidate: &str) -> bool {
    let Some(id) = app.id.as_deref() else {
        return false;
    };
    let candidate = strip_group(candidate);
    if candidate == id {
        return is_distinctive(id);
    }
    // "com.foo" sebagai awalan akan mencakup semua produk vendornya.
    id.split('.').count() >= 3
        && candidate
            .strip_prefix(id)
            .is_some_and(|rest| rest.starts_with('.'))
}

fn matches_name(app: &InstalledApp, candidate: &str) -> bool {
    let candidate_name = squash(candidate);
    [app.name.as_str(), versionless(&app.name)]
        .iter()
        .any(|name| is_distinctive(name) && candidate_name == squash(name))
        && !is_system_entry(candidate)
}

/// Buang versi bertitik dan keterangan arsitektur, bahasa, atau cakupan di
/// akhir nama: "Cursor 1.2.3 (User)" menjadi "Cursor". Angka tunggal dan
/// keterangan lain seperti "(Beta)" dibiarkan karena bisa berarti produk lain.
fn versionless(name: &str) -> &str {
    let mut name = name.trim();
    loop {
        let shorter = match name.strip_suffix(')').and_then(|n| n.rsplit_once(" (")) {
            Some((rest, note)) => note
                .split([' ', ','])
                .filter(|w| !w.is_empty())
                .all(is_qualifier)
                .then_some(rest),
            None => name
                .rsplit_once(' ')
                .filter(|(_, last)| last.contains('.') && is_version(last))
                .map(|(rest, _)| rest.strip_suffix(" version").unwrap_or(rest)),
        };
        match shorter {
            Some(rest) => name = rest.trim_end(),
            None => return name,
        }
    }
}

fn is_version(text: &str) -> bool {
    let text = text.strip_prefix(['v', 'V']).unwrap_or(text);
    text.starts_with(|c: char| c.is_ascii_digit())
        && text.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

fn is_qualifier(word: &str) -> bool {
    let lower = word.to_lowercase();
    let locale = lower.len() == 5
        && lower.bytes().enumerate().all(|(i, b)| {
            if i == 2 {
                b == b'-'
            } else {
                b.is_ascii_alphabetic()
            }
        });
    locale
        || is_version(&lower)
        || matches!(
            lower.as_str(),
            "x64" | "x86" | "arm64" | "amd64" | "64-bit" | "32-bit" | "bit" | "user" | "system"
        )
}

/// Cukup khas untuk menunjuk satu aplikasi.
fn is_distinctive(name: &str) -> bool {
    let squashed = squash(name);
    squashed.chars().count() >= 3 && !GENERIC_NAMES.contains(&squashed.as_str()) && !is_vendor(name)
}

fn is_vendor(name: &str) -> bool {
    SHARED_VENDORS.contains(&name.to_lowercase().as_str())
}

/// Kata khas dari nama atau id, huruf kecil: `brave` dari "Brave Web Browser".
fn distinctive_words(text: &str) -> impl Iterator<Item = String> {
    name_words(text).filter(|w| !COMMON_WORDS.contains(&w.as_str()))
}

fn name_words(text: &str) -> impl Iterator<Item = String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| is_distinctive(w) && !w.bytes().all(|b| b.is_ascii_digit()))
        .map(str::to_lowercase)
}

fn squash(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '_' | '.'))
        .flat_map(char::to_lowercase)
        .collect()
}

/// Buang awalan Group Containers: `TEAMID1234.` dan `group.`, urutan mana pun.
fn strip_group(name: &str) -> &str {
    let without_team = |name| match str::split_once(name, '.') {
        Some((team, rest)) if is_team_id(team) => rest,
        _ => name,
    };
    let name = without_team(name);
    name.strip_prefix("group.").map_or(name, without_team)
}

fn is_team_id(text: &str) -> bool {
    text.len() == 10
        && text
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// Sisa milik `app` di anak langsung tiap root dan satu tingkat di bawahnya.
///
/// Di tingkat kedua, nama saja baru dipercaya bila induknya folder vendor
/// aplikasi itu (`Google/Chrome`). Lokasi aplikasinya sendiri tidak termasuk.
/// Aplikasi lain tidak diketahui di sini: saring dengan `is_claimed_by_other`.
pub fn find_leftovers(app: &InstalledApp, roots: &[PathBuf]) -> Vec<PathBuf> {
    let vendor = app
        .id
        .as_deref()
        .filter(|id| id.split('.').count() >= 3)
        .and_then(|id| id.split('.').nth(1))
        .map(squash);
    let app_name = squash(versionless(&app.name));
    let mut found = Vec::new();
    for root in roots {
        for path in children(root) {
            let name = file_name(&path);
            if is_leftover_of(app, &name) {
                found.push(path);
                continue;
            }
            let lower = name.to_lowercase();
            if lower.starts_with("com.apple.") || is_sandbox_root(root) || !is_real_dir(&path) {
                continue;
            }
            let parent = squash(&name);
            let own_vendor = vendor.as_ref() == Some(&parent);
            let parent_name = name;
            for child in children(&path) {
                let name = file_name(&child);
                let in_vendor = own_vendor && matches_name(app, &name);
                // "Google/Chrome" milik "Google Chrome", tetapi "obsidian/Backup"
                // bukan milik "Obsidian Backup".
                let vendor_and_name = (own_vendor || is_vendor(&parent_name))
                    && is_distinctive(&app_name)
                    && !squash(&name).is_empty()
                    && format!("{parent}{}", squash(&name)) == app_name;
                if matches_id(app, &name) || in_vendor || vendor_and_name {
                    found.push(child);
                }
            }
        }
    }
    let mut seen = HashSet::new();
    found.retain(|p| {
        let is_root = roots.iter().any(|r| contains(p, r));
        let is_app = !app.location.as_os_str().is_empty() && contains(&app.location, p);
        !is_root && !is_app && is_protected_path(p).is_none() && seen.insert(normalize(p))
    });
    found
}

/// Apakah `path` lebih tepat (atau sama tepatnya) dianggap milik aplikasi lain
/// di `apps`. Misalnya `com.google.Chrome.canary` cocok dengan Chrome sebagai
/// turunan id, padahal milik Chrome Canary bila itu terpasang.
///
/// Begitu juga isi folder milik aplikasi lain, misalnya `obsidian/Backup`, dan
/// apa pun yang memuat atau berada di dalam lokasi pemasangannya.
pub fn is_claimed_by_other(app: &InstalledApp, apps: &[InstalledApp], path: &Path) -> bool {
    let strength = |a: &InstalledApp, name: &str| {
        if !matches_name(a, name) {
            return matches_id(a, name).then(|| a.id.as_ref().map_or(0, String::len));
        }
        // Nama persis lebih kuat daripada nama tanpa versi.
        let exact = squash(name) == squash(&a.name);
        Some(if exact { usize::MAX } else { usize::MAX - 1 })
    };
    let in_location = apps
        .iter()
        .filter(|other| !is_same_app(other, app) && !other.location.as_os_str().is_empty())
        .any(|o| contains(&o.location, path) || contains(path, &o.location));
    if in_location {
        return true;
    }
    let names = [Some(path), path.parent()].map(|p| p.map(file_name).unwrap_or_default());
    names.iter().any(|name| {
        let own = strength(app, name);
        apps.iter()
            .filter(|other| !is_same_app(other, app))
            .any(|other| strength(other, name).is_some_and(|s| Some(s) >= own))
    })
}

/// Aplikasi yang sama walau `size` salah satunya sudah dihitung.
fn is_same_app(a: &InstalledApp, b: &InstalledApp) -> bool {
    (&a.name, &a.id, &a.location) == (&b.name, &b.id, &b.location)
}

/// Yang boleh dihapus saat mencopot `app`: lokasinya dan `leftovers`. Semua
/// penghapusan aplikasi harus lewat sini, karena lokasi hasil tebakan bisa
/// menunjuk folder aplikasi lain.
///
/// Di macOS lokasinya harus berupa bundle `.app`.
pub fn removable_paths(app: &InstalledApp, leftovers: &[PathBuf]) -> Vec<PathBuf> {
    let is_bundle = app
        .location
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("app"));
    let own = (!app.location_derived && (is_bundle || !cfg!(target_os = "macos")))
        .then_some(&app.location);
    let mut seen = HashSet::new();
    own.into_iter()
        .chain(leftovers)
        .filter(|p| is_protected_path(p).is_none() && seen.insert(normalize(p)))
        .cloned()
        .collect()
}

/// Jalankan uninstaller resmi `app` dan tunggu sampai selesai atau
/// `stop_waiting` diset; uninstaller-nya sendiri tidak pernah dimatikan.
///
/// Sebagian uninstaller bekerja lewat proses lain, jadi `Ok` belum tentu berarti
/// aplikasinya sudah hilang. `true` bila Windows perlu dimulai ulang.
pub fn run_uninstaller(app: &InstalledApp, stop_waiting: &AtomicBool) -> anyhow::Result<bool> {
    let text = app.uninstaller.as_deref().unwrap_or_default();
    let mut command = uninstall_process(text).context("perintah uninstaller tidak bisa dibaca")?;
    crate::util::hide_console(&mut command);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("uninstaller tidak bisa dijalankan")?;
    loop {
        if let Some(status) = child.try_wait()? {
            return match status.code() {
                Some(code) if needs_restart(code) => Ok(true),
                Some(0) => Ok(false),
                _ => bail!("uninstaller gagal atau dibatalkan ({status})"),
            };
        }
        if stop_waiting.load(Ordering::Relaxed) {
            // Tetap ditunggu di thread lain agar tidak menjadi zombie.
            std::thread::spawn(move || child.wait());
            bail!("uninstaller belum selesai");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// ERROR_SUCCESS_REBOOT_INITIATED dan ERROR_SUCCESS_REBOOT_REQUIRED dari MSI:
/// berhasil, tetapi baru tuntas setelah Windows dimulai ulang.
fn needs_restart(code: i32) -> bool {
    matches!(code, 1641 | 3010)
}

/// Lewat PowerShell karena `Start-Process` memunculkan UAC bila perlu dan ikut
/// menunggu proses turunan. Perintahnya dikirim lewat environment, jadi isinya
/// tidak pernah dibaca sebagai skrip.
#[cfg(windows)]
fn uninstall_process(text: &str) -> Option<Command> {
    const SCRIPT: &str = "$ErrorActionPreference='Stop'; \
        $a=@{FilePath=[Environment]::ExpandEnvironmentVariables($env:RILSCLEANER_PROGRAM); \
        Wait=$true; PassThru=$true}; \
        if ($env:RILSCLEANER_ARGS) { \
        $a.ArgumentList=[Environment]::ExpandEnvironmentVariables($env:RILSCLEANER_ARGS) }; \
        $p=Start-Process @a; exit $p.ExitCode";
    let (program, args) = split_uninstaller(text)?;
    let powershell = crate::remove::powershell_path(std::env::var("SystemRoot").ok());
    let mut command = Command::new(powershell);
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .env("RILSCLEANER_PROGRAM", program)
        .env("RILSCLEANER_ARGS", args);
    Some(command)
}

/// Perintah dari `parse_flatpak` dan `parse_snap`.
#[cfg(not(windows))]
fn uninstall_process(text: &str) -> Option<Command> {
    let mut words = text.split_whitespace();
    let program = words.next()?;
    let mut command = Command::new(program);
    command.args(words);
    if program == "flatpak" {
        // Tidak ada terminal untuk menjawab pertanyaannya.
        command.arg("--noninteractive");
    }
    Some(command)
}

/// Program dan argumen dari `UninstallString`.
#[cfg(any(windows, test))]
fn split_uninstaller(text: &str) -> Option<(String, String)> {
    let text = text.trim();
    let program = windows_program(text).or_else(|| text.split_whitespace().next())?;
    let quote = usize::from(text.starts_with('"'));
    let rest = &text[quote + program.len()..];
    let mut args = rest.strip_prefix('"').unwrap_or(rest).trim().to_string();
    let is_msi = windows_parts(program).last().is_some_and(|name| {
        name.eq_ignore_ascii_case("msiexec.exe") || name.eq_ignore_ascii_case("msiexec")
    });
    // "/I{GUID}" membuka dialog ubah/perbaiki, bukan mencopot.
    if is_msi && args.get(..2).is_some_and(|a| a.eq_ignore_ascii_case("/i")) {
        args.replace_range(..2, "/X");
    }
    (!program.is_empty()).then(|| (program.to_string(), args))
}

/// Buang lokasi tebakan yang sama dengan, atau memuat, lokasi tercatat aplikasi
/// lain. Sesama tebakan dibiarkan supaya foldernya tetap terlindungi.
fn drop_shared_guesses(apps: &mut [InstalledApp]) {
    let recorded: Vec<PathBuf> = apps
        .iter()
        .filter(|a| !a.location_derived && !a.location.as_os_str().is_empty())
        .map(|a| a.location.clone())
        .collect();
    for app in apps.iter_mut().filter(|a| a.location_derived) {
        if recorded.iter().any(|l| contains(&app.location, l)) {
            app.location = PathBuf::new();
            app.location_derived = false;
        }
    }
}

/// PID proses yang programnya berada di dalam lokasi aplikasi. Untuk
/// lokasi tebakan, hanya yang programnya persis sama.
pub fn app_processes(app: &InstalledApp, procs: &[ProcInfo]) -> Vec<u32> {
    if app.location.as_os_str().is_empty() {
        return Vec::new();
    }
    let location = normalize(&app.location);
    // Lokasi seperti "/" atau "C:\Program Files" memuat aplikasi lain.
    let exact_only = app.location_derived || is_protected_path(&app.location).is_some();
    procs
        .iter()
        .filter(|p| {
            p.exe.as_deref().is_some_and(|exe| {
                normalize(exe) == location || (!exact_only && contains(&app.location, exe))
            })
        })
        .map(|p| p.pid)
        .collect()
}

/// PID proses pembantu atau ekstensi `app` yang berjalan di luar lokasinya:
/// nama proses, nama program, atau bundle yang memuatnya adalah id aplikasi atau
/// turunannya (`TEAMID.com.foo.Bar.Helper`). Yang lebih tepat milik aplikasi
/// lain di `apps` tidak termasuk.
pub fn helper_processes(app: &InstalledApp, apps: &[InstalledApp], procs: &[ProcInfo]) -> Vec<u32> {
    // Id pendek seperti "node" juga nama program biasa.
    let specific = |id: &String| id.split('.').count() >= 3 && !is_system_entry(id);
    if !app.id.as_ref().is_some_and(specific) {
        return Vec::new();
    }
    let is_own =
        |name: &str| matches_id(app, name) && !is_claimed_by_other(app, apps, Path::new(name));
    procs
        .iter()
        .filter(|p| {
            let exe = p.exe.as_deref();
            let bundles = exe
                .into_iter()
                .flat_map(Path::components)
                .filter_map(|c| c.as_os_str().to_str())
                .filter_map(|name| {
                    [".app", ".appex", ".xpc"]
                        .iter()
                        .find_map(|suffix| name.strip_suffix(suffix))
                });
            let program = exe.and_then(Path::file_name).and_then(|n| n.to_str());
            (is_own(&p.name) || program.into_iter().chain(bundles).any(is_own))
                && !exe.is_some_and(|exe| is_claimed_by_other(app, apps, exe))
        })
        .map(|p| p.pid)
        .collect()
}

/// Proses yang tampaknya pemilik sisa yatim `path`: pembantu dengan id yang
/// sama, atau program dengan nama yang sama yang dijalankan dari tempat lain.
pub fn orphan_processes(
    path: &Path,
    apps: &[InstalledApp],
    procs: &[ProcInfo],
) -> Vec<(u32, String)> {
    let name = file_name(path);
    let owner = strip_group(stem(&name));
    let pseudo = InstalledApp {
        name: owner.into(),
        id: Some(owner.into()),
        ..Default::default()
    };
    let helpers: HashSet<u32> = helper_processes(&pseudo, apps, procs).into_iter().collect();
    let key = squash(owner);
    let same_name = |p: &ProcInfo| {
        let parts = p.exe.iter().flat_map(|exe| exe.components());
        let mut bundles = parts.filter_map(|c| c.as_os_str().to_str()?.strip_suffix(".app"));
        squash(&p.name) == key || bundles.any(|name| squash(name) == key)
    };
    procs
        .iter()
        .filter(|p| helpers.contains(&p.pid) || same_name(p))
        .map(|p| (p.pid, p.name.clone()))
        .collect()
}

/// Entri milik sistem operasi, folder vendor bersama, atau pustaka bersama.
pub fn is_system_entry(name: &str) -> bool {
    let lower = strip_group(name).to_lowercase();
    let stem = stem(&lower);
    let known = |n: &str| SYSTEM_ENTRIES.contains(&n) || SHARED_VENDORS.contains(&n);
    known(&lower)
        || known(stem)
        || stem == "com.apple"
        || lower.starts_with("com.apple.")
        || lower.contains(".com.apple.")
        || SYSTEM_PREFIXES.iter().any(|p| lower.starts_with(p))
        // Paket npm menyimpan pengaturannya di "<paket>-nodejs".
        || lower.ends_with("-nodejs")
        // Container ber-UUID tidak menyebut pemiliknya.
        || is_uuid(&lower)
}

fn is_uuid(name: &str) -> bool {
    name.len() == 36
        && name.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// Anak langsung tiap root yang tampaknya milik aplikasi yang sudah dihapus,
/// urut ukuran terbesar (semuanya masih 0) lalu path.
///
/// Dilewati: apa pun yang mungkin berhubungan dengan `apps`, entri sistem,
/// nama perintah yang terpasang, symlink, file lepas tanpa nama gaya bundle id,
/// dan path terlindung.
pub fn find_orphan_leftovers(apps: &[InstalledApp], roots: &[PathBuf]) -> Vec<OrphanLeftover> {
    let installed = Installed::new(apps);
    let commands = command_dirs();
    let system_apps = system_app_names();
    let mut seen = HashSet::new();
    let mut found: Vec<OrphanLeftover> = roots
        .iter()
        .flat_map(|root| children(root))
        .filter_map(|path| {
            let name = file_name(&path);
            let meta = path.symlink_metadata().ok()?;
            let reverse_dns = is_reverse_dns(&name);
            let candidate = !meta.is_symlink()
                && (meta.is_dir() || reverse_dns)
                && is_distinctive(&name)
                && !is_system_entry(&name)
                && !system_apps.contains(&squash(&name))
                && !installed.may_own(&name)
                && !is_command(command_name(&name), &commands)
                && !is_live_launch_job(&path)
                && !roots.iter().any(|r| contains(&path, r))
                && !installed.overlaps(&path)
                && is_protected_path(&path).is_none()
                && seen.insert(normalize(&path));
            candidate.then(|| OrphanLeftover {
                size: 0,
                modified: meta.modified().ok(),
                path,
            })
        })
        .collect();
    found.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
    found
}

/// Ciri aplikasi terpasang untuk menyisihkan entri yang mungkin miliknya.
struct Installed<'a> {
    apps: &'a [InstalledApp],
    /// Id aplikasi dan komponen di dalam bundle-nya, huruf kecil.
    ids: HashSet<String>,
    /// Nama aplikasi yang sudah di-`squash`.
    names: HashSet<String>,
    /// Bagian id yang khas, misalnya `tailscale` dari `io.tailscale.ipn`.
    segments: HashSet<String>,
    /// Kata khas dari nama dan id satu bagian, misalnya `brave` dari
    /// `brave-browser` yang menyimpan datanya di `BraveSoftware`.
    words: HashSet<String>,
    /// Semua kata nama, termasuk yang lazim; hanya untuk nama entri yang utuh
    /// sama, misalnya `Code` milik Visual Studio Code.
    all_words: HashSet<String>,
}

impl<'a> Installed<'a> {
    fn new(apps: &'a [InstalledApp]) -> Self {
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        let mut words = HashSet::new();
        let mut all_words = HashSet::new();
        for app in apps {
            let single_id = app.id.as_deref().filter(|id| !id.contains('.'));
            for text in [Some(app.name.as_str()), single_id].into_iter().flatten() {
                words.extend(distinctive_words(text));
                all_words.extend(name_words(text));
            }
            ids.extend(app.id.as_ref().map(|id| id.to_lowercase()));
            names.insert(squash(&app.name));
            // "Foo 2.1 (x64)" menyimpan datanya di "Foo".
            names.insert(squash(bare_name(&app.name)));
            #[cfg(target_os = "macos")]
            if !app.location.as_os_str().is_empty() {
                names.extend(bundle_string(&app.location, "CFBundleName").map(|n| squash(&n)));
                ids.extend(embedded_ids(&app.location));
            }
        }
        let segments = ids
            .iter()
            .flat_map(|id| id.split('.').skip(1))
            .map(squash)
            .filter(|s| is_word(s))
            .collect();
        names.retain(|n| is_word(n));
        Self {
            apps,
            ids,
            names,
            segments,
            words,
            all_words,
        }
    }

    fn may_own(&self, name: &str) -> bool {
        if self.apps.iter().any(|app| is_leftover_of(app, name)) {
            return true;
        }
        let lower = strip_group(name).to_lowercase();
        let entry = stem(&lower);
        if self.ids.contains(entry) || self.all_words.contains(entry) {
            return true;
        }
        // "rune-opencode.stable" milik OpenCode: namanya ada sebagai kata utuh.
        if entry
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| self.names.contains(word) || self.words.contains(word))
        {
            return true;
        }
        let long_words = || self.words.iter().filter(|w| is_word(w));
        let starts_with_name = |text: &str| {
            let mut names = self.names.iter().chain(long_words());
            names.any(|n| text.starts_with(n.as_str()))
        };
        if !entry.contains('.') || !is_reverse_dns(name) {
            let plain = squash(entry);
            return starts_with_name(&plain)
                || self.segments.iter().any(|s| plain.starts_with(s.as_str()))
                || (is_word(&plain) && self.names.iter().any(|n| n.starts_with(&plain)));
        }
        self.ids.iter().any(|id| same_family(entry, id))
            || entry
                .split('.')
                .skip(1)
                .any(|s| starts_with_name(&squash(s)))
    }

    /// `path` memuat, atau berada di dalam, lokasi aplikasi terpasang.
    fn overlaps(&self, path: &Path) -> bool {
        self.apps
            .iter()
            .map(|a| a.location.as_path())
            .filter(|l| !l.as_os_str().is_empty())
            .any(|l| contains(l, path) || contains(path, l))
    }
}

/// Kata yang cukup panjang dan khas untuk pencocokan awalan.
fn is_word(squashed: &str) -> bool {
    squashed.chars().count() >= 4 && is_distinctive(squashed)
}

/// Dua id bergaya bundle yang mungkin dari produk yang sama. Vendor besar punya
/// banyak produk terpisah, jadi hanya komponen bersamanya yang dihitung.
fn same_family(entry: &str, id: &str) -> bool {
    let nested = |a: &str, b: &str| {
        a.strip_prefix(b)
            .is_some_and(|rest| rest.starts_with('.') && b.contains('.'))
    };
    let (mut a, mut b) = (entry.split('.'), id.split('.'));
    let (tld, vendor) = (a.next(), a.next());
    if (tld, vendor) != (b.next(), b.next()) {
        return false;
    }
    let Some(vendor) = vendor else {
        return false;
    };
    if SHARED_VENDORS.contains(&vendor) {
        nested(entry, id)
            || (nested(id, entry) && entry.split('.').count() >= 3)
            || SHARED_COMPONENTS.iter().any(|c| entry.contains(c))
    } else if GENERIC_NAMES.contains(&vendor) {
        // "io.github.pengguna.App": vendornya ada di bagian ketiga.
        let owner = a.next();
        owner.is_some() && owner == b.next()
    } else {
        true
    }
}

/// Buang keterangan versi dan arsitektur di akhir nama tampilan Windows.
fn bare_name(name: &str) -> &str {
    let name = name.split(" (").next().unwrap_or(name).trim();
    name.trim_end_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | ' '))
}

/// Id semua aplikasi, ekstensi, dan layanan di dalam bundle.
#[cfg(target_os = "macos")]
fn embedded_ids(bundle: &Path) -> Vec<String> {
    walkdir::WalkDir::new(bundle.join("Contents"))
        .max_depth(4)
        .follow_links(false)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_dir())
        .filter(|e| {
            e.path()
                .extension()
                .is_some_and(|x| x == "app" || x == "appex" || x == "xpc")
        })
        .filter_map(|e| bundle_string(e.path(), "CFBundleIdentifier"))
        .map(|id| id.to_lowercase())
        .collect()
}

/// Nama aplikasi bawaan OS, yang tidak ikut `list_apps`.
fn system_app_names() -> HashSet<String> {
    let dirs: &[&str] = if cfg!(target_os = "macos") {
        &[
            "/System/Applications",
            "/System/Applications/Utilities",
            "/System/Library/CoreServices",
        ]
    } else {
        &[]
    };
    dirs.iter()
        .flat_map(|d| children(Path::new(d)))
        .filter(|p| p.extension().is_some_and(|e| e == "app"))
        .filter_map(|p| Some(squash(&p.file_stem()?.to_string_lossy())))
        .collect()
}

/// Folder perintah: isi PATH ditambah lokasi umum, karena aplikasi yang dibuka
/// dari Finder atau menu desktop hanya mendapat PATH minimal.
fn command_dirs() -> Vec<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&path)
        .filter(|p| p.is_absolute())
        .collect();
    if cfg!(unix) {
        dirs.extend(
            [
                "/usr/bin",
                "/bin",
                "/usr/sbin",
                "/sbin",
                "/usr/libexec",
                "/usr/local/bin",
                "/opt/homebrew/bin",
                "/opt/homebrew/sbin",
                "/snap/bin",
            ]
            .map(PathBuf::from),
        );
    }
    if let Some(home) = dirs::home_dir() {
        dirs.extend(
            [
                ".local/bin",
                ".cargo/bin",
                ".bun/bin",
                ".deno/bin",
                "go/bin",
            ]
            .map(|d| home.join(d)),
        );
    }
    dirs
}

/// Nama perintah yang mungkin memiliki entri: `cloudflared` dari
/// `com.cloudflare.cloudflared`.
fn command_name(entry: &str) -> &str {
    if is_reverse_dns(entry) {
        let name = stem(entry);
        name.rsplit('.').next().unwrap_or(name)
    } else {
        entry
    }
}

fn is_command(name: &str, dirs: &[PathBuf]) -> bool {
    let extensions: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat", ".com"]
    } else {
        &[""]
    };
    let names = [name.to_string(), name.to_lowercase()];
    dirs.iter().any(|dir| {
        names.iter().any(|n| {
            extensions
                .iter()
                .any(|e| dir.join(format!("{n}{e}")).is_file())
        })
    })
}

/// Tugas launchd yang programnya masih ada, atau tidak bisa dipastikan hilang.
#[cfg(target_os = "macos")]
fn is_live_launch_job(path: &Path) -> bool {
    let in_launch_dir = path
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|d| d == "LaunchAgents" || d == "LaunchDaemons");
    if !in_launch_dir {
        return false;
    }
    let program = plist::Value::from_file(path).ok().and_then(|job| {
        let job = job.as_dictionary()?;
        let program = job
            .get("Program")
            .or_else(|| job.get("ProgramArguments")?.as_array()?.first())?;
        Some(PathBuf::from(program.as_string()?))
    });
    !program.is_some_and(|p| p.is_absolute() && matches!(p.try_exists(), Ok(false)))
}

#[cfg(not(target_os = "macos"))]
fn is_live_launch_job(_path: &Path) -> bool {
    false
}

/// Nama bergaya `com.vendor.App`, tanpa memandang akhiran file.
fn is_reverse_dns(name: &str) -> bool {
    let name = stem(strip_group(name));
    let mut parts = name.split('.');
    name.split('.').count() >= 3
        && !name.contains(' ')
        && parts.next().is_some_and(|tld| {
            (2..=10).contains(&tld.len()) && tld.bytes().all(|b| b.is_ascii_alphabetic())
        })
        && parts.all(|p| !p.is_empty())
}

fn stem(name: &str) -> &str {
    [".plist", ".savedState", ".savedstate", ".binarycookies"]
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))
        .unwrap_or(name)
}

/// `path` sama dengan, atau berada di dalam, `dir`.
fn contains(dir: &Path, path: &Path) -> bool {
    let (dir, path) = (normalize(dir), normalize(path));
    path.strip_prefix(dir.trim_end_matches('/'))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

const SANDBOX_ROOTS: [&str; 3] = ["Containers", "Group Containers", "Application Scripts"];

/// Isi container hanya folder `Data` milik aplikasinya, dan membacanya membuat
/// macOS meminta izin mengakses data aplikasi lain.
fn is_sandbox_root(root: &Path) -> bool {
    cfg!(target_os = "macos")
        && root
            .file_name()
            .is_some_and(|n| SANDBOX_ROOTS.iter().any(|root| n == *root))
}

fn is_real_dir(p: &Path) -> bool {
    p.symlink_metadata().is_ok_and(|m| m.is_dir())
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Isi folder, urut nama; kosong bila tidak ada atau tidak boleh dibaca.
fn children(dir: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    paths.sort();
    paths
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn app(name: &str, id: Option<&str>) -> InstalledApp {
        InstalledApp {
            name: name.into(),
            id: id.map(String::from),
            ..Default::default()
        }
    }

    /// Path absolut di OS mana pun; di Windows "/x" tanpa drive tidak absolut.
    fn abs(path: &str) -> PathBuf {
        if cfg!(windows) {
            format!("C:{}", path.replace('/', "\\")).into()
        } else {
            path.into()
        }
    }

    fn bar() -> InstalledApp {
        app("Bar", Some("com.foo.Bar"))
    }

    fn root_with(entries: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for entry in entries {
            let path = dir.path().join(entry);
            if entry.ends_with('/') {
                fs::create_dir_all(path).unwrap();
            } else {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, "x").unwrap();
            }
        }
        dir
    }

    fn roots(dir: &tempfile::TempDir) -> Vec<PathBuf> {
        vec![dir.path().to_path_buf()]
    }

    fn relative(dir: &tempfile::TempDir, paths: &[PathBuf]) -> Vec<String> {
        let mut names: Vec<String> = paths
            .iter()
            .map(|p| p.strip_prefix(dir.path()).unwrap())
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .collect();
        names.sort();
        names
    }

    fn leftovers(app: &InstalledApp, dir: &tempfile::TempDir) -> Vec<String> {
        relative(dir, &find_leftovers(app, &roots(dir)))
    }

    fn orphans(apps: &[InstalledApp], dir: &tempfile::TempDir) -> Vec<String> {
        let found = find_orphan_leftovers(apps, &roots(dir));
        relative(dir, &found.into_iter().map(|o| o.path).collect::<Vec<_>>())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn application_scripts_match_like_containers() {
        let library = root_with(&[
            "Application Scripts/com.foo.Bar/",
            "Application Scripts/com.foo.Bar.Extension/",
            "Application Scripts/AB12CD34EF.com.foo.Bar/",
            "Application Scripts/com.foo.Barista/",
            // Isi folder aplikasi lain tidak ditelusuri.
            "Application Scripts/com.lain.App/com.foo.Bar/",
        ]);
        let root = library.path().join("Application Scripts");
        assert_eq!(
            relative(&library, &find_leftovers(&bar(), &[root])),
            [
                "Application Scripts/AB12CD34EF.com.foo.Bar",
                "Application Scripts/com.foo.Bar",
                "Application Scripts/com.foo.Bar.Extension",
            ]
        );
        let scripts = Path::new("Library/Application Scripts");
        assert!(leftover_roots().iter().any(|r| r.ends_with(scripts)));
    }

    #[test]
    fn helpers_are_matched_by_app_id_only() {
        let proc = |pid, name: &str, exe: &str| ProcInfo {
            pid,
            name: name.into(),
            exe: Some(abs(exe)),
            ..Default::default()
        };
        let procs = [
            proc(1, "AB12CD34EF.com.foo.Bar.Helper", "/x/helper"),
            proc(2, "terpotong", "/x/AB12CD34EF.com.foo.Bar.Helper"),
            proc(3, "Ext", "/x/com.foo.Bar.Ext.appex/Contents/MacOS/Ext"),
            proc(4, "Barista", "/x/com.foo.Barista"),
            // Nama aplikasi saja bukan bukti.
            proc(5, "Bar", "/x/Bar"),
            // Argumen atau folder biasa juga bukan.
            proc(6, "sh", "/x/com.foo.Bar/sh"),
            proc(7, "com.foo.Bar.canary", "/x/canary"),
            proc(8, "com.foo.Bar.Helper", "/Applications/Lain.app/h"),
        ];
        let mut other = app("Lain", Some("com.lain.App"));
        other.location = abs("/Applications/Lain.app");
        let canary = app("Bar Canary", Some("com.foo.Bar.canary"));
        let apps = [bar(), canary, other];
        assert_eq!(helper_processes(&bar(), &apps, &procs), [1, 2, 3]);
        let short = app("node", Some("node"));
        let node = [proc(9, "node", "/x/node")];
        assert!(helper_processes(&short, &apps, &node).is_empty());
    }

    #[test]
    fn bundle_id_exact() {
        for name in [
            "com.foo.Bar",
            "com.foo.Bar.plist",
            "com.foo.Bar.savedState",
            "com.foo.Bar.helper",
            "group.com.foo.Bar",
            "AB12CD34EF.com.foo.Bar.shared",
            "group.AB12CD34EF.com.foo.Bar",
        ] {
            assert!(is_leftover_of(&bar(), name), "{name}");
        }
        for name in ["com.foo.Barista", "com.foo", "com.foo.Baz", "x.com.foo.Bar"] {
            assert!(!is_leftover_of(&bar(), name), "{name}");
        }
    }

    /// `com.google.chrome.for.testing` bukan milik `com.google.Chrome`.
    #[test]
    fn bundle_id_is_case_sensitive() {
        let chrome = app("Google Chrome", Some("com.google.Chrome"));
        assert!(!is_leftover_of(&chrome, "com.google.chrome.for.testing"));
    }

    #[test]
    fn short_ids_never_match_a_whole_vendor() {
        let vendor = app("Suite", Some("com.foo"));
        assert!(!is_leftover_of(&vendor, "com.foo.Bar"));
        let single = app("Kode", Some("code"));
        assert!(!is_leftover_of(&single, "code.backup"));
        assert!(is_leftover_of(&single, "code"));
        assert!(!is_leftover_of(&app("Go", Some("go")), "go"));
    }

    #[test]
    fn name_component_exact() {
        let notes = app("Notes", None);
        assert!(is_leftover_of(&notes, "Notes"));
        assert!(is_leftover_of(&notes, "notes"));
        assert!(!is_leftover_of(&notes, "MyNotesApp"));
        assert!(!is_leftover_of(&notes, "notes-backup"));
    }

    #[test]
    fn name_with_spaces() {
        let code = app("Visual Studio Code", None);
        for name in [
            "Visual Studio Code",
            "visual-studio-code",
            "VisualStudioCode",
        ] {
            assert!(is_leftover_of(&code, name), "{name}");
        }
    }

    #[test]
    fn short_generic_and_vendor_names_never_match() {
        for name in ["Go", "", "--", "Helper", "Update", "Google", "Microsoft"] {
            assert!(!is_leftover_of(&app(name, None), name), "{name}");
        }
    }

    #[test]
    fn system_entries() {
        for name in [
            "com.apple.x",
            "group.com.apple.notes",
            "Apple",
            "Microsoft",
            "CrashReporter",
            ".DS_Store",
            ".localized",
            "fontconfig",
            "systemd",
            "Packages",
            "Temp",
            "group.is.workflow.shortcuts",
            "create-next-app-nodejs",
            "502A2D58-DF59-45D3-8B35-1083929E020E",
        ] {
            assert!(is_system_entry(name), "{name}");
        }
        for name in ["com.gone.OldApp", "Slack", "com.applesauce.App"] {
            assert!(!is_system_entry(name), "{name}");
        }
    }

    #[test]
    fn find_leftovers_tempdir() {
        let dir = root_with(&["com.foo.Bar/", "Bar/", "Other/"]);
        assert_eq!(leftovers(&bar(), &dir), ["Bar", "com.foo.Bar"]);
    }

    #[test]
    fn nested_leftovers_need_an_id_or_a_vendor_folder() {
        let dir = root_with(&[
            "Google/Chrome/",
            "Google/DriveFS/",
            "ByHost/com.foo.Bar.1234.plist",
            "Foo/Bar/Bar/",
            "Other/Bar/",
            "Other/deep/com.foo.Bar/",
            "com.apple.store/com.foo.Bar/",
        ]);
        assert_eq!(
            leftovers(&bar(), &dir),
            ["ByHost/com.foo.Bar.1234.plist", "Foo/Bar"]
        );
        let chrome = app("Google Chrome", Some("com.google.Chrome"));
        assert_eq!(leftovers(&chrome, &dir), ["Google/Chrome"]);
    }

    #[test]
    fn leftovers_skip_the_app_itself_and_missing_or_protected_roots() {
        let dir = root_with(&["Bar/", "com.foo.Bar/"]);
        let mut bar = bar();
        bar.location = dir.path().join("Bar");
        assert_eq!(leftovers(&bar, &dir), ["com.foo.Bar"]);
        assert!(find_leftovers(&bar, &[dir.path().join("tidak-ada")]).is_empty());

        let home = dirs::home_dir().unwrap();
        let name = home.file_name().unwrap().to_string_lossy().into_owned();
        let same_as_home = app(&name, None);
        let found = find_leftovers(&same_as_home, &[home.parent().unwrap().to_path_buf()]);
        assert!(!found.contains(&home));
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_folders_are_not_followed() {
        let target = root_with(&["com.foo.Bar/"]);
        let dir = root_with(&["Asli/"]);
        std::os::unix::fs::symlink(target.path(), dir.path().join("Vendor")).unwrap();
        assert!(leftovers(&bar(), &dir).is_empty());
        assert_eq!(orphans(&[], &dir), ["Asli"]);
    }

    #[test]
    fn entries_of_a_more_specific_app_are_claimed() {
        let chrome = app("Google Chrome", Some("com.google.Chrome"));
        let canary = app("Google Chrome Canary", Some("com.google.Chrome.canary"));
        let apps = [chrome.clone(), canary.clone()];
        let entry = Path::new("/x/com.google.Chrome.canary.plist");
        assert!(is_claimed_by_other(&chrome, &apps, entry));
        assert!(!is_claimed_by_other(&canary, &apps, entry));
        let own = Path::new("/x/com.google.Chrome.plist");
        assert!(!is_claimed_by_other(&chrome, &apps, own));
    }

    fn registry(values: &[(&str, &str)]) -> Option<InstalledApp> {
        registry_app(
            |key| {
                let found = values.iter().find(|(k, _)| *k == key);
                found.map(|(_, v)| v.to_string())
            },
            false,
        )
    }

    fn registry_location(name: &str, key: &str, value: &str) -> String {
        let app = registry(&[("DisplayName", name), (key, value)]).unwrap();
        app.location.to_string_lossy().into_owned()
    }

    #[test]
    fn registry_values_become_an_app() {
        let app = registry(&[
            ("DisplayName", " Foo Bar "),
            ("InstallLocation", r#""C:\Program Files\Foo Bar\""#),
            ("UninstallString", r#" "C:\Lain\unins000.exe" /S "#),
        ])
        .unwrap();
        assert_eq!(app.name, "Foo Bar");
        assert_eq!(app.id, None);
        assert_eq!(app.location, Path::new(r"C:\Program Files\Foo Bar\"));
        assert_eq!(
            app.uninstaller.as_deref(),
            Some(r#""C:\Lain\unins000.exe" /S"#)
        );
        assert_eq!(app.size, 0);

        assert!(registry(&[("UninstallString", "x")]).is_none());
        assert!(registry(&[("DisplayName", " ")]).is_none());
        assert!(registry(&[("DisplayName", "KB1"), ("ParentKeyName", "Foo")]).is_none());
        assert!(registry_app(|_| Some("Foo".into()), true).is_none());
    }

    #[test]
    fn missing_install_location_comes_from_the_uninstaller_or_icon() {
        let code = r"C:\Users\a\AppData\Local\Programs\Microsoft VS Code";
        let name = "Microsoft Visual Studio Code (User)";
        for (key, value) in [
            (
                "UninstallString",
                format!(r#""{code}\unins000.exe" /SILENT"#),
            ),
            ("UninstallString", format!(r"{code}\unins000.exe /SILENT")),
            ("DisplayIcon", format!(r"{code}\Code.exe,0")),
            ("DisplayIcon", format!(r#""{code}\Code.EXE""#)),
        ] {
            assert_eq!(registry_location(name, key, &value), code, "{value}");
        }
        // Ikon di subfolder umum atau folder versi.
        assert_eq!(
            registry_location(
                "Google Chrome",
                "DisplayIcon",
                r"C:\Program Files\Google\Chrome\Application\120.0.1\chrome.exe,0"
            ),
            r"C:\Program Files\Google\Chrome"
        );
        // MSI hanya menyebut MsiExec, tetapi ikonnya menunjuk foldernya.
        let app = registry(&[
            ("DisplayName", "Foo"),
            ("InstallLocation", ""),
            ("UninstallString", "MsiExec.exe /X{AAAA}"),
            ("DisplayIcon", r"C:\Program Files\Foo\foo.ico"),
        ]);
        assert_eq!(app.unwrap().location, Path::new(r"C:\Program Files\Foo"));
        // Lokasi yang terlalu luas dianggap tidak ada.
        let app = registry(&[
            ("DisplayName", "Foo"),
            ("InstallLocation", r"C:\Program Files\"),
            ("UninstallString", r"C:\Program Files\Foo\u.exe"),
        ]);
        assert_eq!(app.unwrap().location, Path::new(r"C:\Program Files\Foo"));
    }

    #[test]
    fn host_and_vendor_folders_are_never_removable() {
        let chrome = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
        let edge = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";
        let steam = r"C:\Program Files (x86)\Steam\steam.exe";
        let vs = r"C:\Program Files (x86)\Microsoft Visual Studio\Installer\setup.exe";
        let hosts = [
            (
                "YouTube",
                format!(r#""{chrome}" --profile-directory=Default --uninstall-app-id=abc"#),
            ),
            (
                "Outlook (PWA)",
                format!(r#""{edge}" --uninstall-app-id=abc"#),
            ),
            ("Dota 2", format!(r#""{steam}" steam://uninstall/570"#)),
            ("Dota 2", format!("{steam} STEAM://uninstall/570")),
            (
                "Visual Studio Community 2022",
                format!(r#""{vs}" uninstall --installPath x"#),
            ),
        ];
        for (name, command) in &hosts {
            // Ikonnya pun bisa menunjuk program induknya.
            let icon = command.split('"').nth(1).unwrap_or(steam);
            let mut values = vec![
                ("DisplayName", *name),
                ("UninstallString", command.as_str()),
            ];
            let app = registry(&values).unwrap();
            assert_eq!(app.location, Path::new(""), "{command}");
            assert!(removable_paths(&app, &[]).is_empty(), "{command}");
            values.push(("DisplayIcon", icon));
            let app = registry(&values).unwrap();
            assert!(app.location_derived || app.location == Path::new(""));
            assert!(removable_paths(&app, &[]).is_empty(), "{command}");
        }
        let foo = registry(&[
            ("DisplayName", "Foo"),
            (
                "UninstallString",
                r"C:\Program Files\Acme\Uninstall\foo.exe",
            ),
        ])
        .unwrap();
        assert!(foo.location_derived);
        assert!(removable_paths(&foo, &[]).is_empty());
    }

    #[test]
    fn only_a_recorded_location_is_not_derived() {
        let recorded = registry(&[
            ("DisplayName", "Foo"),
            ("InstallLocation", r"C:\Program Files\Foo"),
        ]);
        assert!(!recorded.unwrap().location_derived);
        for (key, value) in [
            ("UninstallString", r"C:\Program Files\Foo\u.exe"),
            ("DisplayIcon", r"C:\Program Files\Foo\foo.exe,0"),
        ] {
            let app = registry(&[("DisplayName", "Foo"), (key, value)]).unwrap();
            assert!(app.location_derived, "{key}");
        }
        assert!(
            !registry(&[("DisplayName", "Foo")])
                .unwrap()
                .location_derived
        );
    }

    #[test]
    fn derived_locations_only_protect() {
        let dir = root_with(&["Host.app/", "Simpanan/", "Biasa.app/"]);
        let mut guess = app("Foo", None);
        guess.location = dir.path().join("Host.app");
        guess.location_derived = true;
        let data = dir.path().join("Simpanan");
        let leftover = std::slice::from_ref(&data);
        assert_eq!(removable_paths(&guess, leftover), *leftover);
        let inside = ProcInfo {
            pid: 1001,
            exe: Some(guess.location.join("host.exe")),
            ..Default::default()
        };
        assert!(app_processes(&guess, &[inside]).is_empty());
        assert_eq!(
            orphans(std::slice::from_ref(&guess), &dir),
            ["Biasa.app", "Simpanan"]
        );
        let other = app("Lain", None);
        let apps = [guess.clone(), other.clone()];
        assert!(is_claimed_by_other(&other, &apps, &guess.location));
        assert!(is_claimed_by_other(
            &other,
            &apps,
            &guess.location.join("x")
        ));
        assert!(is_claimed_by_other(&other, &apps, dir.path()));
        assert!(!is_claimed_by_other(&other, &apps, &data));

        let mut known = app("Biasa", None);
        known.location = dir.path().join("Biasa.app");
        let both = [known.location.clone(), data.clone()];
        assert_eq!(removable_paths(&known, leftover), both);
        assert_eq!(removable_paths(&known, &both), both);
        assert!(removable_paths(&other, &[]).is_empty());
        known.location = dirs::home_dir().unwrap();
        assert!(removable_paths(&known, &[dirs::home_dir().unwrap()]).is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn only_app_bundles_are_removable_locations() {
        let dir = root_with(&["Folder/"]);
        let mut folder = app("Folder", None);
        folder.location = dir.path().join("Folder");
        assert!(removable_paths(&folder, &[]).is_empty());
    }

    #[test]
    fn guesses_covering_another_app_are_dropped() {
        let at = |name: &str, location: &str, derived| InstalledApp {
            location: location.into(),
            location_derived: derived,
            ..app(name, None)
        };
        let mut apps = [
            at("Host", "/p/Host", false),
            at("Sama", "/p/Host", true),
            at("Luas", "/p", true),
            at("Dalam", "/p/Host/sub", true),
            at("Sendiri", "/q/Sendiri", true),
            at("Kosong", "", false),
        ];
        drop_shared_guesses(&mut apps);
        let locations: Vec<_> = apps.iter().map(|a| a.location.to_str().unwrap()).collect();
        assert_eq!(
            locations,
            ["/p/Host", "", "", "/p/Host/sub", "/q/Sendiri", ""]
        );
        assert!(!apps[1].location_derived);
    }

    /// Dua aplikasi satu vendor yang menebak folder sama tetap melindunginya.
    #[test]
    fn equal_guesses_keep_protecting_their_folder() {
        for name in ["Foo", "Bar"] {
            let command = format!(r"C:\Users\a\AppData\Local\Acme\{name}-uninst.exe");
            assert_eq!(
                registry_location(name, "UninstallString", &command),
                r"C:\Users\a\AppData\Local\Acme"
            );
        }
        let dir = root_with(&["Acme/", "Lama/"]);
        let mut apps = [app("Foo", None), app("Bar", None)];
        for app in &mut apps {
            app.location = dir.path().join("Acme");
            app.location_derived = true;
        }
        drop_shared_guesses(&mut apps);
        assert_eq!(orphans(&apps, &dir), ["Lama"]);
        assert!(apps.iter().all(|a| removable_paths(a, &[]).is_empty()));
    }

    #[test]
    fn desktop_exec_is_never_removable() {
        let text = "[Desktop Entry]\nName=Foo\nExec=/opt/foo/foo %U\n";
        let foo = parse_desktop("foo", text).unwrap();
        assert_eq!(foo.location, Path::new("/opt/foo/foo"));
        // Di macOS lokasi non-bundle memang ditolak, jadi periksa tandanya juga.
        assert!(foo.location_derived);
        assert!(removable_paths(&foo, &[]).is_empty());
        let unknown = parse_desktop("x", "[Desktop Entry]\nName=X\nExec=env foo\n").unwrap();
        assert!(!unknown.location_derived);
    }

    /// Aplikasi web dan game Steam berjalan di dalam program induknya.
    #[test]
    fn hosted_desktop_apps_have_no_location() {
        for (program, args) in [
            ("/usr/bin/chromium", "--app-id=abc"),
            (
                "/opt/google/chrome/google-chrome",
                "--profile-directory=Default --app-id=abc",
            ),
            ("/usr/games/steam-run", "steam://rungameid/570"),
        ] {
            let text = format!("[Desktop Entry]\nName=YouTube\nExec={program} {args}\n");
            let hosted = parse_desktop("chrome-abc-Default", &text).unwrap();
            assert_eq!(hosted.location, Path::new(""), "{program}");
            assert!(!hosted.location_derived);
            let host = ProcInfo {
                pid: 1001,
                exe: Some(program.into()),
                ..Default::default()
            };
            assert!(app_processes(&hosted, &[host]).is_empty());
            assert!(removable_paths(&hosted, &[]).is_empty());
        }
    }

    #[test]
    fn derived_locations_match_only_the_exact_program() {
        let proc = |pid, exe: &str| ProcInfo {
            pid,
            exe: Some(abs(exe)),
            ..Default::default()
        };
        let procs = [
            proc(1001, "/opt/foo/foo"),
            proc(1002, "/opt/foo/foo-helper"),
            proc(1003, "/opt/foo/foo/sub"),
        ];
        let mut foo = app("Foo", None);
        foo.location_derived = true;
        assert!(app_processes(&foo, &procs).is_empty());
        foo.location = abs("/opt/foo/foo");
        assert_eq!(app_processes(&foo, &procs), [1001]);
        // Tebakan Windows berupa folder, jadi tidak pernah sama dengan program.
        foo.location = abs("/opt/foo");
        assert!(app_processes(&foo, &procs).is_empty());
    }

    #[test]
    fn an_app_with_a_computed_size_is_still_itself() {
        let mut listed = bar();
        listed.location = "/x/Bar.app".into();
        let sized = InstalledApp {
            size: 42,
            ..listed.clone()
        };
        let own = Path::new("/x/com.foo.Bar");
        assert!(!is_claimed_by_other(&sized, &[listed.clone()], own));
        assert!(!is_claimed_by_other(
            &sized,
            &[listed.clone()],
            &sized.location
        ));
        let mut copy = listed;
        copy.location = "/y/Bar.app".into();
        assert!(is_claimed_by_other(&sized, &[copy], own));
    }

    #[test]
    fn shared_folders_are_never_derived_as_a_location() {
        for value in [
            "MsiExec.exe /I{AAAA}",
            r"C:\Windows\System32\MsiExec.exe /X{AAAA}",
            r"C:\Windows\Installer\{AAAA}\foo.exe",
            r"C:\ProgramData\Package Cache\{AAAA}\foo.exe /uninstall",
            r"C:\Program Files (x86)\InstallShield Installation Information\{A}\foo.exe",
            r"C:\Program Files\foo.exe",
            r"C:\Program Files\Common Files\Foo\foo.exe",
            r"C:\Program Files\Google\foo.exe",
            r"C:\foo.exe",
            r"C:\Users\foo\foo.exe",
            r"C:\Users\foo\Downloads\foo.exe",
            r"C:\Users\foo\AppData\Local\foo.exe",
            r"C:\Program Files\Foo\..\foo.exe",
            r"D:\Games\foo.exe",
            r"%ProgramFiles%\Foo\foo.exe",
            r"Foo\foo.exe",
            "",
        ] {
            assert_eq!(
                registry_location("Foo", "UninstallString", value),
                "",
                "{value}"
            );
        }
        // "Launcher" terlalu umum, tetapi induknya bukan milik aplikasi ini.
        assert_eq!(
            registry_location("Foo", "UninstallString", r"D:\Games\Launcher\u.exe"),
            ""
        );
    }

    #[test]
    fn versioned_names_match_their_plain_folder() {
        let dir = root_with(&["Cursor/", "Cursor Beta/"]);
        for name in [
            "Cursor 1.2.3",
            "Cursor v1.2.3",
            "Cursor 1.2.3 (User)",
            "Cursor (x64)",
            "Cursor (64-bit)",
        ] {
            assert_eq!(leftovers(&app(name, None), &dir), ["Cursor"], "{name}");
        }
        let dir = root_with(&["Mozilla/Firefox/"]);
        let firefox = app("Mozilla Firefox (x64 en-US)", None);
        assert_eq!(leftovers(&firefox, &dir), ["Mozilla/Firefox"]);
        // Angka tunggal dan keterangan lain bisa berarti aplikasi berbeda.
        for name in ["Cursor 2", "Cursor2", "Cursor (Beta)"] {
            assert!(!is_leftover_of(&app(name, None), "Cursor"), "{name}");
        }
        for name in ["Google 1.2.3", "Update 1.2.3", "Go 1.2.3"] {
            let plain = name.split(' ').next().unwrap();
            assert!(!is_leftover_of(&app(name, None), plain), "{name}");
        }
        let old = app("Cursor 1.2.3", None);
        let apps = [old.clone(), app("Cursor", None)];
        assert!(is_claimed_by_other(&old, &apps, Path::new("/x/Cursor")));
        assert!(!is_claimed_by_other(
            &apps[1],
            &apps,
            Path::new("/x/Cursor")
        ));
    }

    #[test]
    fn orphans_exclude_folders_sharing_a_distinctive_word() {
        let dir = root_with(&[
            "BraveSoftware/",
            "Browserino/",
            "com.brave.Thing/",
            "Slack/",
        ]);
        let by_name = app("Brave Web Browser", Some("x-y"));
        assert_eq!(orphans(&[by_name], &dir), ["Browserino", "Slack"]);
        let by_id = app("Peramban", Some("brave-browser"));
        assert_eq!(orphans(&[by_id], &dir), ["Browserino", "Slack"]);
        let dir = root_with(&["Code/", "CodeOther/", "vlc/"]);
        let code = app("Microsoft Visual Studio Code (User)", None);
        let vlc = app("VLC media player", None);
        assert_eq!(orphans(&[code, vlc], &dir), ["CodeOther"]);
        // Hanya untuk mengecualikan yatim, bukan untuk mengklaim sisa.
        let brave = app("Brave Web Browser", Some("brave-browser"));
        let dir = root_with(&["BraveSoftware/"]);
        assert!(leftovers(&brave, &dir).is_empty());
    }

    #[test]
    fn folders_inside_another_app_are_not_leftovers() {
        let dir = root_with(&["obsidian/Backup/", "Obsidian/Backup/", "Acme/Backup/"]);
        let backup = app("Obsidian Backup", Some("obsidian-backup"));
        assert!(leftovers(&backup, &dir).is_empty());
        let vendored = app("Acme Backup", Some("com.acme.tool"));
        assert_eq!(leftovers(&vendored, &dir), ["Acme/Backup"]);

        let apps = [backup.clone(), app("Obsidian", None)];
        let nested = Path::new("/x/obsidian/Backup");
        assert!(is_claimed_by_other(&backup, &apps, nested));
        assert!(!is_claimed_by_other(&apps[1], &apps, nested));
    }

    #[test]
    fn orphans_exclude_installed_and_system() {
        // Perintah bawaan OS; alat seperti git belum tentu terpasang.
        let command = if cfg!(windows) { "robocopy" } else { "mkdir" };
        let (plain, vendored) = (format!("{command}/"), format!("com.vendor.{command}/"));
        let dir = root_with(&[
            "com.foo.Bar/",
            "com.apple.Safari/",
            "Microsoft/",
            "com.gone.OldApp/",
            ".DS_Store",
            &plain,
            &vendored,
            "Updater/",
        ]);
        let found = find_orphan_leftovers(&[bar()], &roots(&dir));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, dir.path().join("com.gone.OldApp"));
        assert_eq!(found[0].size, 0);
        assert!(found[0].modified.is_some());
    }

    #[test]
    fn orphans_exclude_relatives_of_installed_apps() {
        let zoom = app("zoom.us", Some("us.zoom.xos"));
        let code = app("Visual Studio Code", Some("com.microsoft.VSCode"));
        let open = app("OpenCode", Some("ai.opencode.desktop"));
        let dir = root_with(&[
            "rune-opencode.stable/",
            "ZoomUpdater/",
            "us.zoom.updater.plist",
            "COM.MICROSOFT.VSCODE.ShipIt/",
            "com.microsoft.autoupdate2/",
            "com.microsoft.teams2/",
            "Slack/",
        ]);
        assert_eq!(
            orphans(&[zoom, code, open], &dir),
            ["Slack", "com.microsoft.teams2"]
        );
    }

    #[test]
    fn loose_files_are_orphans_only_with_a_reverse_dns_name() {
        let dir = root_with(&["mimeapps.list", "pbs.plist", "com.gone.OldApp.plist"]);
        assert_eq!(orphans(&[], &dir), ["com.gone.OldApp.plist"]);
    }

    #[test]
    fn orphans_exclude_roots_and_install_folders() {
        let dir = root_with(&["Programs/Gone/", "Vendorish/App/bin", "Gone2/"]);
        let mut installed = app("Lain", None);
        installed.location = dir.path().join("Vendorish/App");
        let roots = [dir.path().to_path_buf(), dir.path().join("Programs")];
        let found = find_orphan_leftovers(&[installed], &roots);
        let paths: Vec<_> = found.into_iter().map(|o| o.path).collect();
        assert_eq!(relative(&dir, &paths), ["Gone2", "Programs/Gone"]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn bundles_are_read_with_their_embedded_helpers() {
        let plist = |id: &str, name: &str| {
            format!(
                "<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>{id}</string>\
                 <key>CFBundleName</key><string>{name}</string></dict></plist>"
            )
        };
        let dir = root_with(&[
            "Suite/Foo Bar.app/Contents/Library/H.app/Contents/",
            "x.txt",
        ]);
        let bundle = dir.path().join("Suite/Foo Bar.app");
        fs::write(
            bundle.join("Contents/Info.plist"),
            plist("com.foo.Bar", "Fubar"),
        )
        .unwrap();
        fs::write(
            bundle.join("Contents/Library/H.app/Contents/Info.plist"),
            plist("net.other.Agent", "H"),
        )
        .unwrap();
        let apps = apps_in(dir.path());
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].name, "Foo Bar");
        assert_eq!(apps[0].id.as_deref(), Some("com.foo.Bar"));
        assert_eq!(apps[0].location, bundle);

        let data = root_with(&["Fubar/", "net.other.Agent/", "com.gone.OldApp/"]);
        assert_eq!(orphans(&apps, &data), ["com.gone.OldApp"]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn launch_job_with_existing_program_is_not_an_orphan() {
        let dir = root_with(&["LaunchAgents/"]);
        let root = dir.path().join("LaunchAgents");
        for (name, program) in [("org.a.live", "/bin/sh"), ("org.a.dead", "/tidak/ada")] {
            let xml = format!(
                "<plist version=\"1.0\"><dict><key>ProgramArguments</key>\
                 <array><string>{program}</string></array></dict></plist>"
            );
            fs::write(root.join(format!("{name}.plist")), xml).unwrap();
        }
        let found = find_orphan_leftovers(&[], std::slice::from_ref(&root));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, root.join("org.a.dead.plist"));
    }

    #[test]
    fn desktop_file_becomes_an_app() {
        let text = "[Desktop Entry]\nType=Application\nName=Foo Bar\nName[id]=Lain\n\
                    Exec=\"/opt/foo bar/foo\" --new %U\n[Desktop Action x]\nName=Salah\nExec=salah\n";
        let app = parse_desktop("org.foo.Bar", text).unwrap();
        assert_eq!(app.name, "Foo Bar");
        assert_eq!(app.id.as_deref(), Some("org.foo.Bar"));
        assert_eq!(app.location, Path::new("/opt/foo bar/foo"));
        for exec in ["python3 /opt/x.py", "env A=1 foo", "/usr/bin/flatpak run x"] {
            let text = format!("[Desktop Entry]\nName=X\nExec={exec}\n");
            assert_eq!(parse_desktop("x", &text).unwrap().location, Path::new(""));
        }
        assert!(parse_desktop("x", "[Desktop Entry]\nName=X\nHidden=true\n").is_none());
        assert!(parse_desktop("x", "[Desktop Entry]\nName=X\nType=Link\n").is_none());
        assert!(parse_desktop("x", "bukan desktop").is_none());
    }

    #[test]
    fn flatpak_and_snap_lists() {
        let apps = parse_flatpak("org.gimp.GIMP\n\ncom.slack.Slack\n");
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].name, "GIMP");
        assert_eq!(apps[0].id.as_deref(), Some("org.gimp.GIMP"));
        assert_eq!(
            apps[0].uninstaller.as_deref(),
            Some("flatpak uninstall org.gimp.GIMP")
        );
        let apps = parse_snap(
            "Name    Version  Rev  Tracking  Publisher  Notes\n\
             core22  1        2    latest    canonical  base\n\
             code    1.9      3    latest    vscode     classic\n",
        );
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].name, "code");
        assert_eq!(apps[0].uninstaller.as_deref(), Some("snap remove code"));
    }

    #[test]
    fn orphan_processes_match_by_id_or_name() {
        let proc = |pid, name: &str, exe: &str| ProcInfo {
            pid,
            name: name.into(),
            exe: Some(exe.into()),
            ..Default::default()
        };
        let procs = [
            proc(1, "com.contoh.foozle.Helper", "/x/Helper"),
            proc(2, "Foozle", "/Volumes/F/Foozle.app/Contents/MacOS/Foozle"),
            proc(3, "node", "/x/node"),
        ];
        let pids = |path: &str| -> Vec<u32> {
            let found = orphan_processes(Path::new(path), &[], &procs);
            found.into_iter().map(|(pid, _)| pid).collect()
        };
        assert_eq!(pids("/L/Preferences/com.contoh.foozle.plist"), [1]);
        assert_eq!(pids("/L/Application Support/Foozle"), [2]);
        assert!(pids("/L/Caches/com.contoh.lain").is_empty());
    }

    #[test]
    fn app_processes_are_inside_location() {
        let proc = |pid, exe: &str| ProcInfo {
            pid,
            exe: Some(abs(exe)),
            ..Default::default()
        };
        let procs = [
            proc(1001, "/Applications/Foo.app/Contents/MacOS/Foo"),
            proc(1002, "/Applications/Foo.app.bak/Foo"),
            proc(1003, "/Applications/Other.app/Contents/MacOS/Foo"),
            ProcInfo {
                pid: 1004,
                ..Default::default()
            },
        ];
        let mut foo = app("Foo", None);
        assert!(app_processes(&foo, &procs).is_empty());
        foo.location = abs("/");
        assert!(app_processes(&foo, &procs).is_empty());
        foo.location = abs("/Applications/Foo.app");
        assert_eq!(app_processes(&foo, &procs), [1001]);
        foo.location = abs("/Applications/Other.app/Contents/MacOS/Foo");
        assert_eq!(app_processes(&foo, &procs), [1003]);
    }

    #[test]
    fn listing_the_real_system_does_not_panic() {
        let apps = list_apps();
        assert!(apps.iter().all(|a| a.size == 0));
        assert!(leftover_roots().iter().all(|r| r.is_absolute()));
    }

    #[test]
    fn msi_restart_codes_are_success() {
        assert!(needs_restart(3010) && needs_restart(1641));
        // 1602: dibatalkan user; 1603: gagal.
        assert!(![0, 1602, 1603].into_iter().any(needs_restart));
    }

    #[test]
    fn splits_uninstall_commands() {
        for (text, program, args) in [
            (
                r#""C:\Program Files\Foo\unins000.exe" /SILENT"#,
                r"C:\Program Files\Foo\unins000.exe",
                "/SILENT",
            ),
            (
                r"C:\Program Files\Foo Bar\uninstall.exe _?=C:\Foo",
                r"C:\Program Files\Foo Bar\uninstall.exe",
                r"_?=C:\Foo",
            ),
            ("MsiExec.exe /I{12-AB}", "MsiExec.exe", "/X{12-AB}"),
            ("MsiExec.exe /X{12-AB}", "MsiExec.exe", "/X{12-AB}"),
            ("foo", "foo", ""),
        ] {
            let split = split_uninstaller(text).unwrap();
            assert_eq!(split, (program.to_string(), args.to_string()));
        }
        assert_eq!(split_uninstaller("  "), None);
        assert_eq!(split_uninstaller("\"\""), None);
    }

    #[cfg(unix)]
    #[test]
    fn uninstaller_reports_failure_and_can_stop_waiting() {
        let run = |command: &str, stop: bool| {
            let app = InstalledApp {
                uninstaller: Some(command.into()),
                ..Default::default()
            };
            run_uninstaller(&app, &AtomicBool::new(stop)).map_err(|e| e.to_string())
        };
        assert_eq!(run("true", false), Ok(false));
        assert!(run("false", false).unwrap_err().contains("gagal"));
        assert!(run("sleep 2", true).unwrap_err().contains("belum selesai"));
        assert!(run("", false).is_err());
    }
}
