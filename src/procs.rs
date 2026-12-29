//! Snapshot proses, klasifikasi, dan penghentian paksa yang aman.

use crate::safety::is_protected_process;
#[cfg(not(windows))]
use crate::util::{TOOL_TIMEOUT, output_of};
use crate::verdict::{self, Verdict};
use crate::{gpu, ports};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use sysinfo::{
    Pid, Process, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System, Uid, UpdateKind,
};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProcInfo {
    pub pid: u32,
    pub ppid: Option<u32>,
    pub name: String,
    pub exe: Option<PathBuf>,
    pub cmd: String,
    /// Folder kerja; `None` bila tidak boleh dibaca (proses user lain).
    pub cwd: Option<PathBuf>,
    /// Persen dari satu inti CPU; bisa lebih dari 100.
    pub cpu: f32,
    /// Byte memori residen.
    pub mem: u64,
    pub gpu: Option<f32>,
    pub age_secs: u64,
    /// Detik Unix saat proses mulai; pasangan `pid` untuk `kill_process`.
    pub start_time: u64,
    pub own_user: bool,
    pub has_window: bool,
    /// Daftar jendela berhasil dibaca; bila tidak, `has_window` bukan bukti.
    pub window_known: bool,
    /// Terhubung ke terminal yang masih terbuka; `None` bila tidak terbaca.
    pub tty: Option<bool>,
    /// Punya proses anak yang masih berjalan.
    pub has_children: bool,
    /// Memakai CPU dalam menit terakhir.
    pub recently_busy: bool,
    pub autostart: bool,
    pub ports: Vec<u16>,
    pub flags: ProcFlags,
    pub verdict: Verdict,
    /// Induknya dan aplikasi yang menjalankannya.
    pub launched_by: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProcFlags {
    pub background: bool,
    pub autostart: bool,
    pub unknown: bool,
    pub orphan: bool,
    /// Yatim yang tidak wajar: bukan layanan sistem, aplikasi, atau auto-start.
    pub stray: bool,
    pub agent_leftover: bool,
    pub protected: bool,
    /// RilsCleaner dijalankan dari proses ini, langsung atau tidak.
    pub session: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub procs: Vec<ProcInfo>,
    pub cpu_total: f32,
    pub mem_used: u64,
    pub mem_total: u64,
    pub gpu_total: Option<f32>,
    /// Disk tempat folder home; `None` bila tidak terbaca.
    pub storage: Option<Storage>,
}

/// Ruang sebuah disk, dalam byte.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Storage {
    pub total: u64,
    /// Yang masih bisa dipakai user.
    pub available: u64,
}

impl Storage {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.available)
    }
}

/// Disk yang titik kaitnya paling panjang membawahi `path`.
pub fn storage_of(disks: &[(PathBuf, Storage)], path: &Path) -> Option<Storage> {
    disks
        .iter()
        .filter(|(mount, s)| s.total > 0 && path.starts_with(mount))
        .max_by_key(|(mount, _)| mount.components().count())
        .map(|(_, s)| *s)
}

fn home_storage() -> Option<Storage> {
    let home = dirs::home_dir()?;
    let disks = sysinfo::Disks::new_with_refreshed_list();
    let disks: Vec<(PathBuf, Storage)> = disks
        .list()
        .iter()
        .map(|d| {
            let storage = Storage {
                total: d.total_space(),
                available: d.available_space(),
            };
            (d.mount_point().to_path_buf(), storage)
        })
        .collect();
    storage_of(&disks, &home)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KillOutcome {
    /// Berhenti sendiri setelah diminta (SIGTERM).
    Stopped,
    /// Dihentikan paksa (SIGKILL / TerminateProcess).
    Killed,
    AlreadyGone,
    Refused(String),
    Failed(String),
}

const ORPHAN_MIN_AGE_SECS: u64 = 120;
const WINDOWS_TTL: Duration = Duration::from_secs(5);
const AUTOSTART_TTL: Duration = Duration::from_secs(30);
#[cfg(unix)]
const TERM_WAIT: Duration = Duration::from_secs(2);
/// Persen satu inti; di atas ini proses dianggap sedang bekerja.
const BUSY_CPU: f32 = 1.0;
const BUSY_MEMORY: Duration = Duration::from_secs(60);
const KILL_WAIT: Duration = Duration::from_secs(2);

/// Nama proses dev untuk filter "Sisa agent".
const DEV_PROCESSES: &[&str] = &[
    "node",
    "python",
    "python3",
    "cargo",
    "rustc",
    "deno",
    "bun",
    "java",
    "ruby",
    "go",
    "npm",
    "pnpm",
    "yarn",
    "uvicorn",
    "gunicorn",
    "vite",
    "next-server",
    "esbuild",
    "playwright",
    "chromedriver",
];

/// Program lain yang hanya menjalankan skrip/perintah milik orang lain.
const SHELLS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "fish",
    "perl",
    "cmd",
    "powershell",
    "pwsh",
    "wscript",
    "cscript",
    "rundll32",
];

const KNOWN_DIRS: &[&str] = &[
    "/Applications",
    "/System",
    "/usr",
    "/bin",
    "/sbin",
    "/opt",
    "/Library",
    "/snap",
    "C:/Windows",
    "C:/Program Files",
    "C:/Program Files (x86)",
];

/// Yatim dari sini wajar: launchd/init memang induk layanan dan aplikasi.
const SYSTEM_APP_DIRS: &[&str] = &[
    "/System",
    "/Applications",
    "/Library",
    "/usr/libexec",
    "/usr/lib",
    "/usr/sbin",
    "/sbin",
    "/lib",
    "C:/Windows",
    "C:/Program Files",
    "C:/Program Files (x86)",
];

/// Program bawaan yang biasa menjalankan skrip orang lain (`/bin/bash x.sh`):
/// yatim dari sini tetap mencurigakan, tetapi belum tentu sisa agent.
const SYSTEM_BIN_DIRS: &[&str] = &["/bin", "/usr/bin"];

/// Program di sini bagian dari sistem operasi, bukan pilihan user.
const SYSTEM_PROGRAM_DIRS: &[&str] = &[
    "/System",
    "/Library/Apple",
    "/usr/libexec",
    "/usr/sbin",
    "/sbin",
    "/usr/lib/systemd",
    "/lib/systemd",
    "C:/Windows",
];

/// Program di `C:/Windows` yang biasa dijalankan user atau skripnya.
const WINDOWS_TOOLS: &[&str] = &["conhost", "notepad", "python", "msiexec", "wsl", "mspaint"];

const KNOWN_HOME_DIRS: &[&str] = &["Applications", ".cargo/bin", ".local/bin"];

/// Tandai proses hanya dari data di `p`; tidak menyentuh sistem.
pub fn classify(p: &ProcInfo, parent_alive: bool) -> ProcFlags {
    classify_as(p, parent_alive, !p.has_window)
}

fn classify_as(p: &ProcInfo, parent_alive: bool, background: bool) -> ProcFlags {
    let adopted = matches!(p.ppid, None | Some(1)) || !parent_alive;
    let orphan = p.own_user && adopted && p.age_secs > ORPHAN_MIN_AGE_SECS;
    let stray =
        orphan && !p.has_window && !p.autostart && !p.exe.as_deref().is_some_and(is_system_or_app);
    let system_bin = p.exe.as_deref().is_some_and(is_system_bin);
    let is_dev = is_dev(p);
    ProcFlags {
        background,
        autostart: p.autostart,
        unknown: p.exe.as_deref().is_some_and(|e| !in_known_dir(e)),
        orphan,
        stray,
        agent_leftover: (stray && !system_bin) || (background && !p.ports.is_empty() && is_dev),
        protected: refusal(p.pid, &p.name, p.exe.as_deref()).is_some(),
        session: false,
    }
}

pub(crate) fn is_dev(p: &ProcInfo) -> bool {
    names(p).any(|n| DEV_PROCESSES.contains(&n.as_str()))
}

pub(crate) fn is_shell(p: &ProcInfo) -> bool {
    names(p).any(|n| SHELLS.contains(&n.as_str()))
}

/// Bagian sistem operasi. Aplikasi bawaan seperti Terminal dan Safari tidak
/// termasuk: user sendiri yang membukanya.
fn is_system_program(exe: &Path) -> bool {
    let name = base_name(&file_name(&exe.to_string_lossy()));
    let exe = path_key(&exe.to_string_lossy());
    SYSTEM_PROGRAM_DIRS.iter().any(|d| is_inside(&exe, d))
        && !exe.contains(&path_key("/System/Applications/"))
        && !(is_inside(&exe, "C:/Windows")
            && [SHELLS, WINDOWS_TOOLS]
                .iter()
                .any(|l| l.contains(&name.as_str())))
}

/// Nama proses dan nama berkas exe-nya, dalam bentuk baku. Keduanya perlu
/// karena program bisa mengganti nama prosesnya (node menjadi "MainThread").
pub(crate) fn names(p: &ProcInfo) -> impl Iterator<Item = String> + use<> {
    let exe = p.exe.as_deref().map(|e| file_name(&e.to_string_lossy()));
    [Some(base_name(&p.name)), exe.map(|n| base_name(&n))]
        .into_iter()
        .flatten()
}

/// Huruf kecil, tanpa ".exe" dan tanpa keterangan ("next-server (v15)").
fn base_name(name: &str) -> String {
    let name = name.to_lowercase();
    let name = name.split(" (").next().unwrap_or_default();
    let name = name.strip_suffix(".exe").unwrap_or(name);
    // "python3.12" adalah python3.
    match name.strip_prefix("python3.") {
        Some(minor) if minor.bytes().all(|b| b.is_ascii_digit()) => "python3".into(),
        _ => name.to_string(),
    }
}

/// Komponen terakhir path Unix maupun Windows.
fn file_name(path: &str) -> String {
    let path = slashes(path);
    path.rsplit('/').next().unwrap_or_default().to_string()
}

/// Ubah "\" menjadi "/" hanya untuk path Windows; di Unix "\" bagian dari nama.
fn slashes(path: &str) -> String {
    if path.as_bytes().get(1) == Some(&b':') || path.starts_with(r"\\") {
        path.replace('\\', "/")
    } else {
        path.to_string()
    }
}

fn path_key(path: &str) -> String {
    let path = slashes(path);
    if cfg!(any(windows, target_os = "macos")) {
        path.to_lowercase()
    } else {
        path
    }
}

fn is_system_or_app(exe: &Path) -> bool {
    let exe = path_key(&exe.to_string_lossy());
    SYSTEM_APP_DIRS.iter().any(|d| is_inside(&exe, d))
        || cfg!(target_os = "macos")
            && dirs::home_dir()
                .is_some_and(|h| is_inside(&exe, &h.join("Applications").to_string_lossy()))
}

fn is_system_bin(exe: &Path) -> bool {
    let exe = path_key(&exe.to_string_lossy());
    SYSTEM_BIN_DIRS.iter().any(|d| is_inside(&exe, d))
}

/// `exe` sudah berupa `path_key`.
fn is_inside(exe: &str, dir: &str) -> bool {
    exe.strip_prefix(&path_key(dir))
        .is_some_and(|rest| rest.starts_with('/'))
}

fn in_known_dir(exe: &Path) -> bool {
    let exe = path_key(&exe.to_string_lossy());
    KNOWN_DIRS.iter().any(|d| is_inside(&exe, d))
        || dirs::home_dir().is_some_and(|home| {
            KNOWN_HOME_DIRS
                .iter()
                .any(|d| is_inside(&exe, &home.join(d).to_string_lossy()))
        })
}

/// Program yang terdaftar jalan otomatis.
#[derive(Debug, Clone)]
struct AutostartEntry {
    program: String,
    args: Vec<String>,
    /// Tujuan asli `program` bila berupa symlink (mis. Homebrew `opt/`).
    real: Option<String>,
}

impl AutostartEntry {
    fn new(program: &str, args: Vec<String>) -> Self {
        let real = Path::new(program)
            .is_absolute()
            .then(|| std::fs::canonicalize(program).ok())
            .flatten()
            .map(|p| p.to_string_lossy().into_owned());
        Self {
            program: program.to_string(),
            args,
            real,
        }
    }

    /// Lewati pembungkus `env A=1 ...` dan kode field .desktop (`%U`).
    fn from_argv(argv: Vec<String>) -> Option<Self> {
        let mut argv = argv.into_iter().peekable();
        if argv.peek().is_some_and(|p| file_name(p) == "env") {
            argv.next();
            while argv.next_if(|a| a.contains('=')).is_some() {}
        }
        let program = argv.next().filter(|p| !p.is_empty())?;
        let args = argv
            .filter(|a| !(a.len() == 2 && a.starts_with('%')))
            .collect();
        Some(Self::new(&program, args))
    }

    #[cfg(any(not(target_os = "macos"), test))]
    fn from_command(command: &str) -> Option<Self> {
        let command = command.trim();
        // Registry Windows sering berisi path berspasi tanpa tanda kutip.
        let lower = command.to_ascii_lowercase();
        if command.as_bytes().get(1) == Some(&b':')
            && let Some(end) = lower.find(".exe").map(|i| i + 4)
            && matches!(command.as_bytes().get(end), None | Some(b' '))
        {
            return Some(Self::new(&command[..end], split_args(&command[end..])));
        }
        Self::from_argv(split_args(command))
    }

    fn matches(&self, p: &ProcInfo) -> bool {
        let is_runner = |name: &str| DEV_PROCESSES.contains(&name) || SHELLS.contains(&name);
        let exe = p.exe.as_deref().map(|e| path_key(&e.to_string_lossy()));
        let is_path = self.program.contains(['/', '\\']);
        let same_program = if is_path {
            exe.is_some_and(|e| {
                e == path_key(&self.program)
                    || self.real.as_deref().is_some_and(|r| e == path_key(r))
            })
        } else {
            names(p).any(|n| n == base_name(&self.program))
        };
        if same_program {
            // Exe interpreter dipakai banyak proses; pembedanya argumen.
            let runner = is_runner(&base_name(&file_name(&self.program)));
            return !runner
                || (!self.args.is_empty() && contains_word(&p.cmd, &self.args.join(" ")));
        }
        is_path && names(p).any(|n| is_runner(&n)) && contains_word(&p.cmd, &self.program)
    }
}

/// `word` ada di `text` dan dibatasi spasi, tanda kutip, atau ujung teks.
fn contains_word(text: &str, word: &str) -> bool {
    let edge = |c: Option<char>| c.is_none_or(|c| c.is_whitespace() || c == '"' || c == '\'');
    !word.is_empty()
        && text.match_indices(word).any(|(i, _)| {
            edge(text[..i].chars().next_back()) && edge(text[i + word.len()..].chars().next())
        })
}

/// Pecah baris perintah pada spasi di luar tanda kutip ganda.
#[cfg(any(not(target_os = "macos"), test))]
fn split_args(command: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current: Option<String> = None;
    let mut quoted = false;
    for c in command.chars() {
        if c == '"' {
            quoted = !quoted;
            current.get_or_insert_default();
        } else if c.is_whitespace() && !quoted {
            args.extend(current.take());
        } else {
            current.get_or_insert_default().push(c);
        }
    }
    args.extend(current);
    args
}

/// Daftar program autostart, ditambah PID layanan yang sudah pasti.
#[derive(Debug, Default)]
struct Autostart {
    entries: Vec<AutostartEntry>,
    pids: HashSet<u32>,
}

impl Autostart {
    fn contains(&self, p: &ProcInfo) -> bool {
        self.pids.contains(&p.pid) || self.entries.iter().any(|e| e.matches(p))
    }
}

#[cfg(target_os = "macos")]
fn read_autostart() -> Autostart {
    let user = dirs::home_dir().map(|h| h.join("Library/LaunchAgents"));
    let entries = [
        user,
        Some("/Library/LaunchAgents".into()),
        Some("/Library/LaunchDaemons".into()),
    ]
    .into_iter()
    .flatten()
    .flat_map(|dir| files_in(&dir))
    .filter_map(|path| launchd_entry(&plist::Value::from_file(path).ok()?))
    .collect();
    Autostart {
        entries,
        ..Default::default()
    }
}

#[cfg(target_os = "macos")]
fn launchd_entry(job: &plist::Value) -> Option<AutostartEntry> {
    let job = job.as_dictionary()?;
    if job.get("Disabled").and_then(|v| v.as_boolean()) == Some(true) {
        return None;
    }
    let mut argv: Vec<String> = job
        .get("ProgramArguments")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_string().map(String::from))
        .collect();
    // `Program` menggantikan argumen pertama.
    if let Some(program) = job.get("Program").and_then(|v| v.as_string()) {
        argv.splice(..argv.len().min(1), [program.to_string()]);
    }
    AutostartEntry::from_argv(argv)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn read_autostart() -> Autostart {
    let entries = dirs::config_dir()
        .map(|c| files_in(&c.join("autostart")))
        .unwrap_or_default()
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "desktop"))
        .filter_map(|p| desktop_entry(&std::fs::read_to_string(p).ok()?))
        .collect();
    Autostart {
        entries,
        pids: service_pids(),
    }
}

/// PID utama layanan systemd user yang sedang berjalan.
#[cfg(not(any(target_os = "macos", windows)))]
fn service_pids() -> HashSet<u32> {
    let list = [
        "--user",
        "list-units",
        "--type=service",
        "--state=running",
        "--plain",
        "--no-legend",
    ];
    let units = output_of("systemctl", &list, TOOL_TIMEOUT).unwrap_or_default();
    let units = service_units(&units);
    if units.is_empty() {
        return HashSet::new();
    }
    let mut args = vec!["--user", "show", "--property=MainPID", "--value", "--"];
    args.extend(units);
    output_of("systemctl", &args, TOOL_TIMEOUT)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .filter(|pid| *pid != 0)
        .collect()
}

/// Unit `app-*` dibuat desktop untuk aplikasi yang dibuka user sendiri,
/// kecuali yang berasal dari folder autostart.
#[cfg(any(not(any(target_os = "macos", windows)), test))]
fn service_units(list: &str) -> Vec<&str> {
    list.lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|u| u.ends_with(".service"))
        .filter(|u| !u.starts_with("app-") || u.contains("@autostart"))
        .collect()
}

#[cfg(any(not(any(target_os = "macos", windows)), test))]
fn desktop_entry(text: &str) -> Option<AutostartEntry> {
    let main = text
        .lines()
        .map(str::trim)
        .skip_while(|l| *l != "[Desktop Entry]")
        .skip(1)
        .take_while(|l| !l.starts_with('['));
    let mut exec = None;
    for line in main {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match (key.trim(), value.trim()) {
            ("Hidden", "true") | ("X-GNOME-Autostart-enabled", "false") => return None,
            ("Exec", value) => exec = Some(value),
            _ => {}
        }
    }
    AutostartEntry::from_command(exec?)
}

#[cfg(windows)]
fn read_autostart() -> Autostart {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const RUN_32: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
    let commands = [
        (HKEY_CURRENT_USER, RUN),
        (HKEY_LOCAL_MACHINE, RUN),
        (HKEY_LOCAL_MACHINE, RUN_32),
    ]
    .into_iter()
    .flat_map(|(root, key)| registry_strings(root, key))
    .filter_map(|c| AutostartEntry::from_command(&expand_env(&c, |n| std::env::var(n).ok())));

    const STARTUP: &str = r"Microsoft\Windows\Start Menu\Programs\Startup";
    let startup = [
        dirs::config_dir(),
        std::env::var_os("ProgramData").map(PathBuf::from),
    ]
    .into_iter()
    .flatten()
    .flat_map(|dir| files_in(&dir.join(STARTUP)))
    .filter_map(|path| {
        let is_link = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
        let program = if is_link {
            shortcut_target(&std::fs::read(&path).ok()?)?
        } else {
            path.to_string_lossy().into_owned()
        };
        Some(AutostartEntry::new(&program, Vec::new()))
    });
    Autostart {
        entries: commands.chain(startup).collect(),
        ..Default::default()
    }
}

/// Semua nilai teks di satu kunci registry.
#[cfg(windows)]
fn registry_strings(root: windows_sys::Win32::System::Registry::HKEY, key: &str) -> Vec<String> {
    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        KEY_READ, REG_EXPAND_SZ, REG_SZ, RegCloseKey, RegEnumValueW, RegOpenKeyExW,
    };
    let key: Vec<u16> = key.encode_utf16().chain([0]).collect();
    let mut handle = std::ptr::null_mut();
    // SAFETY: `key` diakhiri nol dan `handle` valid untuk ditulisi.
    if unsafe { RegOpenKeyExW(root, key.as_ptr(), 0, KEY_READ, &mut handle) } != ERROR_SUCCESS {
        return Vec::new();
    }
    let mut values = Vec::new();
    let mut name = vec![0u16; 16384];
    let mut data = vec![0u16; 32768];
    for index in 0.. {
        let mut name_len = name.len() as u32;
        let mut data_len = (data.len() * 2) as u32;
        let mut kind = 0;
        // SAFETY: semua penunjuk menunjuk buffer hidup dengan panjang yang benar.
        let status = unsafe {
            RegEnumValueW(
                handle,
                index,
                name.as_mut_ptr(),
                &mut name_len,
                std::ptr::null(),
                &mut kind,
                data.as_mut_ptr().cast(),
                &mut data_len,
            )
        };
        match status {
            ERROR_SUCCESS if kind == REG_SZ || kind == REG_EXPAND_SZ => {
                let text = &data[..data_len as usize / 2];
                let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
                values.push(String::from_utf16_lossy(&text[..end]));
            }
            ERROR_SUCCESS | ERROR_MORE_DATA => {}
            _ => break,
        }
    }
    // SAFETY: `handle` dibuka di atas dan hanya ditutup sekali.
    unsafe { RegCloseKey(handle) };
    values
}

/// Ganti `%NAMA%` dengan nilainya; yang tidak dikenal dibiarkan.
#[cfg(any(windows, test))]
fn expand_env(text: &str, var: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let value = after
            .find('%')
            .and_then(|end| Some((var(&after[..end])?, end)));
        if let Some((value, end)) = value {
            out.push_str(&value);
            rest = &after[end + 1..];
        } else {
            out.push('%');
            rest = after;
        }
    }
    out + rest
}

/// Path tujuan berkas .lnk (LocalBasePath di struktur LinkInfo, MS-SHLLINK).
#[cfg(any(windows, test))]
fn shortcut_target(link: &[u8]) -> Option<String> {
    let u32_at = |bytes: &[u8], at: usize| {
        let raw = bytes.get(at..at.checked_add(4)?)?;
        Some(u32::from_le_bytes(raw.try_into().ok()?) as usize)
    };
    const HEADER: usize = 0x4C;
    if u32_at(link, 0)? != HEADER {
        return None;
    }
    let flags = u32_at(link, 0x14)?;
    let mut info_at = HEADER;
    if flags & 1 != 0 {
        let len = link.get(HEADER..HEADER + 2)?;
        info_at += 2 + usize::from(u16::from_le_bytes(len.try_into().ok()?));
    }
    if flags & 2 == 0 {
        return None;
    }
    let info = link.get(info_at..)?;
    if u32_at(info, 8)? & 1 == 0 {
        return None;
    }
    // Versi Unicode hanya ada bila header LinkInfo cukup panjang.
    if u32_at(info, 4)? >= 0x24 {
        let units = info
            .get(u32_at(info, 0x1C)?..)?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .take_while(|c| *c != 0);
        return Some(
            char::decode_utf16(units)
                .map(|c| c.unwrap_or('?'))
                .collect(),
        );
    }
    let path = info.get(u32_at(info, 0x10)?..)?;
    let path = path.split(|b| *b == 0).next()?;
    Some(String::from_utf8_lossy(path).into_owned())
}

fn files_in(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()))
        .collect()
}

/// PID yang punya jendela; `None` bila sistem tidak bisa memberi tahu.
#[cfg(target_os = "macos")]
fn window_pids() -> Option<HashSet<u32>> {
    let list = output_of("/usr/bin/lsappinfo", &["list"], TOOL_TIMEOUT)?;
    // Finder selalu ada di sesi grafis; tanpa satu pun, daftarnya tidak terbaca.
    Some(foreground_pids(&list)).filter(|pids| !pids.is_empty())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn window_pids() -> Option<HashSet<u32>> {
    Some(wmctrl_pids(&output_of("wmctrl", &["-lp"], TOOL_TIMEOUT)?))
}

#[cfg(windows)]
fn window_pids() -> Option<HashSet<u32>> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
    };
    unsafe extern "system" fn visit(window: HWND, pids: LPARAM) -> i32 {
        // SAFETY: `pids` adalah HashSet milik pemanggil, hidup selama EnumWindows.
        unsafe {
            if IsWindowVisible(window) != 0 {
                let mut pid = 0;
                GetWindowThreadProcessId(window, &mut pid);
                (*(pids as *mut HashSet<u32>)).insert(pid);
            }
        }
        1
    }
    let mut pids = HashSet::new();
    // SAFETY: `visit` hanya dipanggil selama EnumWindows berjalan.
    let ok = unsafe { EnumWindows(Some(visit), &raw mut pids as LPARAM) };
    (ok != 0).then_some(pids)
}

/// Aplikasi biasa (ada di Dock) dari keluaran `lsappinfo list`.
#[cfg(any(target_os = "macos", test))]
fn foreground_pids(list: &str) -> HashSet<u32> {
    list.lines()
        .filter(|l| l.contains("type=\"Foreground\""))
        .filter_map(|l| l.trim_start().strip_prefix("pid = "))
        .filter_map(|l| l.split_whitespace().next()?.parse().ok())
        .collect()
}

/// Kolom ketiga `wmctrl -lp` adalah PID (0 = tidak diketahui).
#[cfg(any(not(any(target_os = "macos", windows)), test))]
fn wmctrl_pids(list: &str) -> HashSet<u32> {
    list.lines()
        .filter_map(|l| l.split_whitespace().nth(2)?.parse().ok())
        .filter(|pid| *pid != 0)
        .collect()
}

#[cfg(not(any(target_os = "macos", windows)))]
fn has_tty(pid: u32) -> Option<bool> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    Some(stat_has_tty(&stat))
}

/// `None` untuk proses user lain, yang tidak boleh dibaca.
#[cfg(target_os = "macos")]
fn has_tty(pid: u32) -> Option<bool> {
    const NO_DEVICE: u32 = u32::MAX;
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: proc_bsdinfo hanya berisi bilangan, jadi nol semua sah; kernel
    // menulis paling banyak `size` byte ke sana.
    let (read, info) = unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let buffer = (&raw mut info).cast();
        let pid = libc::c_int::try_from(pid).ok()?;
        let read = libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, buffer, size);
        (read, info)
    };
    (read == size).then_some(info.e_tdev != NO_DEVICE)
}

/// Windows tidak punya terminal pengendali; konsolnya tetap berupa jendela.
#[cfg(windows)]
fn has_tty(_pid: u32) -> Option<bool> {
    Some(false)
}

/// Kolom `tty_nr` di /proc/PID/stat. Nama proses bisa berisi ")" dan spasi,
/// jadi hitung dari ")" terakhir: state, ppid, pgrp, session, tty_nr.
#[cfg(any(not(any(target_os = "macos", windows)), test))]
fn stat_has_tty(stat: &str) -> bool {
    stat.rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().nth(4))
        .is_some_and(|tty| tty != "0")
}

/// Nilai yang mahal dibaca, disegarkan paling sering setiap `ttl`.
#[derive(Default)]
struct Cached<T> {
    value: T,
    read_at: Option<Instant>,
}

impl<T> Cached<T> {
    fn refresh(&mut self, ttl: Duration, read: impl FnOnce() -> T) {
        if self.read_at.is_none_or(|at| at.elapsed() >= ttl) {
            self.value = read();
            self.read_at = Some(Instant::now());
        }
    }
}

/// Pengambil snapshot. CPU dihitung dari selisih dua `sample` berurutan, jadi
/// snapshot pertama berisi 0. Lambat; panggil dari thread latar.
pub struct Sampler {
    system: System,
    windows: Cached<Option<HashSet<u32>>>,
    autostart: Cached<Autostart>,
    /// Kapan tiap proses (PID, waktu mulai) terakhir terlihat bekerja.
    busy: HashMap<(u32, u64), Instant>,
}

impl Default for Sampler {
    fn default() -> Self {
        Self::new()
    }
}

impl Sampler {
    pub fn new() -> Self {
        let mut system = System::new();
        system.refresh_cpu_usage();
        Self {
            system,
            windows: Cached::default(),
            autostart: Cached::default(),
            busy: HashMap::new(),
        }
    }

    pub fn sample(&mut self) -> Snapshot {
        self.system.refresh_cpu_usage();
        self.system.refresh_memory();
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .without_tasks()
                .with_cpu()
                .with_memory()
                .with_user(UpdateKind::OnlyIfNotSet)
                // Selalu dibaca ulang karena exec() mengganti isinya.
                .with_exe(UpdateKind::Always)
                .with_cmd(UpdateKind::Always)
                .with_cwd(UpdateKind::Always),
        );
        self.windows.refresh(WINDOWS_TTL, window_pids);
        self.autostart.refresh(AUTOSTART_TTL, read_autostart);

        let processes = self.system.processes();
        let own_user = processes
            .get(&Pid::from_u32(std::process::id()))
            .and_then(|p| p.user_id());
        let (ports, gpu) = (ports::listening(), gpu::per_process());
        let mut procs: Vec<ProcInfo> = processes
            .values()
            .filter(|p| p.thread_kind().is_none() && is_live(p))
            .map(|p| self.describe(p, own_user, &ports, &gpu))
            .collect();
        self.busy.retain(|_, at| at.elapsed() < BUSY_MEMORY);
        for p in procs.iter().filter(|p| p.cpu >= BUSY_CPU) {
            self.busy.insert((p.pid, p.start_time), Instant::now());
        }
        let parents = live_parents(&procs);
        let own = own_ancestors(|pid| {
            let p = processes.get(&Pid::from_u32(pid))?;
            Some((p.parent().map(Pid::as_u32), p.start_time()))
        });
        for p in &mut procs {
            p.flags.session = own.contains(&p.pid);
            p.flags.protected |= p.flags.session;
            p.has_children = parents.contains(&p.pid);
            p.recently_busy = self.busy.contains_key(&(p.pid, p.start_time));
            p.verdict = verdict::process(p);
        }
        let by_pid: HashMap<u32, &ProcInfo> = procs.iter().map(|p| (p.pid, p)).collect();
        let launchers: Vec<String> = procs
            .iter()
            .map(|p| verdict::launched_by(p, &by_pid))
            .collect();
        for (p, launcher) in procs.iter_mut().zip(launchers) {
            p.launched_by = launcher;
        }
        Snapshot {
            procs,
            cpu_total: self.system.global_cpu_usage(),
            mem_used: self.system.used_memory(),
            mem_total: self.system.total_memory(),
            gpu_total: gpu::total(),
            storage: home_storage(),
        }
    }

    fn describe(
        &self,
        p: &Process,
        own_user: Option<&Uid>,
        ports: &HashMap<u32, Vec<u16>>,
        gpu: &HashMap<u32, f32>,
    ) -> ProcInfo {
        let pid = p.pid().as_u32();
        let cmd: Vec<_> = p.cmd().iter().map(|a| a.to_string_lossy()).collect();
        let windows = self.windows.value.as_ref();
        let mut info = ProcInfo {
            pid,
            ppid: p.parent().map(Pid::as_u32),
            name: p.name().to_string_lossy().into_owned(),
            exe: p.exe().map(Path::to_path_buf),
            cmd: cmd.join(" "),
            cwd: p.cwd().map(Path::to_path_buf),
            cpu: p.cpu_usage(),
            mem: p.memory(),
            // Waktu mulai proses yang tidak terbaca adalah 0, bukan tahun 1970.
            age_secs: if p.start_time() == 0 { 0 } else { p.run_time() },
            start_time: p.start_time(),
            own_user: own_user.is_some() && p.user_id() == own_user,
            has_window: windows.is_some_and(|w| w.contains(&pid)),
            window_known: windows.is_some() && !sees_only_some_windows(),
            tty: has_tty(pid),
            ports: ports.get(&pid).cloned().unwrap_or_default(),
            gpu: gpu.get(&pid).copied(),
            ..Default::default()
        };
        info.autostart = self.autostart.value.contains(&info);
        // Tanpa daftar jendela, terminal yang terpasang berarti masih dipakai.
        let background = !info.has_window && (windows.is_some() || info.tty != Some(true));
        info.flags = classify_as(&info, self.parent_alive(p), background);
        info
    }

    /// Induk aslinya masih hidup, bukan pengadopsi (launchd/init/systemd user)
    /// dan bukan proses baru yang memakai ulang PID induk.
    fn parent_alive(&self, p: &Process) -> bool {
        let parent = p.parent().and_then(|pid| self.system.process(pid));
        parent.is_some_and(|parent| {
            let adopter = ["launchd", "init", "systemd"]
                .iter()
                .any(|n| parent.name() == *n);
            is_live(parent) && !adopter && parent.start_time() <= p.start_time()
        })
    }
}

/// Di Wayland, `wmctrl` hanya melihat jendela aplikasi X11.
fn sees_only_some_windows() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// PID yang punya anak; "anak" yang lebih tua hanya memakai ulang PID induknya.
fn live_parents(procs: &[ProcInfo]) -> HashSet<u32> {
    let started: HashMap<u32, u64> = procs.iter().map(|p| (p.pid, p.start_time)).collect();
    let parent = |p: &ProcInfo| {
        let parent = p.ppid?;
        (*started.get(&parent)? <= p.start_time).then_some(parent)
    };
    procs.iter().filter_map(parent).collect()
}

fn is_live(p: &Process) -> bool {
    !matches!(p.status(), ProcessStatus::Zombie | ProcessStatus::Dead)
}

/// Semua induk RilsCleaner. `lookup` memberi induk dan waktu mulai sebuah PID;
/// "induk" yang lebih muda dari anaknya hanya memakai ulang PID-nya.
fn own_ancestors(lookup: impl Fn(u32) -> Option<(Option<u32>, u64)>) -> HashSet<u32> {
    let mut found = HashSet::new();
    let mut child = lookup(std::process::id());
    while let Some((Some(parent), started)) = child {
        child = lookup(parent).filter(|(_, at)| *at <= started);
        if parent <= 1 || child.is_none() || !found.insert(parent) {
            break;
        }
    }
    found
}

/// Seperti [`own_ancestors`], dibaca langsung dari sistem.
fn is_own_ancestor(pid: u32) -> bool {
    let read = |pid: u32| {
        let pid = Pid::from_u32(pid);
        let mut system = System::new();
        let what = ProcessRefreshKind::nothing().without_tasks();
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, what);
        let p = system.process(pid)?;
        Some((p.parent().map(Pid::as_u32), p.start_time()))
    };
    own_ancestors(read).contains(&pid)
}

/// Alasan proses ini tidak boleh dihentikan.
pub(crate) fn refusal(pid: u32, name: &str, exe: Option<&Path>) -> Option<String> {
    // Di Unix, PID negatif berarti grup proses atau semua proses.
    if cfg!(unix) && i32::try_from(pid).is_err() {
        return Some("PID tidak valid".into());
    }
    let exe_name = exe.map(|e| file_name(&e.to_string_lossy()));
    is_protected_process(pid, name)
        .or_else(|| is_protected_process(pid, &exe_name?))
        .or_else(|| {
            exe.is_some_and(is_system_program)
                .then_some("bagian dari sistem operasi")
        })
        .map(String::from)
}

#[derive(Debug, Clone)]
struct Target {
    name: String,
    exe: Option<PathBuf>,
    start_time: u64,
}

/// Baca keadaan terkini satu proses; zombie dianggap sudah tidak ada.
fn lookup(pid: u32) -> Option<Target> {
    let pid = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing()
            .without_tasks()
            .with_exe(UpdateKind::Always),
    );
    let p = system.process(pid).filter(|p| is_live(p))?;
    Some(Target {
        name: p.name().to_string_lossy().into_owned(),
        exe: p.exe().map(Path::to_path_buf),
        start_time: p.start_time(),
    })
}

/// Di Linux waktu mulai dihitung dari waktu boot, yang bisa bergeser saat jam
/// disetel; di OS lain nilainya tetap.
fn same_start(a: u64, b: u64) -> bool {
    let drift = if cfg!(any(windows, target_os = "macos")) {
        0
    } else {
        2
    };
    a.abs_diff(b) <= drift
}

/// Alasan berhenti sebelum sinyal pertama: proses terlindung, atau `pid` kini
/// dipakai proses lain daripada yang dipilih user.
fn check_target(pid: u32, target: &Target, expected_start_time: u64) -> Option<KillOutcome> {
    if let Some(reason) = refusal(pid, &target.name, target.exe.as_deref()) {
        return Some(KillOutcome::Refused(reason));
    }
    if target.start_time == 0 || expected_start_time == 0 {
        return Some(KillOutcome::Failed(
            "waktu mulai proses tidak terbaca; mungkin butuh hak admin".into(),
        ));
    }
    (!same_start(target.start_time, expected_start_time)).then_some(KillOutcome::AlreadyGone)
}

/// Hentikan satu proses: minta baik-baik, tunggu 2 detik, lalu paksa
/// (Windows: langsung TerminateProcess). Memblokir; panggil dari thread latar.
/// Proses terlindung ditolak sebelum ada sinyal yang dikirim. Bila waktu mulai
/// berbeda dari `expected_start_time` (`ProcInfo::start_time`), PID sudah dipakai
/// proses lain: hasilnya `AlreadyGone` dan proses itu tidak disentuh.
pub fn kill_process(pid: u32, expected_start_time: u64) -> KillOutcome {
    match refusal(pid, "", None) {
        Some(reason) => KillOutcome::Refused(reason),
        None if is_own_ancestor(pid) => {
            KillOutcome::Refused("RilsCleaner dijalankan dari proses ini".into())
        }
        None => terminate(pid, expected_start_time),
    }
}

#[cfg(unix)]
fn terminate(pid: u32, expected_start_time: u64) -> KillOutcome {
    const UNIDENTIFIED: &str = "proses tidak bisa dikenali; mungkin butuh hak admin";
    let Some(target) = lookup(pid) else {
        // Sinyal 0 hanya memeriksa keberadaan.
        return match signal(pid, 0) {
            Err(e) if e.raw_os_error() == Some(libc::EPERM) => {
                KillOutcome::Failed(UNIDENTIFIED.into())
            }
            _ => KillOutcome::AlreadyGone,
        };
    };
    if target.name.is_empty() && target.exe.is_none() {
        return KillOutcome::Failed(UNIDENTIFIED.into());
    }
    if let Some(outcome) = check_target(pid, &target, expected_start_time) {
        return outcome;
    }
    match signal(pid, libc::SIGTERM) {
        Ok(()) => {}
        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => return KillOutcome::AlreadyGone,
        Err(e) => return KillOutcome::Failed(signal_reason(&e)),
    }
    // Pemeriksaan terakhir sekaligus memastikan PID belum dipakai proses lain.
    if exits_within(pid, &target, TERM_WAIT) {
        return KillOutcome::Stopped;
    }
    match signal(pid, libc::SIGKILL) {
        Ok(()) => {}
        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => return KillOutcome::Stopped,
        Err(e) => return KillOutcome::Failed(signal_reason(&e)),
    }
    if exits_within(pid, &target, KILL_WAIT) {
        KillOutcome::Killed
    } else {
        KillOutcome::Failed("proses belum berhenti setelah dipaksa".into())
    }
}

/// `pid` sudah lolos `refusal`, jadi selalu positif dan bukan 0/1.
#[cfg(unix)]
fn signal(pid: u32, signal: libc::c_int) -> std::io::Result<()> {
    let pid = libc::pid_t::try_from(pid).map_err(std::io::Error::other)?;
    // SAFETY: kill() tidak menyentuh memori proses ini.
    if unsafe { libc::kill(pid, signal) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(unix)]
fn signal_reason(e: &std::io::Error) -> String {
    if e.raw_os_error() == Some(libc::EPERM) {
        "tidak punya izin; butuh hak admin".into()
    } else {
        e.to_string()
    }
}

#[cfg(unix)]
fn exits_within(pid: u32, target: &Target, wait: Duration) -> bool {
    let start = Instant::now();
    loop {
        if !is_running(pid, target) {
            return true;
        }
        if start.elapsed() >= wait {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Proses yang sama masih hidup.
#[cfg(unix)]
fn is_running(pid: u32, target: &Target) -> bool {
    lookup(pid).is_some_and(|now| same_start(now.start_time, target.start_time))
}

#[cfg(windows)]
fn terminate(pid: u32, expected_start_time: u64) -> KillOutcome {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, HANDLE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    };
    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: handle dibuka oleh OpenProcess dan hanya ditutup di sini.
            unsafe { CloseHandle(self.0) };
        }
    }
    let failed = |e: std::io::Error| KillOutcome::Failed(e.to_string());

    // SAFETY: tidak ada penunjuk yang diberikan.
    let raw = unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid) };
    if raw.is_null() {
        let e = std::io::Error::last_os_error();
        return if e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            KillOutcome::AlreadyGone
        } else {
            failed(e)
        };
    }
    let handle = Handle(raw);
    // Selama handle terbuka PID tidak dipakai ulang, jadi nama yang dibaca di
    // sini pasti milik proses yang akan dihentikan. OpenProcess membulatkan PID
    // ke kelipatan 4; `lookup` hanya menerima PID yang persis sama.
    let Some(target) = lookup(pid) else {
        return KillOutcome::AlreadyGone;
    };
    if let Some(outcome) = check_target(pid, &target, expected_start_time) {
        return outcome;
    }
    let exited = |wait: Duration| {
        // SAFETY: handle masih terbuka.
        unsafe { WaitForSingleObject(handle.0, wait.as_millis() as u32) == WAIT_OBJECT_0 }
    };
    if exited(Duration::ZERO) {
        return KillOutcome::AlreadyGone;
    }
    // SAFETY: handle masih terbuka dan punya hak PROCESS_TERMINATE.
    if unsafe { TerminateProcess(handle.0, 1) } == 0 {
        return failed(std::io::Error::last_os_error());
    }
    if exited(KILL_WAIT) {
        KillOutcome::Killed
    } else {
        KillOutcome::Failed("proses belum berhenti setelah dipaksa".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev_server() -> ProcInfo {
        ProcInfo {
            pid: 4242,
            ppid: Some(1),
            name: "node".into(),
            own_user: true,
            age_secs: 300,
            ports: vec![3000],
            ..Default::default()
        }
    }

    fn with_exe(exe: &str) -> ProcInfo {
        ProcInfo {
            exe: Some(exe.into()),
            ..dev_server()
        }
    }

    #[test]
    fn processes_that_run_this_one_are_refused() {
        let table = HashMap::from([
            (std::process::id(), (Some(50), 100)),
            (50, (Some(40), 90)),
            // Lebih muda dari anaknya: PID-nya dipakai ulang.
            (40, (Some(30), 95)),
        ]);
        let found = own_ancestors(|pid| table.get(&pid).copied());
        assert_eq!(found, HashSet::from([50]));
        let parent = sysinfo::get_current_pid().ok().and_then(|pid| {
            let mut system = System::new();
            system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
            system.process(pid)?.parent()
        });
        let parent = parent.unwrap().as_u32();
        // Waktu mulai yang salah: seandainya lolos, tetap tidak ada sinyal.
        assert!(matches!(kill_process(parent, 1), KillOutcome::Refused(_)));
    }

    #[test]
    fn operating_system_programs_are_protected_but_bundled_apps_are_not() {
        for (exe, expected) in [
            (
                "/System/Library/CoreServices/Finder.app/Contents/MacOS/Finder",
                true,
            ),
            ("/usr/libexec/secd", true),
            (r"C:\Windows\System32\sihost.exe", true),
            (r"C:\Windows\System32\cmd.exe", false),
            (
                "/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal",
                false,
            ),
            (
                "/System/Cryptexes/App/System/Applications/Safari.app/Contents/MacOS/Safari",
                false,
            ),
            ("/usr/bin/tail", false),
            ("/bin/bash", false),
        ] {
            assert_eq!(is_system_program(Path::new(exe)), expected, "{exe}");
            assert_eq!(classify(&with_exe(exe), true).protected, expected, "{exe}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn controlling_terminal_is_detected() {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        let quiet = |command: &mut Command| {
            command.stdin(Stdio::null()).stdout(Stdio::null());
            command.spawn().unwrap()
        };
        let mut detached = Command::new("/bin/sleep");
        detached.arg("20");
        // SAFETY: setsid aman dipanggil di antara fork dan exec.
        unsafe {
            detached.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut detached = quiet(&mut detached);
        // `script` menjalankan perintahnya di terminal semu baru.
        let mut script =
            quiet(Command::new("/usr/bin/script").args(["-q", "/dev/null", "/bin/sleep", "20"]));
        std::thread::sleep(Duration::from_millis(500));
        let without = has_tty(detached.id());
        let mut system = System::new();
        system.refresh_processes(ProcessesToUpdate::All, true);
        let parent = Some(Pid::from_u32(script.id()));
        let inside = system.processes().values().find(|p| p.parent() == parent);
        let with = inside.map(|p| has_tty(p.pid().as_u32()));
        inside.map(|p| p.kill());
        for child in [&mut detached, &mut script] {
            let _ = child.kill();
            let _ = child.wait();
        }
        assert_eq!(without, Some(false));
        assert_eq!(with, Some(Some(true)));
        assert_eq!(has_tty(u32::MAX), None);
    }

    #[test]
    fn only_younger_processes_count_as_children() {
        let proc = |pid, ppid, start_time| ProcInfo {
            pid,
            ppid: Some(ppid),
            start_time,
            ..Default::default()
        };
        let procs = [
            proc(5, 1, 10),
            proc(6, 5, 20),
            proc(7, 6, 15),
            proc(8, 99, 1),
        ];
        assert_eq!(live_parents(&procs), HashSet::from([5]));
    }

    #[test]
    fn orphan_dev_server_is_agent_leftover() {
        let f = classify(&dev_server(), true);
        assert!(f.orphan && f.agent_leftover && f.background);
        assert!(!f.protected && !f.autostart);
    }

    #[test]
    fn orphan_in_system_or_app_dir_is_not_leftover() {
        for exe in [
            "/System/Library/CoreServices/Dock.app/Contents/MacOS/Dock",
            "/Applications/X.app/Contents/MacOS/X",
            "/Library/Foo/helper",
            "/usr/libexec/secd",
            "/usr/sbin/cfprefsd",
            "/usr/lib/systemd/systemd-resolved",
            "/sbin/agetty",
            "/lib/foo/food",
            r"C:\Windows\System32\sihost.exe",
            r"C:\Program Files\Foo\foo.exe",
            r"C:\Program Files (x86)\Foo\foo.exe",
        ] {
            let mut p = with_exe(exe);
            p.name = "helper".into();
            p.ports.clear();
            let f = classify(&p, true);
            assert!(f.orphan && !f.stray && !f.agent_leftover, "{exe}");
        }
        #[cfg(any(windows, target_os = "macos"))]
        assert!(is_system_or_app(Path::new("/applications/x.app/x")));
    }

    #[test]
    fn orphan_in_usr_bin_is_leftover_only_as_dev_server() {
        for exe in ["/usr/bin/ssh-agent", "/bin/sleep"] {
            let mut p = with_exe(exe);
            p.name = "ssh-agent".into();
            p.ports.clear();
            let f = classify(&p, true);
            assert!(f.stray && !f.agent_leftover, "{exe}");
        }
        let mut p = with_exe("/usr/bin/python3");
        p.name = "python3".into();
        assert!(classify(&p, true).agent_leftover);
        p.ports.clear();
        assert!(!classify(&p, true).agent_leftover);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn orphan_in_user_applications_is_not_leftover() {
        let exe = dirs::home_dir()
            .unwrap()
            .join("Applications/X.app/Contents/MacOS/X");
        let mut p = with_exe(exe.to_str().unwrap());
        p.name = "X".into();
        p.ports.clear();
        let f = classify(&p, true);
        assert!(f.orphan && !f.stray && !f.agent_leftover);
    }

    #[test]
    fn orphan_elsewhere_is_leftover() {
        let home = dirs::home_dir().unwrap();
        for exe in [
            std::env::temp_dir().join("t/a.out"),
            home.join("project/target/debug/app"),
            home.join("Library/x/app"),
            "/usr/local/bin/tool".into(),
            "/Systemx/a".into(),
        ] {
            let mut p = with_exe(exe.to_str().unwrap());
            p.name = "app".into();
            p.ports.clear();
            let f = classify(&p, true);
            assert!(f.stray && f.agent_leftover, "{exe:?}");
        }
    }

    #[test]
    fn orphan_with_window_or_autostart_is_not_leftover() {
        let mut p = with_exe("/tmp/app");
        p.name = "app".into();
        p.has_window = true;
        let f = classify(&p, true);
        assert!(f.orphan && !f.stray && !f.agent_leftover);
        p.has_window = false;
        p.autostart = true;
        let f = classify(&p, true);
        assert!(f.orphan && !f.stray && !f.agent_leftover);
    }

    #[test]
    fn stray_shell_script_is_flagged_but_attached_windowed_or_foreign_is_not() {
        let mut script = with_exe("/bin/bash");
        script.name = "bash".into();
        script.ports.clear();
        assert!(classify(&script, true).stray);
        let not_stray = |change: fn(&mut ProcInfo)| {
            let mut p = script.clone();
            change(&mut p);
            !classify(&p, true).stray
        };
        assert!(not_stray(|p| p.ppid = Some(777)));
        assert!(not_stray(|p| p.has_window = true));
        assert!(not_stray(|p| p.autostart = true));
        assert!(not_stray(|p| p.own_user = false));
        assert!(not_stray(|p| p.age_secs = 30));
    }

    #[test]
    fn orphan_when_parent_missing_or_dead() {
        let mut p = dev_server();
        p.ppid = None;
        assert!(classify(&p, false).orphan);
        p.ppid = Some(777);
        assert!(classify(&p, false).orphan);
        assert!(!classify(&p, true).orphan);
    }

    #[test]
    fn young_orphan_not_flagged() {
        let mut p = dev_server();
        p.age_secs = 30;
        assert!(!classify(&p, true).orphan);
        p.age_secs = 120;
        assert!(!classify(&p, true).orphan);
        p.age_secs = 121;
        assert!(classify(&p, true).orphan);
    }

    #[test]
    fn other_user_not_orphan() {
        let mut p = dev_server();
        p.own_user = false;
        assert!(!classify(&p, true).orphan);
    }

    #[test]
    fn attached_dev_server_needs_port_and_no_window() {
        let mut p = dev_server();
        p.ppid = Some(777);
        assert!(classify(&p, true).agent_leftover);
        p.name = "Node.EXE".into();
        assert!(classify(&p, true).agent_leftover);
        p.name = "MainThread".into();
        assert!(!classify(&p, true).agent_leftover);
        p.exe = Some("/usr/bin/node".into());
        assert!(classify(&p, true).agent_leftover);
        p.has_window = true;
        assert!(!classify(&p, true).agent_leftover);
        p.has_window = false;
        p.ports.clear();
        assert!(!classify(&p, true).agent_leftover);
    }

    #[test]
    fn unknown_when_exe_outside_known_dirs() {
        let home = dirs::home_dir().unwrap();
        let unknown = |exe: &str| classify(&with_exe(exe), true).unknown;
        assert!(unknown("/Users/x/tmp/a.out"));
        assert!(unknown("/usrlocal/evil"));
        assert!(unknown(r"C:\Users\x\Temp\a.exe"));
        assert!(!unknown("/Applications/Foo.app/Contents/MacOS/Foo"));
        assert!(!unknown("/usr/bin/true"));
        assert!(!unknown(r"C:\Windows\System32\svchost.exe"));
        assert!(!unknown(r"C:\Program Files (x86)\Foo\foo.exe"));
        assert!(!unknown(home.join(".cargo/bin/cargo").to_str().unwrap()));
        assert!(!classify(&dev_server(), true).unknown);
    }

    #[test]
    fn marks_protected_and_autostart() {
        let mut p = dev_server();
        p.name = "WindowServer".into();
        p.autostart = true;
        let f = classify(&p, true);
        assert!(f.protected && f.autostart);
    }

    #[test]
    fn autostart_needs_same_program() {
        let e = AutostartEntry::new("/opt/x/agent", vec!["--daemon".into()]);
        assert!(e.matches(&with_exe("/opt/x/agent")));
        assert!(!e.matches(&with_exe("/opt/y/agent")));
        let by_name = AutostartEntry::new("node-agent", vec![]);
        let mut p = dev_server();
        assert!(!by_name.matches(&p));
        p.name = "node-agent".into();
        assert!(by_name.matches(&p));
    }

    #[test]
    fn autostart_interpreter_needs_same_script() {
        let e = AutostartEntry::new("/usr/bin/node", vec!["/srv/router.js".into()]);
        let mut p = with_exe("/usr/bin/node");
        p.cmd = "node /tmp/leftover.js".into();
        assert!(!e.matches(&p));
        p.cmd = "node /srv/router.js".into();
        assert!(e.matches(&p));

        let script = AutostartEntry::new("/srv/run.sh", vec![]);
        let mut p = with_exe("/bin/bash");
        p.cmd = "/bin/bash /srv/run.sh".into();
        assert!(script.matches(&p));
        p.cmd = "/bin/bash /srv/other.sh".into();
        assert!(!script.matches(&p));
    }

    #[test]
    fn splits_command_lines() {
        let split = |s: &str| {
            let e = AutostartEntry::from_command(s).unwrap();
            (e.program, e.args)
        };
        assert_eq!(
            split(r#""C:\Program Files\A\a.exe" --min x"#),
            (
                r"C:\Program Files\A\a.exe".into(),
                vec!["--min".into(), "x".into()]
            )
        );
        assert_eq!(split(r"C:\My App\a.EXE /s").0, r"C:\My App\a.EXE");
        assert_eq!(
            split("env A=1 foo --bg %U"),
            ("foo".into(), vec!["--bg".into()])
        );
        assert!(AutostartEntry::from_command("  ").is_none());
    }

    #[test]
    fn reads_desktop_entries() {
        let e = desktop_entry("[Desktop Entry]\nName=A\nExec=/opt/a/a --hidden\n").unwrap();
        assert_eq!(e.program, "/opt/a/a");
        assert!(desktop_entry("[Desktop Entry]\nExec=a\nHidden=true\n").is_none());
        assert!(desktop_entry("[Desktop Entry]\nName=A\n").is_none());
    }

    #[test]
    fn service_units_skip_apps_opened_by_user() {
        let list = "pipewire.service loaded active running X\napp-firefox@1.service loaded\napp-foo@autostart.service loaded\n";
        assert_eq!(
            service_units(list),
            ["pipewire.service", "app-foo@autostart.service"]
        );
    }

    #[test]
    fn expands_windows_variables() {
        let var = |n: &str| (n == "A").then(|| r"C:\A".to_string());
        assert_eq!(expand_env(r"%A%\x.exe 5% %B%", var), r"C:\A\x.exe 5% %B%");
    }

    #[test]
    fn reads_shortcut_target() {
        let mut link = vec![0u8; 0x4C];
        link[0] = 0x4C;
        link[0x14] = 3;
        link.extend([2, 0, 9, 9]); // IDList 2 byte
        let mut info = vec![0u8; 0x1C];
        info[4] = 0x1C;
        info[8] = 1;
        info[0x10] = 0x1C;
        info.extend(b"C:\\A b\\a.exe\0sisa");
        link.extend(&info);
        assert_eq!(shortcut_target(&link).unwrap(), r"C:\A b\a.exe");
        for len in 0..link.len() - info.len() + 0x14 {
            assert_eq!(shortcut_target(&link[..len]), None);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reads_launchd_jobs() {
        let job = |body: &str| {
            let xml = format!("<plist version=\"1.0\"><dict>{body}</dict></plist>");
            launchd_entry(&plist::Value::from_reader_xml(xml.as_bytes()).unwrap())
        };
        let args =
            "<key>ProgramArguments</key><array><string>a</string><string>-x</string></array>";
        let e = job(args).unwrap();
        assert_eq!((e.program.as_str(), e.args), ("a", vec!["-x".to_string()]));
        let e = job(&format!("<key>Program</key><string>/opt/b</string>{args}")).unwrap();
        assert_eq!(
            (e.program.as_str(), e.args),
            ("/opt/b", vec!["-x".to_string()])
        );
        assert!(job(&format!("<key>Disabled</key><true/>{args}")).is_none());
        assert!(job("").is_none());
    }

    #[test]
    fn parses_window_and_tty_sources() {
        let ls = "1) \"Foo\" ASN:0x0-0x1:\n    pid = 418 token=[pid=9] type=\"UIElement\" flavor=3\n    pid = 700 !signalled type=\"Foreground\" flavor=3\n";
        assert_eq!(foreground_pids(ls), HashSet::from([700]));
        let wm = "0x03 0 812 host Judul 99\n0x04 -1 900 host x\nrusak\n";
        assert_eq!(wmctrl_pids(wm), HashSet::from([812, 900]));
        assert!(stat_has_tty("12 (a) b) S 1 12 12 34816 12 0"));
        assert!(!stat_has_tty("12 (node) S 1 12 12 0 -1 0"));
    }

    #[test]
    fn sampler_lists_this_process() {
        let mut sampler = Sampler::new();
        let snap = sampler.sample();
        let me = snap
            .procs
            .iter()
            .find(|p| p.pid == std::process::id())
            .unwrap();
        assert!(me.own_user && me.flags.protected && !me.flags.orphan);
        assert!(me.mem > 0 && me.exe.is_some());
        let cwd = me.cwd.as_ref().unwrap().canonicalize().unwrap();
        let expected = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert_eq!(cwd, expected);
        assert!(snap.mem_total > 0 && snap.mem_used <= snap.mem_total);
        let disk = snap.storage.expect("disk home terbaca");
        assert!(disk.total > 0 && disk.available <= disk.total);
    }

    #[test]
    fn kill_refuses_self() {
        let out = kill_process(std::process::id(), 0);
        assert!(matches!(out, KillOutcome::Refused(_)), "{out:?}");
    }

    #[test]
    fn protected_targets_are_refused() {
        // Hanya pemeriksaannya; tidak ada sinyal yang bisa terkirim dari sini.
        assert!(refusal(0, "", None).is_some());
        assert!(refusal(1, "", None).is_some());
        #[cfg(unix)]
        assert!(refusal(u32::MAX, "", None).is_some());
        assert!(refusal(4242, "WindowServer", None).is_some());
        assert!(refusal(4242, "x", Some("/usr/bin/gnome-shell".as_ref())).is_some());
        assert!(refusal(4242, "node", None).is_none());
    }

    #[test]
    fn target_must_be_the_selected_process() {
        let target = |start_time| Target {
            name: "node".into(),
            exe: None,
            start_time,
        };
        assert_eq!(check_target(4242, &target(1000), 1000), None);
        for expected in [900, 1100] {
            assert_eq!(
                check_target(4242, &target(1000), expected),
                Some(KillOutcome::AlreadyGone)
            );
        }
        // 0 = waktu mulai tidak terbaca, jadi identitas tidak bisa dipastikan.
        for (now, expected) in [(0, 0), (1000, 0), (0, 1000)] {
            let out = check_target(4242, &target(now), expected);
            assert!(matches!(out, Some(KillOutcome::Failed(_))), "{out:?}");
        }
    }

    mod dev_server_ports {
        use super::*;
        use std::process::{Command, Stdio};

        const LISTENER: &str = "RILSCLEANER_TEST_LISTEN";

        /// Bukan tes: server palsu untuk tes di bawah; berhenti saat stdin ditutup.
        #[test]
        fn listen_helper() {
            if std::env::var_os(LISTENER).is_some() {
                let _socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let _ = std::io::stdin().read_line(&mut String::new());
            }
        }

        /// Port harus sudah terisi saat tanda sisa agent dihitung.
        #[test]
        fn sampler_flags_background_dev_server_by_port() {
            let dir = tempfile::tempdir().unwrap();
            let exe = dir
                .path()
                .join(format!("node{}", std::env::consts::EXE_SUFFIX));
            std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
            let mut child = Command::new(&exe)
                .args(["--exact", "procs::tests::dev_server_ports::listen_helper"])
                .env(LISTENER, "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            let mut sampler = Sampler::new();
            let server = (0..50).find_map(|_| {
                std::thread::sleep(Duration::from_millis(100));
                let procs = sampler.sample().procs;
                procs
                    .into_iter()
                    .find(|p| p.pid == child.id() && !p.ports.is_empty())
            });
            drop(child.stdin.take());
            child.wait().unwrap();
            let server = server.expect("port server tidak terdeteksi");
            assert_eq!(server.ports.len(), 1);
            assert!(!server.flags.orphan);
            assert_eq!(server.flags.agent_leftover, server.flags.background);
        }
    }

    #[cfg(unix)]
    mod kill {
        use super::*;
        use std::io::{BufRead, BufReader};
        use std::process::{Child, Command, Stdio};

        fn sleeper() -> Child {
            Command::new("sleep").arg("30").spawn().unwrap()
        }

        /// Proses yang sedang keluar sudah hilang dari daftar sesaat sebelum
        /// bisa di-`wait`.
        fn exits_soon(child: &mut Child) -> bool {
            (0..100).any(|_| {
                std::thread::sleep(Duration::from_millis(10));
                child.try_wait().unwrap().is_some()
            })
        }

        fn started(child: &Child) -> u64 {
            lookup(child.id()).unwrap().start_time
        }

        #[test]
        fn kill_with_wrong_start_time_leaves_process_alone() {
            let mut child = sleeper();
            let real = started(&child);
            let wrong = kill_process(child.id(), real - 100);
            std::thread::sleep(Duration::from_millis(200));
            let survived = child.try_wait().unwrap().is_none();
            let right = kill_process(child.id(), real);
            let exited = exits_soon(&mut child);
            let _ = child.kill();
            let _ = child.wait();
            assert_eq!(wrong, KillOutcome::AlreadyGone);
            assert!(survived);
            assert_eq!(right, KillOutcome::Stopped);
            assert!(exited);
        }

        const HELPER: &str = "RILSCLEANER_TEST_IDLE";

        /// Bukan tes: badan proses anak untuk tes di bawah.
        #[test]
        fn idle_helper() {
            if std::env::var_os(HELPER).is_some() {
                println!("siap");
                std::thread::sleep(Duration::from_secs(30));
            }
        }

        /// Salinan biner tes ini, dinamai seperti proses sistem macOS.
        #[cfg(target_os = "macos")]
        #[test]
        fn kill_refuses_protected_name() {
            let dir = tempfile::tempdir().unwrap();
            let exe = dir.path().join("WindowServer");
            std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
            let mut child = Command::new(&exe)
                .args(["--exact", "procs::tests::kill::idle_helper", "--nocapture"])
                .env(HELPER, "1")
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let ready = BufReader::new(child.stdout.take().unwrap())
                .lines()
                .any(|l| l.unwrap().contains("siap"));
            let target = lookup(child.id());
            let out = target.map(|t| kill_process(child.id(), t.start_time));
            std::thread::sleep(Duration::from_millis(200));
            let survived = child.try_wait().unwrap().is_none();
            let _ = child.kill();
            let _ = child.wait();
            assert!(ready && survived);
            assert!(matches!(out, Some(KillOutcome::Refused(_))), "{out:?}");
        }

        #[test]
        fn kill_gone_pid_is_already_gone() {
            let mut child = sleeper();
            child.kill().unwrap();
            child.wait().unwrap();
            assert_eq!(kill_process(child.id(), 1), KillOutcome::AlreadyGone);
        }

        #[test]
        fn kill_unreaped_child_is_already_gone() {
            let mut child = sleeper();
            let started = started(&child);
            child.kill().unwrap();
            std::thread::sleep(Duration::from_millis(300));
            let out = kill_process(child.id(), started);
            child.wait().unwrap();
            assert_eq!(out, KillOutcome::AlreadyGone);
        }

        #[test]
        fn kill_spawned_child_stops() {
            let mut child = sleeper();
            let out = kill_process(child.id(), started(&child));
            let exited = exits_soon(&mut child);
            let _ = child.kill();
            let _ = child.wait();
            assert_eq!(out, KillOutcome::Stopped);
            assert!(exited);
        }

        #[test]
        fn kill_forces_child_that_ignores_term() {
            let mut child = Command::new("sh")
                .args(["-c", "trap '' TERM; echo siap; exec sleep 30"])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut line = String::new();
            BufReader::new(child.stdout.take().unwrap())
                .read_line(&mut line)
                .unwrap();
            let start = Instant::now();
            let out = kill_process(child.id(), started(&child));
            let exited = exits_soon(&mut child);
            let _ = child.kill();
            let _ = child.wait();
            assert_eq!(out, KillOutcome::Killed);
            assert!(exited);
            assert!(start.elapsed() >= TERM_WAIT);
        }

        #[test]
        fn reused_pid_is_not_the_same_process() {
            let mut child = sleeper();
            let real = lookup(child.id()).unwrap();
            let stale = Target {
                start_time: real.start_time - 100,
                ..real.clone()
            };
            let (alive, reused) = (
                is_running(child.id(), &real),
                is_running(child.id(), &stale),
            );
            let _ = child.kill();
            let _ = child.wait();
            assert!(alive && !reused);
        }
    }

    #[test]
    fn storage_is_the_deepest_mount_holding_the_path() {
        let disk = |total| Storage {
            total,
            available: 1,
        };
        let disks = [
            (PathBuf::from("/"), disk(10)),
            (PathBuf::from("/System/Volumes/Data"), disk(20)),
            (PathBuf::from("/Volumes/USB"), disk(30)),
            (PathBuf::from("/kosong"), disk(0)),
        ];
        let of = |p: &str| storage_of(&disks, Path::new(p)).map(|s| s.total);
        assert_eq!(of("/Users/a"), Some(10));
        assert_eq!(of("/System/Volumes/Data/Users/a"), Some(20));
        assert_eq!(of("/Volumes/USB/x"), Some(30));
        assert_eq!(of("/kosong/x"), Some(10), "disk 0 byte dilewati");
    }
}
